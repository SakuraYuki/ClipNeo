use super::*;
use anyhow::{Context, bail};
use image::{DynamicImage, ImageDecoder};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::{
    collections::HashSet,
    fs,
    io::Cursor,
    path::{Path, PathBuf},
};

pub struct Item {
    pub profile: Profile,
    pub bytes: Option<Vec<u8>>,
    pub rich: Option<Vec<u8>>,
    pub when: DateTime<Utc>,
    pub meta: Metadata,
}
impl Item {
    pub fn commit(&self) -> Commit {
        let mut c = Commit::new(
            self.profile.clone(),
            self.when,
            false,
            self.bytes.as_deref(),
            self.rich.as_deref(),
        );
        c.import = Some(self.meta.clone());
        c
    }
}
#[derive(Default, Clone)]
pub struct Summary {
    pub ready: usize,
    pub duplicates: usize,
    pub missing: usize,
    pub invalid: usize,
}
impl std::fmt::Display for Summary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "可导入 {} 条，重复 {} 条，缺附件 {} 条，格式不支持或损坏 {} 条",
            self.ready, self.duplicates, self.missing, self.invalid
        )
    }
}
pub struct Plan {
    db: Connection,
    root: PathBuf,
    ditto: bool,
    server: bool,
    pub organizer: Organizer,
    pub rows: Vec<(i64, String)>,
    pub summary: Summary,
}
fn read_blob(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let m = fs::symlink_metadata(path)?;
    ensure!(m.is_file() && m.len() <= limit as u64, "无效附件");
    Ok(fs::read(path)?)
}
impl Plan {
    pub fn open(path: &Path, mut known: HashSet<String>) -> Result<Self> {
        let path = path.canonicalize()?;
        let parent = path.parent().context("未找到数据目录")?;
        let db = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        db.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF; BEGIN")?;
        let ditto = db.table_exists(None, "Main")? && db.table_exists(None, "Data")?;
        ensure!(
            ditto || db.table_exists(None, "HistoryRecords")?,
            "无法识别数据库"
        );
        let server = !ditto && db.column_exists(None, "HistoryRecords", "UserId")?;
        if server {
            ensure!(
                db.query_row(
                    "SELECT count(DISTINCT UserId) FROM HistoryRecords WHERE IsDeleted=0",
                    [],
                    |r| r.get::<_, i64>(0)
                )? <= 1,
                "请先按用户拆分多账号数据库"
            );
        }
        let base = if parent.file_name().is_some_and(|s| s == "data") {
            parent.parent().unwrap_or(parent)
        } else {
            parent
        };
        let root = if server {
            base.join("history")
        } else {
            base.join("file/history")
        };
        let mut organizer = Organizer::default();
        let groups = base.join("clipneo.json");
        if server && groups.exists() {
            let value: serde_json::Value =
                serde_json::from_slice(&read_blob(&groups, 8 * 1024 * 1024)?)?;
            let map = value
                .as_object()
                .context("无效的分组设置")?
                .iter()
                .map(|(k, v)| (k.to_lowercase(), v.clone()))
                .collect();
            organizer = serde_json::from_value(serde_json::Value::Object(map))?;
        }
        let query = if ditto {
            "SELECT lID FROM Main WHERE COALESCE(bIsGroup,0)=0 ORDER BY lDate DESC,lID DESC"
        } else {
            "SELECT ID FROM HistoryRecords WHERE IsDeleted=0 ORDER BY LastAccessed DESC, ID DESC"
        };
        let ids = db
            .prepare(query)?
            .query_map([], |r| r.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut plan = Self {
            db,
            root,
            ditto,
            server,
            organizer,
            rows: vec![],
            summary: Summary::default(),
        };
        for id in ids {
            match plan.read(id) {
                Ok(item) => {
                    let key = item.profile.id();
                    if known.insert(key.clone()) {
                        plan.rows.push((id, key));
                        plan.summary.ready += 1;
                    } else {
                        plan.summary.duplicates += 1;
                    }
                }
                Err(e)
                    if e.downcast_ref::<std::io::Error>()
                        .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
                {
                    plan.summary.missing += 1
                }
                Err(e) if e.downcast_ref::<rusqlite::Error>().is_some() => return Err(e),
                Err(_) => plan.summary.invalid += 1,
            }
        }
        Ok(plan)
    }
    pub fn source(&self) -> &'static str {
        if self.ditto {
            "Ditto"
        } else if self.server {
            "SyncClipboard Server"
        } else {
            "SyncClipboard"
        }
    }
    pub fn item(&self, index: usize) -> Result<Item> {
        let (id, key) = &self.rows[index];
        let item = self.read(*id)?;
        ensure!(item.profile.id() == *key, "附件在预览后发生变化");
        Ok(item)
    }
    fn read(&self, id: i64) -> Result<Item> {
        if self.ditto {
            return self.ditto_item(id);
        }
        let mut stmt=self.db.prepare("SELECT Type,Text,Hash,LastAccessed,Stared,Pinned,TransferDataFile,Size FROM HistoryRecords WHERE ID=?1")?;
        let mut rows = stmt.query([id])?;
        let row = rows.next()?.context("历史已删除")?;
        let kind = match row.get::<_, i64>(0)? {
            0 => Kind::Text,
            1 => Kind::File,
            2 => Kind::Image,
            3 => Kind::Group,
            _ => bail!("未知类型"),
        };
        let text: String = row.get(1)?;
        let hash = row.get::<_, String>(2)?.to_ascii_uppercase();
        let when = chrono::NaiveDateTime::parse_from_str(
            &row.get::<_, String>(3)?,
            "%Y-%m-%d %H:%M:%S%.f",
        )?
        .and_utc();
        let name = row.get::<_, Option<String>>(6)?.unwrap_or_default();
        let size = u64::try_from(row.get::<_, i64>(7)?)?;
        let mut profile = Profile::text(&text);
        let mut bytes = None;
        let mut rich = None;
        if kind == Kind::Text && (hash.is_empty() || profile.hash == hash) {
            ensure!(
                (self.server || !text.trim().is_empty()) && text.len() <= MAX_TEXT,
                "空或过长文字"
            );
            if profile.has_data {
                bytes = Some(text.into_bytes());
            }
        } else {
            ensure!(valid_hash(&hash), "无效记录标识");
            let folder = self.root.join(format!("{kind:?}_{hash}"));
            // Never follow a database-provided absolute path or a link out of the attachment tree.
            let leaf = name
                .rsplit(['\\', '/'])
                .next()
                .filter(|s| !s.is_empty())
                .unwrap_or(&text);
            ensure!(
                !leaf.contains(['\\', '/', ':', '\0']) && leaf != ".." && leaf != ".",
                "无效文件名"
            );
            let file = folder.join(leaf);
            let canonical = file.canonicalize()?;
            ensure!(
                canonical.starts_with(self.root.canonicalize()?)
                    && !fs::symlink_metadata(&folder)?.file_type().is_symlink(),
                "附件路径越界"
            );
            let data = read_blob(&file, MAX_TRANSFER)?;
            if kind == Kind::Text {
                ensure!(
                    data.len() <= MAX_TEXT && digest(&data) == hash,
                    "无效长文本"
                );
                profile = Profile::text(std::str::from_utf8(&data)?);
            } else {
                let transfer = digest(&data);
                if kind != Kind::Group {
                    ensure!(
                        digest(format!("{text}|{transfer}").as_bytes()) == hash,
                        "附件不匹配"
                    );
                }
                profile = Profile {
                    kind,
                    text: text.clone(),
                    hash: hash.clone(),
                    size: Some(size),
                    has_data: true,
                    data_name: Some(leaf.to_owned()),
                    transfer_data_hash: Some(transfer),
                    synced_at: None,
                };
            }
            bytes = Some(data);
        }
        if self.server && kind == Kind::Text {
            let file = self
                .root
                .join("clipneo-rich")
                .join(format!("{}.bin", profile.hash));
            if file.is_file() {
                ensure!(
                    file.canonicalize()?.starts_with(self.root.canonicalize()?),
                    "格式路径越界"
                );
                rich = Some(RichText::decode(read_blob(&file, MAX_TEXT + 4)?)?.into_bytes());
            }
        }
        let meta = Metadata {
            starred: row.get(4)?,
            pinned: row.get(5)?,
            group: self.organizer.members.get(&profile.id()).cloned(),
        };
        Ok(Item {
            profile,
            when,
            meta,
            bytes,
            rich,
        })
    }
    fn ditto_item(&self, id: i64) -> Result<Item> {
        let sticky = if self.db.column_exists(None, "Main", "stickyClipOrder")? {
            "COALESCE(m.stickyClipOrder,-2147483647)>-2147483647"
        } else {
            "0"
        };
        let date = if self.db.column_exists(None, "Main", "lastPasteDate")? {
            "max(m.lDate,coalesce(m.lastPasteDate,0))"
        } else {
            "m.lDate"
        };
        let (ts,mut meta)=self.db.query_row(&format!("SELECT {date}, m.lDontAutoDelete<>0,{sticky},g.mText FROM Main m LEFT JOIN Main g ON g.lID=m.lParentID AND g.bIsGroup=1 WHERE m.lID=?1"),[id],|r|Ok((r.get::<_,i64>(0)?,Metadata{starred:r.get::<_,Option<bool>>(1)?.unwrap_or_default(),pinned:r.get(2)?,group:r.get(3)?})))?;
        meta.group = meta
            .group
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty() && s.encode_utf16().count() <= 40);
        let when = DateTime::from_timestamp(ts, 0).context("无效时间")?;
        let get = |format: &str| -> Result<Option<Vec<u8>>> {
            Ok(self.db.query_row("SELECT ooData FROM Data WHERE lParentID=?1 AND strClipBoardFormat=?2 COLLATE NOCASE AND length(ooData)<=?3 LIMIT 1",rusqlite::params![id,format,MAX_FILE as i64],|r|r.get(0)).optional()?)
        };
        let text = if let Some(raw) = get("CF_UNICODETEXT")? {
            let (units, tail) = raw.as_chunks::<2>();
            ensure!(tail.is_empty(), "UTF-16 长度错误");
            let wide: Vec<_> = units
                .iter()
                .copied()
                .map(u16::from_le_bytes)
                .take_while(|v| *v != 0)
                .collect();
            String::from_utf16(&wide)?
        } else if let Some(raw) = get("CF_TEXT")? {
            std::str::from_utf8(&raw)?.trim_end_matches('\0').to_owned()
        } else {
            String::new()
        };
        if !text.trim().is_empty() {
            ensure!(text.len() <= MAX_TEXT, "文字过大");
            let html = get("HTML Format")?.unwrap_or_default();
            let rtf = get("Rich Text Format")?.unwrap_or_default();
            let rich = RichText::new(html_fragment(&html).unwrap_or_default(), &rtf)
                .map(RichText::into_bytes);
            let profile = Profile::text(&text);
            return Ok(Item {
                bytes: profile.has_data.then(|| text.into_bytes()),
                profile,
                rich,
                when,
                meta,
            });
        }
        let data = if let Some(png) = get("PNG")? {
            ensure!(png.starts_with(b"\x89PNG\r\n\x1a\n"), "错误的 PNG");
            png
        } else {
            let dib = match get("CF_DIB")? {
                Some(v) => v,
                None => get("CF_DIBV5")?.context("无可用图像")?,
            };
            let mut dec =
                image::codecs::bmp::BmpDecoder::new_without_file_header(Cursor::new(dib))?;
            let mut limits = image::Limits::default();
            limits.max_alloc = Some(128 * 1024 * 1024);
            dec.set_limits(limits)?;
            let mut out = Cursor::new(Vec::new());
            DynamicImage::from_decoder(dec)?.write_to(&mut out, image::ImageFormat::Png)?;
            out.into_inner()
        };
        ensure!(data.len() <= MAX_FILE, "图片过大");
        let transfer = digest(&data);
        let name = format!("Image_{}.png", &transfer[..16]);
        let profile = Profile {
            kind: Kind::Image,
            text: name.clone(),
            hash: digest(format!("{name}|{transfer}").as_bytes()),
            size: Some(data.len() as u64),
            has_data: true,
            data_name: Some(name),
            transfer_data_hash: Some(transfer),
            synced_at: None,
        };
        Ok(Item {
            profile,
            bytes: Some(data),
            rich: None,
            when,
            meta,
        })
    }
}
fn html_fragment(raw: &[u8]) -> Option<&str> {
    let html = std::str::from_utf8(raw).ok()?.trim_end_matches('\0');
    let offset = |key: &str| {
        html.lines()
            .find_map(|l| l.strip_prefix(key))?
            .trim()
            .parse::<usize>()
            .ok()
    };
    if let (Some(a), Some(b)) = (offset("StartFragment:"), offset("EndFragment:")) {
        return html.get(a..b);
    }
    if html.trim_start().starts_with('<') {
        Some(html)
    } else {
        None
    }
}
