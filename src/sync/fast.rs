use super::{
    State,
    api::{Api, Kind, Profile, digest},
    content::{Content, decode},
};
use anyhow::{Context, Result, ensure};
use clipneo_core::{BLOCK, Commit, MAX_TRANSFER, Manifest, Receipt, valid_hash};
use futures_util::{StreamExt, TryStreamExt, stream};
use reqwest::Method;
use rusqlite::{Connection, OptionalExtension};
use std::sync::atomic::Ordering::SeqCst;

impl Api {
    pub(crate) async fn send_blocks(&self, c: &Commit, data: Option<&[u8]>) -> Result<()> {
        if c.blocks.is_empty() {
            return Ok(());
        }
        let bytes = data.context("附件不完整")?;
        let missing: Vec<String> = self
            .request(Method::POST, "api/v2/missing")
            .json(&c.blocks)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let mut seen = std::collections::HashSet::new();
        let chunks = c
            .blocks
            .iter()
            .zip(bytes.chunks(BLOCK))
            .filter(|(h, _)| missing.contains(h) && seen.insert(*h));
        stream::iter(chunks.map(|(hash, piece)| async move {
            self.request(Method::PUT, &format!("api/v2/blocks/{hash}"))
                .body(piece.to_vec())
                .send()
                .await?
                .error_for_status()?;
            Ok::<_, anyhow::Error>(())
        }))
        .buffer_unordered(4)
        .try_collect::<Vec<_>>()
        .await?;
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
impl State {
    pub(super) async fn resolve_content(&self, p: &Profile) -> Result<Content> {
        if !self.fast.load(SeqCst) || !p.has_data || p.size.unwrap_or(0) <= BLOCK as u64 {
            return self.api.resolve(p, &self.cache).await;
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
                && manifest.blocks.len() <= MAX_TRANSFER.div_ceil(BLOCK)
                && manifest.blocks.iter().all(|v| valid_hash(v)),
            "无效的分块列表"
        );
        let path = self.cache.join(format!(
            "blocks-{}.sqlite",
            digest(self.api.scope.as_bytes())
        ));
        let db = Connection::open(path)?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS blocks(hash TEXT UNIQUE, bytes BLOB)")?;
        let mut pieces = std::collections::HashMap::new();
        let mut missing = vec![];
        for hash in &manifest.blocks {
            if pieces.contains_key(hash) || missing.contains(hash) {
                continue;
            }
            let cached: Option<Vec<u8>> = db
                .query_row("SELECT bytes FROM blocks WHERE hash=?1", [hash], |r| {
                    r.get(0)
                })
                .optional()?;
            if let Some(b) = cached.filter(|b| b.len() <= BLOCK && digest(b) == *hash) {
                pieces.insert(hash.clone(), b);
            } else {
                missing.push(hash.clone());
            }
        }
        let mut downloads = stream::iter(missing.into_iter().map(|hash| async move {
            let bytes = self.api.block(&hash).await?;
            Ok::<_, anyhow::Error>((hash, bytes))
        }))
        .buffer_unordered(4);
        while let Some((hash, bytes)) = downloads.try_next().await? {
            db.execute(
                "INSERT OR REPLACE INTO blocks VALUES(?1,?2)",
                rusqlite::params![hash, bytes],
            )?;
            db.execute("DELETE FROM blocks WHERE rowid IN (SELECT rowid FROM blocks ORDER BY rowid DESC LIMIT -1 OFFSET 64)",[])?;
            pieces.insert(hash, bytes);
        }
        let mut data = vec![];
        for h in manifest.blocks {
            data.extend_from_slice(&pieces[&h]);
        }
        let sum = digest(&data);
        ensure!(
            sum == manifest.digest
                && p.transfer_data_hash
                    .as_ref()
                    .is_none_or(|v| sum.eq_ignore_ascii_case(v))
                && (p.kind != Kind::Text || sum.eq_ignore_ascii_case(&p.hash)),
            "附件内容不匹配"
        );
        decode(p, data, &self.cache)
    }
}
