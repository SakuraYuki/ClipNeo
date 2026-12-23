// Run in a graphical session with cargo run --release --example check_panel.
// Keys go only to this GPUI window, never to another application.
use clipneo::{Store, history::History, panel};
use gpui::{prelude::*, *};
use gpui_component::Root;
use std::time::Duration;

fn main() {
    panel::application()
        .with_quit_mode(QuitMode::Explicit)
        .run(|cx| {
            panel::init(cx);
            cx.set_activation_policy(ActivationPolicy::Accessory);
            let focus_test = std::env::args().any(|arg| arg == "--focus");
            #[cfg(target_os = "macos")]
            let focus_test = focus_test || std::env::args().any(|arg| arg == "--pinyin");
            if std::env::args().any(|arg| arg == "--scroll") {
                check_scroll(cx);
                return;
            }
            let history = Store::new(std::sync::Mutex::new(History::memory().unwrap()));
            if std::env::args().any(|arg| arg == "--text") {
                check_text(history, cx);
                return;
            }
            for text in ["测试 alpha", "beta", "gamma"] {
                history.lock().unwrap().record(text).unwrap();
            }
            if std::env::args().any(|arg| arg == "--pin") {
                check_pin(history, cx);
                return;
            }
            cx.spawn(async move |cx| {
                if focus_test {
                    // Let macOS finish changing the activation policy before opening
                    // the panel, as happens on a shortcut after startup.
                    cx.background_executor()
                        .timer(Duration::from_millis(600))
                        .await;
                }
                for (keys, expected) in [
                    (&["down", "down", "up", "enter"][..], "beta"),
                    (&["a", "l", "p", "h", "a", "enter"][..], "测试 alpha"),
                    (&["down", "escape"][..], "测试 alpha"),
                    (&["down", "shift-enter"][..], "beta"),
                    (&["up", "down", "enter"][..], "测试 alpha"),
                    (&["down", "enter"][..], "beta"),
                    (&["c", "s", "enter"][..], "测试 alpha"),
                    (&["down", "enter"][..], "beta"),
                    (&["c", "e", "s", "h", "i", "enter"][..], "测试 alpha"),
                    (&["a", "delete", "escape"][..], "测试 alpha"),
                    (&["delete", "escape"][..], "beta"),
                    #[cfg(target_os = "macos")]
                    (&["cmd-backspace", "escape"][..], "gamma"),
                ] {
                    // Check native keyboard focus separately from GPUI's simulated input.
                    // The demo never pastes into the external editor.
                    let check = focus_test && keys == ["down", "down", "up", "enter"];
                    let target = check.then(|| {
                        clipneo::platform::Target::capture().expect("focus a separate application")
                    });
                    let rows = history.clone();
                    let snapshot = rows.lock().unwrap().snapshot().unwrap();
                    let handle = cx
                        .open_window(
                            WindowOptions {
                                show: check,
                                // Reproduce a visible popup that did not get the foreground.
                                #[cfg(target_os = "windows")]
                                focus: !check,
                                ..cx.update(|cx| panel::window_options(cx, None))
                            },
                            move |w, cx| {
                                let view = cx
                                    .new(|cx| panel::Panel::new(rows, snapshot, None, true, w, cx));
                                cx.new(|cx| Root::new(view, w, cx))
                            },
                        )
                        .await
                        .unwrap();
                    #[cfg(target_os = "macos")]
                    if check && std::env::args().any(|arg| arg == "--pinyin") {
                        check_pinyin(handle.into(), cx).await;
                        assert!(target.unwrap().ready(), "the original app lost activation");
                        cx.update(|cx| cx.quit());
                        return;
                    }
                    #[cfg(target_os = "windows")]
                    if check {
                        handle
                            .update(cx, |_, w, _| clipneo::platform::activate_shortcut_panel(w))
                            .unwrap();
                    }
                    for (index, key) in keys.iter().enumerate() {
                        cx.background_executor()
                            .timer(Duration::from_millis(50))
                            .await;
                        AnyWindowHandle::from(handle)
                            .update(cx, |_, w, cx| {
                                if let Some(_editor) = &target {
                                    assert!(w.is_window_active(), "panel is not accepting keys");
                                    #[cfg(target_os = "macos")]
                                    assert!(_editor.ready(), "the original app lost activation");
                                    #[cfg(target_os = "windows")]
                                    assert!(
                                        clipneo::platform::panel_has_keyboard_focus(),
                                        "keyboard input is still going to the editor"
                                    );
                                    // On Windows, resizing can itself activate a window.
                                    if index == 0 {
                                        w.resize(size(px(630.), px(398.)));
                                    }
                                }
                                w.dispatch_keystroke(Keystroke::parse(key).unwrap(), cx)
                            })
                            .unwrap_or_else(|e| panic!("panel closed before {key}: {e}"));
                    }
                    cx.background_executor()
                        .timer(Duration::from_millis(50))
                        .await;
                    assert!(
                        cx.update(|cx| cx.windows().is_empty()),
                        "{keys:?} did not close panel"
                    );
                    assert_eq!(
                        history.lock().unwrap().snapshot().unwrap().rows[0].text(),
                        expected
                    );
                    if let Some(editor) = target {
                        assert!(editor.ready(), "the editor was not active after Return");
                        assert_eq!(
                            history.lock().unwrap().panel_size().unwrap(),
                            Some((630, 398))
                        );
                        println!("Panel accepted keys and editor was active after Return");
                    }
                    println!("{keys:?} passed");
                }
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
}

// Run with Simplified Pinyin selected. GPUI's simulated keystrokes bypass AppKit.
#[cfg(target_os = "macos")]
async fn check_pinyin(handle: AnyWindowHandle, cx: &mut AsyncApp) {
    use core_graphics::{
        event::{CGEvent, CGEventFlags},
        event_source::{CGEventSource, CGEventSourceStateID},
    };
    let source = CGEventSource::new(CGEventSourceStateID::CombinedSessionState).unwrap();
    // z h o n g Space, sent only to this demo process.
    for key in [6, 4, 31, 45, 5, 49] {
        cx.background_executor()
            .timer(Duration::from_millis(220))
            .await;
        handle
            .update(cx, |_, w, _| {
                assert!(clipneo::platform::native_panel(w).unwrap().isKeyWindow());
                for down in [true, false] {
                    let event = CGEvent::new_keyboard_event(source.clone(), key, down).unwrap();
                    event.set_flags(CGEventFlags::empty());
                    event.post_to_pid(std::process::id() as i32);
                }
            })
            .unwrap();
    }
    cx.background_executor()
        .timer(Duration::from_millis(300))
        .await;
    handle
        .update(cx, |_, w, cx| {
            let Ok(view) = Root::read(w, cx).view().clone().downcast::<panel::Panel>() else {
                panic!("expected a history panel");
            };
            let (text, _) = view.read(cx).search_state(cx);
            assert!(
                text.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)),
                "no Chinese candidate committed"
            );
            w.remove_window();
        })
        .unwrap();
    println!("First panel accepted a Chinese candidate via the system input method");
}

// Seed more rows than the local retention cap without touching the user's database.
fn check_scroll(cx: &mut App) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("scroll.sqlite3");
    let db = History::open(&path).unwrap();
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(
            "WITH RECURSIVE rows(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM rows WHERE n<979)
         INSERT INTO history(body,bytes,chars,pinyin,initials,used)
         SELECT printf('sample %03d',n),10,10,'','',980-n FROM rows;",
        )
        .unwrap();
    let store = Store::new(std::sync::Mutex::new(db));
    cx.spawn(async move |cx| {
        for (query, count, expected) in [("", 979, "sample 979"), ("9", 251, "sample 978")] {
            let rows = store.clone();
            let snapshot = rows.lock().unwrap().snapshot().unwrap();
            assert_eq!(snapshot.rows.len(), 979);
            // GPUI's Windows resize calls SetWindowPos without SWP_NOACTIVATE.
            let initial_size =
                (cfg!(target_os = "windows") && !query.is_empty()).then_some((620, 386));
            let handle = cx
                .open_window(
                    WindowOptions {
                        // GPUI receives simulated keys directly. Leave real typing in the user's app.
                        focus: false,
                        ..cx.update(|cx| panel::window_options(cx, initial_size))
                    },
                    move |w, cx| {
                        let view =
                            cx.new(|cx| panel::Panel::new(rows, snapshot, None, true, w, cx));
                        cx.new(|cx| Root::new(view, w, cx))
                    },
                )
                .await
                .unwrap();
            let handle = AnyWindowHandle::from(handle);
            // Exercise scrolling and resizing after the first frame has settled.
            cx.background_executor()
                .timer(Duration::from_millis(500))
                .await;
            if !query.is_empty() {
                #[cfg(target_os = "macos")]
                {
                    handle
                        .update(cx, |_, w, _| w.resize(size(px(620.), px(386.))))
                        .unwrap();
                    cx.background_executor()
                        .timer(Duration::from_millis(120))
                        .await;
                }
                handle
                    .update(cx, |_, w, cx| {
                        w.dispatch_keystroke(Keystroke::parse(query).unwrap(), cx);
                    })
                    .unwrap();
                cx.background_executor()
                    .timer(Duration::from_millis(90))
                    .await;
            }
            let check_state = |w: &Window, cx: &App| {
                assert!(!w.is_window_active(), "scroll test took keyboard focus");
                let Ok(view) = Root::read(w, cx).view().clone().downcast::<panel::Panel>() else {
                    panic!("expected a history panel");
                };
                let (actual, visible) = view.read(cx).search_state(cx);
                assert!(
                    actual.as_ref() == query,
                    "unexpected input in the search box"
                );
                assert_eq!(visible, count, "unexpected number of search results");
            };
            // Dispatch wheel input to GPUI, then choose the bottom visible row.
            for delta in [-180., -420., 160., -100_000., -100_000.] {
                if delta > 0. {
                    // Resume in the opposite direction after the idle queue timeout.
                    cx.background_executor()
                        .timer(Duration::from_millis(350))
                        .await;
                }
                handle
                    .update(cx, |_, w, cx| {
                        check_state(w, cx);
                        let position = point(px(120.), px(190.));
                        w.dispatch_event(
                            PlatformInput::Scroll(ScrollEvent {
                                position,
                                delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
                                ..Default::default()
                            }),
                            cx,
                        );
                    })
                    .unwrap();
                cx.background_executor()
                    .timer(Duration::from_millis(75))
                    .await;
            }
            handle
                .update(cx, |_, w, cx| {
                    check_state(w, cx);
                    let position = point(px(110.), w.viewport_size().height - px(49.));
                    click(w, cx, position);
                    w.dispatch_keystroke(Keystroke::parse("enter").unwrap(), cx);
                })
                .unwrap();
            cx.background_executor()
                .timer(Duration::from_millis(70))
                .await;
            assert_eq!(
                store.lock().unwrap().snapshot().unwrap().rows[0].text(),
                expected
            );
            println!("Reached {expected} among {count} rows, query={query:?}");
        }
        drop(dir);
        cx.update(|cx| cx.quit());
    })
    .detach();
}

fn click(w: &mut Window, cx: &mut App, position: Point<Pixels>) {
    mouse_click(w, cx, position, MouseButton::Left);
}

fn mouse_click(w: &mut Window, cx: &mut App, position: Point<Pixels>, button: MouseButton) {
    w.dispatch_event(
        PlatformInput::MouseDown(MouseDownEvent {
            position,
            button,
            click_count: 1,
            ..Default::default()
        }),
        cx,
    );
    w.dispatch_event(
        PlatformInput::MouseUp(MouseUpEvent {
            position,
            button,
            click_count: 1,
            ..Default::default()
        }),
        cx,
    );
}

async fn text_window(history: &Store, cx: &mut AsyncApp) -> AnyWindowHandle {
    let rows = history.clone();
    let snapshot = rows.lock().unwrap().snapshot().unwrap();
    let handle = cx
        .open_window(
            WindowOptions {
                focus: false,
                ..cx.update(|cx| panel::window_options(cx, Some((610, 408))))
            },
            move |w, cx| {
                let view = cx.new(|cx| panel::Panel::new(rows, snapshot, None, true, w, cx));
                cx.new(|cx| Root::new(view, w, cx))
            },
        )
        .await
        .unwrap();
    let handle = AnyWindowHandle::from(handle);
    cx.background_executor()
        .timer(Duration::from_millis(500))
        .await;
    handle
}

fn check_text(history: Store, cx: &mut App) {
    let rich = clipneo::sync::content::RichText::new("<b>原文</b>", &[]).unwrap();
    history
        .lock()
        .unwrap()
        .record_formatted("原文", true, Some(rich.bytes()))
        .unwrap();
    cx.spawn(async move |cx| {
        let before = history.lock().unwrap().snapshot().unwrap().rows[0].used;
        let handle = text_window(&history, cx).await;
        handle
            .update(cx, |_, w, cx| {
                w.dispatch_keystroke(Keystroke::parse("shift-enter").unwrap(), cx);
            })
            .unwrap();
        cx.background_executor()
            .timer(Duration::from_millis(100))
            .await;
        assert!(cx.update(|cx| cx.windows().is_empty()));
        let row = &history.lock().unwrap().snapshot().unwrap().rows[0];
        assert_eq!(row.used, before);
        assert!(row.rich);
        assert_eq!(
            history
                .lock()
                .unwrap()
                .local_format(row.id)
                .unwrap()
                .unwrap(),
            rich.bytes()
        );
        println!("Shift+Enter left history and rich formatting intact");
        let handle = text_window(&history, cx).await;
        let save = if cfg!(target_os = "macos") {
            "cmd-s"
        } else {
            "ctrl-s"
        };
        let select = if cfg!(target_os = "macos") {
            "cmd-a"
        } else {
            "ctrl-a"
        };
        for (keys, expected) in [
            (&["menu", "first"][..], "原文"),
            (&["menu", "first", select, "x", "escape"][..], "原文"),
            (
                &["menu", "first", select, "a", "enter", "b", save][..],
                "a\nb",
            ),
        ] {
            for &key in keys {
                handle
                    .update(cx, |_, w, cx| match key {
                        "menu" => mouse_click(w, cx, point(px(110.), px(88.)), MouseButton::Right),
                        "first" => click(w, cx, point(px(145.), px(105.))),
                        _ => {
                            w.dispatch_keystroke(Keystroke::parse(key).unwrap(), cx);
                        }
                    })
                    .unwrap_or_else(|e| panic!("panel closed before {key}: {e}"));
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
            }
            let snapshot = history.lock().unwrap().snapshot().unwrap();
            assert_eq!(snapshot.rows.len(), 1);
            assert!(!snapshot.rows[0].rich, "format was not removed");
            assert_eq!(snapshot.rows[0].text(), expected);
            println!("{keys:?} passed");
        }
        handle.update(cx, |_, w, _| w.remove_window()).unwrap();
        cx.update(|cx| cx.quit());
    })
    .detach();
}

fn check_pin(history: Store, cx: &mut App) {
    let rows = history.clone();
    let snapshot = rows.lock().unwrap().snapshot().unwrap();
    cx.spawn(async move |cx| {
        // As in --focus, let the switch to accessory mode settle before showing the panel.
        #[cfg(target_os = "macos")]
        cx.background_executor()
            .timer(Duration::from_millis(600))
            .await;
        let handle = cx
            .open_window(
                cx.update(|cx| panel::window_options(cx, Some((610, 408)))),
                move |w, cx| {
                    let view = cx.new(|cx| panel::Panel::new(rows, snapshot, None, true, w, cx));
                    cx.new(|cx| Root::new(view, w, cx))
                },
            )
            .await
            .unwrap();
        let handle = AnyWindowHandle::from(handle);
        // Wait for the first hit-test tree, even on a cold GPUI startup.
        let (painted, ready) = tokio::sync::oneshot::channel();
        handle
            .update(cx, |_, w, _| {
                w.on_next_frame(move |w, _| {
                    w.on_next_frame(move |_, _| painted.send(()).unwrap());
                })
            })
            .unwrap();
        ready.await.unwrap();
        #[cfg(target_os = "macos")]
        handle
            .update(cx, |_, w, _| {
                assert!(clipneo::platform::native_panel(w).unwrap().isKeyWindow());
            })
            .unwrap();
        for (x, y, expected) in [
            (555., 17., "gamma"),
            (120., 113., "beta"),
            (120., 143., "测试 alpha"),
        ] {
            cx.background_executor()
                .timer(Duration::from_millis(100))
                .await;
            handle
                .update(cx, |_, w, cx| {
                    click(w, cx, point(px(x), px(y)));
                    #[cfg(target_os = "macos")]
                    assert!(
                        !clipneo::platform::native_panel(w)
                            .unwrap()
                            .hidesOnDeactivate(),
                        "popup not pinned after clicking {x}, {y}"
                    );
                })
                .unwrap_or_else(|e| panic!("panel closed before clicking {x}, {y}: {e}"));
            assert_eq!(
                history.lock().unwrap().snapshot().unwrap().rows[0].text(),
                expected
            );
        }
        cx.background_executor()
            .timer(Duration::from_millis(100))
            .await;
        handle
            .update(cx, |_, w, cx| {
                #[cfg(target_os = "macos")]
                {
                    let native = clipneo::platform::native_panel(w).unwrap();
                    assert!(native.isVisible() && !native.hidesOnDeactivate());
                    assert_eq!(
                        native.level(),
                        objc2_app_kit::NSFloatingWindowLevel,
                        "panel must float above editors without covering IME candidates"
                    );
                    assert!(
                        !native.isKeyWindow(),
                        "pinned panel retained keyboard focus"
                    );
                }
                w.dispatch_keystroke(Keystroke::parse("escape").unwrap(), cx);
            })
            .unwrap();
        cx.update(|cx| {
            assert!(cx.windows().is_empty());
            println!("Two single clicks, focus release, panel visibility and Escape passed");
            cx.quit();
        });
    })
    .detach();
}
