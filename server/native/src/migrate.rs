use crate::store::{Store, add_block, organizer, record, save};
use anyhow::{Context, Result, ensure};
use clipneo_core::{BLOCK, Kind, Profile, Record, import::Plan, valid_hash};
use rusqlite::{Connection, OpenFlags};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

pub fn run(dest: &Path, args: Vec<OsString>) -> Result<()> {
    let cutover = args.len() == 2 && args[0] == "migrate";
    ensure!(
        cutover
            || (2..=3).contains(&args.len())
                && args[0] == "import"
                && args.get(2).is_none_or(|s| s == "--apply"),
        "usage: clipneo-server import <server directory or database> [--apply] or clipneo-server migrate <stopped server directory>"
    );
    let mut path = PathBuf::from(&args[1]);
    let root = path.clone();
    if cutover {
        ensure!(
            root.is_dir() && !dest.try_exists()?,
            "切换服务需要旧服务器目录和全新的目标库"
        );
    }
    if path.is_dir() {
        path = path.join("data/history.db");
    }
    let known = if dest.try_exists()? {
        ensure!(
            path.canonicalize()? != dest.canonicalize()?,
            "不能覆盖源数据库"
        );
        let db = Connection::open_with_flags(dest, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.prepare("SELECT id FROM clips")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?
    } else {
        Default::default()
    };
    let plan = Plan::open(&path, known)?;
    println!("{} · {}", plan.source(), plan.summary);
    if cutover {
        ensure!(
            plan.source() == "SyncClipboard Server"
                && plan.summary.invalid == 0
                && plan.summary.missing == 0
                && plan.summary.duplicates == 0,
            "源库不完整或有重复，请先检查"
        );
    } else if args.len() == 2 {
        println!("仅预览，添加 --apply 才会写入");
        return Ok(());
    }
    let mut store = Store::open(dest)?;
    let mut groups = organizer(&store.db)?;
    if !cutover && groups.revision == 0 && plan.organizer.revision != 0 {
        groups = plan.organizer.clone();
        groups.members.clear();
        groups.revision = 0;
        store.groups(groups)?;
    }
    let mut count = 0;
    for i in 0..plan.rows.len() {
        let mut item = plan
            .item(i)
            .with_context(|| format!("无法读取源记录 {}", plan.rows[i].0))?;
        if cutover {
            item.meta.group = None;
        }
        let c = item.commit();
        if let Some(data) = item.bytes {
            for (h, b) in c.blocks.iter().zip(data.chunks(BLOCK)) {
                add_block(&store.db, h, b)?;
            }
        }
        if store
            .commit(c)
            .with_context(|| format!("已写入 {count} 条，源记录 {} 写入失败", plan.rows[i].0))?
            .inserted
        {
            count += 1;
        }
    }
    if cutover {
        ensure!(count == plan.rows.len(), "记录数不匹配");
        let mut groups = plan.organizer.clone();
        groups.revision = 0;
        store.groups(groups)?;
        let removed = restore_state(&mut store, &root)?;
        println!("已迁移 {count} 条历史，{removed} 条删除标记，已恢复当前剪贴板状态");
    } else {
        println!("已导入 {count} 条，当前剪贴板未改变");
    }
    Ok(())
}

// An offline replacement must also tell returning clients about deletions.
// Keep only identifiers and timestamps, never the deleted content.
fn restore_state(store: &mut Store, root: &Path) -> Result<usize> {
    let old = Connection::open_with_flags(
        root.join("data/history.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    old.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON;")?;
    ensure!(
        old.query_row(
            "SELECT count(DISTINCT UserId) FROM HistoryRecords",
            [],
            |r| r.get::<_, i64>(0)
        )? <= 1,
        "多账号源库"
    );
    let mut stmt=old.prepare("SELECT Type,Hash,LastModified FROM HistoryRecords WHERE IsDeleted=1 ORDER BY LastModified DESC")?;
    let mut rows = stmt.query([])?;
    let tx = store.db.transaction()?;
    let mut removed = 0;
    while let Some(r) = rows.next()? {
        let kind = match r.get::<_, i64>(0)? {
            0 => Kind::Text,
            1 => Kind::File,
            2 => Kind::Image,
            3 => Kind::Group,
            _ => continue,
        };
        let hash = r.get::<_, String>(1)?.to_ascii_uppercase();
        let profile = Profile {
            kind,
            hash,
            ..Profile::text("")
        };
        if !valid_hash(&profile.hash) || record(&tx, &profile.id())?.is_some() {
            continue;
        }
        let when =
            chrono::NaiveDateTime::parse_from_str(&r.get::<_, String>(2)?, "%Y-%m-%d %H:%M:%S%.f")?
                .and_utc();
        save(
            &tx,
            &Record {
                profile,
                last_modified: when,
                last_accessed: when,
                is_deleted: true,
                starred: false,
                pinned: false,
            },
        )?;
        removed += 1;
    }
    let current = root.join("SyncClipboard.json");
    if current.try_exists()? {
        let source: serde_json::Value = serde_json::from_slice(&std::fs::read(current)?)?;
        let key = format!(
            "{}-{}",
            source["Type"].as_str().context("缺少剪贴板类型")?,
            source["Hash"]
                .as_str()
                .context("缺少标识")?
                .to_ascii_uppercase()
        );
        let mut live = record(&tx, &key)?
            .filter(|r| !r.is_deleted)
            .context("当前剪贴板未包含在有效历史中")?
            .profile;
        live.synced_at = serde_json::from_value(source["SyncedAt"].clone())?;
        tx.execute(
            "INSERT INTO settings VALUES('current',?)",
            [serde_json::to_string(&live)?],
        )?;
    }
    tx.commit()?;
    ensure!(
        store
            .db
            .query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))?
            == "ok",
        "数据库完整性检查失败"
    );
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::current;
    #[test]
    fn cutover_keeps_blank_history_deletions_and_current() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let dest = root.join("new.db");
        std::fs::create_dir(root.join("data"))?;
        let db = Connection::open(root.join("data/history.db"))?;
        db.execute_batch("CREATE TABLE HistoryRecords(ID,UserId,Type,Text,Hash,LastAccessed,LastModified,Stared,Pinned,TransferDataFile,Size,IsDeleted);")?;
        for (i, text) in ["", "current", "deleted"].iter().enumerate() {
            db.execute("INSERT INTO HistoryRecords VALUES(?1,'user',0,?2,?3,'2026-03-01 00:00:00','2026-03-01 00:00:00',1,0,'',?4,?5)",rusqlite::params![i as i64,text,Profile::text(text).hash,text.len() as i64,i==2])?;
        }
        drop(db);
        let p = Profile::text("current");
        let state =
            serde_json::json!({"Type":"Text","Hash":p.hash,"SyncedAt":"2026-03-01T00:00:00Z"});
        std::fs::write(root.join("SyncClipboard.json"), state.to_string())?;
        let args = vec!["migrate".into(), root.as_os_str().to_owned()];
        run(&dest, args.clone())?;
        assert!(run(&dest, args).is_err());
        let db = Store::open(&dest)?;
        assert_eq!(current(&db.db)?.id(), p.id());
        assert!(record(&db.db, &Profile::text("").id())?.unwrap().starred);
        let gone = record(&db.db, &Profile::text("deleted").id())?.unwrap();
        assert!(gone.is_deleted && gone.profile.text.is_empty());
        Ok(())
    }
}
