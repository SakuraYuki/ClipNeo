use crate::Store;
use global_hotkey::{
    GlobalHotKeyManager,
    hotkey::{Code, HotKey, Modifiers},
};
use gpui::Keystroke;

pub fn default_key() -> HotKey {
    HotKey::new(
        Some(Modifiers::CONTROL | Modifiers::SHIFT | Modifiers::ALT),
        Code::KeyK,
    )
}

pub fn label(key: HotKey) -> String {
    let mac = cfg!(target_os = "macos");
    let mut parts = Vec::new();
    for (flag, name, symbol) in [
        (Modifiers::CONTROL, "Ctrl", "⌃"),
        (Modifiers::SHIFT, "Shift", "⇧"),
        (Modifiers::ALT, "Alt", "⌥"),
        (Modifiers::META, "Win", "⌘"),
    ] {
        if key.mods.contains(flag) {
            parts.push(if mac { symbol } else { name });
        }
    }
    let name = key.key.to_string();
    parts.push(
        name.strip_prefix("Key")
            .or_else(|| name.strip_prefix("Digit"))
            .unwrap_or(&name),
    );
    parts.join(if mac { " " } else { " + " })
}

pub fn from_key(key: &Keystroke) -> Result<HotKey, &'static str> {
    let m = key.modifiers;
    let mut mods = Modifiers::empty();
    mods.set(Modifiers::CONTROL, m.control);
    mods.set(Modifiers::ALT, m.alt);
    mods.set(Modifiers::META, m.platform);
    mods.set(Modifiers::SHIFT, m.shift);
    if !m.control && !m.alt && !m.platform {
        return Err("请搭配 Ctrl、Alt 或系统键使用");
    }
    let main = key
        .key
        .parse::<HotKey>()
        .map_err(|_| "不支持这个按键，请换一个")?;
    let result = HotKey::new(Some(mods), main.key);
    let command = if cfg!(target_os = "macos") {
        Modifiers::META
    } else {
        Modifiers::CONTROL
    };
    if mods == command && matches!(result.key, Code::KeyC | Code::KeyX | Code::KeyV) {
        return Err("请保留系统复制、剪切和粘贴快捷键");
    }
    Ok(result)
}

pub struct Shortcut {
    manager: Option<GlobalHotKeyManager>,
    pub key: HotKey,
    pub active: bool,
    pub recording: bool,
}
impl gpui::Global for Shortcut {}

impl Shortcut {
    pub fn start(store: &Store) -> Self {
        let key = store
            .lock()
            .unwrap()
            .shortcut()
            .ok()
            .flatten()
            .and_then(|k| k.parse().ok())
            .unwrap_or_else(default_key);
        let manager = GlobalHotKeyManager::new().ok();
        let active = manager.as_ref().is_some_and(|m| m.register(key).is_ok());
        Self {
            manager,
            key,
            active,
            recording: false,
        }
    }

    pub fn accepts(&self, id: u32) -> bool {
        self.active && !self.recording && id == self.key.id
    }

    pub fn change(&mut self, next: HotKey, store: &Store) -> Result<(), &'static str> {
        if self.active && next == self.key {
            return Ok(());
        }
        let manager = self
            .manager
            .as_ref()
            .ok_or("无法初始化全局快捷键，请重启 ClipNeo")?;
        // Keep the old binding live until the OS accepts the new combination.
        manager
            .register(next)
            .map_err(|_| "快捷键已被占用或系统不支持，请换一个")?;
        if self.active && manager.unregister(self.key).is_err() {
            let _ = manager.unregister(next);
            return Err("旧快捷键无法解除，请重启后再试");
        }
        if store
            .lock()
            .unwrap()
            .set_shortcut(&next.to_string())
            .is_err()
        {
            let _ = manager.unregister(next);
            self.active = self.active && manager.register(self.key).is_ok();
            return Err("保存快捷键失败，请检查本地数据库");
        }
        self.key = next;
        self.active = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn capture_and_restore() {
        let hotkey = from_key(&Keystroke::parse("ctrl-alt-shift-k").unwrap()).unwrap();
        assert_eq!(hotkey, default_key());
        assert_eq!(hotkey.to_string().parse::<HotKey>().unwrap(), hotkey);
        assert!(from_key(&Keystroke::parse("shift-a").unwrap()).is_err());
        let paste = if cfg!(target_os = "macos") {
            "cmd-v"
        } else {
            "ctrl-v"
        };
        assert!(from_key(&Keystroke::parse(paste).unwrap()).is_err());
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("keys.sqlite");
        let open = || crate::history::History::open(&file).unwrap();
        assert!(open().shortcut().unwrap().is_none());
        open().set_shortcut("control+KeyP").unwrap();
        assert_eq!(open().shortcut().unwrap().as_deref(), Some("control+KeyP"));
    }
}
