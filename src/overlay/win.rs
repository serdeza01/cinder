//! The layer over Discord on Windows.
//!
//! - A reading thread finds Phoenix's window and reads its interface through
//!   UI Automation (as a screen reader would): the top bar, the messages on
//!   screen. UI Automation is never used from the thread that owns windows.
//! - The window thread shows cinder's windows over Phoenix's: a button in the
//!   top bar, a tag on the messages cinder kept versions of, a panel and the
//!   DM list with your groups (WebView2, pages served by cinder). They are
//!   owned by Phoenix's window: they stay just above it, and hide with it.
//!
//! Nothing here touches Phoenix itself: its process, memory and drawing stay
//! as they are.

use std::cell::RefCell;
use std::num::NonZeroIsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

use tracing::{info, warn};
use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DWMWCP_ROUNDSMALL,
};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW,
    EndPaint, FillRect, GetDC, GetPixel, InvalidateRect, ReleaseDC, SelectObject, SetBkMode, SetTextColor,
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, DT_CENTER,
    DT_SINGLELINE, DT_VCENTER, HFONT, PAINTSTRUCT, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows_sys::Win32::UI::HiDpi::{
    GetDpiForWindow, SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_LBUTTON,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, EnumWindows, GetClassNameW, GetClientRect, GetForegroundWindow,
    GetMessageW, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible, LoadCursorW, PostMessageW,
    RegisterClassExW, SetCursor, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    TranslateMessage, UpdateLayeredWindow, WindowFromPoint, CHILDID_SELF, EVENT_OBJECT_LOCATIONCHANGE, GWLP_HWNDPARENT,
    HWND_MESSAGE, IDC_ARROW, IDC_HAND, MA_NOACTIVATE, MSG, OBJID_WINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA, WA_INACTIVE, WHEEL_DELTA,
    WINEVENT_OUTOFCONTEXT, WM_ACTIVATE, WM_APP, WM_CLOSE, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_PAINT, WM_SETCURSOR, WM_TIMER, WNDCLASSEXW, WS_CLIPCHILDREN, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_POPUP,
};

use super::layout::{self, Rect};
use crate::config::ReleaseChannel;
use crate::state::App;

/// The mouse left a window (asked with `TrackMouseEvent`).
const WM_MOUSELEAVE: u32 = 0x02A3;
/// A new scene from the reading thread.
pub(super) const WM_SCENE: u32 = WM_APP + 1;
/// A message from the panel's page: wparam 1 close, 2 settings page, 3 height (lparam, CSS pixels).
const WM_PAGE: u32 = WM_APP + 2;
const WM_BUTTON_CLICK: u32 = WM_APP + 3;
/// lparam: the tag window.
const WM_TAG_CLICK: u32 = WM_APP + 4;
const WM_PANEL_LOST: u32 = WM_APP + 5;
/// wparam: 1 the mouse is over the button, 0 it left.
const WM_BUTTON_HOVER: u32 = WM_APP + 6;
/// The DM list has to be made or shown.
const WM_DMS: u32 = WM_APP + 7;
/// A message from the DM list's page: wparam is one of the `DMS_` codes.
const WM_DMS_PAGE: u32 = WM_APP + 8;
/// The page shows the chats: it can be seen.
const DMS_READY: usize = 1;
/// The page needs the keyboard (a name to type), or no longer does.
const DMS_FOCUS: usize = 2;
const DMS_BLUR: usize = 3;
/// Discord's own list, until the DMs are left.
const DMS_NATIVE: usize = 4;
/// Discord's own "new message".
const DMS_NEW_CHAT: usize = 5;
/// Scrolled up past the top: Discord's own links (Friends…) come back.
const DMS_UP: usize = 6;

/// Asks the reading thread to press Discord's "new message" button.
static NEW_CHAT: AtomicBool = AtomicBool::new(false);

/// The timer that checks whether cinder is quitting.
const QUIT_TIMER: usize = 1;
/// The timer that applies a scene that arrived while busy.
const RETRY_TIMER: usize = 2;

/// What to show, as read from Phoenix.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Scene {
    /// Phoenix's window, or 0 when it is not on screen (minimized, closed…).
    pub discord: isize,
    pub window: Rect,
    /// Its scale, in percent (100 at 96 DPI).
    pub scale: u32,
    pub button: Option<Rect>,
    pub tags: Vec<Tag>,
    /// Where cinder's DM list goes, when Discord shows its own.
    pub dms: Option<Rect>,
    /// The colours behind Discord's list, at its top and bottom (0xRRGGBB).
    pub theme: Option<(u32, u32)>,
    /// The chat on screen.
    pub channel: Option<u64>,
}

impl Scene {
    /// The scene once Discord's window moved.
    fn moved(mut self, dx: i32, dy: i32) -> Scene {
        self.window = self.window.moved(dx, dy);
        self.button = self.button.map(|r| r.moved(dx, dy));
        self.dms = self.dms.map(|r| r.moved(dx, dy));
        for tag in &mut self.tags {
            tag.rect = tag.rect.moved(dx, dy);
        }
        self
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Tag {
    message: u64,
    rect: Rect,
    text: String,
}

pub(super) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Starts the layer: its window thread, which starts the reading thread.
pub fn start(app: Arc<App>) {
    // Debug builds: `CINDER_OVERLAY_DRY=1` only reads and logs what would be
    // shown (no window), to test against a Discord in use.
    #[cfg(debug_assertions)]
    if std::env::var_os("CINDER_OVERLAY_DRY").is_some() {
        let (tx, rx) = channel::<Scene>();
        std::thread::spawn(move || {
            for scene in rx {
                info!(
                    "overlay (dry run): window {:?} scale {}% button {:?} dms {:?} theme {:06x?} tags {:?}",
                    scene.window,
                    scene.scale,
                    scene.button,
                    scene.dms,
                    scene.theme,
                    scene.tags.iter().map(|t| (t.rect, t.text.clone())).collect::<Vec<_>>()
                );
            }
        });
        std::thread::spawn(move || reading_thread(app, 0, tx));
        return;
    }
    let spawned = std::thread::Builder::new().name("cinder-overlay".into()).spawn(move || {
        if let Err(e) = window_thread(app) {
            warn!("layer over Discord: {e:#}");
        }
    });
    if let Err(e) = spawned {
        warn!("layer over Discord: cannot start: {e}");
    }
}

// ---- Reading Phoenix's interface ----

mod read {
    use windows::core::Result;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Accessibility::{
        CUIAutomation8, IUIAutomation, IUIAutomationCacheRequest, IUIAutomationCondition, IUIAutomationElement,
        IUIAutomationInvokePattern, TreeScope_Children, TreeScope_Descendants, TreeScope_Subtree,
        UIA_AutomationIdPropertyId, UIA_BoundingRectanglePropertyId, UIA_ControlTypePropertyId,
        UIA_DocumentControlTypeId, UIA_GroupControlTypeId, UIA_InvokePatternId, UIA_TextControlTypeId,
    };

    use super::super::layout::{self, OnScreen, Rect};

    pub struct Reader {
        uia: IUIAutomation,
        cache: IUIAutomationCacheRequest,
        all: IUIAutomationCondition,
        groups: IUIAutomationCondition,
        texts: IUIAutomationCondition,
        document: IUIAutomationCondition,
        /// An unknown column was already logged.
        logged: std::cell::Cell<bool>,
    }

    /// What one reading found.
    pub struct Found {
        pub window: Rect,
        /// The window's first-level elements: (control type, rectangle).
        pub items: Vec<(i32, Rect)>,
        /// Where messages are visible (the conversation).
        pub viewport: Option<Rect>,
        /// The messages on screen, with their element (to read their author line).
        pub messages: Vec<(OnScreen, IUIAutomationElement)>,
        /// The chat or channel they are in.
        pub channel: Option<u64>,
        /// Discord's DM list, when it is shown.
        pub dms: Option<Rect>,
    }

    fn rect(r: windows::Win32::Foundation::RECT) -> Rect {
        Rect { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
    }

    impl Reader {
        pub fn new() -> Result<Self> {
            unsafe {
                // This thread only reads: a multithreaded apartment, as UI Automation advises.
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let uia: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
                let cache = uia.CreateCacheRequest()?;
                cache.AddProperty(UIA_AutomationIdPropertyId)?;
                cache.AddProperty(UIA_BoundingRectanglePropertyId)?;
                cache.AddProperty(UIA_ControlTypePropertyId)?;
                // Every element, as Phoenix gives them (not only the "control" view).
                cache.SetTreeFilter(&uia.RawViewCondition()?)?;
                let kind = |id: i32| uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(id));
                Ok(Reader {
                    all: uia.CreateTrueCondition()?,
                    groups: kind(UIA_GroupControlTypeId.0)?,
                    texts: kind(UIA_TextControlTypeId.0)?,
                    document: kind(UIA_DocumentControlTypeId.0)?,
                    cache,
                    uia,
                    logged: std::cell::Cell::new(false),
                })
            }
        }

        /// Reads Phoenix's window: a few calls, each bringing back only ids,
        /// types and rectangles.
        pub fn read(&self, hwnd: isize, want_dms: bool, scale: u32, new_chat: &mut bool) -> Result<Found> {
            unsafe {
                let root = self.uia.ElementFromHandleBuildCache(HWND(hwnd as _), &self.cache)?;
                let window = rect(root.CachedBoundingRectangle()?);
                let mut found =
                    Found { window, items: Vec::new(), viewport: None, messages: Vec::new(), channel: None, dms: None };
                let children = root.FindAllBuildCache(TreeScope_Children, &self.all, &self.cache)?;
                // The window's buttons, and the area holding everything else
                // (the largest child).
                let mut pane = None;
                let mut largest = 0i64;
                for i in 0..children.Length()? {
                    let e = children.GetElement(i)?;
                    let r = rect(e.CachedBoundingRectangle()?);
                    found.items.push((e.CachedControlType()?.0, r));
                    let area = r.width() as i64 * r.height() as i64;
                    if area > largest {
                        largest = area;
                        pane = Some(e);
                    }
                }
                // Phoenix fills its tree a moment after the first question.
                let Some(pane) = pane else { return Ok(found) };
                let top = pane.FindAllBuildCache(TreeScope_Children, &self.all, &self.cache)?;
                let mut areas = Vec::new();
                for i in 0..top.Length()? {
                    let e = top.GetElement(i)?;
                    areas.push((e.CachedControlType()?.0, rect(e.CachedBoundingRectangle()?)));
                }
                if want_dms {
                    if let Some(i) = layout::sidebar(&areas) {
                        let over: Vec<Rect> = areas.iter().skip(i + 1).map(|(_, r)| *r).collect();
                        found.dms = self.dm_list(&top.GetElement(i as i32)?, &over, scale, new_chat);
                    }
                }
                found.items.extend(areas);
                let Ok(document) = pane.FindFirstBuildCache(TreeScope_Descendants, &self.document, &self.cache) else {
                    return Ok(found);
                };
                found.viewport = Some(rect(document.CachedBoundingRectangle()?));
                let groups = document.FindAllBuildCache(TreeScope_Descendants, &self.groups, &self.cache)?;
                let mut wholes = Vec::new();
                let mut contents = std::collections::HashMap::new();
                for i in 0..groups.Length()? {
                    let e = groups.GetElement(i)?;
                    let id = e.CachedAutomationId()?.to_string();
                    if let Some((channel, message)) = layout::chat_message(&id) {
                        found.channel = Some(channel);
                        wholes.push((message, rect(e.CachedBoundingRectangle()?), e));
                    } else if let Some(message) = layout::message_id(&id) {
                        contents.insert(message, rect(e.CachedBoundingRectangle()?));
                    }
                }
                for (id, group, element) in wholes {
                    if let Some(content) = contents.get(&id) {
                        found.messages.push((OnScreen { id, group, content: *content }, element));
                    }
                }
                Ok(found)
            }
        }

        /// Where Discord's DM list is in the column beside the servers. `over`:
        /// what Phoenix draws after that column (a window over everything hides it).
        /// With `new_chat`, Discord's own "new message" button (under cinder's
        /// list) is pressed too.
        fn dm_list(
            &self,
            sidebar: &IUIAutomationElement,
            over: &[Rect],
            scale: u32,
            new_chat: &mut bool,
        ) -> Option<Rect> {
            unsafe {
                let all = sidebar.FindAllBuildCache(TreeScope_Subtree, &self.all, &self.cache).ok()?;
                let mut elements = Vec::new();
                let mut items: Vec<(String, i32, Rect)> = Vec::new();
                for i in 0..all.Length().ok()? {
                    let Ok(e) = all.GetElement(i) else { continue };
                    let (Ok(id), Ok(kind), Ok(r)) =
                        (e.CachedAutomationId(), e.CachedControlType(), e.CachedBoundingRectangle())
                    else {
                        continue;
                    };
                    items.push((id.to_string(), kind.0, rect(r)));
                    elements.push(e);
                }
                let spot = layout::dm_list(&items, over, scale);
                if spot.is_none() && !self.logged.get() {
                    if let Some(column) = layout::unknown_column(&items) {
                        self.logged.set(true);
                        tracing::info!("layer over Discord: no DM list known in this column: {column}");
                    }
                }
                if spot.is_some() && std::mem::take(new_chat) {
                    let pressed = layout::new_chat_button(&items).map(|i| {
                        elements[i].GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)?.Invoke()
                    });
                    if !matches!(pressed, Some(Ok(()))) {
                        tracing::warn!("layer over Discord: Discord's new message button was not found");
                    }
                }
                spot
            }
        }

        /// The rectangles of a message's texts (to find the time on its author line).
        pub fn texts_of(&self, message: &IUIAutomationElement) -> Vec<Rect> {
            unsafe {
                let Ok(list) = message.FindAllBuildCache(TreeScope_Descendants, &self.texts, &self.cache) else {
                    return Vec::new();
                };
                (0..list.Length().unwrap_or(0))
                    .filter_map(|i| list.GetElement(i).ok())
                    .filter_map(|e| e.CachedBoundingRectangle().ok())
                    .map(rect)
                    .collect()
            }
        }
    }
}

/// Phoenix's executable for this cinder's Discord version (debug builds:
/// `CINDER_OVERLAY_EXE` names another one, to test from another instance).
fn exe_name(channel: ReleaseChannel) -> &'static str {
    #[cfg(debug_assertions)]
    if let Ok(exe) = std::env::var("CINDER_OVERLAY_EXE") {
        return Box::leak(exe.into_boxed_str());
    }
    match channel {
        ReleaseChannel::Stable => "Discord.exe",
        ReleaseChannel::Ptb => "DiscordPTB.exe",
        ReleaseChannel::Canary => "DiscordCanary.exe",
    }
}

/// The executable file name of the process that owns a window.
fn window_exe(hwnd: HWND) -> Option<String> {
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len);
        CloseHandle(process);
        if ok == 0 {
            return None;
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        path.rsplit('\\').next().map(str::to_string)
    }
}

/// Phoenix's main window: the largest visible window of class `Zed::Window`
/// (Phoenix's toolkit) of this Discord's executable.
fn find_discord(exe: &str) -> Option<HWND> {
    struct Search<'a> {
        exe: &'a str,
        best: HWND,
        area: i64,
    }
    unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> i32 {
        let search = &mut *(lparam as *mut Search);
        if IsWindowVisible(hwnd) == 0 {
            return 1;
        }
        let mut class = [0u16; 64];
        let n = GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32);
        if String::from_utf16_lossy(&class[..n.max(0) as usize]) != "Zed::Window" {
            return 1;
        }
        if !window_exe(hwnd).is_some_and(|e| e.eq_ignore_ascii_case(search.exe)) {
            return 1;
        }
        let mut r: RECT = std::mem::zeroed();
        GetWindowRect(hwnd, &mut r);
        let area = (r.right - r.left) as i64 * (r.bottom - r.top) as i64;
        if area > search.area {
            search.area = area;
            search.best = hwnd;
        }
        1
    }
    let mut search = Search { exe, best: std::ptr::null_mut(), area: 0 };
    unsafe { EnumWindows(Some(each), &mut search as *mut Search as LPARAM) };
    (!search.best.is_null()).then_some(search.best)
}

/// Does this window belong to cinder (its panel has the focus)?
fn is_ours(hwnd: HWND) -> bool {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    pid == unsafe { GetCurrentProcessId() }
}

/// The reading thread: reads Phoenix's window several times a second while
/// it is in front (less otherwise), and sends what changed.
fn reading_thread(app: Arc<App>, host: isize, scenes: Sender<Scene>) {
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let reader = match read::Reader::new() {
        Ok(r) => r,
        Err(e) => {
            warn!("layer over Discord: UI Automation is not available: {e}");
            return;
        }
    };
    let exe = exe_name(app.cfg().launcher.channel);
    let mut sent = Scene::default();
    let mut last_tags: Vec<Tag> = Vec::new();
    let mut times: std::collections::HashMap<(u64, Rect), Option<Rect>> = std::collections::HashMap::new();
    let mut failed = false;
    let mut theme = Theme::default();
    let mut mouse = Mouse::default();
    loop {
        if app.quit.load(Ordering::Relaxed) {
            return;
        }
        let cfg = app.cfg();
        let mut scene = Scene::default();
        let mut in_front = false;
        let want_dms = cfg.overlay.dm_groups && !app.safe.is_active();
        let wanted = cfg.overlay.enabled || cfg.overlay.history_tags || want_dms;
        if let Some(hwnd) = wanted.then(|| find_discord(exe)).flatten() {
            let shown = unsafe { IsWindowVisible(hwnd) != 0 && IsIconic(hwnd) == 0 };
            let front = unsafe { GetForegroundWindow() };
            in_front = front == hwnd || is_ours(front);
            if shown {
                let scale = unsafe { GetDpiForWindow(hwnd) }.max(96) * 100 / 96;
                let mut new_chat = NEW_CHAT.swap(false, Ordering::Relaxed);
                #[cfg(debug_assertions)]
                let started = std::time::Instant::now();
                match reader.read(hwnd as isize, want_dms, scale, &mut new_chat) {
                    Ok(found) => {
                        failed = false;
                        #[cfg(debug_assertions)]
                        if std::env::var_os("CINDER_OVERLAY_DRY").is_some() {
                            info!(
                                "overlay (dry run): read in {} ms: {} top elements, {} messages, viewport {:?}",
                                started.elapsed().as_millis(),
                                found.items.len(),
                                found.messages.len(),
                                found.viewport
                            );
                        }
                        scene = Scene {
                            discord: hwnd as isize,
                            window: found.window,
                            scale,
                            button: None,
                            tags: Vec::new(),
                            dms: found.dms,
                            theme: found.dms.and_then(|dms| theme.behind(hwnd, dms, scale)),
                            channel: found.channel.filter(|_| found.dms.is_some()),
                        };
                        if cfg.overlay.enabled {
                            scene.button = layout::button_spot(found.window, &found.items);
                        }
                        if cfg.overlay.history_tags {
                            scene.tags = tags(&app, &reader, &found, scale, &mut times);
                        }
                    }
                    Err(e) if !failed => {
                        failed = true;
                        warn!("layer over Discord: cannot read Phoenix's window: {e}");
                    }
                    Err(_) => {}
                }
            }
        }
        // Tags only once they stay still: not while the messages scroll.
        let now = std::mem::take(&mut scene.tags);
        scene.tags = if now == last_tags { now.clone() } else { Vec::new() };
        last_tags = now;
        if times.len() > 500 {
            times.clear();
        }
        mouse.still = if scene == sent { mouse.still.saturating_add(1) } else { 0 };
        if scene != sent {
            sent = scene.clone();
            if scenes.send(scene).is_err() {
                return;
            }
            unsafe { PostMessageW(host as HWND, WM_SCENE, 0, 0) };
        }
        mouse.wait(in_front);
    }
}

/// When to read again: several times a second (less when nothing moves), and
/// right after a click in Discord (that is when its interface changes).
#[derive(Default)]
struct Mouse {
    down: bool,
    /// Readings left at a quick pace.
    quick: u32,
    /// Readings in a row that changed nothing.
    still: u32,
}

impl Mouse {
    fn wait(&mut self, in_front: bool) {
        const STEP: Duration = Duration::from_millis(15);
        let pause = Duration::from_millis(match (in_front, self.quick) {
            (false, _) => 400,
            (true, 0) if self.still > 15 => 250,
            (true, 0) => 120,
            (true, _) => 30,
        });
        // Debug builds: the pace of a Discord in front, to measure its cost.
        #[cfg(debug_assertions)]
        let pause = match std::env::var_os("CINDER_OVERLAY_PACE") {
            Some(ms) => Duration::from_millis(ms.to_str().and_then(|ms| ms.parse().ok()).unwrap_or(250)),
            None => pause,
        };
        self.quick = self.quick.saturating_sub(1);
        let started = std::time::Instant::now();
        while started.elapsed() < pause {
            std::thread::sleep(STEP);
            // Only whether the left button is down, while Discord is in front.
            let down = in_front && unsafe { GetAsyncKeyState(VK_LBUTTON as i32) } < 0;
            let clicked = self.down && !down;
            self.down = down;
            if clicked {
                self.quick = 8;
                return;
            }
        }
    }
}

/// The colours of Discord's theme behind its DM list, read on screen where
/// cinder's list does not cover it.
#[derive(Default)]
struct Theme {
    at: Option<Rect>,
    colors: Option<(u32, u32)>,
    read: Option<std::time::Instant>,
}

impl Theme {
    fn behind(&mut self, discord: HWND, dms: Rect, scale: u32) -> Option<(u32, u32)> {
        let due = self.read.is_none_or(|t| t.elapsed() > Duration::from_secs(2));
        if self.at != Some(dms) || due {
            // The margin above the list, and the strip left free on its right.
            let gap = (scale as i32 / 50).max(1);
            let top = color_at(discord, dms.left + gap, dms.top - gap);
            let bottom = color_at(discord, dms.right + gap / 2, dms.bottom - 2 * gap);
            if let (Some(top), Some(bottom)) = (top, bottom) {
                self.colors = Some((top, bottom));
                self.at = Some(dms);
                self.read = Some(std::time::Instant::now());
            }
        }
        self.colors
    }
}

/// The colour on screen at a point of Discord's window (0xRRGGBB), or none
/// when another window is there.
fn color_at(discord: HWND, x: i32, y: i32) -> Option<u32> {
    unsafe {
        if WindowFromPoint(POINT { x, y }) != discord {
            return None;
        }
        let screen = GetDC(std::ptr::null_mut());
        let color = GetPixel(screen, x, y);
        ReleaseDC(std::ptr::null_mut(), screen);
        // CLR_INVALID, else 0x00BBGGRR.
        (color != 0xffff_ffff).then_some((color & 0xff) << 16 | (color & 0xff00) | (color >> 16) & 0xff)
    }
}

/// The tags of the messages on screen that cinder kept versions of.
fn tags(
    app: &App,
    reader: &read::Reader,
    found: &read::Found,
    scale: u32,
    times: &mut std::collections::HashMap<(u64, Rect), Option<Rect>>,
) -> Vec<Tag> {
    let Some(viewport) = found.viewport else { return Vec::new() };
    let ids: Vec<u64> = found.messages.iter().map(|(m, _)| m.id).collect();
    #[allow(unused_mut)]
    let mut kept = app.store.kept_among(&ids).unwrap_or_default();
    // Debug builds: `CINDER_OVERLAY_ALL_TAGS=1` tags every message (to test placement).
    #[cfg(debug_assertions)]
    if std::env::var_os("CINDER_OVERLAY_ALL_TAGS").is_some() {
        kept = ids.iter().map(|id| (*id, (false, 1))).collect();
    }
    let height = (18 * scale / 100) as i32;
    let mut out = Vec::new();
    for (message, element) in &found.messages {
        let Some(&(deleted, versions)) = kept.get(&message.id) else { continue };
        let text = layout::tag_text(deleted, versions);
        let width = ((text.chars().count() as u32 * 8 + 14) * scale / 100) as i32;
        let time = if message.has_header() {
            *times
                .entry((message.id, message.group))
                .or_insert_with(|| layout::header_time(message, &reader.texts_of(element)))
        } else {
            None
        };
        if let Some(rect) = layout::tag_spot(message, time, width, height, viewport) {
            out.push(Tag { message: message.id, rect, text });
        }
    }
    out
}

// ---- cinder's windows ----

/// What the panel shows.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Shows {
    Panel,
    Message(u64),
}

struct Ui {
    app: Arc<App>,
    scenes: Receiver<Scene>,
    host: HWND,
    button: HWND,
    panel: HWND,
    /// Tag windows, with what each shows (None: hidden).
    tags: Vec<(HWND, Option<Tag>)>,
    scene: Scene,
    hover: bool,
    /// The button as last drawn: (rectangle, highlighted).
    drawn: Option<(Rect, bool)>,
    shows: Option<Shows>,
    owner: isize,
    webview: Option<wry::WebView>,
    /// Told when Discord's window moves.
    moves: HWINEVENTHOOK,
    dms: HWND,
    dms_page: Option<wry::WebView>,
    /// The page is being made (this runs other window messages).
    dms_making: bool,
    /// The page shows the chats.
    dms_ready: bool,
    /// Where the list is shown.
    dms_at: Option<Rect>,
    /// Discord's own list was asked for, until the DMs are left.
    dms_native: bool,
    /// What the page was last told: theme, chat on screen.
    dms_told: (Option<(u32, u32)>, Option<u64>),
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

/// The panel's WebView2 wants a window handle.
struct Parent(isize);

impl wry::raw_window_handle::HasWindowHandle for Parent {
    fn window_handle(&self) -> Result<wry::raw_window_handle::WindowHandle<'_>, wry::raw_window_handle::HandleError> {
        let handle = wry::raw_window_handle::Win32WindowHandle::new(
            NonZeroIsize::new(self.0).ok_or(wry::raw_window_handle::HandleError::Unavailable)?,
        );
        Ok(unsafe {
            wry::raw_window_handle::WindowHandle::borrow_raw(wry::raw_window_handle::RawWindowHandle::Win32(handle))
        })
    }
}

fn class(name: &str, proc_: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT, hand: bool) -> Vec<u16> {
    let name = wide(name);
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(proc_),
            hInstance: GetModuleHandleW(std::ptr::null()),
            hCursor: LoadCursorW(std::ptr::null_mut(), if hand { IDC_HAND } else { IDC_ARROW }),
            lpszClassName: name.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassExW(&wc);
    }
    name
}

fn window_thread(app: Arc<App>) -> anyhow::Result<()> {
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        // The panel's WebView2 needs OLE on its thread.
        let _ = windows::Win32::System::Ole::OleInitialize(None);
    }
    let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
    let host_class = class("cinder-overlay-host", host_proc, false);
    let button_class = class("cinder-overlay-button", button_proc, true);
    // Tag windows are made when needed, with this class.
    let _tag_class = class("cinder-overlay-tag", tag_proc, true);
    let panel_class = class("cinder-overlay-panel", panel_proc, false);
    let dms_class = class("cinder-overlay-dms", dms_proc, false);
    let title = wide("cinder");
    let (host, button, panel, dms) = unsafe {
        let host = CreateWindowExW(
            0,
            host_class.as_ptr(),
            title.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        );
        let button = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            button_class.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            0,
            0,
            1,
            1,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        );
        let panel = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            panel_class.as_ptr(),
            title.as_ptr(),
            WS_POPUP | WS_CLIPCHILDREN,
            0,
            0,
            360,
            520,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        );
        round_corners(panel, false);
        let border: u32 = 0x003a3a3a;
        DwmSetWindowAttribute(panel, DWMWA_BORDER_COLOR as u32, &border as *const u32 as _, 4);
        let dms = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            dms_class.as_ptr(),
            title.as_ptr(),
            WS_POPUP | WS_CLIPCHILDREN,
            0,
            0,
            220,
            600,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        );
        (host, button, panel, dms)
    };
    if host.is_null() || button.is_null() || panel.is_null() || dms.is_null() {
        anyhow::bail!("cannot create its windows");
    }
    let (tx, rx) = channel();
    let reading_app = app.clone();
    let host_id = host as isize;
    std::thread::Builder::new().name("cinder-overlay-read".into()).spawn(move || {
        #[cfg(debug_assertions)]
        if std::env::var_os("CINDER_OVERLAY_DEMO").is_some() {
            return super::demo::run(reading_app, host_id, tx);
        }
        reading_thread(reading_app, host_id, tx)
    })?;
    UI.with(|ui| {
        *ui.borrow_mut() = Some(Ui {
            app: app.clone(),
            scenes: rx,
            host,
            button,
            panel,
            tags: Vec::new(),
            scene: Scene::default(),
            hover: false,
            drawn: None,
            shows: None,
            owner: 0,
            webview: None,
            moves: std::ptr::null_mut(),
            dms,
            dms_page: None,
            dms_making: false,
            dms_ready: false,
            dms_at: None,
            dms_native: false,
            dms_told: (None, None),
        })
    });
    unsafe { SetTimer(host, QUIT_TIMER, 500, None) };
    info!("layer over Discord started");
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    loop {
        let r = unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) };
        if r <= 0 || app.quit.load(Ordering::Relaxed) {
            return Ok(());
        }
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// Windows 11's rounded corners.
fn round_corners(hwnd: HWND, small: bool) {
    let pref = if small { DWMWCP_ROUNDSMALL } else { DWMWCP_ROUND };
    unsafe { DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE as u32, &pref as *const i32 as _, 4) };
}

unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER if wparam == QUIT_TIMER => {
            let quitting =
                UI.with(|ui| ui.try_borrow().ok().and_then(|u| u.as_ref().map(|u| u.app.quit.load(Ordering::Relaxed))));
            if quitting == Some(true) {
                windows_sys::Win32::UI::WindowsAndMessaging::PostQuitMessage(0);
            }
            0
        }
        WM_SCENE | WM_TIMER => {
            if msg == WM_TIMER {
                windows_sys::Win32::UI::WindowsAndMessaging::KillTimer(hwnd, RETRY_TIMER);
            }
            if !with_ui(apply_scene) {
                SetTimer(hwnd, RETRY_TIMER, 50, None);
            }
            0
        }
        WM_BUTTON_HOVER => {
            with_ui(|ui| {
                ui.hover = wparam == 1;
                draw_button(ui);
            });
            0
        }
        WM_BUTTON_CLICK => {
            let open = with_ui_value(|ui| ui.shows == Some(Shows::Panel)).unwrap_or(false);
            if open {
                with_ui(hide_panel);
            } else {
                show_panel(Shows::Panel);
            }
            0
        }
        WM_TAG_CLICK => {
            let message = with_ui_value(|ui| {
                ui.tags.iter().find(|(h, _)| *h as isize == lparam).and_then(|(_, t)| t.as_ref().map(|t| t.message))
            })
            .flatten();
            if let Some(message) = message {
                show_panel(Shows::Message(message));
            }
            0
        }
        WM_PANEL_LOST => {
            with_ui(hide_panel);
            0
        }
        WM_PAGE => {
            match wparam {
                1 => {
                    with_ui(hide_panel);
                }
                2 => {
                    with_ui(|ui| {
                        crate::settings::web::open_page(&ui.app);
                        hide_panel(ui);
                    });
                }
                3 => {
                    with_ui(|ui| resize_panel(ui, lparam as i32));
                }
                _ => {}
            }
            0
        }
        WM_DMS => {
            make_dms();
            0
        }
        WM_DMS_PAGE => {
            on_dms_page(wparam);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Runs `f` with the window thread's state, unless it is already in use
/// (a window message sent while it works). Returns whether it ran.
fn with_ui(f: impl FnOnce(&mut Ui)) -> bool {
    UI.with(|ui| match ui.try_borrow_mut() {
        Ok(mut guard) => match guard.as_mut() {
            Some(ui) => {
                f(ui);
                true
            }
            None => false,
        },
        Err(_) => false,
    })
}

fn with_ui_value<T>(f: impl FnOnce(&Ui) -> T) -> Option<T> {
    UI.with(|ui| ui.try_borrow().ok().and_then(|guard| guard.as_ref().map(f)))
}

/// Shows the latest scene from the reading thread.
fn apply_scene(ui: &mut Ui) {
    let Some(mut scene) = ui.scenes.try_iter().last() else { return };
    // The window may have moved since it was read.
    if let Some(now) = window_rect(scene.discord).filter(|now| now.same_size(&scene.window)) {
        let (dx, dy) = (now.left - scene.window.left, now.top - scene.window.top);
        scene = scene.moved(dx, dy);
    }
    if scene.discord != ui.owner {
        follow_moves(ui, scene.discord);
        // Owned by Phoenix's window: just above it, hidden with it.
        let mut windows = vec![ui.dms, ui.button, ui.panel];
        windows.extend(ui.tags.iter().map(|(h, _)| *h));
        for hwnd in windows {
            unsafe { SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, scene.discord) };
        }
        ui.owner = scene.discord;
    }
    ui.scene = scene;
    place_dms(ui);
    draw_button(ui);
    place_tags(ui);
    if ui.scene.discord == 0 {
        hide_panel(ui);
    }
}

fn window_rect(hwnd: isize) -> Option<Rect> {
    if hwnd == 0 {
        return None;
    }
    let mut r: RECT = unsafe { std::mem::zeroed() };
    (unsafe { GetWindowRect(hwnd as HWND, &mut r) } != 0).then_some(Rect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    })
}

/// Asks Windows to tell when Discord's window moves, so that cinder's windows
/// move with it at once instead of at the next reading.
fn follow_moves(ui: &mut Ui, discord: isize) {
    unsafe {
        if !ui.moves.is_null() {
            UnhookWinEvent(ui.moves);
            ui.moves = std::ptr::null_mut();
        }
        if discord != 0 {
            let mut pid = 0u32;
            let thread = GetWindowThreadProcessId(discord as HWND, &mut pid);
            let event = EVENT_OBJECT_LOCATIONCHANGE;
            ui.moves =
                SetWinEventHook(event, event, std::ptr::null_mut(), Some(moved), pid, thread, WINEVENT_OUTOFCONTEXT);
        }
    }
}

unsafe extern "system" fn moved(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    object: i32,
    child: i32,
    _thread: u32,
    _time: u32,
) {
    if object != OBJID_WINDOW || child != CHILDID_SELF as i32 {
        return;
    }
    with_ui(|ui| {
        if hwnd as isize != ui.scene.discord {
            return;
        }
        let Some(now) = window_rect(ui.scene.discord).filter(|now| now.same_size(&ui.scene.window)) else { return };
        let (dx, dy) = (now.left - ui.scene.window.left, now.top - ui.scene.window.top);
        if (dx, dy) == (0, 0) {
            return;
        }
        ui.scene = std::mem::take(&mut ui.scene).moved(dx, dy);
        place_dms(ui);
        draw_button(ui);
        place_tags(ui);
        if ui.shows.is_some() {
            if let Some(panel) = window_rect(ui.panel as isize) {
                move_to(ui.panel, panel.left + dx, panel.top + dy);
            }
        }
    });
}

fn move_to(hwnd: HWND, x: i32, y: i32) {
    unsafe { SetWindowPos(hwnd, std::ptr::null_mut(), x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) };
}

// ---- The DM list ----

/// Shows cinder's DM list over Discord's, or hides it.
fn place_dms(ui: &mut Ui) {
    let spot = ui.scene.dms.filter(|_| ui.scene.discord != 0);
    if spot.is_none() {
        ui.dms_native = false;
    }
    let Some(rect) = spot.filter(|_| !ui.dms_native) else {
        if ui.dms_at.take().is_some() {
            unsafe { ShowWindow(ui.dms, SW_HIDE) };
            tell_dms(ui, "cinder.visible(false)");
        }
        return;
    };
    if ui.dms_page.is_none() {
        if !ui.dms_making {
            unsafe { PostMessageW(ui.host, WM_DMS, 0, 0) };
        }
        return;
    }
    // Discord's own list stays until cinder's has the chats.
    if !ui.dms_ready {
        return;
    }
    let told = (ui.scene.theme, ui.scene.channel);
    if let Some((top, bottom)) = told.0.filter(|_| told.0 != ui.dms_told.0) {
        tell_dms(ui, &format!("cinder.theme('#{top:06x}', '#{bottom:06x}')"));
    }
    if told.1 != ui.dms_told.1 {
        tell_dms(ui, &format!("cinder.active('{}')", told.1.map(|c| c.to_string()).unwrap_or_default()));
    }
    ui.dms_told = told;
    if ui.dms_at == Some(rect) {
        return;
    }
    if ui.dms_at.is_none() {
        tell_dms(ui, "cinder.visible(true)");
    }
    let resized = ui.dms_at.is_none_or(|at| !at.same_size(&rect));
    unsafe {
        SetWindowPos(
            ui.dms,
            std::ptr::null_mut(),
            rect.left,
            rect.top,
            rect.width(),
            rect.height(),
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )
    };
    if resized {
        if let Some(page) = &ui.dms_page {
            let _ = page.set_bounds(bounds(rect.width(), rect.height()));
        }
    }
    ui.dms_at = Some(rect);
}

fn tell_dms(ui: &Ui, script: &str) {
    if let Some(page) = ui.dms_page.as_ref().filter(|_| ui.dms_ready) {
        let _ = page.evaluate_script(script);
    }
}

/// Makes the DM list's page (without holding the state: this runs other
/// window messages).
fn make_dms() {
    let Some((hwnd, host, url, dir, rect, theme)) = with_ui_value(|ui| {
        let rect = ui.scene.dms.filter(|_| ui.dms_page.is_none() && !ui.dms_making)?;
        let url = format!(
            "http://127.0.0.1:{}{}overlay-dms?t={}",
            ui.app.cfg().proxy.port,
            crate::settings::web::PREFIX,
            ui.app.control_token
        );
        let dir = ui.app.paths.root.join("webview2");
        Some((ui.dms, ui.host as isize, url, dir, rect, ui.scene.theme))
    })
    .flatten() else {
        return;
    };
    with_ui(|ui| ui.dms_making = true);
    let back = theme.map(|(top, _)| top).unwrap_or(0x121214);
    // Kept for the life of cinder, like the panel's.
    let context: &'static mut wry::WebContext = Box::leak(Box::new(wry::WebContext::new(Some(dir))));
    let built = wry::WebViewBuilder::new_with_web_context(context)
        .with_url(&url)
        .with_background_color(((back >> 16) as u8, (back >> 8) as u8, back as u8, 255))
        .with_bounds(bounds(rect.width(), rect.height()))
        .with_ipc_handler(move |request| {
            let code = match request.body().as_str() {
                "ready" => DMS_READY,
                "focus" => DMS_FOCUS,
                "blur" => DMS_BLUR,
                "native" => DMS_NATIVE,
                "new-chat" => DMS_NEW_CHAT,
                "up" => DMS_UP,
                _ => return,
            };
            unsafe { PostMessageW(host as HWND, WM_DMS_PAGE, code, 0) };
        })
        .build_as_child(&Parent(hwnd as isize));
    with_ui(|ui| match built {
        Ok(page) => {
            ui.dms_making = false;
            ui.dms_page = Some(page);
        }
        // `dms_making` stays: it is not tried again at every reading.
        Err(e) => warn!("layer over Discord: the DM list cannot open (WebView2): {e}"),
    });
}

fn on_dms_page(code: usize) {
    match code {
        DMS_READY => {
            with_ui(|ui| {
                ui.dms_ready = true;
                ui.dms_told = (None, None);
                ui.dms_at = None;
                place_dms(ui);
                info!("layer over Discord: DM list shown");
            });
        }
        DMS_FOCUS => {
            let hwnd = with_ui_value(|ui| ui.dms).unwrap_or(std::ptr::null_mut());
            unsafe { SetForegroundWindow(hwnd) };
            with_ui(|ui| {
                if let Some(page) = &ui.dms_page {
                    let _ = page.focus();
                }
            });
        }
        // Only if the keyboard is still cinder's: you may have clicked elsewhere.
        DMS_BLUR => {
            let (ours, discord) = with_ui_value(|ui| (ui.dms, ui.scene.discord)).unwrap_or((std::ptr::null_mut(), 0));
            unsafe {
                if GetForegroundWindow() == ours && discord != 0 {
                    SetForegroundWindow(discord as HWND);
                }
            }
        }
        DMS_NATIVE => {
            with_ui(|ui| {
                ui.dms_native = true;
                place_dms(ui);
            });
        }
        DMS_NEW_CHAT => NEW_CHAT.store(true, Ordering::Relaxed),
        // Discord's list is under cinder's: it gets the wheel's turn instead.
        DMS_UP => {
            let Some((discord, at)) = with_ui_value(|ui| (ui.scene.discord, ui.dms_at)) else { return };
            let Some(at) = at.filter(|_| discord != 0) else { return };
            let (x, y) = (at.left + at.width() / 2, at.top + at.height() / 2);
            let point = (y as u16 as isize) << 16 | x as u16 as isize;
            unsafe { PostMessageW(discord as HWND, WM_MOUSEWHEEL, (WHEEL_DELTA as usize) << 16, point) };
        }
        _ => {}
    }
}

/// Clicks in the DM list leave the keyboard to Discord (see [`DMS_FOCUS`]).
unsafe extern "system" fn dms_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        WM_CLOSE => 0,
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn draw_button(ui: &mut Ui) {
    let Some(rect) = ui.scene.button.filter(|_| ui.scene.discord != 0) else {
        unsafe { ShowWindow(ui.button, SW_HIDE) };
        ui.drawn = None;
        return;
    };
    let lit = ui.hover || ui.shows == Some(Shows::Panel);
    if ui.drawn == Some((rect, lit)) {
        return;
    }
    let size = rect.width().max(8) as u32;
    let logo_size = size * 3 / 4;
    let pixels = layout::button_pixels(
        &crate::tray::logo_rgba(logo_size).unwrap_or_else(|_| vec![0; (logo_size * logo_size * 4) as usize]),
        logo_size,
        size,
        lit,
    );
    unsafe {
        let screen = GetDC(std::ptr::null_mut());
        let memory = CreateCompatibleDC(screen);
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size as i32,
            biHeight: -(size as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..std::mem::zeroed()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let bitmap = CreateDIBSection(memory, &info, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        if !bitmap.is_null() && !bits.is_null() {
            std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits as *mut u8, pixels.len());
            let old = SelectObject(memory, bitmap);
            let at = POINT { x: rect.left, y: rect.top };
            let extent = SIZE { cx: size as i32, cy: size as i32 };
            let origin = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            UpdateLayeredWindow(ui.button, screen, &at, &extent, memory, &origin, 0, &blend, ULW_ALPHA);
            SelectObject(memory, old);
            DeleteObject(bitmap);
        }
        DeleteDC(memory);
        ReleaseDC(std::ptr::null_mut(), screen);
        ShowWindow(ui.button, SW_SHOWNOACTIVATE);
    }
    ui.drawn = Some((rect, lit));
}

fn place_tags(ui: &mut Ui) {
    let wanted = if ui.scene.discord == 0 { Vec::new() } else { ui.scene.tags.clone() };
    while ui.tags.len() < wanted.len() {
        let class = wide("cinder-overlay-tag");
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class.as_ptr(),
                class.as_ptr(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()),
                std::ptr::null(),
            )
        };
        if hwnd.is_null() {
            break;
        }
        round_corners(hwnd, true);
        unsafe { SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, ui.owner) };
        ui.tags.push((hwnd, None));
    }
    for (i, (hwnd, shown)) in ui.tags.iter_mut().enumerate() {
        match wanted.get(i) {
            Some(tag) => {
                if shown.as_ref() != Some(tag) {
                    let r = tag.rect;
                    unsafe {
                        SetWindowPos(
                            *hwnd,
                            std::ptr::null_mut(),
                            r.left,
                            r.top,
                            r.width(),
                            r.height(),
                            SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                        );
                        InvalidateRect(*hwnd, std::ptr::null(), 1);
                    }
                    *shown = Some(tag.clone());
                }
            }
            None => {
                if shown.take().is_some() {
                    unsafe { ShowWindow(*hwnd, SW_HIDE) };
                }
            }
        }
    }
}

/// The address of the panel's page.
fn page_url(app: &App, shows: Shows) -> String {
    let view = match shows {
        Shows::Panel => "panel".to_string(),
        Shows::Message(id) => format!("message-{id}"),
    };
    format!(
        "http://127.0.0.1:{}{}overlay?t={}&view={view}",
        app.cfg().proxy.port,
        crate::settings::web::PREFIX,
        app.control_token
    )
}

/// Opens the panel under the button, or under a message's tag.
fn show_panel(shows: Shows) {
    // Where, and the page (without holding the state: creating the WebView
    // runs other window messages).
    let Some((panel, url, rect, needs_webview, data_dir)) = with_ui_value(|ui| {
        let scene = &ui.scene;
        if scene.discord == 0 {
            return None;
        }
        let s = scene.scale as i32;
        let (w, h) = match shows {
            Shows::Panel => (360 * s / 100, 520 * s / 100),
            Shows::Message(_) => (420 * s / 100, 360 * s / 100),
        };
        let gap = 6 * s / 100;
        let anchor = match shows {
            Shows::Panel => scene.button?,
            Shows::Message(id) => scene.tags.iter().find(|t| t.message == id)?.rect,
        };
        let win = scene.window;
        let mut x = match shows {
            Shows::Panel => anchor.right - w,
            Shows::Message(_) => anchor.left,
        };
        let mut y = anchor.bottom + gap;
        if y + h > win.bottom - gap {
            y = (anchor.top - gap - h).max(win.top + gap);
        }
        x = x.clamp(win.left + gap, (win.right - gap - w).max(win.left + gap));
        Some((
            ui.panel,
            page_url(&ui.app, shows),
            Rect::new(x, y, w, h),
            ui.webview.is_none(),
            ui.app.paths.root.join("webview2"),
        ))
    })
    .flatten() else {
        return;
    };
    if needs_webview {
        let host = with_ui_value(|ui| ui.host as isize).unwrap_or_default();
        // Kept for the life of cinder: the WebView needs it as long as it exists.
        let context: &'static mut wry::WebContext = Box::leak(Box::new(wry::WebContext::new(Some(data_dir))));
        let built = wry::WebViewBuilder::new_with_web_context(context)
            .with_url(&url)
            .with_background_color((30, 31, 34, 255))
            .with_bounds(bounds(rect.width(), rect.height()))
            .with_ipc_handler(move |request| {
                let body = request.body();
                let (code, value) = match body.as_str() {
                    "close" => (1, 0),
                    "settings" => (2, 0),
                    other => match other.strip_prefix("height:").and_then(|h| h.parse::<isize>().ok()) {
                        Some(h) => (3, h),
                        None => (0, 0),
                    },
                };
                if code != 0 {
                    unsafe { PostMessageW(host as HWND, WM_PAGE, code, value) };
                }
            })
            .build_as_child(&Parent(panel as isize));
        match built {
            Ok(webview) => {
                with_ui(|ui| ui.webview = Some(webview));
            }
            Err(e) => {
                warn!("layer over Discord: the panel cannot open (WebView2): {e}");
                return;
            }
        }
    } else {
        with_ui(|ui| {
            if let Some(webview) = &ui.webview {
                let _ = webview.load_url(&url);
            }
        });
    }
    with_ui(|ui| {
        ui.shows = Some(shows);
        unsafe {
            SetWindowPos(
                ui.panel,
                std::ptr::null_mut(),
                rect.left,
                rect.top,
                rect.width(),
                rect.height(),
                SWP_NOZORDER | SWP_SHOWWINDOW,
            );
            SetForegroundWindow(ui.panel);
        }
        if let Some(webview) = &ui.webview {
            let _ = webview.set_bounds(bounds(rect.width(), rect.height()));
            let _ = webview.focus();
        }
        draw_button(ui);
    });
}

fn bounds(width: i32, height: i32) -> wry::Rect {
    wry::Rect {
        position: wry::dpi::PhysicalPosition::new(0, 0).into(),
        size: wry::dpi::PhysicalSize::new(width.max(1) as u32, height.max(1) as u32).into(),
    }
}

fn hide_panel(ui: &mut Ui) {
    if ui.shows.take().is_some() {
        unsafe { ShowWindow(ui.panel, SW_HIDE) };
        draw_button(ui);
    }
}

/// The page told its height: the panel fits it (within the window).
fn resize_panel(ui: &mut Ui, css_height: i32) {
    if ui.shows.is_none() || css_height <= 0 {
        return;
    }
    let s = ui.scene.scale as i32;
    let mut r: RECT = unsafe { std::mem::zeroed() };
    unsafe { GetWindowRect(ui.panel, &mut r) };
    let max = (ui.scene.window.bottom - r.top - 8 * s / 100).max(120);
    let height = (css_height * s / 100).clamp(80, max);
    let width = r.right - r.left;
    unsafe {
        SetWindowPos(ui.panel, std::ptr::null_mut(), 0, 0, width, height, SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOMOVE)
    };
    if let Some(webview) = &ui.webview {
        let _ = webview.set_bounds(bounds(width, height));
    }
}

unsafe extern "system" fn button_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let host = || with_ui_value(|ui| ui.host).unwrap_or(std::ptr::null_mut());
    match msg {
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        WM_MOUSEMOVE => {
            let mut track = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            TrackMouseEvent(&mut track);
            PostMessageW(host(), WM_BUTTON_HOVER, 1, 0);
            0
        }
        WM_MOUSELEAVE => {
            PostMessageW(host(), WM_BUTTON_HOVER, 0, 0);
            0
        }
        WM_LBUTTONUP => {
            PostMessageW(host(), WM_BUTTON_CLICK, 0, 0);
            0
        }
        WM_SETCURSOR => {
            SetCursor(LoadCursorW(std::ptr::null_mut(), IDC_HAND));
            1
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn tag_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        WM_SETCURSOR => {
            SetCursor(LoadCursorW(std::ptr::null_mut(), IDC_HAND));
            1
        }
        WM_LBUTTONUP => {
            let host = with_ui_value(|ui| ui.host).unwrap_or(std::ptr::null_mut());
            PostMessageW(host, WM_TAG_CLICK, 0, hwnd as LPARAM);
            0
        }
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut r: RECT = std::mem::zeroed();
            GetClientRect(hwnd, &mut r);
            // An ember pill: cinder's colour, readable on Discord's dark theme.
            let background = CreateSolidBrush(rgb(0x5a, 0x2e, 0x22));
            FillRect(dc, &r, background);
            DeleteObject(background);
            let text_and_scale = with_ui_value(|ui| {
                let text =
                    ui.tags.iter().find(|(h, _)| *h == hwnd).and_then(|(_, t)| t.as_ref().map(|t| t.text.clone()));
                (text, ui.scene.scale)
            });
            if let Some((Some(text), scale)) = text_and_scale {
                let font = tag_font(scale);
                let old = SelectObject(dc, font);
                SetBkMode(dc, TRANSPARENT as i32);
                SetTextColor(dc, rgb(0xff, 0xc4, 0xa8));
                let mut wtext: Vec<u16> = text.encode_utf16().collect();
                DrawTextW(dc, wtext.as_mut_ptr(), wtext.len() as i32, &mut r, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                SelectObject(dc, old);
            }
            EndPaint(hwnd, &ps);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// A colour for GDI (0x00BBGGRR).
fn rgb(r: u8, g: u8, b: u8) -> u32 {
    r as u32 | (g as u32) << 8 | (b as u32) << 16
}

thread_local! {
    static FONT: RefCell<(u32, HFONT)> = const { RefCell::new((0, std::ptr::null_mut())) };
}

/// Segoe UI Symbol at the tag's size for this scale (made once per scale).
fn tag_font(scale: u32) -> HFONT {
    FONT.with(|f| {
        let mut f = f.borrow_mut();
        if f.0 != scale || f.1.is_null() {
            if !f.1.is_null() {
                unsafe { DeleteObject(f.1) };
            }
            let face = wide("Segoe UI Symbol");
            let height = -((12 * scale / 100) as i32);
            let font = unsafe { CreateFontW(height, 0, 0, 0, 600, 0, 0, 0, 0, 0, 0, 5, 0, face.as_ptr()) };
            *f = (scale, font);
        }
        f.1
    })
}

unsafe extern "system" fn panel_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_ACTIVATE if (wparam & 0xffff) as u32 == WA_INACTIVE => {
            // Clicked elsewhere: the panel closes, like Discord's own popups.
            let host = with_ui_value(|ui| ui.host).unwrap_or(std::ptr::null_mut());
            PostMessageW(host, WM_PANEL_LOST, 0, 0);
            0
        }
        WM_CLOSE => {
            ShowWindow(hwnd, SW_HIDE);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
