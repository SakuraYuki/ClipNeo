use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::Utc;
use clipneo_core::*;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{collections::HashSet, path::Path};
use tokio::sync::broadcast;

pub struct Store {
    pub db: Connection,
    pub events: broadcast::Sender<String>,
}
pub fn record(db: &Connection, key: &str) -> Result<Option<Record>> {
    let row: Option<String> = db
        .query_row("SELECT body FROM clips WHERE id=?", [key], |r| r.get(0))
        .optional()?;
    Ok(row.map(|v| serde_json::from_str(&v)).transpose()?)
}
pub(crate) fn save(db: &Connection, r: &Record) -> Result<()> {
    db.execute("INSERT INTO clips(id,body,modified) VALUES(?,?,?) ON CONFLICT(id) DO UPDATE SET body=excluded.body, modified=excluded.modified",
        params![r.profile.id(),serde_json::to_string(r)?,r.last_modified.timestamp_micros()])?;
    Ok(())
}
pub fn current(db: &Connection) -> Result<Profile> {
    let data: Option<String> = db
        .query_row("SELECT body FROM settings WHERE id='current'", [], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(match data {
        Some(s) => serde_json::from_str(&s)?,
        None => Profile::text(""),
    })
}
pub fn organizer(db: &Connection) -> Result<Organizer> {
    let data: Option<String> = db
        .query_row("SELECT body FROM settings WHERE id='organizer'", [], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(match data {
        Some(s) => serde_json::from_str(&s)?,
        None => Organizer::default(),
    })
}
fn save_groups(db: &Connection, state: &mut Organizer) -> Result<()> {
    ensure!(
        (1..=8_000_000).contains(&state.limit) && (1..=365).contains(&state.days),
        "invalid cleanup"
    );
    let groups: HashSet<_> = state.groups.iter().collect();
    ensure!(
        groups.len() == state.groups.len()
            && groups
                .iter()
                .all(|s| !s.is_empty() && s.trim() == *s && s.encode_utf16().count() <= 40)
            && state.members.values().all(|s| groups.contains(s)),
        "invalid groups"
    );
    state.revision = state.revision.checked_add(1).context("revision overflow")?;
    db.execute(
        "INSERT OR REPLACE INTO settings VALUES('organizer',?)",
        [serde_json::to_string(state)?],
    )?;
    Ok(())
}
pub fn manifest(db: &Connection, key: &str) -> Result<Manifest> {
    let s: String = db.query_row("SELECT manifest FROM clips WHERE id=?", [key], |r| r.get(0))?;
    Ok(serde_json::from_str(&s)?)
}
pub fn block(db: &Connection, hash: &str) -> Result<Vec<u8>> {
    Ok(db.query_row("SELECT data FROM blocks WHERE hash=?", [hash], |r| r.get(0))?)
}
pub fn attachment(db: &Connection, key: &str) -> Result<Vec<u8>> {
    let m = manifest(db, key)?;
    join(db, &m.blocks)
}
fn join(db: &Connection, parts: &[String]) -> Result<Vec<u8>> {
    ensure!(
        !parts.is_empty() && parts.len() <= MAX_TRANSFER.div_ceil(BLOCK),
        "too many parts"
    );
    let mut bytes = Vec::new();
    for h in parts {
        bytes.extend_from_slice(&block(db, h)?);
    }
    ensure!(bytes.len() <= MAX_TRANSFER, "attachment too large");
    Ok(bytes)
}
pub fn add_block(db: &Connection, hash: &str, bytes: &[u8]) -> Result<()> {
    ensure!(
        bytes.len() <= BLOCK && digest(bytes) == hash,
        "invalid block"
    );
    db.execute("INSERT INTO blocks VALUES(?,?,unixepoch()) ON CONFLICT(hash) DO UPDATE SET uploaded=unixepoch()",params![hash,bytes])?;
    Ok(())
}
fn bind_data(
    db: &Connection,
    p: &mut Profile,
    inline: Option<Vec<u8>>,
    mut blocks: Vec<String>,
) -> Result<()> {
    let key = p.id();
    let (size, transfer, text) = if let Some(data) = inline {
        ensure!(
            blocks.is_empty() && data.len() <= MAX_TRANSFER,
            "invalid inline payload"
        );
        for part in data.chunks(BLOCK) {
            let h = digest(part);
            add_block(db, &h, part)?;
            blocks.push(h);
        }
        if data.is_empty() {
            let h = digest(&[]);
            add_block(db, &h, &[])?;
            blocks.push(h);
        }
        (data.len(), digest(&data), data)
    } else if !blocks.is_empty() {
        use sha2::{Digest, Sha256};
        let limit = match p.kind {
            Kind::Text => MAX_TEXT,
            Kind::Image => MAX_FILE,
            Kind::File => MAX_SYNC_FILE,
            Kind::Group => MAX_ARCHIVE,
        };
        ensure!(blocks.len() <= limit.div_ceil(BLOCK), "too many blocks");
        let mut size = 0;
        let mut hash = Sha256::new();
        let mut text = Vec::new();
        for h in &blocks {
            let data = block(db, h)?;
            size += data.len();
            ensure!(size <= limit, "attachment too large");
            hash.update(&data);
            if p.kind == Kind::Text {
                text.extend_from_slice(&data);
            }
        }
        (size, format!("{:X}", hash.finalize()), text)
    } else {
        let m = manifest(db, &key)?;
        p.transfer_data_hash = Some(m.digest);
        return Ok(());
    };
    ensure!(
        p.transfer_data_hash
            .as_ref()
            .is_none_or(|h| transfer.eq_ignore_ascii_case(h)),
        "bad transfer hash"
    );
    match p.kind {
        Kind::Text => {
            let profile = Profile::text(std::str::from_utf8(&text)?);
            ensure!(
                profile.has_data && size <= MAX_TEXT && profile.hash == p.hash,
                "invalid long text"
            );
            *p = profile;
        }
        Kind::Image | Kind::File => {
            ensure!(
                size <= if p.kind == Kind::Image {
                    MAX_FILE
                } else {
                    MAX_SYNC_FILE
                } && digest(format!("{}|{transfer}", p.text).as_bytes()) == p.hash,
                "bad file identity"
            );
            p.size = Some(size as u64);
        }
        Kind::Group => ensure!(
            size <= MAX_ARCHIVE && p.size.unwrap_or(0) <= MAX_SYNC_FILE as u64,
            "group too large"
        ),
    }
    p.transfer_data_hash = Some(transfer.clone());
    let m = Manifest {
        blocks,
        digest: transfer,
    };
    db.execute(
        "UPDATE clips SET manifest=? WHERE id=?",
        params![serde_json::to_string(&m)?, key],
    )?;
    Ok(())
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path)?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA secure_delete=ON;
        CREATE TABLE IF NOT EXISTS clips(id TEXT PRIMARY KEY,body TEXT NOT NULL, modified INTEGER NOT NULL,manifest TEXT,rich BLOB);
        CREATE INDEX IF NOT EXISTS history_modified ON clips(modified,id);
        CREATE TABLE IF NOT EXISTS settings(id TEXT PRIMARY KEY,body TEXT);
        CREATE TABLE IF NOT EXISTS blocks(hash TEXT PRIMARY KEY,data BLOB,uploaded INTEGER);")?;
        Ok(Self {
            db,
            events: broadcast::channel(256).0,
        })
    }
    fn notify(&self, target: &str, args: Value) {
        let msg = json!({"type":1,"target":target,"arguments":args});
        let _ = self.events.send(format!("{msg}\x1e"));
    }
    pub fn groups(&mut self, mut state: Organizer) -> Result<Organizer> {
        ensure!(
            state.revision == organizer(&self.db)?.revision,
            "stale groups"
        );
        for key in state.members.keys() {
            ensure!(
                record(&self.db, key)?.is_some_and(|r| !r.is_deleted),
                "unknown group member"
            );
        }
        save_groups(&self.db, &mut state)?;
        self.notify("ClipNeoChanged", json!([state]));
        Ok(state)
    }
    pub fn commit(&mut self, c: Commit) -> Result<Receipt> {
        let Commit {
            mut profile,
            when,
            publish,
            data,
            blocks,
            rich,
            import,
        } = c;
        profile.validate()?;
        profile.hash.make_ascii_uppercase();
        profile.synced_at = None;
        ensure!(
            (!profile.text.trim().is_empty() || (import.is_some() && profile.kind == Kind::Text))
                && profile.text.len() <= 128 * 1024,
            "invalid text"
        );
        let key = profile.id();
        let tx = self.db.transaction()?;
        let old = record(&tx, &key)?;
        let imported = import.is_some();
        let meta = import.unwrap_or_default();
        if let Some(existing) = &old
            && (imported
                || (existing.is_deleted && existing.last_modified > when)
                || (!existing.is_deleted && existing.last_accessed > when))
        {
            let rich = tx.query_row(
                "SELECT rich IS NOT NULL FROM clips WHERE id=?",
                [&key],
                |r| r.get(0),
            )?;
            return Ok(Receipt {
                record: existing.clone(),
                published: false,
                rich,
                inserted: false,
            });
        }
        let current = current(&tx)?;
        let now = Utc::now();
        let published = publish && !imported && current.synced_at.is_none_or(|t| t < when);
        let mut row = Record {
            profile: profile.clone(),
            last_modified: now,
            last_accessed: when.min(now),
            is_deleted: false,
            starred: old.as_ref().map_or(meta.starred, |r| r.starred),
            pinned: old.as_ref().map_or(meta.pinned, |r| r.pinned),
        };
        save(&tx, &row)?;
        if profile.has_data {
            bind_data(
                &tx,
                &mut profile,
                data.map(|s| STANDARD.decode(s)).transpose()?,
                blocks,
            )?;
            row.profile = profile.clone();
            save(&tx, &row)?;
        } else {
            ensure!(data.is_none() && blocks.is_empty(), "unexpected attachment");
        }
        let rich = rich
            .map(|s| -> Result<_> {
                ensure!(profile.kind == Kind::Text, "only text can have formatting");
                Ok(RichText::decode(STANDARD.decode(s)?)?.into_bytes())
            })
            .transpose()?;
        tx.execute("UPDATE clips SET rich=? WHERE id=?", params![rich, key])?;
        let mut changed = None;
        if let Some(group) = meta.group {
            let mut groups = organizer(&tx)?;
            if !groups.groups.contains(&group) {
                groups.groups.push(group.clone());
            }
            groups.members.insert(key.clone(), group);
            save_groups(&tx, &mut groups)?;
            changed = Some(groups);
        }
        if published {
            profile.synced_at = Some(now);
            tx.execute(
                "INSERT OR REPLACE INTO settings VALUES('current',?)",
                [serde_json::to_string(&profile)?],
            )?;
        }
        tx.commit()?;
        self.notify("RemoteHistoryChanged", json!([row]));
        if profile.kind == Kind::Text {
            self.notify("ClipNeoFormat", json!([key, rich.is_some()]));
        }
        if let Some(groups) = changed {
            self.notify("ClipNeoChanged", json!([groups]));
        }
        if published {
            self.notify("RemoteProfileChanged", json!([profile]));
        }
        Ok(Receipt {
            record: row,
            published,
            rich: rich.is_some(),
            inserted: old.is_none(),
        })
    }
    pub fn publish(&mut self, p: Profile) -> Result<()> {
        let mut r = record(&self.db, &p.id())?
            .filter(|v| !v.is_deleted)
            .context("missing record")?;
        let now = Utc::now();
        r.last_modified = now;
        r.last_accessed = now;
        let mut live = r.profile.clone();
        live.synced_at = Some(now);
        let tx = self.db.transaction()?;
        save(&tx, &r)?;
        tx.execute(
            "INSERT OR REPLACE INTO settings VALUES('current',?)",
            [serde_json::to_string(&live)?],
        )?;
        tx.commit()?;
        self.notify("RemoteHistoryChanged", json!([r]));
        self.notify("RemoteProfileChanged", json!([live]));
        Ok(())
    }
    pub fn patch(&mut self, key: String, value: Value) -> Result<()> {
        let mut r = record(&self.db, &key)?
            .filter(|v| !v.is_deleted)
            .context("missing")?;
        if value["isDelete"] == true {
            // Legacy PATCH is an explicit external deletion. ClipNeo uses delete(), which also checks marks and revision.
            ensure!(current(&self.db)?.id() != key, "current");
            return self.remove(vec![r], organizer(&self.db)?);
        }
        if let Some(v) = value["starred"].as_bool() {
            r.starred = v;
        }
        if let Some(v) = value["pinned"].as_bool() {
            r.pinned = v;
        }
        r.last_modified = Utc::now();
        save(&self.db, &r)?;
        self.notify("RemoteHistoryChanged", json!([r]));
        Ok(())
    }
    pub fn edit_text(&mut self, edit: TextEdit) -> Result<EditedText> {
        let tx = self.db.transaction()?;
        let key = edit.key;
        let mut row = record(&tx, &key)?
            .filter(|r| {
                !r.is_deleted
                    && r.profile.kind == Kind::Text
                    && r.last_modified.timestamp_micros() == edit.modified
            })
            .context("text changed")?;
        let rich: bool = tx.query_row(
            "SELECT rich IS NOT NULL FROM clips WHERE id=?",
            [&key],
            |r| r.get(0),
        )?;
        let mut records = Vec::new();
        let mut changed = None;
        row.last_modified = Utc::now();
        match edit.action {
            TextAction::ConvertToPlain => {
                ensure!(rich, "not formatted");
                tx.execute("UPDATE clips SET rich=NULL WHERE id=?", [&key])?;
            }
            TextAction::Replace(text) => {
                ensure!(
                    !rich && text.len() <= MAX_TEXT && !text.trim().is_empty(),
                    "invalid plain text"
                );
                let mut profile = Profile::text(&text);
                let next = profile.id();
                ensure!(
                    record(&tx, &next)?.is_none_or(|r| r.is_deleted),
                    "duplicate text"
                );
                // A new body has a new content key. Keep the old key as a tombstone
                // for offline clients, without publishing a clipboard change.
                let mut old = row.clone();
                old.is_deleted = true;
                old.profile.text.clear();
                old.profile.data_name = None;
                old.pinned = false;
                old.starred = false;
                save(&tx, &old)?;
                if old.profile.has_data && current(&tx)?.id() != key {
                    tx.execute("UPDATE clips SET manifest=NULL WHERE id=?", [&key])?;
                }
                records.push(old);
                if profile.has_data {
                    row.profile = profile.clone();
                    save(&tx, &row)?;
                    bind_data(&tx, &mut profile, Some(text.into_bytes()), vec![])?;
                }
                row.profile = profile;
                let mut groups = organizer(&tx)?;
                if let Some(group) = groups.members.remove(&key) {
                    groups.members.insert(next, group);
                    save_groups(&tx, &mut groups)?;
                    changed = Some(groups);
                }
            }
        }
        save(&tx, &row)?;
        tx.commit()?;
        let new_key = row.profile.id();
        records.push(row);
        for record in &records {
            self.notify("RemoteHistoryChanged", json!([record]));
        }
        self.notify("ClipNeoFormat", json!([new_key, false]));
        if let Some(groups) = &changed {
            self.notify("ClipNeoChanged", json!([groups]));
        }
        Ok(EditedText {
            records,
            organizer: changed,
        })
    }

    pub fn set_rich(&self, key: String, data: Vec<u8>) -> Result<()> {
        let rich = if data.is_empty() {
            None
        } else {
            Some(RichText::decode(data)?.into_bytes())
        };
        ensure!(
            record(&self.db, &key)?.is_some_and(|r| !r.is_deleted),
            "deleted"
        );
        self.db
            .execute("UPDATE clips SET rich=? WHERE id=?", params![rich, key])?;
        self.notify("ClipNeoFormat", json!([key, rich.is_some()]));
        Ok(())
    }
    pub fn page(&self, page: u32, after: i64) -> Result<Vec<Record>> {
        let mut stmt = self.db.prepare(
            "SELECT body FROM clips WHERE modified>=? ORDER BY modified DESC,id LIMIT 100 OFFSET ?",
        )?;
        let rows = stmt.query_map(
            params![after, i64::from(page.saturating_sub(1)) * 100],
            |r| r.get::<_, String>(0),
        )?;
        rows.map(|r| Ok(serde_json::from_str(&r?)?)).collect()
    }
    fn remove(&mut self, mut rows: Vec<Record>, mut groups: Organizer) -> Result<()> {
        let tx = self.db.transaction()?;
        let mut changed = false;
        for row in &mut rows {
            let id = row.profile.id();
            changed |= groups.members.remove(&id).is_some();
            row.is_deleted = true;
            row.last_modified = Utc::now();
            row.profile.text.clear();
            row.profile.data_name = None;
            save(&tx, row)?;
            tx.execute("UPDATE clips SET rich=NULL,manifest=NULL WHERE id=?", [id])?;
        }
        if changed {
            save_groups(&tx, &mut groups)?;
        }
        tx.commit()?;
        for row in rows {
            self.notify("RemoteHistoryChanged", json!([row]));
        }
        if changed {
            self.notify("ClipNeoChanged", json!([groups]));
        }
        Ok(())
    }
    pub fn delete(&mut self, selection: Option<Selection>, preview: bool) -> Result<usize> {
        let groups = organizer(&self.db)?;
        if let Some(s) = &selection {
            ensure!(groups.revision == s.revision, "stale selection");
        } else if !preview && !groups.enabled {
            return Ok(0);
        }
        let cur = current(&self.db)?.id();
        let cutoff = Utc::now() - chrono::Duration::days(groups.days);
        let mut rows = vec![];
        if let Some(s) = selection {
            for (key, stamp) in s.items {
                if key != cur
                    && let Some(r) = record(&self.db, &key)?
                    && !r.is_deleted
                    && !r.starred
                    && !r.pinned
                    && r.last_modified.timestamp_micros() == stamp
                {
                    rows.push(r);
                }
            }
        } else {
            let mut query=self.db.prepare("SELECT body FROM clips WHERE json_extract(body,'$.type')='Text' AND json_extract(body,'$.size')>? AND json_extract(body,'$.isDeleted')=0")?;
            let candidates = query.query_map([groups.limit as i64], |r| r.get::<_, String>(0))?;
            for candidate in candidates {
                let r: Record = serde_json::from_str(&candidate?)?;
                let p = &r.profile;
                let key = p.id();
                if r.starred
                    || r.pinned
                    || key == cur
                    || groups.members.contains_key(&key)
                    || r.last_accessed > cutoff
                {
                    continue;
                }
                let count = if p.has_data {
                    std::str::from_utf8(&attachment(&self.db, &key)?)?
                        .chars()
                        .count()
                } else {
                    p.text.chars().count()
                };
                if count > groups.limit {
                    rows.push(r);
                }
            }
        }
        let n = rows.len();
        if !preview && n > 0 {
            self.remove(rows, groups)?;
        }
        Ok(n)
    }
    pub fn collect(&self) -> Result<()> {
        // Other devices can still need the previous long text while it is current.
        self.db.execute("UPDATE clips SET manifest=NULL WHERE manifest IS NOT NULL AND id<>? AND json_extract(body,'$.isDeleted')=1", [current(&self.db)?.id()])?;
        self.db.execute("DELETE FROM blocks WHERE uploaded<unixepoch()-3600 AND hash NOT IN (SELECT j.value FROM clips c,json_each(c.manifest,'$.blocks') j WHERE c.manifest IS NOT NULL)",[])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_current_long_text_preserves_clipboard_and_protects_concurrent_edits() -> Result<()> {
        let mut db = Store::open(Path::new(":memory:"))?;
        let text = "段落\n".repeat(6000);
        let original = Profile::text(&text);
        let key = original.id();
        let rich = RichText::new("<p>段落</p>", &[]).unwrap();
        let row = db
            .commit(Commit::new(
                original,
                Utc::now(),
                true,
                Some(text.as_bytes()),
                Some(rich.bytes()),
            ))?
            .record;
        let edit = |r: &Record, action| TextEdit {
            key: r.profile.id(),
            modified: r.last_modified.timestamp_micros(),
            action,
        };
        let plain = db
            .edit_text(edit(&row, TextAction::ConvertToPlain))?
            .records
            .remove(0);
        assert_eq!(attachment(&db.db, &key)?, text.as_bytes());
        db.patch(key.clone(), json!({"starred":true,"pinned":true}))?;
        let replace = |r: &Record, text: &str| edit(r, TextAction::Replace(text.to_string()));
        assert!(db.edit_text(replace(&plain, "过期")).is_err());
        let marked = record(&db.db, &key)?.unwrap();
        let mut groups = organizer(&db.db)?;
        groups.groups.push("一组".into());
        groups.members.insert(key.clone(), "一组".into());
        db.groups(groups)?;
        db.commit(Commit::new(
            Profile::text("已有"),
            Utc::now(),
            false,
            None,
            None,
        ))?;
        assert!(db.edit_text(replace(&marked, "已有")).is_err());
        assert!(!record(&db.db, &key)?.unwrap().is_deleted);
        let saved = db.edit_text(replace(&marked, "新内容"))?;
        let new_key = Profile::text("新内容").id();
        let new = record(&db.db, &new_key)?.unwrap();
        assert!(new.starred && new.pinned && !new.is_deleted);
        assert_eq!(new.last_accessed, marked.last_accessed);
        assert!(saved.records[0].is_deleted);
        let groups = saved.organizer.unwrap();
        assert_eq!(groups.members[&new_key], "一组");
        assert!(!groups.members.contains_key(&key));
        db.collect()?;
        assert_eq!(current(&db.db)?.id(), key);
        assert_eq!(attachment(&db.db, &key)?, text.as_bytes());
        db.publish(new.profile)?;
        db.collect()?;
        assert!(manifest(&db.db, &key).is_err());
        Ok(())
    }

    #[test]
    fn restart_import_and_protected_cleanup() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("server.db");
        let mut db = Store::open(&path)?;
        let live = Profile::text("current");
        let rich = RichText::new("<b>current</b>", &[]).unwrap().into_bytes();
        let now = Utc::now();
        assert!(
            db.commit(Commit::new(live.clone(), now, true, None, Some(&rich)))?
                .published
        );
        let mut older = Commit::new(
            Profile::text("older"),
            now - chrono::Duration::days(9),
            true,
            None,
            None,
        );
        older.import = Some(Metadata {
            group: Some("group".into()),
            ..Default::default()
        });
        assert!(!db.commit(older.clone())?.published);
        assert!(!db.commit(older.clone())?.inserted);
        let mut groups = organizer(&db.db)?;
        groups.enabled = true;
        groups.limit = 1;
        db.groups(groups)?;
        let expired = Profile::text("expired");
        db.commit(Commit::new(expired.clone(), older.when, false, None, None))?;
        drop(db);
        let mut reopened = Store::open(&path)?;
        assert_eq!(current(&reopened.db)?.id(), live.id());
        assert_eq!(
            reopened
                .db
                .query_row("SELECT rich FROM clips WHERE id=?", [live.id()], |r| r
                    .get::<_, Vec<u8>>(0))?,
            rich
        );
        assert_eq!(
            organizer(&reopened.db)?.members[&older.profile.id()],
            "group"
        );
        assert_eq!(reopened.delete(None, false)?, 1);
        assert!(record(&reopened.db, &expired.id())?.unwrap().is_deleted);
        assert!(
            !record(&reopened.db, &older.profile.id())?
                .unwrap()
                .is_deleted
        );
        Ok(())
    }
    #[test]
    fn incomplete_data_rolls_back_and_blocks_are_shared() -> Result<()> {
        let mut db = Store::open(Path::new(":memory:"))?;
        let text = "x".repeat(2 * BLOCK);
        let profile = Profile::text(&text);
        let c = Commit::new(
            profile.clone(),
            Utc::now(),
            true,
            Some(text.as_bytes()),
            None,
        );
        assert!(db.commit(c.clone()).is_err());
        assert!(record(&db.db, &profile.id())?.is_none());
        let bytes = &text.as_bytes()[..BLOCK];
        add_block(&db.db, &digest(bytes), bytes)?;
        db.commit(c)?;
        add_block(&db.db, &digest(b"orphan"), b"orphan")?;
        db.db.execute("UPDATE blocks SET uploaded=0", [])?;
        db.collect()?;
        assert_eq!(
            db.db
                .query_row("SELECT count(*) FROM blocks", [], |r| r.get::<_, i64>(0))?,
            1
        );
        assert_eq!(attachment(&db.db, &profile.id())?, text.as_bytes());
        Ok(())
    }
}
