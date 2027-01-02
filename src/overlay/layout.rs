#![cfg_attr(not(windows), allow(dead_code))]

//! Where the layer's pieces go, from what Phoenix tells Windows' accessibility
//! about its window: no Windows call here, so that it is tested everywhere.
//!
//! Phoenix names the elements of its interface like a web page does: each
//! message on screen is a group `chat-messages-<channel>-<message>` holding a
//! group `message-content-<message>`, the message box is `chat-composer`, the
//! window buttons are `win-minimize`… Positions are in screen pixels.

/// A rectangle on screen, in pixels.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn new(left: i32, top: i32, width: i32, height: i32) -> Self {
        Rect { left, top, right: left + width, bottom: top + height }
    }

    pub fn width(&self) -> i32 {
        self.right - self.left
    }

    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }

    pub fn is_empty(&self) -> bool {
        self.width() <= 0 || self.height() <= 0
    }

    /// The same rectangle, moved.
    pub fn moved(&self, dx: i32, dy: i32) -> Rect {
        Rect { left: self.left + dx, top: self.top + dy, right: self.right + dx, bottom: self.bottom + dy }
    }

    pub fn same_size(&self, other: &Rect) -> bool {
        self.width() == other.width() && self.height() == other.height()
    }

    pub fn contains(&self, other: &Rect) -> bool {
        other.left >= self.left && other.right <= self.right && other.top >= self.top && other.bottom <= self.bottom
    }
}

/// UI Automation's control types that matter here.
pub const BUTTON: i32 = 50000;
pub const GROUP: i32 = 50026;

/// The column beside the servers (channels, or DMs), among the first-level
/// groups: the first one right of the left-most (the servers), nearly as high.
pub fn sidebar(items: &[(i32, Rect)]) -> Option<usize> {
    let tall = |r: &Rect, as_: &Rect| r.height() * 10 >= as_.height() * 7;
    let groups = || items.iter().enumerate().filter(|(_, (kind, r))| *kind == GROUP && !r.is_empty());
    let (_, (_, servers)) = groups().min_by_key(|(_, (_, r))| r.left)?;
    groups()
        .filter(|(_, (_, r))| {
            r.left >= servers.right - 2 && r.left <= servers.right + servers.width() && tall(r, servers)
        })
        .min_by_key(|(_, (_, r))| r.left)
        .map(|(i, _)| i)
}

/// The message of a `message-content-<id>` element.
pub fn message_id(automation_id: &str) -> Option<u64> {
    automation_id.strip_prefix("message-content-")?.parse().ok()
}

/// The channel and message of a `chat-messages-<channel>-<message>` element.
pub fn chat_message(automation_id: &str) -> Option<(u64, u64)> {
    let (channel, message) = automation_id.strip_prefix("chat-messages-")?.split_once('-')?;
    Some((channel.parse().ok()?, message.parse().ok()?))
}

/// Where cinder's button goes: in the top bar, left of the buttons on its
/// right half (Inbox, Help), with their size. `items` are the window's
/// first-level elements: (control type, rectangle).
pub fn button_spot(window: Rect, items: &[(i32, Rect)]) -> Option<Rect> {
    let middle = window.left + window.width() / 2;
    let bar_bottom = window.top + window.height().min(80) / 2;
    let first = items
        .iter()
        .filter(|(kind, r)| *kind == BUTTON && r.top < bar_bottom && r.left > middle && !r.is_empty())
        .map(|(_, r)| *r)
        .min_by_key(|r| r.left)?;
    let size = first.height();
    let gap = size / 2;
    Some(Rect::new(first.left - gap - size, first.top, size, size))
}

const LIST: i32 = 50008;
/// Space left free on the right of cinder's DM list: the edge Discord's column
/// is resized by, and where its colour is read.
const EDGE: i32 = 4;

/// Where cinder's DM list goes: over Discord's, from its "Direct Messages"
/// line (`dm-header`) down to the end of the list. The links above it (Friends,
/// Nitro…) stay Discord's. `items`: the column's elements (id, control type,
/// rectangle). `over`: what Phoenix draws after the column.
///
/// Nothing unless every mark is there: Discord's list is never covered on a guess.
pub fn dm_list(items: &[(String, i32, Rect)], over: &[Rect]) -> Option<Rect> {
    let header = items.iter().find(|(id, _, r)| id == "dm-header" && r.width() > 40).map(|(_, _, r)| *r)?;
    let list = items
        .iter()
        .filter(|(_, kind, r)| *kind == LIST && r.left <= header.left && r.right + EDGE >= header.right)
        .map(|(_, _, r)| *r)
        .max_by_key(Rect::height)?;
    let top = header.top.max(list.top);
    let spot = Rect { left: list.left, top, right: list.right - EDGE, bottom: list.bottom };
    if spot.width() < 120 || spot.height() < 120 {
        return None;
    }
    // A window of Discord over its interface (settings, a picture…): hidden.
    let middle = (spot.left + spot.width() / 2, spot.top + spot.height() / 2);
    let covered = over
        .iter()
        .any(|r| r.left <= middle.0 && middle.0 < r.right && r.top <= middle.1 && middle.1 < r.bottom && r.width() > 2);
    (!covered).then_some(spot)
}

/// The column's elements in short, for the log when it is not a server's and
/// its DM list was not recognized (Discord changed it): ids without their
/// numbers, types and rectangles, never a name. Nothing for a server's column.
pub fn unknown_column(items: &[(String, i32, Rect)]) -> Option<String> {
    let server = |id: &str| id.starts_with("guild-") || id.starts_with("channel-") || id == "sidebar-channel";
    if items.len() < 8 || items.iter().any(|(id, _, _)| server(id)) {
        return None;
    }
    let origin = items[0].2;
    let line = |(id, kind, r): &(String, i32, Rect)| {
        let id: String = id.chars().filter(|c| !c.is_ascii_digit()).collect();
        format!("{kind}#{id}[{},{} {}x{}]", r.left - origin.left, r.top - origin.top, r.width(), r.height())
    };
    Some(items.iter().take(40).map(line).collect::<Vec<_>>().join(" "))
}

/// A message on screen: where its text is, and where its line starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OnScreen {
    pub id: u64,
    /// The whole message (with its author line, when it has one).
    pub group: Rect,
    /// Its text.
    pub content: Rect,
}

impl OnScreen {
    /// Does the message start with its author's name and time (instead of
    /// following the previous message of the same author)?
    pub fn has_header(&self) -> bool {
        self.content.top - self.group.top > self.content.height().min(22) / 2
    }
}

/// What a tag says: the message was deleted (✕), and how many earlier
/// versions cinder kept (✎). Symbols of Segoe UI Symbol, which Windows draws
/// everywhere (no colour emoji).
pub fn tag_text(deleted: bool, versions: usize) -> String {
    match (deleted, versions) {
        (true, 0) => "✕".to_string(),
        (true, n) => format!("✕ ✎{n}"),
        (false, n) => format!("✎ {n}"),
    }
}

/// Where a message's tag goes, `width`×`height`: after the time of its
/// author line (`time`: the right end of that time), or in the space left of
/// its text (where the avatar would be) when it follows another message.
/// Nothing when that place is outside `viewport` (scrolled away, under the
/// channel header or the message box).
pub fn tag_spot(message: &OnScreen, time: Option<Rect>, width: i32, height: i32, viewport: Rect) -> Option<Rect> {
    let spot = match (message.has_header(), time) {
        (true, Some(t)) => Rect::new(t.right + height / 2, t.top + (t.height() - height) / 2, width, height),
        (true, None) => return None,
        (false, _) => {
            let room = message.content.left - message.group.left;
            if room < width + 4 {
                return None;
            }
            let line = message.content.height().min(height + 6);
            Rect::new(message.group.left + (room - width) / 2, message.content.top + (line - height) / 2, width, height)
        }
    };
    viewport.contains(&spot).then_some(spot)
}

/// The time on a message's author line, among the texts of the message
/// (control type, rectangle): the right-most text of that line that is not
/// the whole line nor hidden (Phoenix keeps 1×1 texts for screen readers).
pub fn header_time(message: &OnScreen, texts: &[Rect]) -> Option<Rect> {
    let line_bottom = message.content.top;
    texts
        .iter()
        .filter(|r| r.width() > 2 && r.height() > 2)
        .filter(|r| r.top >= message.group.top && r.bottom <= line_bottom + 2)
        .filter(|r| r.width() < message.content.width() / 2)
        .max_by_key(|r| r.right)
        .copied()
}

/// The button's picture, `size` pixels square, as premultiplied BGRA (what a
/// layered window shows): the logo, on a light rounded square when the mouse
/// is over it or its panel is open.
pub fn button_pixels(logo_rgba: &[u8], logo_size: u32, size: u32, highlight: bool) -> Vec<u8> {
    let mut out = vec![0u8; (size * size * 4) as usize];
    let radius = size as f32 / 4.0;
    let offset = (size.saturating_sub(logo_size)) / 2;
    for y in 0..size {
        for x in 0..size {
            let i = ((y * size + x) * 4) as usize;
            // The background: white at 12 % in a rounded square.
            let (mut r, mut g, mut b, mut a) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
            if highlight && inside_rounded(x as f32 + 0.5, y as f32 + 0.5, size as f32, radius) {
                (r, g, b, a) = (1.0, 1.0, 1.0, 0.12);
            }
            // The logo over it.
            if (offset..offset + logo_size).contains(&x) && (offset..offset + logo_size).contains(&y) {
                let j = (((y - offset) * logo_size + (x - offset)) * 4) as usize;
                let la = logo_rgba[j + 3] as f32 / 255.0;
                let (lr, lg, lb) =
                    (logo_rgba[j] as f32 / 255.0, logo_rgba[j + 1] as f32 / 255.0, logo_rgba[j + 2] as f32 / 255.0);
                let na = la + a * (1.0 - la);
                if na > 0.0 {
                    r = (lr * la + r * a * (1.0 - la)) / na;
                    g = (lg * la + g * a * (1.0 - la)) / na;
                    b = (lb * la + b * a * (1.0 - la)) / na;
                }
                a = na;
            }
            out[i] = (b * a * 255.0).round() as u8;
            out[i + 1] = (g * a * 255.0).round() as u8;
            out[i + 2] = (r * a * 255.0).round() as u8;
            out[i + 3] = (a * 255.0).round() as u8;
        }
    }
    out
}

fn inside_rounded(x: f32, y: f32, size: f32, radius: f32) -> bool {
    let cx = x.clamp(radius, size - radius);
    let cy = y.clamp(radius, size - radius);
    (x - cx).powi(2) + (y - cy).powi(2) <= radius * radius
}

#[cfg(test)]
mod tests {
    use super::*;

    /// UI Automation's text control type.
    const TEXT: i32 = 50020;

    #[test]
    fn reads_phoenix_ids() {
        assert_eq!(message_id("message-content-1580287585161584721"), Some(1580287585161584721));
        assert_eq!(message_id("message-content-x"), None);
        assert_eq!(
            chat_message("chat-messages-1390050465546502194-1579869529679601707"),
            Some((1390050465546502194, 1579869529679601707))
        );
        assert_eq!(chat_message("chat-composer"), None);
    }

    #[test]
    fn the_button_goes_left_of_the_top_bar_buttons() {
        // As in Phoenix: back and forward on the left, Inbox and Help on the right.
        let window = Rect::new(1000, 0, 1096, 1888);
        let items = [
            (BUTTON, Rect::new(1016, 12, 24, 24)),
            (BUTTON, Rect::new(1048, 12, 24, 24)),
            (BUTTON, Rect::new(1899, 12, 24, 24)),
            (BUTTON, Rect::new(1935, 12, 24, 24)),
            (TEXT, Rect::new(1511, 15, 100, 18)),
            (BUTTON, Rect::new(1600, 1600, 32, 32)),
        ];
        assert_eq!(button_spot(window, &items), Some(Rect::new(1899 - 12 - 24, 12, 24, 24)));
        assert_eq!(button_spot(window, &items[..2]), None, "nothing on the right");
    }

    /// Phoenix's first-level elements on a server, as read on 2027-01-02.
    fn areas() -> Vec<(i32, Rect)> {
        vec![
            (TEXT, Rect::new(528, 15, 64, 18)),
            (BUTTON, Rect::new(16, 12, 24, 24)),
            (BUTTON, Rect::new(899, 12, 24, 24)),
            (GROUP, Rect::new(8, 40, 72, 1731)),
            (TEXT, Rect::new(31, 1727, 26, 16)),
            (GROUP, Rect::new(81, 41, 231, 1839)),
            (GROUP, Rect::new(312, 41, 776, 1839)),
        ]
    }

    #[test]
    fn the_column_beside_the_servers_is_found() {
        assert_eq!(sidebar(&areas()), Some(5));
        // Without it (the column is hidden), the conversation is not taken for it.
        let mut hidden = areas();
        hidden.remove(5);
        assert_eq!(sidebar(&hidden), None);
        assert_eq!(sidebar(&[]), None);
    }

    #[test]
    fn the_dm_list_covers_discords_from_its_title_down() {
        let item = |id: &str, kind: i32, r: Rect| (id.to_string(), kind, r);
        let mut items = vec![
            item("", LIST, Rect::new(80, 90, 231, 1677)),
            item("dm-friends-link", BUTTON, Rect::new(88, 98, 215, 40)),
            item("dm-header", GROUP, Rect::new(88, 200, 215, 40)),
        ];
        let spot = Rect { left: 80, top: 200, right: 307, bottom: 1767 };
        let chat = Rect::new(312, 41, 776, 1839);
        assert_eq!(dm_list(&items, &[chat]), Some(spot));
        // Discord's settings cover the window: nothing is drawn over them.
        assert_eq!(dm_list(&items, &[chat, Rect::new(8, 40, 1080, 1840)]), None);
        // Scrolled: the links went up, the list follows, never above its place.
        items[2].2 = Rect::new(88, 60, 215, 40);
        assert_eq!(dm_list(&items, &[chat]).map(|r| r.top), Some(90));
        // On a server: no title, nothing.
        items.remove(2);
        assert_eq!(dm_list(&items, &[chat]), None);
    }

    #[test]
    fn a_column_that_changed_is_described_without_names_or_ids() {
        let item = |id: &str| (id.to_string(), BUTTON, Rect::new(80, 90, 20, 10));
        let mut items: Vec<_> = (0..8).map(|i| item(&format!("dm-row-12345678{i}"))).collect();
        let text = unknown_column(&items).unwrap();
        assert!(text.starts_with("50000#dm-row-[0,0 20x10] "), "{text}");
        assert!(!text.contains("1234"));
        items.push(item("sidebar-channel"));
        assert_eq!(unknown_column(&items), None, "a server's column");
    }

    #[test]
    fn tags_go_after_the_time_or_in_the_avatar_space() {
        let viewport = Rect::new(312, 90, 776, 1700);
        let header = OnScreen { id: 1, group: Rect::new(312, 966, 760, 48), content: Rect::new(384, 990, 664, 22) };
        assert!(header.has_header());
        let texts = [
            Rect::new(384, 968, 664, 22), // the whole author line
            Rect::new(384, 968, 53, 22),  // the name
            Rect::new(488, 968, 70, 22),  // the time
            Rect::new(484, 968, 1, 1),    // hidden full date
            Rect::new(384, 990, 664, 22), // the text
        ];
        let time = header_time(&header, &texts).unwrap();
        assert_eq!(time, Rect::new(488, 968, 70, 22));
        assert_eq!(tag_spot(&header, Some(time), 40, 18, viewport), Some(Rect::new(567, 970, 40, 18)));
        assert_eq!(tag_spot(&header, None, 40, 18, viewport), None);

        let follower = OnScreen { id: 2, group: Rect::new(312, 832, 760, 26), content: Rect::new(384, 834, 664, 22) };
        assert!(!follower.has_header());
        assert_eq!(tag_spot(&follower, None, 40, 18, viewport), Some(Rect::new(328, 836, 40, 18)));
        // Scrolled under the channel header: not shown.
        let hidden = OnScreen { id: 3, group: Rect::new(312, 70, 760, 26), content: Rect::new(384, 72, 664, 22) };
        assert_eq!(tag_spot(&hidden, None, 40, 18, viewport), None);
    }

    #[test]
    fn tags_say_what_was_kept() {
        assert_eq!(tag_text(false, 2), "✎ 2");
        assert_eq!(tag_text(true, 0), "✕");
        assert_eq!(tag_text(true, 3), "✕ ✎3");
    }

    #[test]
    fn the_button_picture_is_premultiplied() {
        let logo = [255u8, 0, 0, 255].repeat(4); // 2×2 opaque red
        let px = button_pixels(&logo, 2, 4, false);
        assert_eq!(px.len(), 64);
        assert_eq!(&px[0..4], &[0, 0, 0, 0], "transparent corner");
        let center = (4 + 1) * 4; // pixel (1, 1)
        assert_eq!(&px[center..center + 4], &[0, 0, 255, 255], "red, as BGRA");
        let lit = button_pixels(&logo, 2, 4, true);
        let edge = 4; // pixel (1, 0)
        assert!(lit[edge + 3] > 0 && lit[edge + 3] < 64, "a faint background around the logo");
        assert!(lit[edge] <= lit[edge + 3], "premultiplied");
    }
}
