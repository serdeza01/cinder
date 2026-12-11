//! Clean links: removes tracking parameters from the links you send
//! (`utm_*`, `fbclid`, YouTube and Spotify `si`…), like Vencord's ClearURLs.
//! Only the query string of the link changes, never the rest of the message.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

static URL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"https?://[^\s<>()\[\]`|]+").unwrap());

/// Parameters removed from every link.
const EVERYWHERE: &[&str] = &[
    "fbclid",
    "gclid",
    "gclsrc",
    "dclid",
    "gbraid",
    "wbraid",
    "msclkid",
    "yclid",
    "twclid",
    "ttclid",
    "igshid",
    "igsh",
    "mc_cid",
    "mc_eid",
    "_hsenc",
    "_hsmi",
    "mkt_tok",
    "srsltid",
    "oly_anon_id",
    "oly_enc_id",
    "vero_id",
    "rb_clickid",
    "s_cid",
    "__twitter_impression",
];

/// Parameters removed on some sites only: elsewhere they may mean something.
const PER_SITE: &[(&[&str], &[&str])] = &[
    (&["youtube.com", "youtu.be", "music.youtube.com"], &["si", "feature", "pp"]),
    (&["open.spotify.com", "spotify.link"], &["si", "context", "nd", "dlsi"]),
    (&["twitter.com", "x.com", "fxtwitter.com", "vxtwitter.com"], &["s", "t", "ref_src", "ref_url"]),
    (&["instagram.com"], &["igsh", "igshid", "img_index"]),
    (&["tiktok.com"], &["_r", "_t", "is_from_webapp", "sender_device", "web_id", "share_app_id", "share_link_id"]),
    (&["reddit.com"], &["share_id", "rdt", "ref", "ref_source"]),
    (&["facebook.com"], &["mibextid", "rdid", "share_url"]),
    (&["linkedin.com"], &["trk", "trackingId", "lipi", "rcm"]),
    (
        &["amazon.com", "amazon.fr", "amazon.de", "amazon.co.uk", "amazon.es", "amazon.it", "amazon.ca"],
        &[
            "crid",
            "sprefix",
            "dib",
            "dib_tag",
            "pd_rd_w",
            "pd_rd_wg",
            "pd_rd_r",
            "pd_rd_i",
            "pf_rd_p",
            "pf_rd_r",
            "content-id",
            "ref_",
        ],
    ),
];

fn host_matches(host: &str, domain: &str) -> bool {
    host == domain || host.strip_suffix(domain).is_some_and(|rest| rest.ends_with('.'))
}

fn is_tracking(host: &str, key: &str) -> bool {
    let key_lower = key.to_ascii_lowercase();
    if key_lower.starts_with("utm_") || EVERYWHERE.contains(&key_lower.as_str()) {
        return true;
    }
    PER_SITE.iter().any(|(domains, keys)| domains.iter().any(|d| host_matches(host, d)) && keys.contains(&key))
}

/// The link without its tracking parameters.
pub fn clean_url(url: &str) -> Cow<'_, str> {
    let Some((before_query, after)) = url.split_once('?') else { return Cow::Borrowed(url) };
    let (query, fragment) = match after.split_once('#') {
        Some((q, f)) => (q, Some(f)),
        None => (after, None),
    };
    let host = before_query
        .split_once("://")
        .map(|(_, rest)| rest.split(['/', ':']).next().unwrap_or_default())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let params: Vec<&str> = query.split('&').filter(|p| !p.is_empty()).collect();
    let kept: Vec<&str> =
        params.iter().copied().filter(|p| !is_tracking(&host, p.split('=').next().unwrap_or(p))).collect();
    if kept.len() == params.len() {
        return Cow::Borrowed(url);
    }
    let mut out = before_query.to_string();
    if !kept.is_empty() {
        out.push('?');
        out.push_str(&kept.join("&"));
    }
    if let Some(f) = fragment {
        out.push('#');
        out.push_str(f);
    }
    Cow::Owned(out)
}

/// The message with every link cleaned.
pub fn clean_text(text: &str) -> Cow<'_, str> {
    if !text.contains("://") {
        return Cow::Borrowed(text);
    }
    URL.replace_all(text, |c: &regex::Captures| clean_url(&c[0]).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_tracking_parameters() {
        assert_eq!(
            clean_url("https://example.com/a?utm_source=x&id=3&utm_medium=y&fbclid=abc#top"),
            "https://example.com/a?id=3#top"
        );
        assert_eq!(clean_url("https://youtu.be/dQw4w9WgXcQ?si=abcdef"), "https://youtu.be/dQw4w9WgXcQ");
        assert_eq!(
            clean_url("https://www.youtube.com/watch?v=dQw4w9WgXcQ&si=x&t=42"),
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=42"
        );
        assert_eq!(clean_url("https://open.spotify.com/track/1?si=abc"), "https://open.spotify.com/track/1");
        assert_eq!(clean_url("https://x.com/user/status/1?s=20&t=abc"), "https://x.com/user/status/1");
    }

    #[test]
    fn keeps_meaningful_parameters() {
        // `si` and `t` mean something on other sites.
        assert_eq!(clean_url("https://example.com/?si=1&t=2"), "https://example.com/?si=1&t=2");
        assert_eq!(clean_url("https://www.youtube.com/watch?v=abc"), "https://www.youtube.com/watch?v=abc");
        assert_eq!(clean_url("https://example.com/path"), "https://example.com/path");
        assert!(matches!(clean_url("https://example.com/?q=1"), Cow::Borrowed(_)));
        // A domain that only ends like a known one is not that site.
        assert_eq!(clean_url("https://notyoutube.com/?si=1"), "https://notyoutube.com/?si=1");
    }

    #[test]
    fn cleans_links_inside_a_message() {
        assert_eq!(
            clean_text("look https://youtu.be/abc?si=x and <https://example.com/?utm_campaign=z&p=1>!"),
            "look https://youtu.be/abc and <https://example.com/?p=1>!"
        );
        assert!(matches!(clean_text("no link here"), Cow::Borrowed(_)));
    }
}
