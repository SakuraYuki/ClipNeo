pub mod import;
use crate::organizer::Change;
pub mod api;
pub mod content;
mod fast;
pub mod hub;

use crate::Store;
use anyhow::{Context, Result};
use api::{Api, Profile};
use chrono::{DateTime, Utc};
use content::{Content, Upload};
use hub::{Event, Hub};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicI64, AtomicU64, Ordering::SeqCst},
    },
    time::Duration,
};
use tokio::{
    sync::{Notify, oneshot},
    time::sleep,
};

pub struct Incoming {
    pub revision: u64,
    pub content: Content,
}

struct State {
    api: Api,
    store: Store,
    cache: PathBuf,
    wake: Notify,
    fast: std::sync::atomic::AtomicBool,
    status: Mutex<&'static str>,
    changed: AtomicU64,
    revision: AtomicU64,
    local_time: AtomicI64,
    offset: AtomicI64,
    own: Mutex<std::collections::HashSet<String>>,
}

#[derive(Clone)]
pub struct Client {
    state: Arc<State>,
    runtime: tokio::runtime::Handle,
    _stop: Arc<oneshot::Sender<()>>,
}

impl Client {
    pub fn start(
        api: Api,
        store: Store,
        revision: u64,
        deliver: impl Fn(Incoming) + Send + Sync + 'static,
    ) -> Result<Self> {
        let cache = dirs::cache_dir()
            .context("无法定位缓存")?
            .join("ClipNeo/files");
        std::fs::create_dir_all(&cache)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        store.lock().unwrap().bind(&api.scope)?;
        let state = Arc::new(State {
            api,
            store,
            cache,
            wake: Notify::new(),
            fast: false.into(),
            status: Mutex::new("正在连接"),
            changed: AtomicU64::new(0),
            revision: AtomicU64::new(revision),
            local_time: AtomicI64::new(0),
            offset: AtomicI64::new(0),
            own: Mutex::default(),
        });
        let (stop, done) = oneshot::channel();
        let client = Self {
            _stop: Arc::new(stop),
            state: state.clone(),
            runtime: runtime.handle().clone(),
        };
        std::thread::Builder::new()
            .name("clipneo-sync".into())
            .spawn(move || {
                runtime.block_on(async {
                    tokio::select! {_=state.run(deliver)=>{},_=done=>{}}
                })
            })?;
        Ok(client)
    }

    pub(crate) fn api(&self) -> &Api {
        &self.state.api
    }

    pub fn status(&self) -> &'static str {
        *self.state.status.lock().unwrap()
    }
    pub fn uses_v2(&self) -> bool {
        self.state.fast.load(SeqCst)
    }
    pub fn changed(&self) -> u64 {
        self.state.changed.load(SeqCst)
    }
    pub fn revision(&self) -> u64 {
        self.state.revision.load(SeqCst)
    }
    pub fn written(&self, revision: u64) {
        self.state.revision.store(revision, SeqCst);
    }
    pub fn observe(&self, revision: u64) -> DateTime<Utc> {
        let now = Utc::now() + chrono::Duration::microseconds(self.state.offset.load(SeqCst));
        self.state.local_time.store(now.timestamp_micros(), SeqCst);
        self.written(revision);
        now
    }

    pub fn submit_local(&self, content: Content, time: DateTime<Utc>) -> Result<()> {
        let originals = match &content {
            Content::Files(paths) => paths.clone(),
            _ => Vec::new(),
        };
        self.queue(Upload::new(content)?, time, &originals)
    }

    pub fn submit(&self, upload: Upload, time: DateTime<Utc>) -> Result<()> {
        self.queue(upload, time, &[])
    }

    fn queue(&self, upload: Upload, time: DateTime<Utc>, originals: &[PathBuf]) -> Result<()> {
        self.state
            .store
            .lock()
            .unwrap()
            .enqueue_with_paths(&upload, time, originals)?;
        self.state.dirty();
        self.state.wake.notify_one();
        Ok(())
    }

    pub fn change(&self, change: Change) -> oneshot::Receiver<Result<Option<usize>>> {
        let (tx, rx) = oneshot::channel();
        let state = self.state.clone();
        self.runtime.spawn(async move {
            let result = async {
                match change {
                    Change::Save(value) => {
                        let saved = state.api.save_organizer(&value).await?;
                        state.store.lock().unwrap().update_organizer(&saved)?;
                        Ok(None)
                    }
                    Change::Mark { key, mark } => {
                        let record = state.api.set_mark(&key, mark).await?;
                        state.store.lock().unwrap().merge(&[record])?;
                        Ok(None)
                    }
                    Change::DeleteOne(selection) => {
                        let (key, stamp) =
                            selection.items.first_key_value().context("未指定记录")?;
                        anyhow::ensure!(selection.items.len() == 1, "只能选择一条记录");
                        let n = state.api.delete_selected(&selection).await?;
                        if n == 0 {
                            // Current attachments are also used by devices that have not downloaded them yet.
                            anyhow::ensure!(
                                state.api.current().await?.id() == *key
                                    && state.store.lock().unwrap().defer_current(key, *stamp)?,
                                "记录已变化或受保护"
                            );
                            state.wake.notify_one();
                        }
                        Ok(Some(n))
                    }
                    Change::Delete(selection) => {
                        let n = state.api.delete_selected(&selection).await?;
                        Ok(Some(n))
                    }
                }
            }
            .await;
            if result.is_err() {
                // Refresh the panel, but never replay a rejected edit or deletion.
                let _ = state.refresh_organizer().await;
            }
            state.dirty();
            let _ = tx.send(result);
        });
        rx
    }

    pub fn edit_text(&self, edit: clipneo_core::TextEdit) -> oneshot::Receiver<Result<()>> {
        let (tx, rx) = oneshot::channel();
        let state = self.state.clone();
        self.runtime.spawn(async move {
            let result = async {
                let saved: clipneo_core::EditedText = state
                    .api
                    .request(reqwest::Method::POST, "api/clipneo/text")
                    .json(&edit)
                    .send()
                    .await?
                    .error_for_status()?
                    .json()
                    .await?;
                let mut db = state.store.lock().unwrap();
                db.merge(&saved.records)?;
                if let Some(groups) = saved.organizer {
                    db.update_organizer(&groups)?;
                }
                if let Some(row) = saved.records.last() {
                    db.set_format(&row.profile.id(), false)?;
                }
                Ok(())
            }
            .await;
            state.dirty();
            let _ = tx.send(result);
        });
        rx
    }

    pub fn image_resolution(&self, p: Profile) -> tokio::task::JoinHandle<Result<String>> {
        let state = self.state.clone();
        self.runtime.spawn(async move {
            let (w, h) = state.api.image_dimensions(&p).await?;
            let resolution = format!("{w} × {h}");
            state
                .store
                .lock()
                .unwrap()
                .cache_resolution(&p, &resolution)?;
            Ok(resolution)
        })
    }

    pub fn preview_bytes(&self, p: Profile, small: bool) -> oneshot::Receiver<Result<Vec<u8>>> {
        let (tx, rx) = oneshot::channel();
        let state = self.state.clone();
        self.runtime.spawn(async move {
            let result = if small {
                state.api.thumbnail(&p).await
            } else {
                state.api.download(&p).await
            };
            let _ = tx.send(result);
        });
        rx
    }

    // Run on the panel's background executor. Only network I/O needs the sync runtime.
    pub async fn attachment_paths(&self, p: Profile) -> Result<Vec<PathBuf>> {
        let state = &self.state;
        let saved = state.store.lock().unwrap().attachment_paths(&p)?;
        if let Some(paths) = saved.into_iter().find(|paths| content::usable_paths(paths)) {
            return Ok(paths);
        }
        let pending = state.store.lock().unwrap().pending_data(&p)?;
        let bytes = if let Some(data) = pending {
            data
        } else {
            let state = state.clone();
            let profile = p.clone();
            self.runtime
                .spawn(async move { state.download_data(&profile).await })
                .await??
        };
        let paths = content::save_attachment(&p, bytes, &state.cache)?;
        state.store.lock().unwrap().cache_paths(&p, &paths)?;
        Ok(paths)
    }

    pub fn resolve(&self, p: Profile) -> oneshot::Receiver<Result<Content>> {
        self.resolve_with_format(p, true)
    }

    pub(crate) fn resolve_with_format(
        &self,
        p: Profile,
        formatted: bool,
    ) -> oneshot::Receiver<Result<Content>> {
        let (tx, rx) = oneshot::channel();
        let state = self.state.clone();
        self.runtime.spawn(async move {
            let result = async {
                let bytes = state.store.lock().unwrap().pending_data(&p)?;
                let content = if let Some(bytes) = bytes {
                    content::decode(&p, bytes, &state.cache)?
                } else {
                    state.resolve_content(&p).await?
                };
                if formatted {
                    state.with_format(&p, content, true).await
                } else {
                    Ok(content)
                }
            }
            .await;
            let _ = tx.send(result);
        });
        rx
    }
}

impl State {
    async fn resolve_content(&self, p: &Profile) -> Result<Content> {
        if !p.has_data {
            return self.api.resolve(p, &self.cache).await;
        }
        let content = content::decode(p, self.download_data(p).await?, &self.cache)?;
        if let Content::Files(paths) = &content
            && self.store.lock().unwrap().cache_paths(p, paths).is_err()
        {
            eprintln!("无法记住附件的缓存位置");
        }
        Ok(content)
    }

    fn dirty(&self) {
        self.changed.fetch_add(1, SeqCst);
    }
    fn status(&self, msg: &'static str) {
        let mut old = self.status.lock().unwrap();
        if *old != msg {
            *old = msg;
            self.dirty();
        }
    }

    async fn refresh_organizer(&self) -> Result<()> {
        let before = self.store.lock().unwrap().organizer()?.revision;
        if let Some(value) = self.api.organizer().await? {
            self.store
                .lock()
                .unwrap()
                .apply_organizer_snapshot(&value, before)?;
        }
        Ok(())
    }

    async fn backfill(&self, start: DateTime<Utc>) -> Result<()> {
        let after = self.store.lock().unwrap().checkpoint()?;

        for n in 1.. {
            let page = self.api.page(n, after).await?;
            if page.is_empty() {
                break;
            }
            self.store.lock().unwrap().merge(&page)?;
            if n == 1 {
                self.dirty();
            }
        }
        self.store
            .lock()
            .unwrap()
            .advance(start - chrono::Duration::seconds(5))?;
        self.dirty();
        Ok(())
    }

    async fn run(self: Arc<Self>, deliver: impl Fn(Incoming) + Send + Sync + 'static) {
        let mut latest = 0;
        loop {
            if self.session(&mut latest, &deliver).await.is_err() {
                self.status("离线 · 自动重连");
                sleep(Duration::from_secs(5)).await;
            }
        }
    }

    async fn with_format(&self, p: &Profile, content: Content, local: bool) -> Result<Content> {
        let Content::Text(text) = content else {
            return Ok(content);
        };
        let key = p.id();
        let queued = if local {
            self.store.lock().unwrap().queued_format(&key)?
        } else {
            None
        };
        let rich = if let Some(bytes) = queued {
            bytes.map(content::RichText::decode).transpose()?
        } else if self.store.lock().unwrap().has_format(&key)? {
            self.api.format(p).await?
        } else {
            None
        };
        Ok(match rich {
            Some(r) => Content::Rich(text, r),
            None => Content::Text(text),
        })
    }

    async fn receive(&self, p: Profile, latest: &mut i64, deliver: &impl Fn(Incoming)) {
        let time = p.synced_at.map_or(0, |t| t.timestamp_micros());
        if time <= *latest {
            return;
        }
        *latest = time;
        if self.own.lock().unwrap().remove(&p.id()) || time <= self.local_time.load(SeqCst) {
            return;
        }
        let revision = self.revision.load(SeqCst);
        let result = async {
            let content = self.resolve_content(&p).await?;
            self.with_format(&p, content, false).await
        }
        .await;
        match result {
            Ok(content) => deliver(Incoming { content, revision }),
            Err(_) => self.status("下载失败 · 可从历史重试"),
        }
    }

    async fn send_next(&self, latest: i64, formats: bool, hub: &mut Hub) -> Result<bool> {
        let item = self.store.lock().unwrap().pending()?;
        let Some(item) = item else { return Ok(false) };
        let Upload {
            profile,
            bytes,
            rich,
        } = item.upload;
        if hub.fast {
            let key = profile.id();
            let should_publish = || {
                item.publish
                    && item.when.timestamp_micros() >= self.local_time.load(SeqCst)
                    && item.when.timestamp_micros() > latest
            };
            let mut c = clipneo_core::Commit::new(
                profile.clone(),
                item.when,
                should_publish(),
                bytes.as_deref(),
                rich.as_deref(),
            );
            let receipt = if c.direct() {
                hub.commit(&c).await?
            } else {
                self.api.send_blocks(&c, bytes.as_deref()).await?;
                c.publish = should_publish();
                self.api.commit(&c).await?
            };
            anyhow::ensure!(receipt.record.profile.id() == key, "服务端确认记录不匹配");
            if receipt.published {
                self.own.lock().unwrap().insert(key.clone());
            }
            let mut db = self.store.lock().unwrap();
            db.merge(&[receipt.record])?;
            db.set_format(&key, receipt.rich)?;
            db.finish(&profile, item.when)?;
            self.dirty();
            return Ok(true);
        }
        let large = bytes.is_some() || rich.is_some();
        let record = self
            .api
            .ensure_history(&profile, bytes, item.when, item.publish)
            .await?;
        self.store
            .lock()
            .unwrap()
            .merge(std::slice::from_ref(&record))?;
        if formats
            && !record.is_deleted
            && profile.kind == api::Kind::Text
            && (rich.is_some()
                || (item.publish && self.store.lock().unwrap().has_format(&profile.id())?))
            && record.last_accessed <= item.when
        {
            let enabled = rich.is_some();
            self.api.set_format(&profile, rich).await?;
            self.store
                .lock()
                .unwrap()
                .set_format(&profile.id(), enabled)?;
        }
        let time = item.when.timestamp_micros();
        if item.publish
            && !record.is_deleted
            && time >= self.local_time.load(SeqCst)
            && time > latest
            // A slow file upload must not overwrite a newer copy from another device.
            && (!large || self.api.current().await?.synced_at.is_none_or(|t| t<item.when))
        {
            self.own.lock().unwrap().insert(profile.id());
            self.api.publish(&profile).await?;
        }
        self.store.lock().unwrap().finish(&profile, item.when)?;
        self.dirty();
        Ok(true)
    }

    async fn flush_deferred(&self) -> Result<()> {
        if self.store.lock().unwrap().deferred()?.is_empty() {
            return Ok(());
        }
        let current = self.api.current().await?.id();
        let selection = {
            let db = self.store.lock().unwrap();
            let mut items = db.deferred()?;
            items.remove(&current);
            if items.is_empty() {
                return Ok(());
            }
            crate::organizer::Selection {
                revision: db.organizer()?.revision,
                items,
            }
        };
        // The server rechecks revision, last modification, pins and current clipboard.
        // The history event or reconnect backfill clears the matching deferred flags.
        self.api.delete_selected(&selection).await?;
        Ok(())
    }

    async fn session(
        self: &Arc<Self>,
        latest: &mut i64,
        deliver: &impl Fn(Incoming),
    ) -> Result<()> {
        let mut hub = Hub::connect(&self.api).await?;
        self.fast.store(hub.fast, SeqCst);
        self.status("正在同步");
        let before = Utc::now().timestamp_micros();
        let start = self.api.time().await?;
        let midpoint = (before + Utc::now().timestamp_micros()) / 2;
        self.offset
            .store(start.timestamp_micros() - midpoint, SeqCst);
        let index = self.api.formats().await?;
        self.store
            .lock()
            .unwrap()
            .replace_formats(index.as_deref().unwrap_or_default())?;
        // Establish the remote watermark before touching the offline queue.
        let current = self.api.current().await?;
        if *latest == 0 {
            *latest = current.synced_at.map_or(1, |t| t.timestamp_micros());
        } else {
            self.receive(current, latest, deliver).await;
        }
        self.own.lock().unwrap().clear();
        // Establish the server's revision before consuming queued group events.
        self.refresh_organizer().await?;
        let mut pulling = Box::pin(self.backfill(start));
        let mut loading = true;
        let mut sending = true;
        loop {
            tokio::select! {
                result=hub.next()=>match result?{
                    Event::Format(key,rich)=>{
                        self.store.lock().unwrap().set_format(&key,rich)?;
                        self.dirty();
                    }
                    Event::Organizer(value)=>{
                        self.store.lock().unwrap().update_organizer(&value)?;
                        self.dirty();
                    }
                    Event::History(r)=>{
                        self.store.lock().unwrap().merge(&[r])?;
                        self.dirty();
                    }
                    Event::Current(p)=>{
                        self.receive(p,latest,deliver).await;
                        sending=true;
                    },
                },
                result=&mut pulling,if loading=>{result?;loading=false;sending=true;}
                _=self.wake.notified()=>{sending=true;}
                _=std::future::ready(()),if sending=>{
                    sending=self.send_next(*latest,index.is_some(),&mut hub).await?;
                    if !sending && !loading {self.flush_deferred().await?;}
                }
            }
            if !loading && !sending && *self.status.lock().unwrap() == "正在同步" {
                self.status("实时同步");
            }
        }
    }
}
