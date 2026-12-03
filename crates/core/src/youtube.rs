//! YouTube source adapter: per-channel Atom feed (handover section 4.1).
//!
//! The feed returns the 15 latest uploads, metadata only. Fetching and
//! conditional GET live in the scheduler; this module builds URLs and parses.
//! It also finds a channel's avatar on its page (one fetch per channel, cached by the store).

use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use crate::model::{Channel, Item, ItemKind, Platform};
use crate::{Error, Result};

/// Feed URL for a `UC...` channel id. With `hide_shorts`, uses the `UULF`
/// uploads playlist, which excludes Shorts.
pub fn feed_url(channel_id: &str, hide_shorts: bool) -> String {
    match channel_id.strip_prefix("UC") {
        Some(rest) if hide_shorts => {
            format!("https://www.youtube.com/feeds/videos.xml?playlist_id=UULF{rest}")
        }
        _ => format!("https://www.youtube.com/feeds/videos.xml?channel_id={channel_id}"),
    }
}

/// Predictable 320x180 thumbnail, used when the feed has none.
pub fn thumbnail_url(video_id: &str) -> String {
    format!("https://i.ytimg.com/vi/{video_id}/mqdefault.jpg")
}

/// Size suffix asked of the avatar image; the channel list draws it at about 44 px.
const AVATAR_SIZE: &str = "=s88";

/// The channel avatar URL from a channel page's `og:image` meta tag, resized to [`AVATAR_SIZE`].
pub fn avatar_from_page(html: &str) -> Option<String> {
    let at = html.find("property=\"og:image\"")?;
    // The tag's bounds, so `content` is read from this tag and not a later one.
    let start = html[..at].rfind('<')?;
    let tag = &html[start..start + html[start..].find('>')?];
    let rest = &tag[tag.find("content=\"")? + "content=\"".len()..];
    let url = &rest[..rest.find('"')?];
    if !url.starts_with("https://") {
        return None;
    }
    // `...=s900-c-k-c0x00ffffff-no-rj`: keep the crop flags, swap the size.
    let size = url.find("=s")?;
    let flags = &url[size + 2..];
    let flags = &flags[flags.find('-').unwrap_or(flags.len())..];
    Some(format!("{}{AVATAR_SIZE}{flags}", &url[..size]))
}

/// Downloads a channel's page and extracts its avatar URL. The page is about 1.5 MB, so call this once
/// per channel. `SOCS=CAI` skips the EU consent page.
#[cfg(feature = "http")]
pub fn fetch_avatar(fetcher: &crate::http::HttpFetcher, channel_id: &str) -> std::result::Result<String, String> {
    const BROWSER: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0 Safari/537.36";
    let url = format!("https://www.youtube.com/channel/{channel_id}");
    let headers = [("User-Agent", BROWSER), ("Cookie", "SOCS=CAI")];
    let (status, body) = fetcher.get_text_limit(&url, &headers, 8 * 1024 * 1024)?;
    if status != 200 {
        return Err(format!("HTTP {status}"));
    }
    avatar_from_page(&body).ok_or_else(|| "no avatar on the page".to_string())
}

/// What the user pasted to add one channel ("Add channel").
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelRef {
    /// A `UC…` id, from a /channel/ link or typed bare. Needs no lookup.
    Id(String),
    /// A page whose channel yt-dlp has to look up: a channel's Videos tab (@handle, /c/, /user/) or a video.
    Lookup(String),
}

/// `UC` + 22 characters of `[A-Za-z0-9_-]`.
pub fn is_channel_id(s: &str) -> bool {
    s.len() == 24 && s.starts_with("UC") && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | '·')
}

/// Reads a channel link, `@handle`, bare handle, channel id, or video link (watch, youtu.be, shorts, live).
/// Anything with spaces is refused: YouTube has no exact lookup by display name.
pub fn parse_channel_ref(input: &str) -> std::result::Result<ChannelRef, String> {
    const HINT: &str = "Paste the channel's link, its @handle, or a link to one of its videos.";
    let s = input.trim();
    let s = s.strip_prefix("https://").or_else(|| s.strip_prefix("http://")).unwrap_or(s);
    let s = ["www.", "m.", "music."].iter().find_map(|p| s.strip_prefix(p)).unwrap_or(s);
    if s.is_empty() || s.contains(char::is_whitespace) {
        return Err(HINT.into());
    }
    if let Some(rest) = s.strip_prefix("youtu.be/") {
        let id: String = rest.chars().take_while(|c| is_name_char(*c)).collect();
        return if id.is_empty() { Err(HINT.into()) } else { Ok(ChannelRef::Lookup(format!("https://www.youtube.com/watch?v={id}"))) };
    }
    let path = match s.strip_prefix("youtube.com") {
        Some(p) => p.trim_start_matches('/'),
        None if s.contains('/') || s.contains('.') && !s.starts_with('@') => return Err(HINT.into()),
        None => s,
    };
    let first = |p: &str| -> String { p.chars().take_while(|c| is_name_char(*c) || *c == '@').collect() };
    if let Some(rest) = path.strip_prefix("channel/") {
        let id = first(rest);
        return if is_channel_id(&id) { Ok(ChannelRef::Id(id)) } else { Err(HINT.into()) };
    }
    if is_channel_id(path) {
        return Ok(ChannelRef::Id(path.to_string()));
    }
    if let Some(q) = path.strip_prefix("watch?") {
        let id = q.split('&').find_map(|kv| kv.strip_prefix("v=")).map(first).unwrap_or_default();
        return if id.is_empty() { Err(HINT.into()) } else { Ok(ChannelRef::Lookup(format!("https://www.youtube.com/watch?v={id}"))) };
    }
    for kind in ["shorts/", "live/"] {
        if let Some(rest) = path.strip_prefix(kind) {
            let id = first(rest);
            return if id.is_empty() { Err(HINT.into()) } else { Ok(ChannelRef::Lookup(format!("https://www.youtube.com/watch?v={id}"))) };
        }
    }
    for kind in ["c/", "user/"] {
        if let Some(rest) = path.strip_prefix(kind) {
            let name = first(rest);
            return if name.is_empty() { Err(HINT.into()) } else { Ok(ChannelRef::Lookup(format!("https://www.youtube.com/{kind}{name}/videos"))) };
        }
    }
    // "@handle", "@handle/videos", or a bare handle.
    let handle = first(path.trim_start_matches('@'));
    if handle.is_empty() || handle.contains('@') {
        return Err(HINT.into());
    }
    Ok(ChannelRef::Lookup(format!("https://www.youtube.com/@{handle}/videos")))
}

#[derive(Debug)]
pub struct ParsedFeed {
    pub channel: Channel,
    pub items: Vec<Item>,
}

#[derive(Default)]
struct Entry {
    video_id: String,
    channel_id: String,
    title: String,
    author: String,
    published: String,
    url: String,
    description: String,
    thumbnail: Option<String>,
}

pub fn parse_feed(xml: &str, fetched_at: i64) -> Result<ParsedFeed> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut stack: Vec<String> = Vec::new();
    let mut feed_title = String::new();
    let mut feed_channel_id = String::new();
    let mut entry: Option<Entry> = None;
    let mut entries = Vec::new();

    loop {
        match reader.read_event()? {
            Event::Start(e) => {
                let name = element_name(&e);
                if name == "entry" {
                    entry = Some(Entry::default());
                }
                read_attrs(&name, &e, entry.as_mut())?;
                stack.push(name);
            }
            Event::Empty(e) => read_attrs(&element_name(&e), &e, entry.as_mut())?,
            Event::Text(t) => {
                let text = t.unescape()?;
                let top = stack.last().map(String::as_str).unwrap_or_default();
                let parent = stack.len().checked_sub(2).map_or("", |i| stack[i].as_str());
                let target = match (entry.as_mut(), top, parent) {
                    (Some(en), "yt:videoId", _) => &mut en.video_id,
                    (Some(en), "yt:channelId", _) => &mut en.channel_id,
                    (Some(en), "title", "entry") => &mut en.title,
                    (Some(en), "name", "author") => &mut en.author,
                    (Some(en), "published", _) => &mut en.published,
                    (Some(en), "media:description", _) => &mut en.description,
                    (None, "title", "feed") => &mut feed_title,
                    (None, "yt:channelId", _) => &mut feed_channel_id,
                    _ => continue,
                };
                target.push_str(&text);
            }
            Event::End(_) => {
                if stack.pop().as_deref() == Some("entry") {
                    entries.extend(entry.take());
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }

    // Entry ids are authoritative: the feed-level id drops its "UC" prefix
    // in live feeds (seen Nov 2026), and playlist feeds may omit it.
    if let Some(e) = entries.iter().find(|e| !e.channel_id.is_empty()) {
        feed_channel_id = e.channel_id.clone();
    } else if feed_channel_id.len() == 22 && !feed_channel_id.starts_with("UC") {
        feed_channel_id.insert_str(0, "UC");
    }
    if feed_channel_id.is_empty() {
        return Err(Error::Feed("no channel id in feed".into()));
    }
    // A playlist feed's title is the playlist name, so prefer the author.
    let channel_name = entries
        .first()
        .map(|e| e.author.clone())
        .filter(|a| !a.is_empty())
        .unwrap_or(feed_title);

    let items = entries
        .into_iter()
        .filter(|e| !e.video_id.is_empty())
        .map(|e| to_item(e, &feed_channel_id, &channel_name, fetched_at))
        .collect::<Result<_>>()?;

    Ok(ParsedFeed {
        channel: Channel {
            platform: Platform::YouTube,
            external_id: feed_channel_id,
            name: channel_name,
        },
        items,
    })
}

fn to_item(e: Entry, feed_channel_id: &str, feed_name: &str, fetched_at: i64) -> Result<Item> {
    let published_at = OffsetDateTime::parse(&e.published, &Rfc3339)
        .map_err(|err| Error::Feed(format!("bad date {:?}: {err}", e.published)))?
        .unix_timestamp();
    let url = if e.url.is_empty() {
        format!("https://www.youtube.com/watch?v={}", e.video_id)
    } else {
        e.url
    };
    // Shorts link to /shorts/ in channel feeds [verified 15 Nov 2026: 32 of 60 live items].
    let kind = if url.contains("/shorts/") { ItemKind::Short } else { ItemKind::Upload };
    Ok(Item {
        platform: Platform::YouTube,
        thumbnail_url: Some(e.thumbnail.unwrap_or_else(|| thumbnail_url(&e.video_id))),
        external_id: e.video_id,
        channel_id: if e.channel_id.is_empty() { feed_channel_id.into() } else { e.channel_id },
        channel_name: if e.author.is_empty() { feed_name.into() } else { e.author },
        title: e.title,
        description: e.description,
        published_at,
        kind,
        url,
        duration_secs: None,
        seen: false,
        fetched_at,
    })
}

fn element_name(e: &BytesStart<'_>) -> String {
    String::from_utf8_lossy(e.name().as_ref()).into_owned()
}

fn read_attrs(name: &str, e: &BytesStart<'_>, entry: Option<&mut Entry>) -> Result<()> {
    let Some(en) = entry else { return Ok(()) };
    match name {
        "link" => {
            let rel = e.try_get_attribute("rel")?;
            let alternate = rel.is_none_or(|r| r.value.as_ref() == b"alternate");
            if let (true, Some(href)) = (alternate, e.try_get_attribute("href")?) {
                en.url = href.unescape_value()?.into_owned();
            }
        }
        "media:thumbnail" => {
            if let Some(url) = e.try_get_attribute("url")? {
                en.thumbnail = Some(url.unescape_value()?.into_owned());
            }
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FEED: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns:yt="http://www.youtube.com/xml/schemas/2015" xmlns:media="http://search.yahoo.com/mrss/" xmlns="http://www.w3.org/2005/Atom">
 <link rel="self" href="http://www.youtube.com/feeds/videos.xml?channel_id=UCabc"/>
 <id>yt:channel:abc</id>
 <yt:channelId>abc</yt:channelId>
 <title>Some Channel</title>
 <link rel="alternate" href="https://www.youtube.com/channel/UCabc"/>
 <author><name>Some Channel</name><uri>https://www.youtube.com/channel/UCabc</uri></author>
 <published>2015-01-01T00:00:00+00:00</published>
 <entry>
  <id>yt:video:vid1</id>
  <yt:videoId>vid1</yt:videoId>
  <yt:channelId>UCabc</yt:channelId>
  <title>Tom &amp; Jerry review</title>
  <link rel="alternate" href="https://www.youtube.com/watch?v=vid1"/>
  <author><name>Some Channel</name><uri>https://www.youtube.com/channel/UCabc</uri></author>
  <published>2026-11-10T15:00:05+00:00</published>
  <updated>2026-11-11T01:00:00+00:00</updated>
  <media:group>
   <media:title>Tom &amp; Jerry review</media:title>
   <media:content url="https://www.youtube.com/v/vid1?version=3" type="application/x-shockwave-flash" width="640" height="390"/>
   <media:thumbnail url="https://i2.ytimg.com/vi/vid1/hqdefault.jpg" width="480" height="360"/>
   <media:description>Line one
Line two</media:description>
  </media:group>
 </entry>
 <entry>
  <id>yt:video:vid2</id>
  <yt:videoId>vid2</yt:videoId>
  <yt:channelId>UCabc</yt:channelId>
  <title>A short</title>
  <link rel="alternate" href="https://www.youtube.com/shorts/vid2"/>
  <author><name>Some Channel</name></author>
  <published>2026-11-09T10:00:00+00:00</published>
  <media:group><media:description></media:description></media:group>
 </entry>
</feed>"#;

    #[test]
    fn avatar_page() {
        let page = r#"<head><meta property="og:title" content="X"><meta property="og:image" content="https://yt3.googleusercontent.com/abc_DEF=s900-c-k-c0x00ffffff-no-rj"><meta property="og:url" content="https://x"></head>"#;
        assert_eq!(
            avatar_from_page(page).as_deref(),
            Some("https://yt3.googleusercontent.com/abc_DEF=s88-c-k-c0x00ffffff-no-rj")
        );
        assert_eq!(avatar_from_page("<html></html>"), None);
        assert_eq!(avatar_from_page(r#"<meta property="og:image" content="/relative.png">"#), None);
    }

    /// Network check, run by hand: `cargo test -p minimal-feed-core avatar_fetch -- --ignored --nocapture`.
    #[cfg(feature = "http")]
    #[test]
    #[ignore]
    fn avatar_fetch() {
        let url = fetch_avatar(&crate::http::HttpFetcher::new(), "UC_x5XG1OV2P6uZZ5FSM9Ttw").unwrap();
        println!("{url}");
        assert!(url.starts_with("https://yt3.googleusercontent.com/") && url.contains("=s88"));
    }

    #[test]
    fn channel_refs() {
        let id = "UCsXVk37bltHxD1rDPwtNM8Q";
        let look = |u: &str| Ok(ChannelRef::Lookup(u.to_string()));
        let videos = |h: &str| look(&format!("https://www.youtube.com/@{h}/videos"));
        assert_eq!(parse_channel_ref(&format!("https://www.youtube.com/channel/{id}/videos")), Ok(ChannelRef::Id(id.into())));
        assert_eq!(parse_channel_ref(&format!("  {id} ")), Ok(ChannelRef::Id(id.into())));
        assert_eq!(parse_channel_ref("https://www.youtube.com/@kurzgesagt"), videos("kurzgesagt"));
        assert_eq!(parse_channel_ref("youtube.com/@kurzgesagt/featured"), videos("kurzgesagt"));
        assert_eq!(parse_channel_ref("@TomScottGo"), videos("TomScottGo"));
        assert_eq!(parse_channel_ref("kurzgesagt"), videos("kurzgesagt"));
        assert_eq!(parse_channel_ref("@日本語チャンネル"), videos("日本語チャンネル"));
        assert_eq!(parse_channel_ref("https://m.youtube.com/c/Vsauce"), look("https://www.youtube.com/c/Vsauce/videos"));
        assert_eq!(parse_channel_ref("youtube.com/user/pewdiepie"), look("https://www.youtube.com/user/pewdiepie/videos"));
        let watch = look("https://www.youtube.com/watch?v=dQw4w9WgXcQ");
        assert_eq!(parse_channel_ref("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=42s"), watch);
        assert_eq!(parse_channel_ref("https://youtu.be/dQw4w9WgXcQ?si=abc"), watch);
        assert_eq!(parse_channel_ref("https://www.youtube.com/shorts/dQw4w9WgXcQ"), watch);
        for bad in ["", "Tom Scott", "https://example.com/@x", "youtube.com/channel/UCshort", "youtube.com/watch?list=1", "a@b"] {
            assert!(parse_channel_ref(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn parses_channel_and_entries() {
        let feed = parse_feed(FEED, 99).unwrap();
        assert_eq!(feed.channel.external_id, "UCabc");
        assert_eq!(feed.channel.name, "Some Channel");
        assert_eq!(feed.items.len(), 2);

        let v1 = &feed.items[0];
        assert_eq!(v1.external_id, "vid1");
        assert_eq!(v1.title, "Tom & Jerry review");
        assert_eq!(v1.url, "https://www.youtube.com/watch?v=vid1");
        assert_eq!(v1.description, "Line one\nLine two");
        assert_eq!(v1.thumbnail_url.as_deref(), Some("https://i2.ytimg.com/vi/vid1/hqdefault.jpg"));
        assert_eq!(v1.published_at, 1_794_322_805);
        assert_eq!(v1.kind, ItemKind::Upload);
        assert_eq!(v1.fetched_at, 99);

        let v2 = &feed.items[1];
        assert_eq!(v2.kind, ItemKind::Short);
        assert_eq!(v2.thumbnail_url.as_deref(), Some("https://i.ytimg.com/vi/vid2/mqdefault.jpg"));
    }

    #[test]
    fn rejects_feed_without_channel() {
        assert!(parse_feed("<feed><title>x</title></feed>", 0).is_err());
    }

    #[test]
    fn feed_urls() {
        assert_eq!(
            feed_url("UCabc", false),
            "https://www.youtube.com/feeds/videos.xml?channel_id=UCabc"
        );
        assert_eq!(
            feed_url("UCabc", true),
            "https://www.youtube.com/feeds/videos.xml?playlist_id=UULFabc"
        );
    }

    #[test]
    fn parsed_feed_round_trips_through_store() {
        let feed = parse_feed(FEED, 0).unwrap();
        let mut store = crate::Store::open_in_memory().unwrap();
        store.upsert_channel(&feed.channel, 0).unwrap();
        assert_eq!(store.upsert_items(&feed.items).unwrap(), 2);
        assert_eq!(store.upsert_items(&feed.items).unwrap(), 0);
        assert_eq!(store.search_local("jerry", 5).unwrap().len(), 1);
    }
}
