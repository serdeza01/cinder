//! Debug builds only, with `CINDER_OVERLAY_DEMO=1`: the layer over a stand-in
//! for Discord's window (off the screen), with made-up chats. It checks the
//! real windows and pages without a Discord, and without bothering anyone.

use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tracing::info;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DispatchMessageW, PeekMessageW, PostMessageW, SetWindowPos, MSG, PM_REMOVE, SWP_NOACTIVATE,
    SWP_NOSIZE, SWP_NOZORDER, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
};

use super::layout::Rect;
use super::win::{wide, Scene, WM_SCENE};
use crate::plugins::{dm_groups::Edit, mutual_groups};
use crate::state::App;

fn chats(app: &App) {
    let names = ["Alex", "Sam", "Jordan", "Mika", "Robin", "Charlie", "Kim", "Lou", "Sacha", "Andrea", "Eden", "Yuki"];
    let mut list: Vec<serde_json::Value> = names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            json!({ "id": (100 + i).to_string(), "type": 1, "last_message_id": (900 - i).to_string(),
                    "recipients": [{ "id": ((i as u64 + 1) << 22).to_string(), "username": name }] })
        })
        .collect();
    list.push(json!({ "id": "300", "type": 3, "name": "Weekend trip", "last_message_id": "899",
                      "recipients": [list[0]["recipients"][0], list[1]["recipients"][0]] }));
    app.session.lock().unwrap().self_id = Some(1);
    mutual_groups::load_private_channels(app, &list);
    app.channels_loaded.store(true, Ordering::Relaxed);
    if app.dm_groups.list().is_empty() {
        for v in [
            json!({ "op": "create", "name": "Friends", "channel": "101" }),
            json!({ "op": "place", "channel": "300", "group": 1 }),
            json!({ "op": "color", "group": 1, "color": "#f26b3a" }),
            json!({ "op": "create", "name": "Work", "channel": "104" }),
        ] {
            let edit: Edit = serde_json::from_value(v).expect("a demo edit");
            app.dm_groups.edit(&edit).expect("a demo group");
        }
    }
}

/// Instead of the reading thread: sends one scene, then moves the stand-in to
/// see cinder's windows follow it.
pub fn run(app: Arc<App>, host: isize, scenes: Sender<Scene>) {
    chats(&app);
    let (x, y) = (-6000, -6000);
    let class = wide("STATIC");
    let discord = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class.as_ptr(),
            class.as_ptr(),
            WS_POPUP | WS_VISIBLE,
            x,
            y,
            1096,
            800,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    };
    let scene = Scene {
        discord: discord as isize,
        window: Rect::new(x, y, 1096, 800),
        scale: 100,
        button: Some(Rect::new(x + 863, y + 12, 24, 24)),
        dms: Some(Rect::new(x + 80, y + 200, 227, 560)),
        theme: Some((0x121214, 0x1a1a2e)),
        channel: Some(300),
        ..Default::default()
    };
    info!("overlay demo: DM list expected at {:?}", scene.dms);
    let _ = scenes.send(scene);
    unsafe { PostMessageW(host as HWND, WM_SCENE, 0, 0) };
    let started = std::time::Instant::now();
    let mut moved = false;
    while !app.quit.load(Ordering::Relaxed) {
        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                DispatchMessageW(&msg);
            }
            if !moved && started.elapsed() > Duration::from_secs(8) {
                moved = true;
                let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
                SetWindowPos(discord, std::ptr::null_mut(), x + 40, y + 30, 0, 0, flags);
                info!("overlay demo: Discord's stand-in moved by 40, 30");
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
