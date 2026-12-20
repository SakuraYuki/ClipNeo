use anyhow::Result;
use clipneo::{Store, history::History, sync::import::apply};
use clipneo_core::{Profile, import::Plan};
use rusqlite::Connection;
use std::{fs, sync::Mutex};

#[test]
fn ditto_readonly_dedup_and_local_import() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("Ditto.db");
    let db = Connection::open(&path)?;
    db.execute_batch("CREATE TABLE Main(lID INTEGER,bIsGroup,lDate,lParentID,mText,lDontAutoDelete,stickyClipOrder,lastPasteDate);
    CREATE TABLE Data(lParentID,strClipBoardFormat,ooData);
    INSERT INTO Main VALUES(1,1,100,0,'项目',0,0,0),(2,0,200,1,'预览',1,1,300),(3,0,150,0,'旧副本',0,0,0),(4,0,400,0,'文件路径',0,0,0);
    INSERT INTO Data VALUES(2,'HTML Format',CAST('<b>样例</b>' AS BLOB));")?;
    let text: Vec<_> = "样例\0".encode_utf16().flat_map(u16::to_le_bytes).collect();
    db.execute(
        "INSERT INTO Data VALUES(2,'CF_UNICODETEXT',?1),(3,'CF_UNICODETEXT',?1)",
        [text],
    )?;
    drop(db);
    let before = fs::read(&path)?;
    let plan = Plan::open(&path, Default::default())?;
    assert_eq!(
        (
            plan.summary.ready,
            plan.summary.duplicates,
            plan.summary.invalid
        ),
        (1, 1, 1)
    );
    assert!(!plan.item(0)?.commit().publish);
    let store = Store::new(Mutex::new(History::memory()?));
    assert_eq!(apply(plan, store.clone(), None)?, 1);
    assert_eq!(
        apply(Plan::open(&path, Default::default())?, store.clone(), None)?,
        0
    );
    let view = store.lock().unwrap().snapshot()?;
    let row = &view.rows[0];
    assert_eq!(row.text(), "样例");
    assert!(row.rich && row.pinned && row.starred);
    assert_eq!(row.used, 300000000);
    assert_eq!(view.organizer.members[&row.key], "项目");
    assert_eq!(before, fs::read(path)?);
    Ok(())
}
#[test]
fn syncclipboard_deleted_missing_and_duplicate() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("history.db");
    let db = Connection::open(&path)?;
    db.execute_batch("CREATE TABLE HistoryRecords(ID,Type,Text,Hash,LastAccessed,Stared,Pinned,TransferDataFile,Size,IsDeleted);
    INSERT INTO HistoryRecords VALUES(1,0,'测试','','2025-02-01 00:00:00',1,0,'',2,0),(2,0,'已删除','','2025-01-01 00:00:00',0,0,'',3,1);")?;
    db.execute("INSERT INTO HistoryRecords VALUES(3,2,'test.png',?,'2025-02-01 00:00:00',0,0,'test.png',2,0)",["A".repeat(64)])?;
    drop(db);
    let plan = Plan::open(&path, [Profile::text("测试").id()].into())?;
    assert_eq!(
        (
            plan.summary.ready,
            plan.summary.duplicates,
            plan.summary.missing
        ),
        (0, 1, 1)
    );
    Ok(())
}
