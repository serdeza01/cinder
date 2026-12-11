//! Dialogs (cinder has no window): Windows message boxes, macOS AppleScript
//! dialogs.

#[cfg(windows)]
mod system {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, IDYES, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_SETFOREGROUND, MB_YESNO,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn show(text: &str, style: u32) -> i32 {
        let text = wide(text);
        let title = wide("cinder");
        unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), style | MB_SETFOREGROUND) }
    }

    pub fn info(text: &str) {
        show(text, MB_OK | MB_ICONINFORMATION);
    }

    pub fn error(text: &str) {
        show(text, MB_OK | MB_ICONERROR);
    }

    pub fn ask(text: &str) -> bool {
        show(text, MB_YESNO | MB_ICONQUESTION) == IDYES
    }
}

#[cfg(target_os = "macos")]
mod system {
    use std::process::Command;

    fn quoted(text: &str) -> String {
        format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
    }

    fn dialog(text: &str, buttons: &str, default: &str, icon: &str) -> String {
        let script = format!(
            "display dialog {} with title \"cinder\" buttons {{{buttons}}} default button \"{default}\" with icon {icon}",
            quoted(text)
        );
        Command::new("osascript")
            .args(["-e", &script])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap_or_default()
    }

    pub fn info(text: &str) {
        dialog(text, "\"OK\"", "OK", "note");
    }

    pub fn error(text: &str) {
        dialog(text, "\"OK\"", "OK", "stop");
    }

    pub fn ask(text: &str) -> bool {
        dialog(text, "\"No\", \"Yes\"", "Yes", "note").contains("button returned:Yes")
    }

    pub fn notify(title: &str, text: &str) {
        let script = format!("display notification {} with title {}", quoted(text), quoted(title));
        let _ = Command::new("osascript").args(["-e", &script]).spawn();
    }
}

/// System notification (on Windows, the tray icon shows them).
#[cfg(target_os = "macos")]
pub fn notify(title: &str, text: &str) {
    system::notify(title, text);
}

/// Information message.
pub fn info(text: &str) {
    system::info(text);
}

/// Error message.
pub fn error(text: &str) {
    system::error(text);
}

/// Yes/No question. Returns `true` for Yes.
pub fn ask(text: &str) -> bool {
    system::ask(text)
}
