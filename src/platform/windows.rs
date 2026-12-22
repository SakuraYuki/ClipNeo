use crate::sync::{
    api::MAX_TEXT,
    content::{Content, RichText},
};
use clipboard_win::{Clipboard, Unicode, raw};
use windows_sys::Win32::{
    Foundation::HWND,
    UI::{
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, GetFocus, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
            KEYEVENTF_KEYUP, SendInput, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT, VK_V,
        },
        WindowsAndMessaging::{
            GUITHREADINFO, GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId,
            SetForegroundWindow,
        },
    },
};

pub fn revision() -> u64 {
    raw::seq_num().map_or(0, |n| u64::from(n.get()))
}

pub async fn read(media: bool, executor: &gpui::BackgroundExecutor) -> Option<Content> {
    // The app that notified us may still own the clipboard.
    for _ in 0..5 {
        if let Ok(lock) = Clipboard::new_attempts(5) {
            return read_open(lock, media);
        }
        executor.timer(std::time::Duration::from_millis(20)).await;
    }
    None
}

fn read_open(_clipboard: Clipboard, media: bool) -> Option<Content> {
    let exclude = raw::register_format("ExcludeClipboardContentFromMonitorProcessing")?;
    if raw::is_format_avail(exclude.get()) {
        return None;
    }
    for name in ["CanIncludeInClipboardHistory", "CanUploadToCloudClipboard"] {
        let flag = raw::register_format(name)?.get();
        if raw::is_format_avail(flag) {
            let mut data = [0; 4];
            if raw::get(flag, &mut data).ok()? != 4 || u32::from_le_bytes(data) == 0 {
                return None;
            }
        }
    }
    let files = raw::is_format_avail(15); // CF_HDROP
    if !files {
        let mut html = Vec::new();
        let mut rtf = Vec::new();
        if let Some(fmt) = raw::register_format("HTML Format")
            && raw::size(fmt.get()).is_some_and(|n| n.get() <= MAX_TEXT + 4096)
            && raw::get_html(fmt.get(), &mut html).is_err()
        {
            html.clear();
        }
        if let Some(fmt) = raw::register_format("Rich Text Format")
            && raw::size(fmt.get()).is_some_and(|n| n.get() <= MAX_TEXT + 1)
            && raw::get_vec(fmt.get(), &mut rtf).is_err()
        {
            rtf.clear();
        }
        while rtf.last() == Some(&0) {
            rtf.pop();
        }
        if let Some(rich) = RichText::new(std::str::from_utf8(&html).unwrap_or_default(), &rtf)
            && let Ok(text) = clipboard_win::get::<String, _>(Unicode)
            && !text.trim().is_empty()
        {
            return Some(Content::Rich(text, rich));
        }
    }
    if files
        || raw::is_format_avail(8)
        || raw::is_format_avail(17)
        || raw::is_format_avail(raw::register_format("PNG")?.get())
    {
        if !media {
            return None;
        }
        drop(_clipboard);
        let mut clipboard = arboard::Clipboard::new().ok()?;
        return if files {
            clipboard.get().file_list().ok().map(Content::Files)
        } else {
            clipboard.get_image().ok().map(Content::Image)
        };
    }
    clipboard_win::get(Unicode).ok().map(Content::Text)
}

pub fn write_rich(text: &str, rich: &RichText) -> bool {
    let Ok(_clipboard) = Clipboard::new_attempts(5) else {
        return false;
    };
    if raw::set_string(text).is_err() {
        return false;
    }
    if !rich.html().is_empty()
        && !raw::register_format("HTML Format")
            .is_some_and(|fmt| raw::set_html(fmt.get(), rich.html()).is_ok())
    {
        return false;
    }
    if !rich.rtf().is_empty() {
        let mut bytes = rich.rtf().to_vec();
        bytes.push(0);
        return raw::register_format("Rich Text Format")
            .is_some_and(|fmt| raw::set_without_clear(fmt.get(), &bytes).is_ok());
    }
    true
}

pub fn write(text: &str) -> bool {
    clipboard_win::set_clipboard_string(text).is_ok()
}

// GPUI can have a focused search field while Windows still sends keys to the editor.
// GetFocus is local to this UI thread, so also check the system foreground window.
pub fn panel_has_keyboard_focus() -> bool {
    let focus = unsafe { GetFocus() };
    !focus.is_null() && focus == unsafe { GetForegroundWindow() }
}

pub fn activate_shortcut_panel(window: &gpui::Window) {
    if !panel_has_keyboard_focus() {
        window.activate_window();
    }
}

#[derive(Clone)]
pub struct Target {
    window: HWND,
    pid: u32,
    focus: HWND,
}

impl Target {
    pub fn capture() -> Option<Self> {
        let mut pid = 0;
        let window = unsafe { GetForegroundWindow() };
        let thread = unsafe { GetWindowThreadProcessId(window, &mut pid) };
        if thread == 0 || pid == std::process::id() {
            return None;
        }
        let mut gui = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        unsafe { GetGUIThreadInfo(thread, &mut gui) };
        Some(Self {
            window,
            pid,
            focus: gui.hwndFocus,
        })
    }
    pub fn allowed(&self) -> bool {
        true
    }
    // Request activation while our panel still owns the foreground. Don't steal it
    // back if the user has already switched to another application.
    pub fn restore(&self) {
        let mut pid = 0;
        unsafe {
            GetWindowThreadProcessId(GetForegroundWindow(), &mut pid);
            if pid != std::process::id() {
                return;
            }
            if GetWindowThreadProcessId(self.window, &mut pid) != 0 && pid == self.pid {
                SetForegroundWindow(self.window);
            }
        }
    }
    pub fn ready(&self) -> bool {
        Self::capture().is_some_and(|now| {
            now.window == self.window
                && now.pid == self.pid
                && (self.focus.is_null() || now.focus == self.focus)
        }) && [VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN]
            .into_iter()
            .all(|key| unsafe { GetAsyncKeyState(key as i32) } >= 0)
    }
    pub fn paste(&self) -> bool {
        if !self.ready() {
            return false;
        }
        let keys = [
            (VK_CONTROL, 0),
            (VK_V, 0),
            (VK_V, KEYEVENTF_KEYUP),
            (VK_CONTROL, KEYEVENTF_KEYUP),
        ]
        .map(|(key, flags)| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: key,
                    dwFlags: flags,
                    ..Default::default()
                },
            },
        });
        unsafe {
            SendInput(keys.len() as u32, keys.as_ptr(), size_of::<INPUT>() as i32)
                == keys.len() as u32
        }
    }
}
