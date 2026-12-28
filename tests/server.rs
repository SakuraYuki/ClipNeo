// This target never reads a real account or the system clipboard.
use anyhow::{Result, ensure};
use chrono::Utc;
use clipneo::sync::{
    api::{Api, Profile},
    content::{Content, Upload},
    hub::{Event, Hub},
};
use std::{fs, time::Duration};
use tokio::time::timeout;

fn client() -> Result<Api> {
    Api::new(serde_json::from_value(serde_json::json!({
        "RemoteURL":"http://127.0.0.1:15873","UserName":"neon-test","Password":"isolated-test"
    }))?)
}

async fn all_records(api: &Api) -> Result<Vec<clipneo::sync::api::Record>> {
    let mut records = Vec::new();
    for page in 1.. {
        let batch = api.page(page, None).await?;
        if batch.is_empty() {
            break;
        }
        records.extend(batch);
    }
    Ok(records)
}

async fn transfer(
    sender: &Api,
    receiver: &Api,
    hub: &mut Hub,
    content: Content,
) -> Result<Content> {
    let Upload { profile, bytes, .. } = Upload::new(content)?;
    eprintln!("checking {:?}", profile.kind);
    sender
        .ensure_history(&profile, bytes, Utc::now(), true)
        .await?;
    sender.publish(&profile).await?;
    let current: Profile = timeout(Duration::from_secs(5), async {
        let mut history = false;
        loop {
            match hub.next().await? {
                Event::History(r) if r.profile.id() == profile.id() => history = true,
                Event::Current(p) if p.id() == profile.id() => {
                    ensure!(history, "missing history update");
                    return Ok::<_, anyhow::Error>(p);
                }
                _ => {}
            }
        }
    })
    .await??;
    ensure!(current.synced_at.is_some());
    ensure!(receiver.current().await?.id() == profile.id());
    let record = all_records(receiver)
        .await?
        .into_iter()
        .find(|r| r.profile.id() == profile.id())
        .unwrap();
    ensure!(!record.is_deleted);
    let cache = tempfile::tempdir()?;
    let value = receiver.resolve(&record.profile, cache.path()).await?;
    if let Content::Files(paths) = &value {
        if paths.len() == 1 {
            assert_eq!(fs::read(&paths[0])?, b"binary\0");
        } else {
            assert_eq!(paths.len(), 2);
            assert_eq!(
                fs::read(paths[0].parent().unwrap().join("目录/子文件.txt"))?,
                b"ok"
            );
        }
    }
    Ok(value)
}

#[tokio::test]
#[ignore = "requires a disposable SyncClipboard 3.3.3 on 127.0.0.1:15873"]
async fn bidirectional() -> Result<()> {
    let (a, b) = (client()?, client()?);
    let (mut x, mut y) = (Hub::connect(&a).await?, Hub::connect(&b).await?);
    let stamp = Utc::now().timestamp_micros().to_string();
    for (sender, receiver, hub, text) in [
        (&a, &b, &mut y, format!("采购单\r\n{stamp}")),
        (
            &b,
            &a,
            &mut x,
            format!("{}{}", "🌱中文".repeat(4096), stamp),
        ),
    ] {
        assert!(
            matches!(transfer(sender,receiver,hub,Content::Text(text.clone())).await?,Content::Text(t) if t==text)
        );
    }
    let pixels = [255, 100, 25, 255].repeat(800 * 400);
    let img = arboard::ImageData {
        width: 800,
        height: 400,
        bytes: pixels.clone().into(),
    };
    assert!(
        matches!(transfer(&a,&b,&mut y,Content::Image(img)).await?,Content::Image(i) if i.bytes==pixels)
    );
    let p = b.current().await?;
    let thumb = image::load_from_memory(&b.thumbnail(&p).await?)?.into_rgba8();
    assert_eq!(thumb.dimensions(), (288, 144));
    assert_eq!(b.image_dimensions(&p).await?, (800, 400));
    assert_eq!(thumb.get_pixel(0, 0).0, [255, 100, 25, 255]);
    let tmp = tempfile::tempdir()?;
    let file = tmp.path().join("文档.bin");
    fs::write(&file, b"binary\0")?;
    transfer(&b, &a, &mut x, Content::Files(vec![file.clone()])).await?;
    let dir = tmp.path().join("目录");
    fs::create_dir(&dir)?;
    fs::write(dir.join("子文件.txt"), "ok")?;
    transfer(&a, &b, &mut y, Content::Files(vec![dir, file])).await?;
    Ok(())
}

async fn until(mut check: impl FnMut() -> bool) -> Result<()> {
    timeout(Duration::from_secs(8), async {
        while !check() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable SyncClipboard 3.3.3 on 127.0.0.1:15873, run serially"]
async fn workers() -> Result<()> {
    use clipneo::{Store, history::History, sync::Client};
    use std::sync::Mutex;
    let primary = client()?;
    let first = Store::new(Mutex::new(History::memory()?));
    let second = Store::new(Mutex::new(History::memory()?));
    let stamp = Utc::now().timestamp_micros();
    let legacy = format!("旧采购单{stamp}");
    let offline = format!("断线复制{stamp}");
    first.lock().unwrap().record(&legacy)?;
    {
        let mut db = second.lock().unwrap();
        db.bind(&primary.scope)?;
        db.enqueue(
            &Upload::new(Content::Text(offline.clone()))?,
            Utc::now() - chrono::Duration::hours(1),
        )?;
    }
    let current = Upload::new(Content::Text(format!("另一台电脑刚复制{stamp}")))?;
    primary
        .ensure_history(&current.profile, None, Utc::now(), true)
        .await?;
    primary.publish(&current.profile).await?;
    let (at, ar) = async_channel::unbounded();
    let (bt, br) = async_channel::unbounded();
    let a = Client::start(client()?, first.clone(), 1, move |c| {
        at.try_send(c).unwrap()
    })?;
    let b = Client::start(client()?, second.clone(), 2, move |c| {
        bt.try_send(c).unwrap()
    })?;
    until(|| a.status() == "实时同步" && b.status() == "实时同步").await?;
    let contains = |store: &Store, text: &str| {
        store
            .lock()
            .unwrap()
            .snapshot()
            .unwrap()
            .rows
            .iter()
            .any(|r| r.text() == text)
    };
    until(|| contains(&second, &legacy) && contains(&first, &offline)).await?;
    assert_eq!(primary.current().await?.id(), current.profile.id());
    assert!(ar.is_empty() && br.is_empty());
    for (sender, receiver, rev) in [(&a, &br, 3), (&b, &ar, 4)] {
        let text = format!("双向{stamp}-{rev}");
        let when = sender.observe(rev);
        sender.submit(Upload::new(Content::Text(text.clone()))?, when)?;
        let incoming = timeout(Duration::from_secs(5), receiver.recv()).await??;
        assert!(matches!(incoming.content,Content::Text(t) if t==text));
        until(|| contains(&first, &text) && contains(&second, &text)).await?;
    }
    // Pin on the first device. Delete is protected until the second device unpins.
    use clipneo::organizer::{Change, Mark, Selection};
    let key = Profile::text(&offline).id();
    let pinned = |store: &Store| {
        store
            .lock()
            .unwrap()
            .snapshot()
            .unwrap()
            .rows
            .iter()
            .find(|r| r.key == key)
            .map(|r| r.pinned)
    };
    let delete = |store: &Store| {
        let view = store.lock().unwrap().snapshot().unwrap();
        let row = view.rows.iter().find(|r| r.key == key).unwrap();
        Change::Delete(Selection {
            revision: view.organizer.revision,
            items: [(key.clone(), row.modified.unwrap())].into(),
        })
    };
    a.change(Change::Mark {
        key: key.clone(),
        mark: Mark::Pin(true),
    })
    .await??;
    until(|| pinned(&first) == Some(true) && pinned(&second) == Some(true)).await?;
    for store in [&first, &second] {
        let view = store.lock().unwrap().snapshot()?;
        let pos = view.rows.iter().position(|r| r.key == key).unwrap();
        assert!(view.rows[..pos].iter().all(|r| r.pinned));
    }
    assert_eq!(a.change(delete(&first)).await??, Some(0));
    let flags = |store: &Store| {
        store
            .lock()
            .unwrap()
            .snapshot()
            .unwrap()
            .rows
            .iter()
            .find(|r| r.key == key)
            .map(|r| (r.pinned, r.starred, r.used))
    };
    let used = flags(&first).unwrap().2;
    let star = |value| Change::Mark {
        key: key.clone(),
        mark: Mark::Star(value),
    };
    a.change(star(true)).await??;
    until(|| {
        flags(&first) == Some((true, true, used)) && flags(&second) == Some((true, true, used))
    })
    .await?;
    b.change(Change::Mark {
        key: key.clone(),
        mark: Mark::Pin(false),
    })
    .await??;
    until(|| pinned(&first) == Some(false) && pinned(&second) == Some(false)).await?;
    assert_eq!(flags(&first), Some((false, true, used)));
    assert_eq!(a.change(delete(&first)).await??, Some(0));
    b.change(star(false)).await??;
    until(|| {
        flags(&first) == Some((false, false, used)) && flags(&second) == Some((false, false, used))
    })
    .await?;
    assert_eq!(a.change(delete(&first)).await??, Some(1));
    until(|| !contains(&first, &offline) && !contains(&second, &offline)).await?;
    assert!(ar.is_empty() && br.is_empty());

    // Let one device miss a history update, then reopen its saved checkpoint.
    drop(b);
    until(|| br.is_closed()).await?;
    let gap = format!("重新连接{stamp}");
    let when = a.observe(5);
    a.submit(Upload::new(Content::Text(gap.clone()))?, when)?;
    until(|| first.lock().unwrap().pending().unwrap().is_none()).await?;
    assert!(!contains(&second, &gap));
    let (bt, br) = async_channel::unbounded();
    let b = Client::start(client()?, second.clone(), 6, move |c| {
        bt.try_send(c).unwrap()
    })?;
    until(|| b.status() == "实时同步" && contains(&second, &gap)).await?;
    let profile = Profile::text(&legacy);
    let update = |data| {
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .patch(format!(
                "http://127.0.0.1:15873/api/history/Text/{}",
                profile.hash
            ))
            .basic_auth("neon-test", Some("isolated-test"))
            .json(&data)
            .send()
    };
    update(serde_json::json!({"starred":true}))
        .await?
        .error_for_status()?;
    until(|| {
        first
            .lock()
            .unwrap()
            .snapshot()
            .unwrap()
            .rows
            .iter()
            .any(|r| r.text() == legacy && r.starred)
    })
    .await?;
    update(serde_json::json!({"isDelete":true}))
        .await?
        .error_for_status()?;
    until(|| !contains(&first, &legacy) && !contains(&second, &legacy)).await?;
    assert!(ar.is_empty() && br.is_empty());
    Ok(())
}

#[tokio::test]
#[ignore = "requires the disposable 3.3.3 + ClipNeo server; run serially"]
async fn organize_and_clean() -> Result<()> {
    use clipneo::organizer::Selection;
    let api = client()?;
    let other = client()?;
    let mut socket = Hub::connect(&other).await?;
    let mut state = api.organizer().await?.unwrap();
    let suffix = Utc::now().timestamp_micros();
    let group = format!("采购{suffix}");
    let before = state.clone();
    assert!(state.rename(None, &group));
    let long = "测".repeat(12000);
    let old = Utc::now() - chrono::Duration::days(8);
    let mut samples = Vec::new();
    for (i, text) in [
        long.clone(),
        long.clone(),
        long.clone(),
        long.clone(),
        long.clone(),
        long.clone(),
        "😀".repeat(6000),
        "短文本".into(),
    ]
    .into_iter()
    .enumerate()
    {
        let Upload { profile, bytes, .. } =
            Upload::new(Content::Text(format!("{i}{suffix}{text}")))?;
        samples.push(
            api.ensure_history(&profile, bytes, if i == 4 { Utc::now() } else { old }, true)
                .await?,
        );
    }
    state.members.insert(samples[1].profile.id(), group.clone());
    let http = reqwest::Client::builder().no_proxy().build()?;
    for (i, flag) in [(2, "starred"), (3, "pinned")] {
        http.patch(format!(
            "http://127.0.0.1:15873/api/history/Text/{}",
            samples[i].profile.hash
        ))
        .basic_auth("neon-test", Some("isolated-test"))
        .json(&serde_json::json!({(flag):true}))
        .send()
        .await?
        .error_for_status()?;
    }
    api.publish(&samples[5].profile).await?;
    state.enabled = false;
    state = api.save_organizer(&state).await?;
    assert!(other.save_organizer(&before).await.is_err());
    timeout(Duration::from_secs(3), async {
        loop {
            if let Event::Organizer(data) = socket.next().await.unwrap() {
                assert_eq!(data, state);
                break;
            }
        }
    })
    .await?;
    let mut pulled = other.organizer().await?.unwrap();
    assert!(pulled.rename(Some(&group), &format!("改名{suffix}")));
    let latest = other.save_organizer(&pulled).await?;
    assert_eq!(api.organizer().await?.unwrap(), latest);
    let preview = || {
        http.get("http://127.0.0.1:15873/api/clipneo/preview")
            .basic_auth("neon-test", Some("isolated-test"))
            .send()
    };
    let count = preview().await?.error_for_status()?.json::<usize>().await?;
    assert_eq!(count, 1);
    let mut selection = Selection {
        revision: latest.revision,
        items: Default::default(),
    };
    for r in &samples {
        selection
            .items
            .insert(r.profile.id(), r.last_modified.timestamp_micros());
    }
    selection.items.insert(samples[1].profile.id(), 0);
    assert_eq!(api.delete_selected(&selection).await?, 4);
    assert_eq!(
        preview().await?.error_for_status()?.json::<usize>().await?,
        0
    );
    let records = all_records(&other).await?;
    for (i, sample) in samples.iter().enumerate() {
        let r = records
            .iter()
            .find(|r| r.profile.id() == sample.profile.id())
            .unwrap();
        assert_eq!(r.is_deleted, matches!(i, 0 | 4 | 6 | 7));
    }
    Ok(())
}

#[test]
#[ignore = "requires the disposable 3.3.3 server"]
fn connection_settings_probe() -> Result<()> {
    let good = client()?;
    clipneo::connection::check(good).map_err(anyhow::Error::msg)?;
    let invalid = Api::new(serde_json::from_value(serde_json::json!({
        "RemoteURL":"http://127.0.0.1:15873","UserName":"neon-test","Password":"wrong-test-password"
    }))?)?;
    assert!(clipneo::connection::check(invalid).is_err());
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated loopback server"]
async fn delete_after_server_revision_reset() -> Result<()> {
    use clipneo::{
        Store,
        history::History,
        organizer::{Change, Selection},
        sync::Client,
    };
    use std::sync::Mutex;

    let api = client()?;
    let current = api.organizer().await?.unwrap();
    let mut old = current.clone();
    old.revision += 1;
    let mut db = History::memory()?;
    db.bind(&api.scope)?;
    db.update_organizer(&old)?;
    let store = Store::new(Mutex::new(db));
    let profile = Profile::text(&format!("revision-reset-{}", Utc::now().timestamp_micros()));
    let row = api
        .ensure_history(&profile, None, Utc::now(), false)
        .await?;
    let select = |revision| {
        Change::DeleteOne(Selection {
            revision,
            items: [(profile.id(), row.last_modified.timestamp_micros())].into(),
        })
    };
    let worker = Client::start(client()?, store.clone(), 1, |_| {})?;
    until(|| worker.status() == "实时同步").await?;
    let revision = || store.lock().unwrap().organizer().unwrap().revision;
    assert_eq!(revision(), current.revision);

    // A stale panel must refresh without silently repeating a destructive action.
    store.lock().unwrap().update_organizer(&old)?;
    let err = worker.change(select(revision())).await?.unwrap_err();
    assert_eq!(
        err.downcast_ref::<reqwest::Error>().unwrap().status(),
        Some(reqwest::StatusCode::CONFLICT)
    );
    assert_eq!(revision(), current.revision);
    assert_eq!(worker.change(select(revision())).await??, Some(1));
    until(|| {
        !store
            .lock()
            .unwrap()
            .snapshot()
            .unwrap()
            .rows
            .iter()
            .any(|r| r.key == profile.id())
    })
    .await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires disposable SyncClipboard + ClipNeo on 127.0.0.1:15873; run serially"]
async fn delete_current_image_after_clipboard_changes() -> Result<()> {
    use clipneo::{
        Store,
        history::History,
        organizer::{Change, Selection},
        sync::Client,
    };
    use std::sync::Mutex;
    let api = client()?;
    let stamp = Utc::now().timestamp_micros();
    let pixels = [stamp as u8, (stamp >> 8) as u8, (stamp >> 16) as u8, 255].repeat(24 * 24);
    let photo = Upload::new(Content::Image(arboard::ImageData {
        width: 24,
        height: 24,
        bytes: pixels.clone().into(),
    }))?;
    let key = photo.profile.id();
    api.ensure_history(&photo.profile, photo.bytes, Utc::now(), true)
        .await?;
    api.publish(&photo.profile).await?;
    let db = Store::new(Mutex::new(History::memory()?));
    let other = Store::new(Mutex::new(History::memory()?));
    let a = Client::start(client()?, db.clone(), 1, |_| {})?;
    let b = Client::start(client()?, other.clone(), 2, |_| {})?;
    until(|| a.status() == "实时同步" && b.status() == "实时同步").await?;
    let contains = |store: &Store| {
        store
            .lock()
            .unwrap()
            .snapshot()
            .unwrap()
            .rows
            .iter()
            .any(|e| e.key == key)
    };
    let snapshot = db.lock().unwrap().snapshot()?;
    let row = snapshot.rows.iter().find(|r| r.key == key).unwrap();
    let selection = Selection {
        revision: snapshot.organizer.revision,
        items: [(key.clone(), row.modified.unwrap())].into(),
    };
    assert_eq!(a.change(Change::DeleteOne(selection)).await??, Some(0));
    assert!(!contains(&db) && contains(&other));
    let current = api.current().await?;
    assert_eq!(current.id(), key);
    assert!(matches!(b.resolve(current).await??,Content::Image(img) if img.bytes==pixels));
    let time = b.observe(3);
    b.submit(
        Upload::new(Content::Text(format!("替换图片{stamp}")))?,
        time,
    )?;
    until(|| !contains(&other) && db.lock().unwrap().deferred().unwrap().is_empty()).await?;
    assert!(!contains(&db));
    assert!(api.download(&photo.profile).await.is_err());
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable SyncClipboard 3.3.3 + ClipNeo on 127.0.0.1:15873"]
async fn rich_text_workers() -> Result<()> {
    use clipneo::{
        Store,
        history::History,
        sync::{Client, content::RichText},
    };
    use std::sync::Mutex;
    let api = client()?;
    let first = Store::new(Mutex::new(History::memory()?));
    let second = Store::new(Mutex::new(History::memory()?));
    let (tx, rx) = async_channel::unbounded();
    let (ty, ry) = async_channel::unbounded();
    let a = Client::start(client()?, first.clone(), 1, move |c| {
        tx.try_send(c).unwrap()
    })?;
    let b = Client::start(client()?, second.clone(), 2, move |c| {
        ty.try_send(c).unwrap()
    })?;
    until(|| a.status() == "实时同步" && b.status() == "实时同步").await?;
    let stamp = Utc::now().timestamp_micros();
    let text = format!("富文本中文🌱{stamp}");
    let html = format!("<b>{text}</b>");
    let rich = || RichText::new(&html, br"{\rtf1\b example}").unwrap();
    let p = Profile::text(&text);
    let key = p.id();
    a.submit(
        Upload::new(Content::Rich(text.clone(), rich()))?,
        a.observe(3),
    )?;
    let message = timeout(Duration::from_secs(6), ry.recv()).await??;
    assert!(
        matches!(message.content,Content::Rich(t,r) if t==text && r==rich()),
        "实时剪贴板没收到完整格式"
    );
    assert_eq!(api.current().await?.text, text);
    assert!(api.formats().await?.unwrap().contains(&key));
    until(|| {
        second
            .lock()
            .unwrap()
            .snapshot()
            .unwrap()
            .rows
            .iter()
            .any(|r| r.rich && r.key == key)
    })
    .await?;
    assert!(matches!(b.resolve(p.clone()).await??, Content::Rich(t,r) if t==text && r==rich()));
    let third = Store::new(Mutex::new(History::memory()?));
    let c = Client::start(client()?, third.clone(), 0, |_| {})?;
    until(|| {
        c.status() == "实时同步"
            && third
                .lock()
                .unwrap()
                .snapshot()
                .unwrap()
                .rows
                .iter()
                .any(|r| r.rich && r.key == key)
    })
    .await?;
    let long = format!("{stamp}{}", "长".repeat(12000));
    let rtf = || RichText::new("", br"{\rtf1\b second}").unwrap();
    b.submit(
        Upload::new(Content::Rich(long.clone(), rtf()))?,
        b.observe(4),
    )?;
    assert!(
        matches!(timeout(Duration::from_secs(6),rx.recv()).await??.content,Content::Rich(t,r) if t==long && r==rtf())
    );
    assert!(
        matches!(a.resolve(Profile::text(&long)).await??,Content::Rich(t,r) if t==long && r==rtf())
    );
    b.submit(Upload::new(Content::Text(text.clone()))?, b.observe(5))?;
    assert!(
        matches!(timeout(Duration::from_secs(6),rx.recv()).await??.content,Content::Text(t) if t==text)
    );
    assert!(api.format(&p).await?.is_none());
    let snapshot = first.lock().unwrap().snapshot()?;
    let row = snapshot
        .rows
        .iter()
        .find(|e| e.key == Profile::text(&long).id())
        .unwrap();
    let selection = clipneo::organizer::Selection {
        revision: snapshot.organizer.revision,
        items: [(row.key.clone(), row.modified.unwrap())].into(),
    };
    assert_eq!(api.delete_selected(&selection).await?, 1);
    assert!(!api.formats().await?.unwrap().contains(&row.key));
    Ok(())
}

#[tokio::test]
#[ignore = "requires an isolated native ClipNeo server"]
async fn text_edits_reach_other_clients_without_copying() -> Result<()> {
    use clipneo::{
        Store,
        history::History,
        sync::{Client, content::RichText},
    };
    use clipneo_core::{TextAction, TextEdit};
    use std::sync::Mutex;
    if std::env::var_os("CLIPNEO_TEST_NATIVE").is_none() {
        return Ok(());
    }
    let api = client()?;
    let first = Store::new(Mutex::new(History::memory()?));
    let other = Store::new(Mutex::new(History::memory()?));
    let (tx, rx) = async_channel::unbounded();
    let a = Client::start(client()?, first.clone(), 0, |_| {})?;
    let b = Client::start(client()?, other.clone(), 0, move |event| {
        let _ = tx.try_send(event);
    })?;
    until(|| a.status() == "实时同步" && b.status() == "实时同步").await?;
    let text = format!("示例{}", Utc::now().timestamp_micros());
    let key = Profile::text(&text).id();
    a.submit_local(
        Content::Rich(text.clone(), RichText::new("<b>示例</b>", &[]).unwrap()),
        a.observe(1),
    )?;
    let _ = timeout(Duration::from_secs(6), rx.recv()).await??;
    let stamp = |store: &Store, key: &str, rich| {
        store
            .lock()
            .unwrap()
            .snapshot()
            .unwrap()
            .rows
            .into_iter()
            .find(|r| r.key == key && r.rich == rich)
            .and_then(|r| r.modified)
    };
    until(|| stamp(&first, &key, true).is_some() && stamp(&other, &key, true).is_some()).await?;
    let modified = stamp(&first, &key, true).unwrap();
    a.edit_text(TextEdit {
        key: key.clone(),
        modified,
        action: TextAction::ConvertToPlain,
    })
    .await??;
    until(|| stamp(&other, &key, false).is_some()).await?;
    assert!(!api.formats().await?.unwrap().contains(&key));
    let long = format!("{text}\n{}结尾", "新内容".repeat(5000));
    let profile = Profile::text(&long);
    b.edit_text(TextEdit {
        key: key.clone(),
        modified: stamp(&other, &key, false).unwrap(),
        action: TextAction::Replace(long.clone()),
    })
    .await??;
    until(|| stamp(&first, &profile.id(), false).is_some() && stamp(&first, &key, false).is_none())
        .await?;
    assert!(matches!(a.resolve(profile).await??, Content::Text(t) if t==long));
    assert_eq!(api.current().await?.id(), key);
    assert!(rx.is_empty());
    Ok(())
}

#[tokio::test]
async fn fast_commit_waits_for_ack_and_keeps_interleaved_events() -> Result<()> {
    use clipneo_core::{Commit, Receipt, Record};
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let api = Api::new(serde_json::from_value(
        serde_json::json!({"RemoteURL":format!("http://{}",listener.local_addr()?),"UserName":"test","Password":"test"}),
    )?)?;
    let peer = tokio::spawn(async move {
        let mut ws = tokio_tungstenite::accept_async(listener.accept().await.unwrap().0)
            .await
            .unwrap();
        ws.next().await.unwrap().unwrap();
        ws.send(Message::Text("{\"clipneo\":2}\x1e".into()))
            .await
            .unwrap();
        let request = ws.next().await.unwrap().unwrap().into_text().unwrap();
        let v: serde_json::Value = serde_json::from_str(request.trim_end_matches('\x1e')).unwrap();
        let c: Commit = serde_json::from_value(v["arguments"][0].clone()).unwrap();
        assert_eq!(v["target"], "Commit");
        let now = Utc::now();
        let receipt = Receipt {
            record: Record {
                profile: c.profile,
                last_accessed: now,
                last_modified: now,
                is_deleted: false,
                pinned: false,
                starred: false,
            },
            rich: false,
            published: true,
            inserted: true,
        };
        let event = serde_json::json!({"type":1,"target":"RemoteHistoryChanged","arguments":[receipt.record]});
        let ack = serde_json::json!({"type":3,"invocationId":"1","result":receipt});
        ws.send(Message::Text(format!("{event}\x1e{ack}\x1e").into()))
            .await
            .unwrap();
    });
    let mut hub = Hub::connect(&api).await?;
    let c = Commit::new(Profile::text("新协议"), Utc::now(), true, None, None);
    assert!(hub.commit(&c).await?.published);
    assert!(matches!(hub.next().await?, Event::History(r) if r.profile.text=="新协议"));
    peer.await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated loopback server"]
async fn migration_and_chunked_workers() -> Result<()> {
    use clipneo::{
        Store,
        history::History,
        sync::{Client, import::apply},
    };
    use clipneo_core::{BLOCK, import::Plan};
    use std::sync::Mutex;
    let api = client()?;
    let native = Hub::connect(&api).await?.fast;
    if std::env::var_os("CLIPNEO_TEST_NATIVE").is_some() {
        ensure!(native, "expected v2");
    }
    let previous = api.current().await?.id();
    let first = Store::new(Mutex::new(History::memory()?));
    let second = Store::new(Mutex::new(History::memory()?));
    let (at, ar) = async_channel::unbounded();
    let (bt, br) = async_channel::unbounded();
    let a = Client::start(client()?, first.clone(), 1, move |c| {
        let _ = at.try_send(c);
    })?;
    let b = Client::start(client()?, second.clone(), 2, move |c| {
        let _ = bt.try_send(c);
    })?;
    until(|| a.status() == "实时同步" && b.status() == "实时同步").await?;
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("Ditto.db");
    let db = rusqlite::Connection::open(&path)?;
    db.execute_batch(
        "CREATE TABLE Main(lID,bIsGroup,lDate,lParentID,mText,lDontAutoDelete);
        CREATE TABLE Data(lParentID,strClipBoardFormat,ooData);
        INSERT INTO Main VALUES(1,1,100,0,'导入测试',0),(2,0,1700000000,1,'样例',1);
        INSERT INTO Data VALUES(2,'HTML Format',CAST('<b>test</b>' AS BLOB));",
    )?;
    let stamp = Utc::now().timestamp_micros();
    let text = format!("import-{stamp}");
    db.execute("INSERT INTO Data VALUES(2,'CF_TEXT',?)", [text.as_bytes()])?;
    drop(db);
    let key = Profile::text(&text).id();
    let copy = a.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        for n in [1, 0] {
            assert_eq!(
                apply(
                    Plan::open(&path, Default::default())?,
                    first.clone(),
                    Some(copy.clone())
                )?,
                n
            );
        }
        Ok(())
    })
    .await??;
    until(|| {
        let view = second.lock().unwrap().snapshot().unwrap();
        view.organizer.members.contains_key(&key)
            && view
                .rows
                .iter()
                .any(|r| r.key == key && r.rich && r.starred && r.used == 1700000000000000)
    })
    .await?;
    assert_eq!(api.current().await?.id(), previous);
    assert!(ar.is_empty() && br.is_empty());
    if !native {
        return Ok(());
    }
    for (sender, receiver, rev) in [(&a, &br, 3), (&b, &ar, 4)] {
        let path = tmp.path().join(format!("{stamp}-{rev}.bin"));
        let mut data = vec![9; BLOCK * 3];
        data.push(rev as u8);
        fs::write(&path, &data)?;
        let time = sender.observe(rev);
        sender.submit_local(Content::Files(vec![path.clone()]), time)?;
        let incoming = timeout(Duration::from_secs(5), receiver.recv()).await??;
        let Content::Files(paths) = incoming.content else {
            anyhow::bail!("expected file")
        };
        assert_eq!(fs::read(&paths[0])?, data);
        let profile = api.current().await?;
        assert_eq!(
            sender.attachment_paths(profile.clone()).await?,
            std::slice::from_ref(&path)
        );
        fs::remove_file(path)?;
        let restored = sender.attachment_paths(profile.clone()).await?;
        assert_eq!(fs::read(&restored[0])?, data);
        assert_eq!(sender.attachment_paths(profile.clone()).await?, restored);
        assert_eq!(api.current().await?.id(), profile.id());
        let hashes: Vec<_> = data.chunks(BLOCK).map(clipneo_core::digest).collect();
        let missing: Vec<String> = reqwest::Client::new()
            .post("http://127.0.0.1:15873/api/v2/missing")
            .basic_auth("neon-test", Some("isolated-test"))
            .json(&hashes)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert!(missing.is_empty());
    }
    Ok(())
}

#[tokio::test]
#[ignore = "local two-client latency sample"]
async fn short_text_latency() -> Result<()> {
    use clipneo::{Store, history::History, sync::Client};
    use std::{sync::Mutex, time::Instant};
    let (tx, rx) = async_channel::unbounded();
    let a = Client::start(
        client()?,
        Store::new(Mutex::new(History::memory()?)),
        0,
        |_| {},
    )?;
    let b = Client::start(
        client()?,
        Store::new(Mutex::new(History::memory()?)),
        0,
        move |c| {
            let _ = tx.try_send(c);
        },
    )?;
    until(|| a.status() == "实时同步" && b.status() == "实时同步").await?;
    let mut timings = Vec::new();
    let id = Utc::now().timestamp_micros();
    for i in 1..=35 {
        let text = format!("ClipNeo sample {id}-{i}");
        let upload = Upload::new(Content::Text(text.clone()))?;
        let start = Instant::now();
        a.submit(upload, a.observe(i))?;
        let incoming = timeout(Duration::from_secs(5), rx.recv()).await??;
        let elapsed = start.elapsed().as_micros();
        ensure!(
            matches!(incoming.content,Content::Text(t) if t==text),
            "unexpected copy"
        );
        if i > 5 {
            timings.push(elapsed);
        }
    }
    timings.sort();
    eprintln!("30 samples: p50 {} us, p95 {} us", timings[14], timings[28]);
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable native server on 127.0.0.1:15873"]
async fn large_file_workers() -> Result<()> {
    use clipneo::{Store, history::History, sync::Client};
    use clipneo_core::{BLOCK, MIB};
    use std::{
        io::{Read, Write},
        sync::Mutex,
    };
    if std::env::var_os("CLIPNEO_TEST_NATIVE").is_none() {
        return Ok(());
    }
    let temp = tempfile::tempdir()?;
    let db = temp.path().join("history.sqlite3");
    let store = Store::new(Mutex::new(History::open(&db)?));
    let sender = Client::start(client()?, store.clone(), 0, |_| {})?;
    let (tx, rx) = async_channel::unbounded();
    let receiver = Client::start(
        client()?,
        Store::new(Mutex::new(History::memory()?)),
        0,
        move |e| {
            let _ = tx.try_send(e);
        },
    )?;
    until(|| sender.status() == "实时同步" && receiver.status() == "实时同步").await?;
    let path = temp
        .path()
        .join(format!("{}.bin", Utc::now().timestamp_micros()));
    let copy = |rev| sender.submit_local(Content::Files(vec![path.clone()]), sender.observe(rev));
    let mut f = fs::File::create(&path)?;
    assert_eq!(store.lock().unwrap().file_limit_mib()?, 200);
    f.set_len(200 * MIB as u64 + 1)?;
    assert!(copy(1).is_err());
    assert!(sender.transfer_status().unwrap().contains("超过 200 MiB"));
    assert!(store.lock().unwrap().pending()?.is_none());
    store.lock().unwrap().set_file_limit_mib(50)?;
    assert_eq!(History::open(&db)?.file_limit_mib()?, 50);
    f.set_len(65 * MIB as u64)?;
    assert!(copy(2).is_err());
    assert!(sender.transfer_status().unwrap().contains("超过 50 MiB"));
    store.lock().unwrap().set_file_limit_mib(200)?;
    for i in 0..130 {
        f.write_all(&vec![i; BLOCK])?;
    }
    drop(f);
    copy(3)?;
    fs::remove_file(&path)?;
    until(|| sender.transfer_status().is_some_and(|s| s.contains('%'))).await?;
    let Content::Files(paths) = timeout(Duration::from_secs(90), rx.recv()).await??.content else {
        anyhow::bail!("expected file")
    };
    let mut restored = fs::File::open(&paths[0])?;
    let mut block = vec![0; BLOCK];
    for i in 0..130 {
        restored.read_exact(&mut block)?;
        ensure!(block.iter().all(|b| *b == i));
    }
    assert_eq!(restored.read(&mut block)?, 0);
    drop(restored);
    fs::remove_file(&paths[0])?;
    fs::File::create(&path)?.set_len(200 * MIB as u64)?;
    copy(4)?;
    let Content::Files(paths) = timeout(Duration::from_secs(90), rx.recv()).await??.content else {
        anyhow::bail!("expected boundary file")
    };
    assert_eq!(paths[0].metadata()?.len(), 200 * MIB as u64);
    fs::remove_file(&paths[0])?;
    until(|| {
        sender.transfer_status().is_none() && store.lock().unwrap().pending().unwrap().is_none()
    })
    .await?;
    assert_eq!(fs::read_dir(temp.path().join("pending-files"))?.count(), 0);
    Ok(())
}
