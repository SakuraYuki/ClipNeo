use crate::organizer::{Change, Mark, Organizer, Selection};
use crate::sync::{
    Client,
    api::{Profile, Record},
    content::Upload,
};
use chrono::{DateTime, Utc};
use pinyin::ToPinyin;
use rusqlite::{Connection, OptionalExtension, Result, params};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

const MAX_ITEMS: usize = 100;
const MAX_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_LINES: usize = 10;
const PREVIEW_CHARS: usize = 1200;

pub struct Entry {
    pub rich: bool,
    pub key: String,
    pub used: i64,
    pub modified: Option<i64>,
    pub id: i64,
    pub remote: Option<Profile>,
    pub starred: bool,
    pub pinned: bool,
    local_text: String,
    pub count: usize,
    lowercase: Option<String>,
    pinyin: String,
    initials: String,
}

impl Entry {
    pub fn text(&self) -> &str {
        self.remote.as_ref().map_or(&self.local_text, |p| &p.text)
    }

    pub fn preview(&self) -> String {
        preview(self.text(), self.count)
    }

    pub fn text_len(&self) -> Option<usize> {
        match &self.remote {
            Some(p) if p.kind != crate::sync::api::Kind::Text => None,
            Some(p) if p.has_data => p.size.map(|s| s as usize),
            _ => Some(self.count),
        }
    }
    // The panel normalizes the query once, not once per row.
    pub fn matches(&self, query: &str) -> bool {
        query.is_empty()
            || self
                .lowercase
                .as_deref()
                .unwrap_or_else(|| self.text())
                .contains(query)
            || self.pinyin.contains(query)
            || self.initials.contains(query)
    }
}

fn search_forms(text: &str) -> (String, String) {
    if text.is_ascii() {
        return (String::new(), String::new());
    }
    let mut full = String::new();
    let mut initials = String::new();
    let mut has_chinese = false;
    for ch in text.chars() {
        if let Some(py) = ch.to_pinyin() {
            has_chinese = true;
            full.push_str(py.plain());
            initials.push(py.plain().as_bytes()[0] as char);
        } else {
            full.extend(ch.to_lowercase());
            initials.extend(ch.to_lowercase());
        }
    }
    if has_chinese {
        (full, initials)
    } else {
        (String::new(), String::new())
    }
}

fn preview(text: &str, count: usize) -> String {
    let mut s = text
        .chars()
        .take(PREVIEW_CHARS)
        .collect::<String>()
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\t', "    ");
    if count > PREVIEW_CHARS {
        s.push('…');
    }
    s
}

pub struct Snapshot {
    pub organizer: Organizer,
    pub client: Option<(Client, u64)>,
    pub rows: Vec<Entry>,
    pub lines: usize,
    pub thumbnails: bool,
    pub compact: bool,
    pub warning: Option<&'static str>,
}

pub struct History(Connection, String);

pub struct Pending {
    pub upload: Upload,
    pub when: DateTime<Utc>,
    pub publish: bool,
}
fn encode(p: &Profile) -> Result<String> {
    serde_json::to_string(p).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))
}
fn decode(s: String) -> Result<Profile> {
    serde_json::from_str(&s).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(5, rusqlite::types::Type::Text, Box::new(e))
    })
}

impl History {
    pub fn local() -> Result<Self, Box<dyn std::error::Error>> {
        let root = dirs::data_local_dir().ok_or("找不到应用数据目录")?;
        Self::in_data_root(&root)
    }

    fn in_data_root(root: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        let dir = root.join("ClipNeo");
        let database = dir.join("history.sqlite3");
        let legacy = root.join("ClipNeon/history.sqlite3");
        if !database.try_exists()? && legacy.try_exists()? {
            return Ok(Self::open(&legacy)?);
        }
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.recursive(true).create(&dir)?;
        Ok(Self::open(&database)?)
    }

    pub fn open(path: &Path) -> Result<Self> {
        Self::init(Connection::open(path)?)
    }

    pub fn memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(db: Connection) -> Result<Self> {
        db.busy_timeout(Duration::from_millis(300))?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                body TEXT NOT NULL, bytes INTEGER NOT NULL, chars INTEGER NOT NULL,
                pinyin TEXT NOT NULL, initials TEXT NOT NULL, used INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS recent_history ON history(used DESC);
             CREATE TABLE IF NOT EXISTS settings (
                id INTEGER PRIMARY KEY CHECK(id=1),
                max_lines INTEGER NOT NULL CHECK(max_lines BETWEEN 1 AND 10)
             );
             INSERT OR IGNORE INTO settings VALUES(1,3);
             CREATE TABLE IF NOT EXISTS panel_size(id INTEGER PRIMARY KEY CHECK(id=1),width INTEGER NOT NULL,height INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS shortcut(id INTEGER PRIMARY KEY CHECK(id=1),binding TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS display(id INTEGER PRIMARY KEY CHECK(id=1), thumbnails INTEGER NOT NULL, compact INTEGER NOT NULL);
             INSERT OR IGNORE INTO display VALUES(1,1,1);
             CREATE TABLE IF NOT EXISTS update_settings(id INTEGER PRIMARY KEY CHECK(id=1), mode TEXT NOT NULL);
             INSERT OR IGNORE INTO update_settings VALUES(1,'download');
             CREATE TABLE IF NOT EXISTS file_settings(id INTEGER PRIMARY KEY CHECK(id=1), mib INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS formats(scope TEXT,key TEXT,PRIMARY KEY(scope,key));
             CREATE TABLE IF NOT EXISTS attachment_paths(scope TEXT,key TEXT,original INTEGER,paths TEXT NOT NULL,PRIMARY KEY(scope,key,original));
             CREATE TABLE IF NOT EXISTS thumbnails(scope TEXT, key TEXT, png BLOB NOT NULL, PRIMARY KEY(scope,key));
             CREATE TABLE IF NOT EXISTS organizers(scope TEXT PRIMARY KEY,revision INTEGER NOT NULL,body TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS sync_state(scope TEXT PRIMARY KEY,checkpoint INTEGER);
             CREATE TABLE IF NOT EXISTS synced(
                scope TEXT,key TEXT,profile TEXT,used INTEGER,modified INTEGER,pinyin TEXT,initials TEXT,
                starred INTEGER,pinned INTEGER,PRIMARY KEY(scope,key));
             CREATE TABLE IF NOT EXISTS pending(
                scope TEXT,key TEXT,profile TEXT,data BLOB,used INTEGER,publish INTEGER,PRIMARY KEY(scope,key));",
        )?;
        if !db.column_exists(None, "history", "migrated")? {
            db.execute_batch("ALTER TABLE history ADD COLUMN migrated TEXT;")?;
        }
        if !db.column_exists(None, "history", "pinned")? {
            db.execute_batch("ALTER TABLE history ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0;")?;
        }
        if !db.column_exists(None, "history", "starred")? {
            db.execute_batch("ALTER TABLE history ADD COLUMN starred INTEGER NOT NULL DEFAULT 0;")?;
        }
        if !db.column_exists(None, "synced", "deferred")? {
            db.execute_batch("ALTER TABLE synced ADD COLUMN deferred INTEGER NOT NULL DEFAULT 0;")?;
        }
        if !db.column_exists(None, "thumbnails", "resolution")? {
            db.execute_batch("ALTER TABLE thumbnails ADD COLUMN resolution TEXT;")?;
        }
        for table in ["history", "pending"] {
            if !db.column_exists(None, table, "rich")? {
                db.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN rich BLOB;"))?;
            }
        }
        if !db.column_exists(None, "pending", "spool")? {
            db.execute_batch("ALTER TABLE pending ADD COLUMN spool TEXT;")?;
        }
        Ok(Self(db, String::new()))
    }

    // Import once. Old local copies must never become the active server clipboard.
    pub fn bind(&mut self, scope: &str) -> Result<()> {
        let tx = self.0.transaction()?;
        tx.execute(
            "INSERT OR IGNORE INTO sync_state(scope) VALUES(?1)",
            [scope],
        )?;
        let old = tx
            .prepare("SELECT id,body,used FROM history WHERE migrated IS NULL ORDER BY used")?
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>>>()?;
        let now = Utc::now().timestamp_micros();
        let start = now - old.len() as i64 * 1000;
        for (i, (id, text, used)) in old.into_iter().enumerate() {
            let p = Profile::text(&text);
            let time = if used < 1_000_000_000_000 {
                start + i as i64 * 1000
            } else {
                used
            };
            let bytes = p.has_data.then(|| text.into_bytes());
            tx.execute(
                "INSERT OR IGNORE INTO pending(scope,key,profile,data,used,publish,rich)
                VALUES(?1,?2,?3,?4,?5,0,(SELECT rich FROM history WHERE id=?6))",
                params![scope, p.id(), encode(&p)?, bytes, time, id],
            )?;
            tx.execute(
                "UPDATE history SET migrated=?1 WHERE id=?2",
                params![scope, id],
            )?;
        }
        tx.commit()?;
        self.1 = scope.to_owned();
        Ok(())
    }

    pub fn checkpoint(&self) -> Result<Option<DateTime<Utc>>> {
        Ok(self
            .0
            .query_row(
                "SELECT checkpoint FROM sync_state WHERE scope=?1",
                [&self.1],
                |r| r.get::<_, Option<i64>>(0),
            )?
            .and_then(DateTime::from_timestamp_micros))
    }

    pub fn advance(&self, t: DateTime<Utc>) -> Result<()> {
        self.0.execute(
            "UPDATE sync_state SET checkpoint=?2 WHERE scope=?1",
            params![self.1, t.timestamp_micros()],
        )?;
        Ok(())
    }

    pub fn merge(&mut self, records: &[Record]) -> Result<()> {
        let tx = self.0.transaction()?;
        for r in records {
            let p = &r.profile;
            let profile = if r.is_deleted { None } else { Some(encode(p)?) };
            let (full, initials) = if r.is_deleted {
                Default::default()
            } else {
                search_forms(&p.text)
            };
            let changed = tx.execute("INSERT INTO synced(scope,key,profile,used,modified,pinyin,initials,starred,pinned)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)
                ON CONFLICT(scope,key) DO UPDATE SET profile=excluded.profile,used=excluded.used,
                modified=excluded.modified,pinyin=excluded.pinyin,initials=excluded.initials,
                deferred=CASE WHEN excluded.modified=synced.modified AND excluded.profile IS NOT NULL
                    AND NOT excluded.starred AND NOT excluded.pinned THEN synced.deferred ELSE 0 END,
                starred=excluded.starred,pinned=excluded.pinned WHERE excluded.modified>=synced.modified",
                params![self.1,p.id(),profile,r.last_accessed.timestamp_micros(),r.last_modified.timestamp_micros(),full,initials,r.starred,r.pinned])?;
            if changed > 0 && r.is_deleted {
                tx.execute(
                    "DELETE FROM formats WHERE scope=?1 AND key=?2",
                    params![self.1, p.id()],
                )?;
                tx.execute(
                    "DELETE FROM attachment_paths WHERE scope=?1 AND key=?2",
                    params![self.1, p.id()],
                )?;
                tx.execute(
                    "DELETE FROM thumbnails WHERE scope=?1 AND key=?2",
                    params![self.1, p.id()],
                )?;
            }
        }
        tx.commit()
    }

    pub fn defer_current(&self, key: &str, modified: i64) -> Result<bool> {
        Ok(self.0.execute(
            "UPDATE synced SET deferred=1 WHERE scope=?1 AND key=?2 AND modified=?3
            AND profile IS NOT NULL AND NOT pinned AND NOT starred
            AND NOT EXISTS (SELECT 1 FROM pending WHERE scope=?1 AND key=?2)",
            params![self.1, key, modified],
        )? == 1)
    }

    pub fn deferred(&self) -> Result<std::collections::BTreeMap<String, i64>> {
        self.0
            .prepare("SELECT key,modified FROM synced WHERE scope=?1 AND deferred=1")?
            .query_map([&self.1], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect()
    }

    pub fn replace_formats(&mut self, keys: &[String]) -> Result<()> {
        let tx = self.0.transaction()?;
        tx.execute("DELETE FROM formats WHERE scope=?1", [&self.1])?;
        for key in keys {
            tx.execute(
                "INSERT OR IGNORE INTO formats VALUES(?1,?2)",
                params![self.1, key],
            )?;
        }
        tx.commit()
    }

    pub fn has_format(&self, key: &str) -> Result<bool> {
        self.0.query_row(
            "SELECT EXISTS(SELECT 1 FROM formats WHERE scope=?1 AND key=?2)",
            params![self.1, key],
            |r| r.get(0),
        )
    }

    pub fn set_format(&self, key: &str, rich: bool) -> Result<()> {
        let sql = if rich {
            "INSERT OR IGNORE INTO formats VALUES(?1,?2)"
        } else {
            "DELETE FROM formats WHERE scope=?1 AND key=?2"
        };
        self.0.execute(sql, params![self.1, key])?;
        Ok(())
    }

    pub fn local_format(&self, id: i64) -> Result<Option<Vec<u8>>> {
        self.0
            .query_row("SELECT rich FROM history WHERE id=?1", [id], |r| r.get(0))
    }

    pub fn queued_format(&self, key: &str) -> Result<Option<Option<Vec<u8>>>> {
        self.0
            .query_row(
                "SELECT rich FROM pending WHERE scope=?1 AND key=?2",
                params![self.1, key],
                |r| r.get(0),
            )
            .optional()
    }

    pub fn enqueue(&mut self, upload: &Upload, when: DateTime<Utc>) -> Result<()> {
        self.enqueue_with_paths(upload, when, &[])
    }

    pub(crate) fn enqueue_with_paths(
        &mut self,
        upload: &Upload,
        when: DateTime<Utc>,
        originals: &[PathBuf],
    ) -> Result<()> {
        self.enqueue_snapshot(upload, when, originals, None)
    }

    pub(crate) fn pending_dir(&self) -> PathBuf {
        self.0
            .path()
            .and_then(|s| Path::new(s).parent())
            .map(|p| p.join("pending-files"))
            .unwrap_or_else(std::env::temp_dir)
    }

    fn spool(&self, p: &Profile) -> Result<Option<PathBuf>> {
        let name: Option<String> = self
            .0
            .query_row(
                "SELECT spool FROM pending WHERE scope=? AND key=? AND spool IS NOT NULL",
                params![self.1, p.id()],
                |r| r.get(0),
            )
            .optional()?;
        name.map(|n| {
            if Path::new(&n).file_name() != Some(n.as_ref()) || !n.starts_with("clipneo-") {
                return Err(rusqlite::Error::InvalidQuery);
            }
            Ok(self.pending_dir().join(n))
        })
        .transpose()
    }

    pub(crate) fn pending_file(&self, p: &Profile) -> anyhow::Result<Option<std::fs::File>> {
        Ok(self.spool(p)?.map(std::fs::File::open).transpose()?)
    }

    pub(crate) fn enqueue_snapshot(
        &mut self,
        upload: &Upload,
        when: DateTime<Utc>,
        originals: &[PathBuf],
        file: Option<tempfile::NamedTempFile>,
    ) -> Result<()> {
        let replacing = file.is_some() || upload.bytes.is_some();
        let old = if replacing {
            self.spool(&upload.profile)?
        } else {
            None
        };
        let name = file
            .as_ref()
            .map(|f| f.path().file_name().unwrap().to_string_lossy());
        let tx = self.0.transaction()?;
        if !originals.is_empty() {
            let paths = serde_json::to_string(originals)
                .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
            tx.execute(
                "INSERT OR REPLACE INTO attachment_paths(scope,key,original,paths) VALUES(?1,?2,1,?3)",
                params![self.1, upload.profile.id(), paths],
            )?;
        }
        tx.execute(
            "UPDATE synced SET deferred=0 WHERE scope=?1 AND key=?2 AND deferred=1",
            params![self.1, upload.profile.id()],
        )?;
        tx.execute(
            "UPDATE pending SET publish=0 WHERE scope=?1 AND publish=1",
            [&self.1],
        )?;
        tx.execute(
            "INSERT INTO pending(scope,key,profile,data,used,publish,rich,spool) VALUES(?1,?2,?3,?4,?5,1,?6,?7)
            ON CONFLICT(scope,key) DO UPDATE SET
            profile=CASE WHEN ?8 THEN excluded.profile ELSE pending.profile END,
            data=CASE WHEN ?8 THEN excluded.data ELSE pending.data END,
            spool=CASE WHEN ?8 THEN excluded.spool ELSE pending.spool END,
            used=excluded.used,publish=1,rich=excluded.rich",
            params![
                self.1,
                upload.profile.id(),
                encode(&upload.profile)?,
                upload.bytes,
                when.timestamp_micros(),upload.rich,name.as_deref(),replacing
            ],
        )?;
        let kept = file
            .map(|f| f.keep().map(|(_, path)| path))
            .transpose()
            .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
        let result = tx.commit();
        let discard = if result.is_ok() { old } else { kept };
        if let Some(path) = discard {
            let _ = std::fs::remove_file(path);
        }
        result
    }

    pub(crate) fn uploads_pending(&self) -> Result<bool> {
        self.0
            .query_row("SELECT EXISTS(SELECT 1 FROM pending)", [], |row| row.get(0))
    }

    pub fn pending(&self) -> Result<Option<Pending>> {
        self.pending_for(clipneo_core::MAX_SYNC_FILE)
    }
    pub(crate) fn pending_for(&self, limit: usize) -> Result<Option<Pending>> {
        self.0.query_row("SELECT profile,data,used,publish,rich FROM pending WHERE scope=?1
            AND (json_extract(profile,'$.type') NOT IN ('File','Group') OR coalesce(json_extract(profile,'$.size'),0)<=?2) ORDER BY publish DESC,used DESC LIMIT 1",
            params![self.1,limit as i64],|r|Ok(Pending{upload:Upload{profile:decode(r.get(0)?)?,bytes:r.get(1)?,rich:r.get(4)?},
            when: DateTime::from_timestamp_micros(r.get(2)?).ok_or(rusqlite::Error::InvalidQuery)?,publish:r.get(3)?})).optional()
    }

    pub fn thumbnail(&self, p: &Profile) -> Result<Option<(Vec<u8>, Option<String>)>> {
        self.0
            .query_row(
                "SELECT png,resolution FROM thumbnails WHERE scope=?1 AND key=?2",
                params![self.1, p.id()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
    }

    pub fn cache_resolution(&self, p: &Profile, resolution: &str) -> Result<()> {
        self.0.execute(
            "UPDATE thumbnails SET resolution=?3 WHERE scope=?1 AND key=?2",
            params![self.1, p.id(), resolution],
        )?;
        Ok(())
    }

    pub fn cache_thumbnail(&mut self, p: &Profile, data: &[u8]) -> Result<()> {
        let tx = self.0.transaction()?;
        // The item may have been deleted on another device during the download.
        tx.execute(
            "INSERT OR REPLACE INTO thumbnails(scope,key,png)
            SELECT scope,key,?3 FROM synced WHERE scope=?1 AND key=?2 AND profile IS NOT NULL",
            params![self.1, p.id(), data],
        )?;
        tx.execute(
            "DELETE FROM thumbnails WHERE rowid IN
            (SELECT rowid FROM thumbnails ORDER BY rowid DESC LIMIT -1 OFFSET 256)",
            [],
        )?;
        tx.commit()
    }

    // Paths are local to this device. Never include them in a profile or upload.
    pub(crate) fn cache_paths(&self, p: &Profile, paths: &[PathBuf]) -> anyhow::Result<()> {
        // Do not recreate a deleted record's mapping if a download finishes late.
        self.0.execute(
            "INSERT OR REPLACE INTO attachment_paths(scope,key,original,paths)
             SELECT ?1,?2,0,?3 WHERE EXISTS(SELECT 1 FROM synced WHERE scope=?1 AND key=?2 AND profile IS NOT NULL)
             OR EXISTS(SELECT 1 FROM pending WHERE scope=?1 AND key=?2)",
            params![self.1, p.id(), serde_json::to_string(paths)?],
        )?;
        Ok(())
    }

    pub(crate) fn attachment_paths(&self, p: &Profile) -> anyhow::Result<Vec<Vec<PathBuf>>> {
        let mut stmt = self.0.prepare(
            "SELECT paths FROM attachment_paths WHERE scope=?1 AND key=?2 ORDER BY original DESC",
        )?;
        stmt.query_map(params![self.1, p.id()], |r| r.get::<_, String>(0))?
            .map(|row| Ok(serde_json::from_str(&row?)?))
            .collect()
    }

    pub fn pending_data(&self, p: &Profile) -> Result<Option<Vec<u8>>> {
        self.0
            .query_row(
                "SELECT data FROM pending WHERE scope=?1 AND key=?2 AND data IS NOT NULL",
                params![self.1, p.id()],
                |r| r.get(0),
            )
            .optional()
    }

    pub fn finish(&self, p: &Profile, when: DateTime<Utc>) -> Result<()> {
        let spool = self.spool(p)?;
        let removed = self.0.execute(
            "DELETE FROM pending WHERE scope=?1 AND key=?2 AND used=?3",
            params![self.1, p.id(), when.timestamp_micros()],
        )?;
        if removed > 0
            && let Some(path) = spool
        {
            let _ = std::fs::remove_file(path);
        }
        Ok(())
    }

    pub fn import_local(&mut self, item: clipneo_core::import::Item) -> anyhow::Result<bool> {
        anyhow::ensure!(
            self.1.is_empty() && item.profile.kind == clipneo_core::Kind::Text,
            "本机仅支持导入文本"
        );
        let text = match item.bytes {
            Some(b) => String::from_utf8(b)?,
            None => item.profile.text,
        };
        let mut groups = self.organizer()?;
        let tx = self.0.transaction()?;
        let (full, initials) = search_forms(&text);
        let added=tx.execute("INSERT INTO history(body,bytes,chars,pinyin,initials,used,migrated,rich,pinned,starred)
            SELECT ?1,?2,?3,?4,?5,?6,'import',?7,?8,?9 WHERE NOT EXISTS(SELECT 1 FROM history WHERE bytes=?2 AND body=?1)",
            params![text,text.len() as i64,text.chars().count() as i64,full,initials,item.when.timestamp_micros(),item.rich,item.meta.pinned,item.meta.starred])?;
        if added > 0
            && let Some(group) = item.meta.group
        {
            if !groups.groups.contains(&group) {
                groups.groups.push(group.clone());
            }
            groups
                .members
                .insert(tx.last_insert_rowid().to_string(), group);
            groups.revision += 1;
            Self::write_organizer(&tx, &self.1, &groups, None)?;
        }
        tx.commit()?;
        Ok(added > 0)
    }

    pub fn record(&mut self, text: &str) -> Result<()> {
        self.record_local(text, false)
    }

    // Keep text copied explicitly in local-only mode out of a later account import.
    pub fn record_local(&mut self, text: &str, private: bool) -> Result<()> {
        self.record_formatted(text, private, None)
    }

    pub fn record_formatted(
        &mut self,
        text: &str,
        private: bool,
        rich: Option<&[u8]>,
    ) -> Result<()> {
        if text.len() > MAX_BYTES || text.trim().is_empty() {
            return Ok(());
        }
        let tx = self
            .0
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let existing: Option<i64> = tx
            .query_row(
                "SELECT id FROM history WHERE bytes=?1 AND body=?2",
                params![text.len() as i64, text],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = existing {
            promote(&tx, id)?;
            tx.execute("UPDATE history SET rich=?1 WHERE id=?2", params![rich, id])?;
        } else {
            let (full, initials) = search_forms(text);
            tx.execute(
                "INSERT INTO history(body,bytes,chars,pinyin,initials,used,migrated,rich)
                 SELECT ?1,?2,?3,?4,?5,max(coalesce(max(used),0)+1,?6),?7,?8 FROM history",
                params![
                    text,
                    text.len() as i64,
                    text.chars().count() as i64,
                    full,
                    initials,
                    Utc::now().timestamp_micros(),
                    private.then_some(""),
                    rich
                ],
            )?;
            tx.execute(
                "DELETE FROM history WHERE id IN (
                    SELECT id FROM (
                        SELECT id, row_number() OVER recent AS n, sum(bytes+coalesce(length(rich),0)) OVER recent AS total
                        FROM history WHERE pinned=0 AND starred=0 AND migrated IS NOT 'import' WINDOW recent AS (ORDER BY used DESC)
                    ) WHERE n>?1 OR total>?2
                 )",
                params![MAX_ITEMS as i64, MAX_BYTES as i64],
            )?;
        }
        tx.commit()
    }

    pub fn reuse(&self, entry: &Entry) -> Result<()> {
        promote(&self.0, entry.id)?;
        Ok(())
    }

    pub fn organizer(&self) -> Result<Organizer> {
        let data: Option<String> = self
            .0
            .query_row(
                "SELECT body FROM organizers WHERE scope=?1",
                [&self.1],
                |r| r.get(0),
            )
            .optional()?;
        match data {
            None => Ok(Organizer::default()),
            Some(s) => serde_json::from_str(&s).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            }),
        }
    }

    pub fn update_organizer(&self, value: &Organizer) -> Result<()> {
        Self::write_organizer(&self.0, &self.1, value, None)
    }

    // A migrated server can restart revision numbering. Only a fresh GET may
    // lower the revision, and only if the cache hasn't advanced in the meantime.
    pub(crate) fn apply_organizer_snapshot(&self, value: &Organizer, before: i64) -> Result<()> {
        Self::write_organizer(&self.0, &self.1, value, Some(before))
    }

    fn write_organizer(
        db: &Connection,
        scope: &str,
        value: &Organizer,
        before: Option<i64>,
    ) -> Result<()> {
        let data = serde_json::to_string(value)
            .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
        db.execute(
            "INSERT INTO organizers(scope,revision,body) VALUES(?1,?2,?3)
            ON CONFLICT(scope) DO UPDATE SET revision=excluded.revision,body=excluded.body
            WHERE excluded.revision>=organizers.revision OR organizers.revision=?4",
            params![scope, value.revision, data, before],
        )?;
        Ok(())
    }

    pub fn edit_local_text(&mut self, edit: clipneo_core::TextEdit) -> anyhow::Result<()> {
        use clipneo_core::TextAction;
        anyhow::ensure!(self.1.is_empty(), "仅限本机记录");
        let tx = self.0.transaction()?;
        // Local rows use the access timestamp as their optimistic version.
        let changed = match edit.action {
            TextAction::ConvertToPlain => tx.execute(
                "UPDATE history SET rich=NULL,used=used+1 WHERE id=? AND used=? AND rich IS NOT NULL",
                params![edit.key, edit.modified],
            )?,
            TextAction::Replace(text) => {
                anyhow::ensure!(!text.trim().is_empty() && text.len() <= MAX_BYTES, "文字为空或过长");
                let (full, initials) = search_forms(&text);
                tx.execute("UPDATE history SET body=?1,bytes=?2,chars=?3,pinyin=?4,initials=?5,used=used+1
                    WHERE id=?6 AND used=?7 AND rich IS NULL AND NOT EXISTS
                    (SELECT 1 FROM history WHERE bytes=?2 AND body=?1)",
                    params![text, text.len() as i64, text.chars().count() as i64, full, initials, edit.key, edit.modified])?
            }
        };
        anyhow::ensure!(changed == 1, "记录已变化或文字重复");
        tx.commit()?;
        Ok(())
    }

    pub fn change_local(&mut self, change: Change) -> Result<Option<usize>> {
        if !self.1.is_empty() {
            return Err(rusqlite::Error::InvalidQuery);
        }
        if let Change::Mark { key, mark } = change {
            let (sql, value) = match mark {
                Mark::Pin(value) => ("UPDATE history SET pinned=?1 WHERE id=?2", value),
                Mark::Star(value) => ("UPDATE history SET starred=?1 WHERE id=?2", value),
            };
            let n = self.0.execute(sql, params![value, key])?;
            if n == 0 {
                return Err(rusqlite::Error::QueryReturnedNoRows);
            }
            return Ok(None);
        }
        let mut current = self.organizer()?;
        let tx = self.0.transaction()?;
        let count = match change {
            Change::Save(next) if next.revision == current.revision => {
                current = next;
                None
            }
            Change::Delete(selection) | Change::DeleteOne(selection)
                if selection.revision == current.revision =>
            {
                let mut count = 0;
                for (key, stamp) in selection.items {
                    let n = tx.execute(
                        "DELETE FROM history WHERE id=?1 AND used=?2 AND pinned=0 AND starred=0",
                        params![key, stamp],
                    )?;
                    if n > 0 {
                        current.members.remove(&key);
                    }
                    count += n;
                }
                Some(count)
            }
            _ => return Err(rusqlite::Error::InvalidQuery),
        };
        current.revision += 1;
        Self::write_organizer(&tx, &self.1, &current, None)?;
        tx.commit()?;
        Ok(count)
    }

    pub fn clean_local(&mut self) -> Result<()> {
        if !self.1.is_empty() || !self.organizer()?.enabled {
            return Ok(());
        }
        let view = self.snapshot()?;
        let now = Utc::now();
        // Preserve the latest local clipboard entry even when it is old.
        let latest = view.rows.iter().map(|e| e.used).max();
        let items = view
            .rows
            .iter()
            .filter(|e| Some(e.used) != latest)
            .filter(|e| crate::organizer::candidate(&view.organizer, e, now))
            .map(|e| (e.key.clone(), e.used))
            .collect::<std::collections::BTreeMap<_, _>>();
        if !items.is_empty() {
            self.change_local(Change::Delete(Selection {
                revision: view.organizer.revision,
                items,
            }))?;
        }
        Ok(())
    }

    pub fn panel_size(&self) -> Result<Option<(u32, u32)>> {
        self.0
            .query_row("SELECT width,height FROM panel_size WHERE id=1", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()
    }

    pub(crate) fn release_cache(&self) -> Result<()> {
        self.0.release_memory()
    }

    pub fn set_panel_size(&self, width: u32, height: u32) -> Result<()> {
        self.0.execute(
            "INSERT OR REPLACE INTO panel_size VALUES(1,?1,?2)",
            params![width, height],
        )?;
        Ok(())
    }

    pub fn shortcut(&self) -> Result<Option<String>> {
        self.0
            .query_row("SELECT binding FROM shortcut WHERE id=1", [], |r| r.get(0))
            .optional()
    }

    pub fn set_shortcut(&self, key: &str) -> Result<()> {
        self.0
            .execute("INSERT OR REPLACE INTO shortcut VALUES(1,?1)", [key])?;
        Ok(())
    }

    pub fn file_limit_mib(&self) -> Result<usize> {
        Ok(self
            .0
            .query_row("SELECT mib FROM file_settings WHERE id=1", [], |r| {
                r.get::<_, u32>(0)
            })
            .optional()?
            .map(|n| n as usize)
            .filter(|n| clipneo_core::FILE_LIMITS.contains(n))
            .unwrap_or(clipneo_core::DEFAULT_FILE_MIB))
    }
    pub fn set_file_limit_mib(&self, mib: usize) -> Result<()> {
        if !clipneo_core::FILE_LIMITS.contains(&mib) {
            return Err(rusqlite::Error::InvalidQuery);
        }
        self.0.execute(
            "INSERT OR REPLACE INTO file_settings VALUES(1,?)",
            [mib as i64],
        )?;
        Ok(())
    }

    pub(crate) fn update_mode(&self) -> Result<String> {
        self.0
            .query_row("SELECT mode FROM update_settings WHERE id=1", [], |r| {
                r.get(0)
            })
    }

    pub(crate) fn set_update_mode(&self, mode: &str) -> Result<()> {
        self.0
            .execute("UPDATE update_settings SET mode=?1 WHERE id=1", [mode])?;
        Ok(())
    }

    pub fn set_display(&self, thumbnails: bool, compact: bool) -> Result<()> {
        self.0.execute(
            "UPDATE display SET thumbnails=?1,compact=?2 WHERE id=1",
            params![thumbnails, compact],
        )?;
        Ok(())
    }

    pub fn set_lines(&self, lines: usize) -> Result<()> {
        self.0.execute(
            "UPDATE settings SET max_lines=?1 WHERE id=1",
            [lines as i64],
        )?;
        Ok(())
    }

    // Only the open window owns the searchable text. Closing it releases these allocations.
    pub fn snapshot(&self) -> Result<Snapshot> {
        let lines = self
            .0
            .query_row("SELECT max_lines FROM settings WHERE id=1", [], |r| {
                r.get::<_, u8>(0)
            })? as usize;
        let mut stmt=self.0.prepare(
            "SELECT id,body,chars,pinyin,initials,NULL,starred,pinned,used,used,rich IS NOT NULL FROM history WHERE ?1=''
             UNION ALL
             SELECT -s.rowid,'',0,s.pinyin,s.initials,s.profile,s.starred,s.pinned,s.used,s.modified,EXISTS(SELECT 1 FROM formats f WHERE f.scope=s.scope AND f.key=s.key) FROM synced s
             WHERE s.scope=?1 AND s.profile IS NOT NULL AND s.deferred=0 AND NOT EXISTS
                (SELECT 1 FROM pending p WHERE p.scope=s.scope AND p.key=s.key)
             UNION ALL
             SELECT p.rowid,'',0,NULL,NULL,p.profile,coalesce(s.starred,0),coalesce(s.pinned,0),p.used,NULL,p.rich IS NOT NULL
             FROM pending p LEFT JOIN synced s ON s.scope=p.scope AND s.key=p.key AND s.profile IS NOT NULL
             WHERE p.scope=?1 ORDER BY 8 DESC,9 DESC,1 DESC")?;
        let rows = stmt
            .query_map([&self.1], |r| {
                let remote = r.get::<_, Option<String>>(5)?.map(decode).transpose()?;
                let local_text: String = r.get(1)?;
                let text = remote.as_ref().map_or(&local_text, |p| &p.text);
                let count = if remote.is_some() {
                    text.chars().count()
                } else {
                    r.get::<_, u32>(2)? as usize
                };
                let (pinyin, initials) = if let Some(full) = r.get::<_, Option<String>>(3)? {
                    (full, r.get(4)?)
                } else {
                    search_forms(text)
                };
                let id: i64 = r.get(0)?;
                Ok(Entry {
                    rich: r.get(10)?,
                    key: remote.as_ref().map_or_else(|| id.to_string(), Profile::id),
                    used: r.get(8)?,
                    modified: r.get(9)?,
                    id,
                    lowercase: text
                        .chars()
                        .any(char::is_uppercase)
                        .then(|| text.to_lowercase()),
                    local_text,
                    count,
                    pinyin,
                    initials,
                    remote,
                    starred: r.get(6)?,
                    pinned: r.get(7)?,
                })
            })?
            .collect::<Result<_>>()?;
        let (thumbnails, compact) = self.0.query_row(
            "SELECT thumbnails,compact FROM display WHERE id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok(Snapshot {
            thumbnails,
            compact,
            organizer: self.organizer()?,
            client: None,
            rows,
            lines,
            warning: None,
        })
    }
}

fn promote(db: &Connection, id: i64) -> Result<()> {
    db.execute(
        "UPDATE history SET used=(SELECT max(max(used)+1,?2) FROM history) WHERE id=?1",
        [id, Utc::now().timestamp_micros()],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_fresh_snapshot_can_lower_the_cached_revision() -> Result<()> {
        let mut db = History::memory()?;
        db.bind("one")?;
        let mut old = Organizer {
            revision: 2,
            ..Default::default()
        };
        db.update_organizer(&old)?;
        let remote = Organizer {
            revision: 1,
            groups: vec!["new".into()],
            ..Default::default()
        };
        db.update_organizer(&remote)?;
        assert_eq!(db.organizer()?, old);
        old.revision = 3;
        db.update_organizer(&old)?;
        db.apply_organizer_snapshot(&remote, 2)?;
        assert_eq!(db.organizer()?, old);
        db.apply_organizer_snapshot(&remote, 3)?;
        assert_eq!(db.organizer()?, remote);
        Ok(())
    }

    #[test]
    fn attachment_paths_stay_local_and_follow_account_and_deletion() -> anyhow::Result<()> {
        use crate::sync::content::Content;
        let dir = tempfile::tempdir()?;
        let original = dir.path().join("原文件 1.txt");
        std::fs::write(&original, "sample")?;
        let upload = Upload::new(Content::Files(vec![original.clone()]))?;
        let profile = &upload.profile;
        let now = Utc::now();
        let file = dir.path().join("history.db");
        let mut db = History::open(&file)?;
        db.bind("one")?;
        db.enqueue_with_paths(&upload, now, std::slice::from_ref(&original))?;
        assert_eq!(db.pending()?.unwrap().upload.profile.text, "原文件 1.txt");
        let mut row = Record {
            profile: profile.clone(),
            last_accessed: now,
            last_modified: now,
            is_deleted: false,
            starred: false,
            pinned: false,
        };
        db.merge(std::slice::from_ref(&row))?;
        db.finish(profile, now)?;
        let cached = dir.path().join("cache").join(&profile.text);
        db.cache_paths(profile, std::slice::from_ref(&cached))?;
        drop(db);
        let mut db = History::open(&file)?;
        db.bind("two")?;
        assert!(db.attachment_paths(profile)?.is_empty());
        db.bind("one")?;
        assert_eq!(
            db.attachment_paths(profile)?,
            [vec![original.clone()], vec![cached.clone()]]
        );
        row.is_deleted = true;
        db.merge(&[row])?;
        db.cache_paths(profile, &[cached])?;
        assert!(db.attachment_paths(profile)?.is_empty());
        assert!(original.exists());
        Ok(())
    }

    #[test]
    fn thumbnails_follow_active_history_and_account() {
        let mut db = History::memory().unwrap();
        db.bind("one").unwrap();
        let now = Utc::now();
        let mut profile = Profile::text("sample");
        profile.kind = crate::sync::api::Kind::Image;
        profile.has_data = true;
        let mut row = Record {
            profile: profile.clone(),
            last_accessed: now,
            last_modified: now,
            is_deleted: false,
            starred: false,
            pinned: false,
        };
        db.merge(std::slice::from_ref(&row)).unwrap();
        db.cache_thumbnail(&profile, b"data").unwrap();
        db.cache_resolution(&profile, "800 × 400").unwrap();
        db.bind("two").unwrap();
        assert!(db.thumbnail(&profile).unwrap().is_none());
        db.bind("one").unwrap();
        assert_eq!(
            db.thumbnail(&profile).unwrap().unwrap(),
            (b"data".to_vec(), Some("800 × 400".into()))
        );
        row.is_deleted = true;
        db.merge(&[row]).unwrap();
        db.cache_thumbnail(&profile, b"late").unwrap();
        assert!(db.thumbnail(&profile).unwrap().is_none());
    }

    #[test]
    fn renamed_app_keeps_existing_history_and_prefers_the_new_database() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let old = root.join("ClipNeon");
        std::fs::create_dir(&old).unwrap();
        {
            let mut db = History::open(&old.join("history.sqlite3")).unwrap();
            db.record("旧记录").unwrap();
            db.set_lines(7).unwrap();
            db.set_display(false, false).unwrap();
        }
        let view = History::in_data_root(root).unwrap().snapshot().unwrap();
        assert_eq!(view.rows[0].text(), "旧记录");
        assert_eq!(view.lines, 7);
        assert!(!view.thumbnails && !view.compact);
        let new = root.join("ClipNeo");
        assert!(!new.exists());
        std::fs::create_dir(&new).unwrap();
        History::open(&new.join("history.sqlite3"))
            .unwrap()
            .record("新记录")
            .unwrap();
        let view = History::in_data_root(root).unwrap().snapshot().unwrap();
        assert_eq!(view.rows[0].text(), "新记录");
    }

    #[test]
    fn survives_reopen_and_preserves_order_and_line_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.sqlite3");
        {
            let mut db = History::open(&path).unwrap();
            assert_eq!(db.snapshot().unwrap().lines, 3);
            db.record("采购入库单").unwrap();
            db.record("第二条").unwrap();
            db.record("第三条").unwrap();
            db.record("第二条").unwrap();
            let view = db.snapshot().unwrap();
            assert_eq!(view.rows.len(), 3);
            db.reuse(&view.rows[2]).unwrap();
            assert_eq!(view.rows[0].text(), "第二条");
            db.set_lines(6).unwrap();
            assert!(db.set_lines(0).is_err());
            assert!(db.set_lines(MAX_LINES + 1).is_err());
        }
        let db = History::open(&path).unwrap();
        let view = db.snapshot().unwrap();
        assert_eq!(view.lines, 6);
        assert_eq!(
            view.rows.iter().map(Entry::text).collect::<Vec<_>>(),
            ["采购入库单", "第二条", "第三条"]
        );
        assert!(view.rows[0].matches("cgrkd"));
        assert!(view.rows[0].matches("caigouruku"));
    }

    #[test]
    fn supports_mixed_search_without_wildcards() {
        let mut db = History::memory().unwrap();
        db.record("USB手机2.txt").unwrap();
        db.record("收集資料").unwrap();
        db.record("📱手機").unwrap();
        let view = db.snapshot().unwrap();
        let hits = |q: &str| {
            view.rows
                .iter()
                .filter(|e| e.matches(&q.to_lowercase()))
                .count()
        };
        for (query, expected) in [
            ("手机", 1),
            ("shouji", 3),
            ("USBshouji2.txt", 1),
            ("usbsj2", 1),
            ("SJZL", 1),
            ("📱shouji", 1),
            ("TXT", 1),
            ("%", 0),
            ("_", 0),
            ("", 3),
        ] {
            assert_eq!(hits(query), expected, "{query}");
        }
    }

    #[test]
    fn preview_does_not_limit_search_or_paste() {
        let mut db = History::memory().unwrap();
        let text = format!("第一行\r\n{}金蝶", "🌱".repeat(PREVIEW_CHARS));
        db.record(&text).unwrap();
        let view = db.snapshot().unwrap();
        let first = &view.rows[0];
        assert_eq!(first.text(), text);
        assert!(first.preview().starts_with("第一行\n"));
        assert!(first.preview().ends_with('…'));
        assert!(!first.preview().contains("金蝶"));
        assert!(first.matches("jindie"));
        assert!(first.matches("金蝶"));
    }

    #[test]
    fn prunes_oldest_first_and_skips_empty_or_oversized_contents() {
        let mut db = History::memory().unwrap();
        for i in 0..110 {
            db.record(&i.to_string()).unwrap();
        }
        db.record("  ").unwrap();
        db.record(&"a".repeat(MAX_BYTES + 1)).unwrap();
        let view = db.snapshot().unwrap();
        assert_eq!(view.rows.len(), MAX_ITEMS);
        assert_eq!(view.rows.last().unwrap().text(), "10");
        db.record(&"a".repeat(MAX_BYTES)).unwrap();
        assert_eq!(db.snapshot().unwrap().rows.len(), 1);
    }

    #[test]
    fn upgrades_v2_once_and_keeps_new_local_only_copies_private() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("history.sqlite3");
        let old = Connection::open(&path).unwrap();
        old.execute_batch(
            "CREATE TABLE history (id INTEGER PRIMARY KEY AUTOINCREMENT,
            body TEXT,bytes INTEGER,chars INTEGER,pinyin TEXT,initials TEXT,used INTEGER);
            INSERT INTO history VALUES(1,'采购单',9,3,'caigoudan','cgd',1);",
        )
        .unwrap();
        drop(old);
        let mut db = History::open(&path).unwrap();
        db.record_local("只留本地", true).unwrap();
        db.bind("first").unwrap();
        let item = db.pending().unwrap().unwrap();
        assert!(!item.publish);
        assert_eq!(item.upload.profile.text, "采购单");
        drop(db);
        let mut db = History::open(&path).unwrap();
        db.bind("second").unwrap();
        assert!(db.pending().unwrap().is_none());
        assert!(db.uploads_pending().unwrap());
        db.bind("first").unwrap();
        db.finish(&item.upload.profile, item.when).unwrap();
        assert!(!db.uploads_pending().unwrap());
        db.bind("first").unwrap();
        assert!(db.pending().unwrap().is_none());
    }

    #[test]
    fn a_late_page_does_not_undo_deletions_or_prune_remote_history() {
        let mut db = History::memory().unwrap();
        db.bind("a").unwrap();
        let time = Utc::now();
        let rows: Vec<_> = (0..125)
            .map(|i| Record {
                profile: Profile::text(&format!("采购单{i}")),
                last_accessed: time,
                last_modified: time,
                is_deleted: false,
                pinned: false,
                starred: false,
            })
            .collect();
        let mut deletion = rows[0].clone();
        deletion.last_modified += chrono::Duration::seconds(1);
        deletion.is_deleted = true;
        db.merge(&[deletion]).unwrap();
        db.merge(&rows).unwrap();
        let view = db.snapshot().unwrap();
        assert_eq!(view.rows.len(), 124);
        assert!(
            view.rows
                .iter()
                .all(|r| r.matches("cgd") && r.text() != "采购单0")
        );
        db.bind("b").unwrap();
        assert!(db.snapshot().unwrap().rows.is_empty());
    }

    #[test]
    fn offline_rich_text_survives_restart_and_plain_replacement() {
        use crate::sync::content::{Content, RichText};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("formats.db");
        let mut db = History::open(&path).unwrap();
        db.bind("test").unwrap();
        let rich = RichText::new("<i>hello</i>", &[]).unwrap();
        let bytes = rich.bytes().to_vec();
        db.enqueue(
            &Upload::new(Content::Rich("hello".into(), rich)).unwrap(),
            Utc::now(),
        )
        .unwrap();
        drop(db);
        let mut db = History::open(&path).unwrap();
        db.bind("test").unwrap();
        assert!(db.snapshot().unwrap().rows[0].rich);
        assert_eq!(db.pending().unwrap().unwrap().upload.rich, Some(bytes));
        db.enqueue(
            &Upload::new(Content::Text("hello".into())).unwrap(),
            Utc::now(),
        )
        .unwrap();
        assert!(db.pending().unwrap().unwrap().upload.rich.is_none());
        assert!(!db.snapshot().unwrap().rows[0].rich);
    }

    #[test]
    fn offline_reuse_preserves_bytes_and_only_publishes_the_last_copy() {
        let mut db = History::memory().unwrap();
        db.bind("a").unwrap();
        let now = Utc::now();
        let text = "😀".repeat(6000);
        let upload = Upload::new(crate::sync::content::Content::Text(text.clone())).unwrap();
        db.enqueue(&upload, now).unwrap();
        let reuse = Upload {
            profile: upload.profile.clone(),
            bytes: None,
            rich: None,
        };
        db.enqueue(&reuse, now + chrono::Duration::seconds(1))
            .unwrap();
        db.finish(&upload.profile, now).unwrap();
        assert_eq!(
            db.pending_data(&upload.profile).unwrap().unwrap(),
            text.as_bytes()
        );
        let last = Upload {
            profile: Profile::text("新内容"),
            bytes: None,
            rich: None,
        };
        let t = now + chrono::Duration::seconds(2);
        db.enqueue(&last, t).unwrap();
        let next = db.pending().unwrap().unwrap();
        assert!(next.publish);
        assert_eq!(next.upload.profile.text, "新内容");
        db.finish(&last.profile, t).unwrap();
        assert!(!db.pending().unwrap().unwrap().publish);
    }

    #[test]
    fn local_text_edits_keep_metadata_and_refresh_search() -> anyhow::Result<()> {
        use clipneo_core::{RichText, TextAction::*, TextEdit};
        let mut db = History::memory()?;
        db.record("已有")?;
        let rich = RichText::new("<b>原文</b>", &[]).unwrap();
        db.record_formatted("原文", true, Some(rich.bytes()))?;
        let row = &db.snapshot()?.rows[0];
        let edit = |row: &Entry, action| TextEdit {
            key: row.key.clone(),
            modified: row.modified.unwrap(),
            action,
        };
        db.change_local(Change::Mark {
            key: row.key.clone(),
            mark: Mark::Star(true),
        })?;
        db.change_local(Change::Mark {
            key: row.key.clone(),
            mark: Mark::Pin(true),
        })?;
        let mut groups = db.organizer()?;
        groups.groups.push("示例".into());
        groups.members.insert(row.key.clone(), "示例".into());
        db.change_local(Change::Save(groups))?;
        assert!(
            db.edit_local_text(edit(row, Replace("覆盖".into())))
                .is_err()
        );
        db.edit_local_text(edit(row, ConvertToPlain))?;
        assert!(db.local_format(row.id)?.is_none());
        let plain = &db.snapshot()?.rows[0];
        for duplicate in ["已有", "  "] {
            assert!(
                db.edit_local_text(edit(plain, Replace(duplicate.into())))
                    .is_err()
            );
        }
        db.edit_local_text(edit(plain, Replace("会议纪要\n🌱".into())))?;
        assert!(
            db.edit_local_text(edit(plain, Replace("迟到".into())))
                .is_err()
        );
        let view = db.snapshot()?;
        assert_eq!(view.rows.len(), 2);
        let updated = &view.rows[0];
        assert!(updated.pinned && updated.starred && !updated.rich);
        assert_eq!(updated.text(), "会议纪要\n🌱");
        assert_eq!(updated.text_len(), Some(6));
        assert!(updated.matches("hyjy") && !updated.matches("原文"));
        assert_eq!(view.organizer.members[&updated.key], "示例");
        Ok(())
    }

    #[test]
    fn cleanup_counts_chinese_characters_and_keeps_the_limit() {
        for limit in [1000, 2000, 3000] {
            let mut db = History::memory().unwrap();
            db.record_local(&"字".repeat(limit), true).unwrap();
            db.record_local(&"字".repeat(limit + 1), true).unwrap();
            db.0.execute("UPDATE history SET used=id", []).unwrap();
            db.record_local("当前内容", true).unwrap();
            db.change_local(Change::Save(Organizer {
                enabled: true,
                limit,
                ..Default::default()
            }))
            .unwrap();
            db.clean_local().unwrap();
            let view = db.snapshot().unwrap();
            assert_eq!(view.organizer.limit, limit);
            assert_eq!(view.rows.len(), 2);
            assert_eq!(view.rows[1].text_len(), Some(limit));
        }
    }

    #[test]
    fn group_and_cleanup_rules_survive_restart_and_protect_items() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("storage.sqlite3");
        let mut db = History::open(&path).unwrap();
        for text in [
            "a".repeat(10001),
            "b".repeat(10000),
            "c".repeat(10002),
            "d".repeat(10003),
        ] {
            db.record_local(&text, true).unwrap();
        }
        let old = (Utc::now() - chrono::Duration::days(8)).timestamp_micros();
        db.0.execute("UPDATE history SET used=?1+id", [old])
            .unwrap();
        let mut organizer = Organizer {
            enabled: true,
            ..Default::default()
        };
        assert!(organizer.rename(None, "常用"));
        assert!(!organizer.rename(None, " 常用 "));
        organizer.members.insert("3".into(), "常用".into());
        assert!(organizer.rename(Some("常用"), "收藏资料"));
        assert_eq!(organizer.members["3"], "收藏资料");
        db.change_local(Change::Save(organizer)).unwrap();
        drop(db);
        let mut db = History::open(&path).unwrap();
        db.clean_local().unwrap();
        let mut view = db.snapshot().unwrap();
        assert_eq!(
            view.rows.iter().map(|e| e.id).collect::<Vec<_>>(),
            [4, 3, 2]
        );
        view.organizer.dissolve("收藏资料");
        assert!(view.organizer.members.is_empty());
        db.change_local(Change::Save(view.organizer)).unwrap();
        assert_eq!(db.snapshot().unwrap().rows.len(), 3);
        db.clean_local().unwrap();
        assert_eq!(db.snapshot().unwrap().rows.len(), 2);
    }

    #[test]
    fn favorites_keep_order_and_survive_pruning_until_unstarred() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.sqlite3");
        let mut db = History::open(&path).unwrap();
        db.record_local(&"藏".repeat(10001), true).unwrap();
        db.record_local("更新", true).unwrap();
        let change = |value| Change::Mark {
            key: "1".into(),
            mark: Mark::Star(value),
        };
        db.change_local(change(true)).unwrap();
        let old = (Utc::now() - chrono::Duration::days(10)).timestamp_micros();
        db.0.execute("UPDATE history SET used=?1 WHERE id=1", [old])
            .unwrap();
        db.change_local(Change::Save(Organizer {
            enabled: true,
            ..Default::default()
        }))
        .unwrap();
        drop(db);
        let mut db = History::open(&path).unwrap();
        let view = db.snapshot().unwrap();
        assert_eq!(view.rows[0].text(), "更新");
        assert!(view.rows[1].starred && !view.rows[1].pinned);
        let delete = Selection {
            revision: view.organizer.revision,
            items: [("1".to_owned(), old)].into(),
        };
        assert_eq!(db.change_local(Change::Delete(delete)).unwrap(), Some(0));
        for n in 0..MAX_ITEMS {
            db.record_local(&n.to_string(), true).unwrap();
        }
        db.clean_local().unwrap();
        assert!(db.snapshot().unwrap().rows.last().unwrap().starred);
        db.change_local(change(false)).unwrap();
        db.clean_local().unwrap();
        assert!(db.snapshot().unwrap().rows.iter().all(|row| row.id != 1));
    }

    #[test]
    fn pins_and_panel_size_survive_reopen_and_protect_pinned_history() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let mut db = History::open(&path).unwrap();
        assert_eq!(db.panel_size().unwrap(), None);
        db.set_panel_size(651, 407).unwrap();
        db.record_local("保留", true).unwrap();
        db.change_local(Change::Mark {
            key: "1".into(),
            mark: Mark::Pin(true),
        })
        .unwrap();
        for n in 0..=MAX_ITEMS {
            db.record_local(&format!("新记录{n}"), true).unwrap();
        }
        drop(db);
        let mut db = History::open(&path).unwrap();
        assert_eq!(db.panel_size().unwrap(), Some((651, 407)));
        let view = db.snapshot().unwrap();
        assert_eq!(view.rows[0].text(), "保留");
        assert!(view.rows[0].pinned);
        let delete = Selection {
            revision: view.organizer.revision,
            items: [("1".to_owned(), view.rows[0].used)].into(),
        };
        assert_eq!(db.change_local(Change::Delete(delete)).unwrap(), Some(0));
        db.change_local(Change::Mark {
            key: "1".into(),
            mark: Mark::Pin(false),
        })
        .unwrap();
        let view = db.snapshot().unwrap();
        assert_eq!(view.rows.last().unwrap().text(), "保留");
        let delete = Selection {
            revision: view.organizer.revision,
            items: [("1".to_owned(), view.rows[0].used)].into(),
        };
        assert_eq!(db.change_local(Change::Delete(delete)).unwrap(), Some(0));
    }

    #[test]
    fn deferred_delete_survives_reopen_but_not_recopy_or_remote_pin() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        let mut db = History::open(&path).unwrap();
        db.bind("alpha").unwrap();
        let time = Utc::now();
        let mut record = Record {
            profile: Profile::text("important"),
            last_accessed: time,
            last_modified: time,
            is_deleted: false,
            pinned: false,
            starred: false,
        };
        db.merge(std::slice::from_ref(&record)).unwrap();
        let key = record.profile.id();
        assert!(db.defer_current(&key, time.timestamp_micros()).unwrap());
        drop(db);
        let mut db = History::open(&path).unwrap();
        db.bind("other").unwrap();
        assert!(db.deferred().unwrap().is_empty());
        db.bind("alpha").unwrap();
        db.merge(std::slice::from_ref(&record)).unwrap();
        assert!(db.snapshot().unwrap().rows.is_empty());
        assert_eq!(db.deferred().unwrap().len(), 1);
        let upload = Upload {
            profile: record.profile.clone(),
            bytes: None,
            rich: None,
        };
        db.enqueue(&upload, time).unwrap();
        assert!(db.deferred().unwrap().is_empty());
        db.finish(&record.profile, time).unwrap();
        assert!(db.defer_current(&key, time.timestamp_micros()).unwrap());
        record.pinned = true;
        record.last_modified += chrono::Duration::seconds(1);
        db.merge(&[record]).unwrap();
        assert!(db.deferred().unwrap().is_empty());
        assert!(db.snapshot().unwrap().rows[0].pinned);
    }

    #[test]
    fn bulk_delete_does_not_delete_reused_or_unselected_rows() {
        let mut db = History::memory().unwrap();
        for s in ["first", "second", "unselected"] {
            db.record(s).unwrap();
        }
        let selection = Selection {
            revision: 0,
            items: db
                .snapshot()
                .unwrap()
                .rows
                .iter()
                .skip(1)
                .map(|e| (e.key.clone(), e.used))
                .collect(),
        };
        db.record("first").unwrap();
        assert_eq!(db.change_local(Change::Delete(selection)).unwrap(), Some(1));
        let view = db.snapshot().unwrap();
        assert_eq!(
            view.rows.iter().map(Entry::text).collect::<Vec<_>>(),
            ["first", "unselected"]
        );
    }

    #[test]
    fn malformed_database_is_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        std::fs::write(&path, b"not an SQLite database").unwrap();
        assert!(History::open(&path).is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"not an SQLite database");
    }
}
