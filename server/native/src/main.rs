mod migrate;
mod store;
use anyhow::{Context, Result, ensure};
use axum::{
    Form, Json, Router,
    extract::{
        DefaultBodyLimit, Multipart, Path, Request, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, StatusCode as Code, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, patch, post, put},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, Utc};
use clipneo_core::*;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    env,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use store::*;
use subtle::ConstantTimeEq;
use tokio::sync::broadcast;

#[derive(Clone)]
struct App {
    db: Arc<Mutex<Store>>,
    events: broadcast::Sender<String>,
    auth: Arc<String>,
    images: Arc<tokio::sync::Semaphore>,
}
type Http<T> = std::result::Result<T, Code>;
impl App {
    async fn run<T: Send + 'static>(
        &self,
        op: impl FnOnce(&mut Store) -> Result<T> + Send + 'static,
    ) -> Http<T> {
        let db = self.db.clone();
        tokio::task::spawn_blocking(move || op(&mut db.lock().expect("store")))
            .await
            .map_err(|_| Code::INTERNAL_SERVER_ERROR)?
            .map_err(|e| {
                if let Some(rusqlite::Error::QueryReturnedNoRows) =
                    e.downcast_ref::<rusqlite::Error>()
                {
                    Code::NOT_FOUND
                } else if e.downcast_ref::<rusqlite::Error>().is_some() {
                    eprintln!("SQLite operation failed: {e}");
                    Code::INTERNAL_SERVER_ERROR
                } else {
                    Code::CONFLICT
                }
            })
    }
}
async fn auth(State(app): State<App>, req: Request, next: Next) -> Response {
    if !req
        .headers()
        .get(header::AUTHORIZATION)
        .is_some_and(|h| bool::from(h.as_bytes().ct_eq(app.auth.as_bytes())))
    {
        return (
            Code::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Basic realm=\"ClipNeo\"")],
        )
            .into_response();
    }
    let mut reply = next.run(req).await;
    reply
        .headers_mut()
        .insert(header::CACHE_CONTROL, "private, no-store".parse().unwrap());
    reply
}
async fn socket(State(app): State<App>, ws: WebSocketUpgrade) -> Response {
    let events = app.events.subscribe();
    ws.max_message_size(256 * 1024)
        .max_frame_size(256 * 1024)
        .on_upgrade(move |s| async move {
            let _ = live(app, s, events).await;
        })
        .into_response()
}
async fn live(app: App, mut s: WebSocket, mut events: broadcast::Receiver<String>) -> Result<()> {
    let hello = tokio::time::timeout(Duration::from_secs(10), s.recv())
        .await?
        .context("closed")??;
    let request: Value = serde_json::from_str(hello.to_text()?.trim_end_matches('\x1e'))?;
    ensure!(
        request["protocol"] == "json" && request["version"] == 1,
        "unsupported"
    );
    let ack = json!({"clipneo":2, "maxFileMiB":MAX_SYNC_FILE / MIB});
    s.send(Message::Text(format!("{ack}\x1e").into())).await?;
    let mut heartbeat = tokio::time::interval(Duration::from_secs(12));
    loop {
        tokio::select! {
            _=heartbeat.tick()=>s.send(Message::Text("{\"type\":6}\x1e".into())).await?,
            change=events.recv()=>s.send(Message::Text(change?.into())).await?,
            msg=s.recv()=>match msg.context("closed")??{
                Message::Close(_)=>break,
                Message::Text(raw)=>for chunk in raw.split('\x1e').filter(|v|!v.is_empty()){
                    let mut v:Value=serde_json::from_str(chunk)?;
                    if v["type"]==6{continue;}
                    ensure!(v["type"]==1&&v["target"]=="Commit","unknown action");
                    let c:Commit=serde_json::from_value(v["arguments"][0].take())?;
                    ensure!(c.direct() && c.blocks.is_empty() && c.data.is_none(),"large payload");
                    let response=match app.run(move|db|db.commit(c)).await{
                        Ok(r)=>json!({"type":3,"invocationId":v["invocationId"],"result":r}),
                        Err(_)=>json!({"type":3,"invocationId":v["invocationId"],"error":"commit failed"}),
                    };
                    s.send(Message::Text(format!("{response}\x1e").into())).await?;
                },
                _=>{}
            }
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct Query {
    page: u32,
    #[serde(rename = "modifiedAfter")]
    after: Option<DateTime<Utc>>,
}
async fn legacy_upload(State(app): State<App>, mut form: Multipart) -> Http<Json<Record>> {
    let mut params = HashMap::new();
    let mut bytes = None;
    while let Some(f) = form.next_field().await.map_err(|_| Code::BAD_REQUEST)? {
        let key = f.name().ok_or(Code::BAD_REQUEST)?.to_owned();
        if key == "data" {
            bytes = Some(f.bytes().await.map_err(|_| Code::BAD_REQUEST)?);
        } else {
            params.insert(key, f.text().await.map_err(|_| Code::BAD_REQUEST)?);
        }
    }
    app.run(move |s| {
        let when = params
            .get("lastAccessed")
            .context("no timestamp")?
            .parse()?;
        let p: Profile = serde_json::from_value(json!({
            "text":params.get("text"),"type":params.get("type"),"hash":params.get("hash"),
            "size":params.get("size").and_then(|s|s.parse::<u64>().ok()),
            "hasData":bytes.is_some(),"dataName":params.get("text"),
        }))?;
        let c = Commit::new(p, when, false, None, None);
        let mut c = c;
        c.data = bytes.map(|b| STANDARD.encode(b));
        Ok(Json(s.commit(c)?.record))
    })
    .await
}
async fn data(
    State(app): State<App>,
    Path(key): Path<String>,
    headers: HeaderMap,
) -> Http<Response> {
    let prefix = headers
        .get(header::RANGE)
        .is_some_and(|h| h == "bytes=0-8191");
    let m = app.run(move |s| manifest(&s.db, &key)).await?;
    let headers = [("X-SyncClipboard-Transfer-Data-Hash", m.digest)];
    if prefix {
        let first = m.blocks.into_iter().next().ok_or(Code::NOT_FOUND)?;
        let mut bytes = app.run(move |s| block(&s.db, &first)).await?;
        bytes.truncate(8192);
        return Ok((headers, bytes).into_response());
    }
    use futures_util::{StreamExt, stream};
    let chunks = stream::iter(m.blocks).then(move |hash| {
        let app = app.clone();
        async move {
            app.run(move |s| block(&s.db, &hash))
                .await
                .map_err(|_| std::io::Error::other("missing block"))
        }
    });
    Ok((headers, axum::body::Body::from_stream(chunks)).into_response())
}
async fn thumbnail(State(app): State<App>, Path(hash): Path<String>) -> Http<Vec<u8>> {
    let permit = app
        .images
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| Code::SERVICE_UNAVAILABLE)?;
    let data = app
        .run(move |s| attachment(&s.db, &format!("Image-{hash}")))
        .await?;
    tokio::task::spawn_blocking(move || {
        let _guard = permit;
        let mut png = vec![0; 192 * 1024];
        let len = clipneo_thumbnail::thumbnail(&data, &mut png)
            .map_err(|_| Code::UNPROCESSABLE_ENTITY)?;
        png.truncate(len);
        Ok(png)
    })
    .await
    .map_err(|_| Code::INTERNAL_SERVER_ERROR)?
}
async fn rich(State(app): State<App>, Path(hash): Path<String>) -> Http<Response> {
    app.run(move |s| {
        let value: Option<Vec<u8>> = s.db.query_row(
            "SELECT rich FROM clips WHERE id=?",
            [format!("Text-{hash}")],
            |r| r.get(0),
        )?;
        Ok(match value {
            Some(b) => b.into_response(),
            None => Code::NO_CONTENT.into_response(),
        })
    })
    .await
}
type S = State<App>;
fn routes(app: App) -> Router {
    Router::new()
    .route("/SyncClipboardHub",get(socket))
    .route("/api/time",get(||async{Json(Utc::now())}))
    .route("/SyncClipboard.json",get(|State(a):S|async move{a.run(|s|Ok(Json(current(&s.db)?))).await})
        .put(|State(a):S,Json(p):Json<Profile>|async move{a.run(move|s|s.publish(p)).await}))
    .route("/api/history/query",post(|State(a):S,Form(q):Form<Query>|async move{
        a.run(move|s|Ok(Json(s.page(q.page,q.after.map_or(0,|d|d.timestamp_micros()))?))).await
    }))
    .route("/api/history",post(legacy_upload))
    .route("/api/history/{key}",get(|State(a):S,Path(key):Path<String>|async move{
        a.run(move|s|record(&s.db,&key)).await?.map(Json).ok_or(Code::NOT_FOUND)
    }))
    .route("/api/history/{key}/data",get(data))
    .route("/api/history/{kind}/{hash}",patch(|State(a):S,Path((kind,hash)):Path<(String,String)>,Json(v):Json<Value>|async move{
        a.run(move|s|s.patch(format!("{kind}-{hash}"),v)).await
    }))
    .route("/api/clipneo",get(|State(a):S|async move{a.run(|s|Ok(Json(organizer(&s.db)?))).await})
       .put(|State(a):S,Json(g):Json<Organizer>|async move{a.run(move|s|s.groups(g).map(Json)).await}))
    .route("/api/clipneo/text",post(|State(a):S,Json(edit):Json<TextEdit>|async move{
        a.run(move |s|s.edit_text(edit).map(Json)).await
    }))
    .route("/api/clipneo/delete",post(|State(a):S,Json(value):Json<Selection>|async move{
        a.run(move|s|s.delete(Some(value),false).map(Json)).await
    }))
    .route("/api/clipneo/preview",get(|State(a):S|async move{a.run(|s|s.delete(None,true).map(Json)).await}))
    .route("/api/clipneo/thumbnail/{hash}",get(thumbnail))
    .route("/api/clipneo/formats",get(|State(a):S|async move{a.run(|s|{
        let mut stmt=s.db.prepare("SELECT id FROM clips WHERE rich IS NOT NULL")?;
        Ok(Json(stmt.query_map([],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?))
    }).await}))
    .route("/api/clipneo/formats/{hash}",get(rich).put(|State(a):S,Path(h):Path<String>,data:axum::body::Bytes|async move{
        a.run(move|s|s.set_rich(format!("Text-{h}"),data.to_vec())).await.map(|_|Code::NO_CONTENT)
    }))
    .route("/api/v2/commit",post(|State(a):S,Json(c):Json<Commit>|async move{a.run(move|s|s.commit(c).map(Json)).await}))
    .route("/api/v2/missing",post(|State(a):S,Json(hashes):Json<Vec<String>>|async move{
        a.run(move|s|{
            ensure!(hashes.len()<=MAX_ARCHIVE.div_ceil(BLOCK),"too many blocks");
            let mut missing=Vec::new();
            for h in hashes{ensure!(valid_hash(&h),"invalid hash");
                if !s.db.query_row("SELECT EXISTS(SELECT 1 FROM blocks WHERE hash=?)",[&h],|r|r.get::<_,bool>(0))? && !missing.contains(&h){missing.push(h);}
            }
            Ok(Json(missing))
        }).await
    }))
    .route("/api/v2/blocks/{hash}",put(|State(a):S,Path(h):Path<String>,b:axum::body::Bytes|async move{
        a.run(move|s|add_block(&s.db,&h,&b)).await
    }).get(|State(a):S,Path(h):Path<String>|async move{a.run(move|s|block(&s.db,&h)).await}))
    .route("/api/v2/files/{key}",get(|State(a):S,Path(key):Path<String>|async move{a.run(move|s|manifest(&s.db,&key).map(Json)).await}))
    .layer(DefaultBodyLimit::max(MAX_TRANSFER+1024*1024))
    .layer(middleware::from_fn_with_state(app.clone(),auth)).with_state(app)
}
#[tokio::main(worker_threads = 2)]
async fn main() -> Result<()> {
    let path = PathBuf::from(env::var_os("CLIPNEO_DB").unwrap_or_else(|| "clipneo.sqlite3".into()));
    let args: Vec<_> = env::args_os().skip(1).collect();
    if !args.is_empty() {
        return migrate::run(&path, args);
    }
    let db = Store::open(&path)?;
    let user = env::var("CLIPNEO_USER").context("set CLIPNEO_USER")?;
    let password = env::var("CLIPNEO_PASSWORD").context("set CLIPNEO_PASSWORD")?;
    ensure!(
        !user.trim().is_empty() && !user.contains(':') && !password.is_empty(),
        "invalid credentials"
    );
    let auth = Arc::new(format!(
        "Basic {}",
        STANDARD.encode(format!("{user}:{password}"))
    ));
    let app = App {
        auth,
        events: db.events.clone(),
        db: Arc::new(Mutex::new(db)),
        images: Arc::new(tokio::sync::Semaphore::new(2)),
    };
    let state = app.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(600)).await;
            if state
                .run(|s| {
                    s.delete(None, false)?;
                    s.collect()
                })
                .await
                .is_err()
            {
                eprintln!("cleanup failed");
            }
        }
    });
    let port = env::var("CLIPNEO_PORT")
        .unwrap_or_else(|_| "5033".into())
        .parse::<u16>()?;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    println!(
        "ClipNeo Server {} on {}",
        env!("CARGO_PKG_VERSION"),
        listener.local_addr()?
    );
    axum::serve(listener, routes(app)).await?;
    Ok(())
}
