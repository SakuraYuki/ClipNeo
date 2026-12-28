#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use async_channel::Sender;
use clipneo::{
    Store,
    connection::{self, Source},
    history::{History, Snapshot},
    panel, platform,
    shortcut::Shortcut,
    sync::{
        Client, Incoming,
        api::Api,
        content::{Content, Upload},
    },
};
use global_hotkey::{GlobalHotKeyEvent, HotKeyState};
use gpui::{prelude::*, *};
use gpui_component::{Root, Theme, ThemeMode};
use std::time::Duration;

use tray_icon::{
    Icon, TrayIcon, TrayIconBuilder,
    menu::{Menu, MenuEvent, MenuItem},
};

#[cfg(target_os = "macos")]
mod polling;

enum Command {
    Remote(Incoming),
    Poll,
    Toggle(u32),
    Show,
    Quit,
}

fn tray(tx: Sender<Command>) -> Result<TrayIcon, Box<dyn std::error::Error>> {
    let show = MenuItem::with_id("show", "打开剪贴板历史", true, None);
    let quit = MenuItem::with_id("quit", "退出 ClipNeo", true, None);
    let menu = Menu::with_items(&[&show, &quit])?;
    MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
        let _ = tx.try_send(if e.id == "quit" {
            Command::Quit
        } else {
            Command::Show
        });
    }));

    #[cfg(target_os = "macos")]
    let icon = include_bytes!("../packaging/tray-macos.png");
    #[cfg(not(target_os = "macos"))]
    let icon = include_bytes!("../packaging/tray-windows.png");
    let pixels = image::load_from_memory(icon)?.into_rgba8();
    let (width, height) = pixels.dimensions();
    Ok(TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("ClipNeo")
        .with_icon(Icon::from_rgba(pixels.into_raw(), width, height)?)
        .with_icon_as_template(cfg!(target_os = "macos"))
        .build()?)
}

fn main() {
    if clipneo::updates::run_helper() {
        return;
    }
    let demo = std::env::args().any(|arg| arg == "--demo");
    let (tx, rx) = async_channel::unbounded();
    let app = panel::application().with_quit_mode(QuitMode::Explicit);
    let reopen = tx.clone();
    app.on_reopen(move |_| {
        let _ = reopen.try_send(Command::Show);
    });
    #[cfg(target_os = "macos")]
    if std::env::args().any(|arg| arg == "--import-account") && !demo {
        app.run(move |cx| {
            cx.set_activation_policy(ActivationPolicy::Accessory);
            cx.spawn(async move |cx| {
                match clipneo::connection::import_account(cx).await {
                    Ok(()) => println!("ClipNeo account ready"),
                    Err(e) => {
                        eprintln!("{e}");
                        std::process::exit(1);
                    }
                }
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
        return;
    }
    app.run(move |cx| {
        panel::init(cx);
        Theme::change(ThemeMode::Light, None, cx);
        let mut warning = None;
        let mut db = if demo {
            History::memory().expect("无法创建演示数据库")
        } else {
            History::local().unwrap_or_else(|e| {
                eprintln!("无法打开历史数据库: {e}");
                warning = Some("无法打开数据库，本次记录只保留到退出");
                History::memory().expect("无法创建临时数据库")
            })
        };
        if demo {
            let pixels = image::RgbaImage::from_fn(800,400,|x,y| {
                let (x,y)=(x as i32,y as i32);
                image::Rgba(if y>340-(x-680).abs()/4 { [18,81,83,255] }
                    else if y>130+(x-248).abs()/2 || y>175+(x-490).abs()/3 { [58,150,146,255] }
                    else if (x-590).pow(2)+(y-102).pow(2)<2900 { [255,183,84,255] }
                    else { [163+(y/4) as u8,222,222,255] })
            });
            let image=Upload::new(Content::Image(arboard::ImageData{width:800,height:400,bytes:pixels.into_raw().into()})).unwrap();
            for sample in [
                "项目讨论 · 下周三下午三点",
                "cargo test --release --locked",
                "https://gpui.rs/",
                "SELECT name, created_at FROM orders ORDER BY created_at DESC;",
                "会议纪要\n完成 Windows 和 macOS 剪贴板面板的交互验证。\n试试搜索「hyjy」或「huiyijiyao」。\n这段文字可用来查看不同行高的效果。",
                "你好，ClipNeo！",
            ] {
                if sample.starts_with("会议") { db.enqueue(&image,chrono::Utc::now()).unwrap(); }
                db.record(sample).expect("无法添加演示数据");
            }
        } else {
            let poll=tx.clone();
            #[cfg(target_os="windows")]
            {
                let sender=tx.clone();
                std::thread::spawn(move || {
                    while !sender.is_closed() {
                        if let Ok(mut listener)=clipboard_win::Monitor::new() {
                            while let Ok(true)=listener.recv() {
                                if sender.try_send(Command::Poll).is_err() {return;}
                            }
                        }
                        // Registration failed or the listener shut down. Keep capturing while retrying.
                        if sender.try_send(Command::Poll).is_err(){return;}
                        std::thread::sleep(Duration::from_millis(200));
                    }
                });
            }
            #[cfg(target_os="macos")]
            cx.spawn(async move |cx| polling::run(cx.background_executor(), poll).await).detach();
            #[cfg(target_os="windows")]
            cx.spawn(async move |cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(15)).await;
                    if poll.try_send(Command::Poll).is_err(){break;}
                }
            }).detach();
        }
        let store = Store::new(std::sync::Mutex::new(db));
        let history_opened = warning.is_none();
        // Start at the current revision so content copied before launch stays private.
        let mut last = (!demo).then(platform::revision);
        let local = demo || std::env::args().any(|a|a=="--local");
        let tray=tray(tx.clone()).expect("无法创建 ClipNeo 托盘菜单");
        cx.set_global(Shortcut::start(&store));
        if !demo {
            clipneo::updates::start(cx, &store, local);
        }
        let events=tx.clone();
        GlobalHotKeyEvent::set_event_handler(Some(move |e:GlobalHotKeyEvent|{
            if e.state==HotKeyState::Pressed {let _=events.try_send(Command::Toggle(e.id));}
        }));
        cx.set_activation_policy(ActivationPolicy::Accessory);
        if !std::env::args().any(|arg| arg == "--background") {
            let _ = tx.try_send(Command::Show);
        }
        cx.spawn(async move |cx| {
            let _tray = tray;
            // Credential migration may wait for the user at a system prompt.
            // Confirm that the database, tray and event loop are ready first.
            if !demo && !clipneo::updates::started(history_opened) {
                cx.update(|cx| cx.quit());
                return;
            }
            let client=if !local {
                let (source,account)=Source::load(connection::saved(cx).await);
                cx.update(|cx|cx.set_global(source));
                let remote=tx.clone();
                match account.and_then(Api::new).and_then(|api|Client::start(api,store.clone(),last.unwrap(),move |incoming|{
                    let _=remote.try_send(Command::Remote(incoming));
                })){
                    Ok(client)=>Some(client),
                    Err(_)=>{
                        warning=warning.or(Some(if source==Source::Locked{"无法读取同步账号，已暂停同步"}else{"仅本机 · 请在设置中检查服务器账号"}));
                        None
                    }
                }
            }else{
                cx.update(|cx|cx.set_global(Source::Local));
                None
            };
            let mut write_failed = false;
            let mut cleanup=std::time::Instant::now();
            while let Ok(command) = rx.recv().await {
                if matches!(command, Command::Quit) {
                    cx.update(|cx| cx.quit());
                    break;
                }
                // Remember the destination before any clipboard encoding or database work.
                let shortcut=if let Command::Toggle(id)=command {
                    if !cx.update(|cx|cx.global::<Shortcut>().accepts(id)){continue;}
                    true
                }else{false};
                let target=if !demo && shortcut { platform::Target::capture() } else {None};
                // Refresh on hotkey too, even if a change notification is still pending.
                if let Command::Remote(incoming)=command{
                    if platform::revision()==incoming.revision && let Some(sync)=&client{
                        if incoming.content.write(){
                            sync.written(platform::revision());
                        } else {
                            warning=Some("写入远端剪贴板失败，可从历史重试");
                        }
                    }
                    continue;
                }
                if let Some(previous) = last.as_mut() {
                    let now = platform::revision();
                    if client.is_none() && cx.update(|cx| cx.try_global::<panel::PlainPasteRevision>().is_some_and(|r| r.0 == now)) {
                        *previous = now;
                    }
                    if now != client.as_ref().map_or(*previous,Client::revision) {
                        *previous = now;
                        let time=client.as_ref().map(|c|c.observe(now));
                        #[cfg(target_os="windows")]
                        let content=platform::read(client.is_some(),cx.background_executor()).await;
                        #[cfg(target_os="macos")]
                        let content=platform::read(client.is_some());
                        if let Some(content) = content && platform::revision()==now {
                            let history = store.clone();
                            let sync=client.clone();
                            let result = cx.background_executor().spawn(async move {
                                if let (Some(sync),Some(time))=(sync,time){
                                    sync.submit_local(content,time)?;
                                }else if let Content::Rich(text,rich)=content{
                                    history.lock().unwrap().record_formatted(&text,true,Some(rich.bytes()))?;
                                }else if let Content::Text(text)=content{
                                    history.lock().unwrap().record_local(&text,true)?;
                                }
                                Ok::<_,anyhow::Error>(())
                            }).await;
                            if result.is_err_and(|e| !e.is::<clipneo::sync::content::TooLarge>()){write_failed=true;}
                        }
                    }
                }
                if !demo && client.is_none() && std::time::Instant::now()>=cleanup {
                    cleanup=std::time::Instant::now()+Duration::from_secs(600);
                    let db=store.clone();
                    if cx.background_executor().spawn(async move{db.lock().unwrap().clean_local()}).await.is_err(){
                        warning=Some("本地自动清理失败，请检查数据库");
                    }
                }
                if matches!(command, Command::Poll) {
                    if !demo && history_opened && !write_failed && rx.is_empty()
                        && client.as_ref().map(Client::revision).or(last)==Some(platform::revision())
                        && cx.update(|cx| clipneo::updates::install_if_idle(cx,&store)) {
                        cx.update(|cx| cx.quit());
                        break;
                    }
                    continue;
                }
                if let Some(handle) = cx.update(|cx| cx.windows().first().copied()) {
                    let _ = handle.update(cx, |_, window, _| {
                        if shortcut {
                            window.remove_window();
                        } else {
                            window.activate_window();
                        }
                    });
                    continue;
                }
                let saved_size = store.lock().unwrap().panel_size().unwrap_or_default();
                let options = cx.update(|cx| panel::window_options(cx,saved_size));
                let history = store.clone();
                let reader = store.clone();
                let sync_view=client.as_ref().map(|c|(c.clone(),c.changed()));
                let mut snapshot = cx.background_executor().spawn(async move {
                    reader.lock().unwrap().snapshot()
                }).await.unwrap_or_else(|e| {
                    eprintln!("读取历史记录失败: {e}");
                    Snapshot { organizer:Default::default(),client:None,rows:Vec::new(), lines:3, thumbnails:true,compact:true, warning:Some("读取历史失败，请关闭面板后重试") }
                });
                snapshot.client=sync_view;
                if snapshot.warning.is_none() {
                    snapshot.warning = warning.or(write_failed.then_some("有内容超出限制或写入失败"));
                }
                write_failed=false;
                let open = cx
                    .open_window(
                        options,
                        move |window, cx| {
                            window.set_window_title("ClipNeo");
                            let panel = cx.new(|cx| {
                                panel::Panel::new(history, snapshot, target, demo, window, cx)
                            });
                            cx.new(|cx| Root::new(panel, window, cx))
                        },
                    )
                    .await;
                match open {
                    #[cfg(target_os = "windows")]
                    Ok(handle) if shortcut => {
                        _ = handle.update(cx, |_, window, _| platform::activate_shortcut_panel(window));
                    }
                    // The nonactivating NSPanel keeps the editor's selection on macOS.
                    #[cfg(target_os = "macos")]
                    Ok(_) if shortcut => {},
                    Ok(_) => cx.update(|cx| cx.activate(true)),
                    Err(e) => {
                        eprintln!("无法打开历史面板: {e}");
                        cx.update(|cx| cx.quit());
                        break;
                    }
                }
            }
        })
        .detach();
    });
}
