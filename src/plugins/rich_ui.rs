//! Rich panels: cinder's messages in Discord drawn with Discord's newer
//! message layout ("components v2"). A panel is a box with an ember edge,
//! made of texts, sections (a text with a button or a picture on its right),
//! separators and rows of buttons. Phoenix draws it like the message of any
//! app, with its own widgets.
//!
//! Such a message has no `content` and no embeds: everything is a component,
//! and the message carries the [`IS_COMPONENTS_V2`] flag. The classic layout
//! (text, then rows of buttons) stays as a fallback: when the
//! `general.rich_panels` setting is off, or when a panel would go over
//! Discord's limits (see [`fits`]).

use serde_json::{json, Value};

use crate::plugins::discord_app::{APP_ID, ICON_HASH};

/// The message flag of this layout.
pub const IS_COMPONENTS_V2: u64 = 1 << 15;
/// At most this many components in one message, nested ones included.
pub const MAX_COMPONENTS: usize = 40;
/// At most this many characters in all the texts of one message.
pub const MAX_TEXT: usize = 4000;
/// cinder's ember, on the edge of its panels.
pub const ACCENT: u64 = 0xf26b3a;

const ACTION_ROW: u64 = 1;
const SECTION: u64 = 9;
const TEXT_DISPLAY: u64 = 10;
const THUMBNAIL: u64 = 11;
const SEPARATOR: u64 = 14;
const CONTAINER: u64 = 17;

/// A text, with Discord's markdown (`### title`, `-# small`, `**bold**`…).
pub fn text(content: impl Into<String>) -> Value {
    json!({ "type": TEXT_DISPLAY, "content": content.into() })
}

/// A line between two parts of a panel; `large` leaves more room around it.
pub fn separator(large: bool) -> Value {
    json!({ "type": SEPARATOR, "divider": true, "spacing": if large { 2 } else { 1 } })
}

/// A text with a button or a picture ([`thumbnail`]) on its right.
pub fn section(content: impl Into<String>, accessory: Value) -> Value {
    json!({ "type": SECTION, "components": [text(content)], "accessory": accessory })
}

/// A small square picture, for the right of a [`section`].
pub fn thumbnail(url: &str, description: &str) -> Value {
    json!({ "type": THUMBNAIL, "media": media(url), "description": description, "spoiler": false })
}

/// A picture as Discord describes it once it has fetched it.
fn media(url: &str) -> Value {
    let path = url.split('?').next().unwrap_or_default();
    let content_type = match path.rsplit('.').next() {
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("jpg" | "jpeg") => "image/jpeg",
        _ => "image/png",
    };
    json!({
        "url": url,
        "proxy_url": url,
        "width": 128,
        "height": 128,
        "content_type": content_type,
        "flags": 0,
        "loading_state": 2,
    })
}

/// cinder's ember (served by cinder itself, like the app's icon).
pub fn cinder_icon() -> Value {
    thumbnail(&format!("https://cdn.discordapp.com/app-icons/{APP_ID}/{ICON_HASH}.png?size=128"), "cinder")
}

/// Someone's profile picture, or Discord's default one when they have none.
pub fn avatar(id: u64, user: &Value) -> Value {
    let name = user["global_name"].as_str().or_else(|| user["username"].as_str()).unwrap_or_default();
    let url = match user["avatar"].as_str().filter(|h| !h.is_empty()) {
        Some(hash) => format!("https://cdn.discordapp.com/avatars/{id}/{hash}.png?size=128"),
        None => format!("https://cdn.discordapp.com/embed/avatars/{}.png", (id >> 22) % 6),
    };
    thumbnail(&url, name)
}

/// The box around a panel, with cinder's colour on its edge.
pub fn container(components: Vec<Value>) -> Value {
    tinted(components, ACCENT)
}

fn tinted(components: Vec<Value>, accent: u64) -> Value {
    json!({ "type": CONTAINER, "accent_color": accent, "spoiler": false, "components": components })
}

/// A classic panel (a text, then rows of buttons and menus) in a box.
pub fn simple(content: &str, rows: &[Value]) -> Vec<Value> {
    let mut parts = Vec::new();
    if !content.trim().is_empty() {
        parts.push(text(content));
    }
    parts.extend(rows.iter().filter(|r| r["type"] == ACTION_ROW).cloned());
    if parts.is_empty() {
        return Vec::new();
    }
    vec![container(parts)]
}

/// An embed (title, description, fields, picture, footer) as a panel.
pub fn from_embed(embed: &Value) -> Vec<Value> {
    let mut parts = Vec::new();
    let mut head = String::new();
    if let Some(title) = embed["title"].as_str().filter(|t| !t.is_empty()) {
        head.push_str(&format!("### {title}"));
    }
    if let Some(description) = embed["description"].as_str().filter(|d| !d.is_empty()) {
        if !head.is_empty() {
            head.push('\n');
        }
        head.push_str(description);
    }
    if !head.is_empty() {
        parts.push(match embed["thumbnail"]["url"].as_str() {
            Some(url) => section(head, thumbnail(url, "")),
            None => text(head),
        });
    }
    let fields: Vec<String> = embed["fields"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| {
            let name = f["name"].as_str()?;
            let value = f["value"].as_str()?;
            Some(if value.contains('\n') { format!("**{name}**\n{value}") } else { format!("**{name}** · {value}") })
        })
        .collect();
    if !fields.is_empty() {
        if !parts.is_empty() {
            parts.push(separator(false));
        }
        parts.push(text(fields.join("\n")));
    }
    if let Some(footer) = embed["footer"]["text"].as_str().filter(|f| !f.is_empty()) {
        parts.push(text(format!("-# {footer}")));
    }
    if parts.is_empty() {
        return Vec::new();
    }
    vec![tinted(parts, embed["color"].as_u64().unwrap_or(ACCENT))]
}

/// Gives every component its number, in reading order, as Discord does in
/// the messages it sends.
pub fn number(components: &mut [Value]) {
    let mut next = 1;
    for c in components {
        number_one(c, &mut next);
    }
}

fn number_one(c: &mut Value, next: &mut u64) {
    let Some(obj) = c.as_object_mut() else { return };
    obj.insert("id".into(), json!(*next));
    *next += 1;
    if let Some(children) = obj.get_mut("components").and_then(Value::as_array_mut) {
        for child in children {
            number_one(child, next);
        }
    }
    if let Some(accessory) = obj.get_mut("accessory") {
        number_one(accessory, next);
    }
}

fn children(c: &Value) -> impl Iterator<Item = &Value> {
    c["components"].as_array().into_iter().flatten().chain(c.get("accessory"))
}

/// How many components, nested ones included.
pub fn count(components: &[Value]) -> usize {
    fn one(c: &Value) -> usize {
        1 + children(c).map(one).sum::<usize>()
    }
    components.iter().map(one).sum()
}

/// How many characters in all the texts.
pub fn text_len(components: &[Value]) -> usize {
    fn one(c: &Value) -> usize {
        let own = if c["type"] == TEXT_DISPLAY { c["content"].as_str().unwrap_or_default().chars().count() } else { 0 };
        own + children(c).map(one).sum::<usize>()
    }
    components.iter().map(one).sum()
}

/// Can Discord show this panel? Within its limits: at most
/// [`MAX_COMPONENTS`] components, [`MAX_TEXT`] characters of text, 5 items
/// per row and 3 texts per section.
pub fn fits(components: &[Value]) -> bool {
    fn shapes_ok(c: &Value) -> bool {
        let kids = c["components"].as_array().map(Vec::len).unwrap_or_default();
        let ok = match c["type"].as_u64() {
            Some(ACTION_ROW) => (1..=5).contains(&kids),
            Some(SECTION) => (1..=3).contains(&kids) && c.get("accessory").is_some(),
            Some(CONTAINER) => kids >= 1,
            _ => true,
        };
        ok && children(c).all(shapes_ok)
    }
    !components.is_empty()
        && count(components) <= MAX_COMPONENTS
        && text_len(components) <= MAX_TEXT
        && components.iter().all(shapes_ok)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn button(id: &str) -> Value {
        json!({ "type": 2, "style": 2, "label": id, "custom_id": id })
    }

    #[test]
    fn numbers_every_component_in_reading_order() {
        let mut panel = vec![container(vec![
            section("a", button("x")),
            separator(false),
            json!({ "type": ACTION_ROW, "components": [button("y"), button("z")] }),
        ])];
        number(&mut panel);
        let c = &panel[0];
        assert_eq!(c["id"], 1);
        assert_eq!(c["components"][0]["id"], 2);
        assert_eq!(c["components"][0]["components"][0]["id"], 3);
        assert_eq!(c["components"][0]["accessory"]["id"], 4);
        assert_eq!(c["components"][1]["id"], 5);
        assert_eq!(c["components"][2]["components"][1]["id"], 8);
        assert_eq!(count(&panel), 8);
    }

    #[test]
    fn checks_discord_limits() {
        assert!(fits(&simple("hi", &[])));
        assert!(!fits(&[]), "an empty panel is not shown");
        assert!(simple("  ", &[]).is_empty());
        assert!(!fits(&simple(&"a".repeat(MAX_TEXT + 1), &[])));
        let many: Vec<Value> = (0..MAX_COMPONENTS).map(|i| text(i.to_string())).collect();
        assert!(!fits(&[container(many)]), "the box counts too");
        let six =
            json!({ "type": ACTION_ROW, "components": (0..6).map(|i| button(&i.to_string())).collect::<Vec<_>>() });
        assert!(!fits(&simple("hi", &[six])));
        let bare = json!({ "type": SECTION, "components": [text("no accessory")] });
        assert!(!fits(&[container(vec![bare])]));
    }

    #[test]
    fn keeps_rows_and_drops_anything_else_in_simple_panels() {
        let rows = vec![json!({ "type": ACTION_ROW, "components": [button("a")] }), json!({ "type": 99 })];
        let panel = simple("hello", &rows);
        let parts = panel[0]["components"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["content"], "hello");
        assert_eq!(panel[0]["accent_color"], ACCENT);
    }

    #[test]
    fn embeds_become_panels() {
        let embed = json!({
            "title": "Server",
            "description": "About it",
            "color": 0x123456,
            "thumbnail": { "url": "https://cdn.discordapp.com/icons/1/a_b.gif?size=128" },
            "fields": [
                { "name": "Owner", "value": "Ann", "inline": true },
                { "name": "Created", "value": "<t:1:D>\n<t:1:R>", "inline": true },
            ],
            "footer": { "text": "Id 1 · cinder" },
        });
        let panel = from_embed(&embed);
        assert!(fits(&panel));
        let parts = panel[0]["components"].as_array().unwrap();
        assert_eq!(panel[0]["accent_color"], 0x123456);
        assert_eq!(parts[0]["components"][0]["content"], "### Server\nAbout it");
        assert_eq!(parts[0]["accessory"]["media"]["content_type"], "image/gif");
        assert!(parts[2]["content"].as_str().unwrap().contains("**Owner** · Ann\n**Created**\n<t:1:D>"));
        assert_eq!(parts[3]["content"], "-# Id 1 · cinder");
        assert!(from_embed(&json!({})).is_empty());
    }

    #[test]
    fn pictures_of_people_fall_back_to_discord_defaults() {
        let pic = avatar(42, &json!({ "username": "ann", "avatar": "abc" }));
        assert_eq!(pic["media"]["url"], "https://cdn.discordapp.com/avatars/42/abc.png?size=128");
        let id = 5u64 << 22;
        let pic = avatar(id, &json!({ "username": "bob", "avatar": null }));
        assert_eq!(pic["media"]["url"], "https://cdn.discordapp.com/embed/avatars/5.png");
    }

    #[test]
    fn the_ember_is_served_by_cinder() {
        let url = cinder_icon()["media"]["url"].as_str().unwrap().to_string();
        let path = url.trim_start_matches("https://cdn.discordapp.com").split('?').next().unwrap();
        assert!(crate::plugins::discord_app::is_icon_path(path), "{url}");
    }
}
