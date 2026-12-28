use super::{
    State,
    api::{Api, Kind, Profile, digest},
};
use anyhow::{Context, Result, ensure};
use clipneo_core::{
    BLOCK, Commit, MAX_ARCHIVE, MAX_SYNC_FILE, MAX_TRANSFER, Manifest, Receipt, valid_hash,
};
use futures_util::{StreamExt, TryStreamExt, stream};
use reqwest::Method;
use rusqlite::{Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use std::sync::atomic::Ordering::SeqCst;
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
};

impl Api {
    pub(crate) async fn send_blocks(&self, c: &Commit, data: Option<&[u8]>) -> Result<()> {
        if c.blocks.is_empty() {
            return Ok(());
        }
        let bytes = data.context("附件不完整")?;
        let mut missing = self.missing(&c.blocks).await?;
        let chunks = c
            .blocks
            .iter()
            .zip(bytes.chunks(BLOCK))
            .filter(|(h, _)| missing.remove(*h));
        stream::iter(chunks.map(|(hash, piece)| self.put_block(hash, piece.to_vec())))
            .buffer_unordered(4)
            .try_collect::<Vec<_>>()
            .await?;
        Ok(())
    }
    async fn missing(&self, blocks: &[String]) -> Result<HashSet<String>> {
        Ok(self
            .request(Method::POST, "api/v2/missing")
            .json(blocks)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }
    async fn put_block(&self, hash: &str, bytes: Vec<u8>) -> Result<()> {
        self.request(Method::PUT, &format!("api/v2/blocks/{hash}"))
            .body(bytes)
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }
    pub(crate) async fn commit(&self, c: &Commit) -> Result<Receipt> {
        Ok(self
            .request(Method::POST, "api/v2/commit")
            .json(c)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }
    async fn block(&self, hash: &str) -> Result<Vec<u8>> {
        let mut resp = self
            .request(Method::GET, &format!("api/v2/blocks/{hash}"))
            .send()
            .await?
            .error_for_status()?;
        let mut bytes = vec![];
        while let Some(chunk) = resp.chunk().await? {
            ensure!(bytes.len() + chunk.len() <= BLOCK, "分块过大");
            bytes.extend_from_slice(&chunk);
        }
        ensure!(digest(&bytes) == hash, "分块校验失败");
        Ok(bytes)
    }
}
fn file_blocks(mut file: File, p: &Profile) -> Result<(File, Vec<String>, usize)> {
    let len = usize::try_from(file.metadata()?.len())?;
    ensure!(len > 0 && len <= MAX_ARCHIVE, "文件快照大小异常");
    let mut hashes = Vec::new();
    let mut sum = Sha256::new();
    let mut buffer = vec![0; BLOCK];
    for pos in (0..len).step_by(BLOCK) {
        let bytes = &mut buffer[..BLOCK.min(len - pos)];
        file.read_exact(bytes)?;
        sum.update(&*bytes);
        hashes.push(digest(bytes));
    }
    let transfer = format!("{:X}", sum.finalize());
    ensure!(
        p.transfer_data_hash.as_ref() == Some(&transfer),
        "文件快照校验失败"
    );
    Ok((file, hashes, len))
}

impl State {
    pub(super) async fn send_file(&self, c: &mut Commit, file: File) -> Result<()> {
        self.progress.store(0, SeqCst);
        let profile = c.profile.clone();
        let (mut file, hashes, len) =
            tokio::task::spawn_blocking(move || file_blocks(file, &profile)).await??;
        c.blocks = hashes;
        let mut missing = self.api.missing(&c.blocks).await?;
        let pieces: Vec<_> = c
            .blocks
            .iter()
            .enumerate()
            .filter(|(_, hash)| missing.remove(*hash))
            .collect();
        let total = pieces.len();
        let mut sends = stream::iter(pieces.into_iter().map(|(i, hash)| {
            let offset = i * BLOCK;
            let mut bytes = vec![0; BLOCK.min(len - offset)];
            let read = file
                .seek(SeekFrom::Start(offset as u64))
                .and_then(|_| file.read_exact(&mut bytes));
            async move {
                read?;
                self.api.put_block(hash, bytes).await
            }
        }))
        .buffer_unordered(4);
        let mut done = 0;
        while sends.try_next().await?.is_some() {
            done += 1;
            self.progress.store((done * 100 / total).min(99), SeqCst);
        }
        self.progress.store(99, SeqCst);
        Ok(())
    }

    pub(super) async fn download_data(&self, p: &Profile) -> Result<Vec<u8>> {
        let mut data = Vec::new();
        self.download_into(p, &mut data, MAX_TRANSFER).await?;
        Ok(data)
    }

    pub(super) async fn download_file(&self, p: &Profile) -> Result<File> {
        let mut file = tempfile::tempfile_in(&self.cache)?;
        let max = if p.kind == Kind::Group {
            MAX_ARCHIVE
        } else {
            MAX_SYNC_FILE
        };
        self.download_into(p, &mut file, max).await?;
        Ok(file)
    }

    async fn download_into(
        &self,
        p: &Profile,
        output: &mut (impl Write + Send),
        max: usize,
    ) -> Result<()> {
        if !self.fast.load(SeqCst) || (p.kind != Kind::Group && p.size.unwrap_or(0) <= BLOCK as u64)
        {
            output.write_all(&self.api.download(p).await?)?;
            return Ok(());
        }
        p.validate()?;
        let manifest: Manifest = self
            .api
            .request(Method::GET, &format!("api/v2/files/{}", p.id()))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        ensure!(
            !manifest.blocks.is_empty()
                && manifest.blocks.len() <= max.div_ceil(BLOCK)
                && manifest.blocks.iter().all(|h| valid_hash(h)),
            "无效的分块列表"
        );
        let path = self.cache.join(format!(
            "blocks-{}.sqlite",
            digest(self.api.scope.as_bytes())
        ));
        let db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_secs(2))?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS blocks(hash TEXT UNIQUE, bytes BLOB)")?;
        let mut length = 0;
        let mut hash = Sha256::new();
        // Keep at most four pieces in memory, including when a block is reused.
        for batch in manifest.blocks.chunks(4) {
            let mut pieces = HashMap::new();
            let mut missing = HashSet::new();
            for h in batch {
                if pieces.contains_key(h) || missing.contains(h) {
                    continue;
                }
                let cached: Option<Vec<u8>> = db
                    .query_row("SELECT bytes FROM blocks WHERE hash=?1", [h], |r| r.get(0))
                    .optional()?;
                if let Some(b) = cached.filter(|b| b.len() <= BLOCK && digest(b) == *h) {
                    pieces.insert(h.clone(), b);
                } else {
                    missing.insert(h.clone());
                }
            }
            let mut downloads = stream::iter(missing.into_iter().map(|h| async move {
                let bytes = self.api.block(&h).await?;
                Ok::<_, anyhow::Error>((h, bytes))
            }))
            .buffer_unordered(4);
            while let Some((h, bytes)) = downloads.try_next().await? {
                db.execute(
                    "INSERT OR REPLACE INTO blocks VALUES(?1,?2)",
                    rusqlite::params![h, bytes],
                )?;
                db.execute("DELETE FROM blocks WHERE rowid IN (SELECT rowid FROM blocks ORDER BY rowid DESC LIMIT -1 OFFSET 64)",[])?;
                pieces.insert(h, bytes);
            }
            for h in batch {
                let bytes = &pieces[h];
                length += bytes.len();
                ensure!(length <= max, "文件超出大小限制");
                output.write_all(bytes)?;
                hash.update(bytes);
            }
        }
        let sum = format!("{:X}", hash.finalize());
        ensure!(
            sum == manifest.digest
                && p.transfer_data_hash
                    .as_ref()
                    .is_none_or(|v| sum.eq_ignore_ascii_case(v))
                && (p.kind != Kind::Text || sum.eq_ignore_ascii_case(&p.hash)),
            "附件内容不匹配"
        );
        Ok(())
    }
}
