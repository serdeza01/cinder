//! Windows message boxes (cinder has no console window).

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

/// Yes/No question. Returns `true` for Yes.
pub fn ask(text: &str) -> bool {
    show(text, MB_YESNO | MB_ICONQUESTION) == IDYES
}
