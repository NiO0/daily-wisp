//! Odysee, PeerTube and Vimeo channels through their RSS feeds: no account, no API key.
//!
//! A channel is followed by its feed URL, which is also its id in the store ([`Platform::Rss`]). [`feed_link`]
//! turns a pasted link into that URL, or names the video page whose channel yt-dlp has to find first;
//! [`parse`] reads a feed. The videos play through mpv's yt-dlp hook, which knows all three sites.
//!
//! Checked 6 Dec 2026: Odysee and Vimeo send `max-age=3600` with Last-Modified (Vimeo also an ETag), PeerTube
//! (framatube.org) an ETag. Odysee's feeds also list text posts (`text/markdown` enclosures), which are skipped.

use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;
use time::format_description::well_known::Rfc2822;
use time::OffsetDateTime;

use crate::model::{Item, ItemKind, Platform};
use crate::{Error, Result};

/// The site behind a feed URL, for labels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Site {
    Odysee,
    PeerTube,
    Vimeo,
}

impl Site {
    pub fn name(self) -> &'static str {
        match self {
            Site::Odysee => "Odysee",
            Site::PeerTube => "PeerTube",
            Site::Vimeo => "Vimeo",
        }
    }
}

/// Which site a feed URL from [`feed_link`] belongs to. PeerTube runs on many hosts, so it is the rest.
pub fn site(feed_url: &str) -> Site {
    if feed_url.starts_with("https://odysee.com/") {
        Site::Odysee
    } else if feed_url.starts_with("https://vimeo.com/") {
        Site::Vimeo
    } else {
        Site::PeerTube
    }
}

/// What a pasted link leads to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    /// The channel's feed URL.
    Feed(String),
    /// A video (or a page without the channel's id): yt-dlp names its channel, which [`feed_link`] then reads.
    Lookup(String),
}

const ANY_SITE: &str = "Paste a channel link from YouTube, Odysee, PeerTube or Vimeo.";
const ODYSEE: &str = "Paste the Odysee channel’s link (odysee.com/@Name:x) or a link to one of its videos.";
const VIMEO: &str = "Paste the Vimeo user’s or channel’s link, or a link to one of its videos.";

/// Reads a pasted Odysee, Vimeo or PeerTube link. None when it is not a link to another site than YouTube
/// (YouTube links, @handles and channel ids go to the YouTube lookup).
pub fn feed_link(input: &str) -> Option<std::result::Result<Link, String>> {
    let s = input.trim();
    let s = s.strip_prefix("https://").or_else(|| s.strip_prefix("http://")).unwrap_or(s);
    if s.contains(char::is_whitespace) {
        return None;
    }
    let (host, rest) = s.split_once('/').unwrap_or((s, ""));
    let host = host.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    if !host.contains('.') || host.starts_with('@') {
        return None;
    }
    if host == "youtu.be" || host == "youtube.com" || host.ends_with(".youtube.com") {
        return None;
    }
    let (path, query) = rest.split_once('?').map_or((rest, ""), |(p, q)| (p, q));
    let path = path.split('#').next().unwrap_or_default();
    let segs: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    Some(match host {
        "odysee.com" => match segs.as_slice() {
            ["$", "rss", channel, ..] => Ok(Link::Feed(format!("https://odysee.com/$/rss/{channel}"))),
            [channel, ..] if channel.starts_with('@') && channel.contains(':') => {
                Ok(Link::Feed(format!("https://odysee.com/$/rss/{channel}")))
            }
            [_, ..] => Ok(Link::Lookup(format!("https://odysee.com/{path}"))),
            [] => Err(ODYSEE.into()),
        },
        "player.vimeo.com" => match segs.as_slice() {
            ["video", id, ..] if digits(id) => Ok(Link::Lookup(format!("https://vimeo.com/{id}"))),
            _ => Err(VIMEO.into()),
        },
        "vimeo.com" => match segs.as_slice() {
            [kind @ ("channels" | "groups"), name, video, ..] if digits(video) => {
                Ok(Link::Lookup(format!("https://vimeo.com/{kind}/{name}/{video}")))
            }
            [kind @ ("channels" | "groups"), name, ..] => Ok(Link::Feed(format!("https://vimeo.com/{kind}/{name}/videos/rss"))),
            [id, ..] if digits(id) => Ok(Link::Lookup(format!("https://vimeo.com/{path}"))),
            // Site pages, not people.
            [page, ..]
                if ["showcase", "album", "ondemand", "watch", "search", "categories", "features", "blog", "upload", "settings", "manage", "log_in", "join"]
                    .contains(page) =>
            {
                Err(VIMEO.into())
            }
            [user, ..] => Ok(Link::Feed(format!("https://vimeo.com/{user}/videos/rss"))),
            [] => Err(VIMEO.into()),
        },
        // Any other host: PeerTube, recognised by its paths.
        _ => match segs.as_slice() {
            ["a" | "accounts", name, ..] => Ok(Link::Feed(format!("https://{host}/feeds/videos.xml?accountName={name}"))),
            ["c" | "video-channels", name, ..] => {
                Ok(Link::Feed(format!("https://{host}/feeds/videos.xml?videoChannelName={name}")))
            }
            ["w", id] | ["videos", "watch", id] if *id != "p" => Ok(Link::Lookup(format!("https://{host}/{path}"))),
            ["feeds", "videos.xml"] if !query.is_empty() => Ok(Link::Feed(format!("https://{host}/feeds/videos.xml?{query}"))),
            _ => Err(ANY_SITE.into()),
        },
    })
}

/// The channel's name in the feed's title: "Odysee on Odysee", "Vimeo / Vimeo’s videos" and
/// "Vimeo / Vimeo Staff Picks" lose the site's part.
fn channel_name(title: &str) -> String {
    let t = title.trim();
    let t = t.strip_suffix(" on Odysee").unwrap_or(t);
    let t = t.strip_prefix("Vimeo / ").unwrap_or(t);
    let t = t.strip_suffix("’s videos").or_else(|| t.strip_suffix("'s videos")).unwrap_or(t);
    t.trim().to_string()
}

#[derive(Debug)]
pub struct ParsedFeed {
    /// The channel's name.
    pub name: String,
    /// The channel's picture.
    pub avatar: Option<String>,
    pub items: Vec<Item>,
}

#[derive(Default)]
struct Entry {
    title: String,
    link: String,
    guid: String,
    published: String,
    description: String,
    enclosure_type: String,
    thumbnail: Option<String>,
    itunes_image: Option<String>,
    duration: Option<u32>,
    itunes_duration: String,
}

/// Reads an RSS 2.0 feed of one channel. Its items become feed items of `feed_url`; items that are not
/// videos or audio (Odysee posts) and items without a link or a date are left out. Fails when the body is
/// not such a feed (Odysee answers an unknown channel with 200 and a line of text).
pub fn parse(xml: &str, feed_url: &str, fetched_at: i64) -> Result<ParsedFeed> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut stack: Vec<String> = Vec::new();
    let mut title = String::new();
    let mut avatar = None;
    let mut entry: Option<Entry> = None;
    let mut entries = Vec::new();
    loop {
        let text = match reader.read_event()? {
            Event::Start(e) => {
                let name = element_name(&e);
                if name == "item" {
                    entry = Some(Entry::default());
                }
                read_attrs(&name, &e, entry.as_mut(), &stack, &mut avatar)?;
                stack.push(name);
                continue;
            }
            Event::Empty(e) => {
                read_attrs(&element_name(&e), &e, entry.as_mut(), &stack, &mut avatar)?;
                continue;
            }
            Event::Text(t) => t.unescape()?.into_owned(),
            Event::CData(t) => String::from_utf8_lossy(&t.into_inner()).into_owned(),
            Event::End(_) => {
                if stack.pop().as_deref() == Some("item") {
                    entries.extend(entry.take());
                }
                continue;
            }
            Event::Eof => break,
            _ => continue,
        };
        let top = stack.last().map(String::as_str).unwrap_or_default();
        let parent = stack.len().checked_sub(2).map_or("", |i| stack[i].as_str());
        let target = match (entry.as_mut(), top, parent) {
            (Some(en), "title", "item") => &mut en.title,
            (Some(en), "link", "item") => &mut en.link,
            (Some(en), "guid", _) => &mut en.guid,
            (Some(en), "pubDate", _) => &mut en.published,
            (Some(en), "description", "item") => &mut en.description,
            (Some(en), "itunes:duration", _) => &mut en.itunes_duration,
            (None, "title", "channel") => &mut title,
            (None, "url", "image") if stack.len() >= 3 && stack[stack.len() - 3] == "channel" => {
                avatar.get_or_insert_with(|| text.trim().to_string());
                continue;
            }
            _ => continue,
        };
        target.push_str(&text);
    }
    if is_rss(xml) && !title.trim().is_empty() {
        let name = channel_name(&title);
        let items = entries.into_iter().filter_map(|e| to_item(e, feed_url, &name, fetched_at)).collect();
        return Ok(ParsedFeed { name, avatar: avatar.filter(|a| a.starts_with("https://")), items });
    }
    Err(Error::Feed("not a channel's RSS feed".into()))
}

/// The document is an `<rss>` feed (a channel title alone could come from any XML).
fn is_rss(xml: &str) -> bool {
    let start = xml.trim_start().trim_start_matches('\u{feff}');
    let body = match start.strip_prefix("<?xml") {
        Some(rest) => rest.split_once("?>").map_or("", |(_, b)| b),
        None => start,
    };
    body.trim_start().starts_with("<rss")
}

fn to_item(e: Entry, feed_url: &str, channel: &str, fetched_at: i64) -> Option<Item> {
    let kind = e.enclosure_type.split('/').next().unwrap_or_default();
    if !e.enclosure_type.is_empty() && kind != "video" && kind != "audio" {
        return None;
    }
    let url = e.link.trim().to_string();
    if !url.starts_with("https://") {
        return None;
    }
    let published_at = OffsetDateTime::parse(e.published.trim(), &Rfc2822).ok()?.unix_timestamp();
    let thumbnail_url = e.thumbnail.or(e.itunes_image).or_else(|| first_img(&e.description));
    Some(Item {
        platform: Platform::Rss,
        external_id: if e.guid.trim().is_empty() { url.clone() } else { e.guid.trim().to_string() },
        channel_id: feed_url.to_string(),
        channel_name: channel.to_string(),
        title: e.title.trim().to_string(),
        description: plain_text(&e.description),
        published_at,
        kind: ItemKind::Upload,
        url,
        thumbnail_url: thumbnail_url.filter(|t| t.starts_with("https://")),
        duration_secs: e.duration.or_else(|| clock_secs(&e.itunes_duration)),
        seen: false,
        fetched_at,
    })
}

/// `itunes:duration`: "413", "6:53" or "1:02:03".
fn clock_secs(s: &str) -> Option<u32> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    s.split(':').try_fold(0u32, |acc, part| Some(acc.checked_mul(60)?.checked_add(part.parse::<f64>().ok()? as u32)?))
}

/// The first `<img src="…">` of an HTML description (Odysee puts the thumbnail there too).
fn first_img(html: &str) -> Option<String> {
    let at = html.find("<img")?;
    let rest = &html[at..];
    let rest = &rest[rest.find("src=\"")? + 5..];
    Some(rest[..rest.find('"')?].to_string())
}

/// An HTML description as plain text for local search: tags dropped, the common entities decoded.
fn plain_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => {
                in_tag = true;
                out.push(' ');
            }
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    let out = out
        .replace("&hellip;", "…")
        .replace("&nbsp;", " ")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&");
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn element_name(e: &BytesStart<'_>) -> String {
    String::from_utf8_lossy(e.name().as_ref()).into_owned()
}

fn attr(e: &BytesStart<'_>, name: &str) -> Result<Option<String>> {
    Ok(match e.try_get_attribute(name)? {
        Some(a) => Some(a.unescape_value()?.into_owned()),
        None => None,
    })
}

fn read_attrs(name: &str, e: &BytesStart<'_>, entry: Option<&mut Entry>, stack: &[String], avatar: &mut Option<String>) -> Result<()> {
    let Some(en) = entry else {
        // The channel's own picture: `<itunes:image href>` when there is no `<image><url>`.
        if name == "itunes:image" && stack.last().is_some_and(|p| p == "channel") && avatar.is_none() {
            *avatar = attr(e, "href")?;
        }
        return Ok(());
    };
    match name {
        "enclosure" => en.enclosure_type = attr(e, "type")?.unwrap_or_default(),
        "media:thumbnail" if en.thumbnail.is_none() => en.thumbnail = attr(e, "url")?,
        "itunes:image" if en.itunes_image.is_none() => en.itunes_image = attr(e, "href")?,
        "media:content" if en.duration.is_none() => {
            en.duration = attr(e, "duration")?.and_then(|d| d.parse::<f64>().ok()).map(|d| d as u32);
        }
        _ => {}
    }
    Ok(())
}

/// The channel's feed URL and name for a pasted link: `lookup` (yt-dlp) names a video's channel page, then
/// the feed is fetched once to check it is a channel. Blocking, about 1 s (a video link: 5–10 s more).
#[cfg(feature = "http")]
pub fn resolve(
    http: &crate::http::HttpFetcher,
    input: &str,
    lookup: &dyn Fn(&str, Site) -> std::result::Result<String, String>,
) -> std::result::Result<(String, String), String> {
    const NOT_FOUND: &str = "Couldn’t find a channel there. Check the link and try again.";
    let feed = match feed_link(input).ok_or(ANY_SITE)?? {
        Link::Feed(url) => url,
        Link::Lookup(page) => {
            let site = if page.starts_with("https://odysee.com/") {
                Site::Odysee
            } else if page.starts_with("https://vimeo.com/") {
                Site::Vimeo
            } else {
                Site::PeerTube
            };
            let channel = lookup(&page, site)?;
            match feed_link(&channel) {
                Some(Ok(Link::Feed(url))) => url,
                _ => return Err(NOT_FOUND.into()),
            }
        }
    };
    let (status, body) = http.get_text(&feed, &[])?;
    match status {
        200 => {}
        404 | 410 => return Err(format!("{} has no channel at that address.", site(&feed).name())),
        s => return Err(format!("Couldn’t reach {} (HTTP {s}). Try again later.", site(&feed).name())),
    }
    let parsed = parse(&body, &feed, 0).map_err(|_| NOT_FOUND.to_string())?;
    Ok((feed, parsed.name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(input: &str) -> String {
        match feed_link(input) {
            Some(Ok(Link::Feed(url))) => url,
            other => panic!("{input}: {other:?}"),
        }
    }

    fn lookup(input: &str) -> String {
        match feed_link(input) {
            Some(Ok(Link::Lookup(url))) => url,
            other => panic!("{input}: {other:?}"),
        }
    }

    #[test]
    fn links_become_feeds_or_lookups() {
        assert_eq!(feed("https://odysee.com/@Odysee:8"), "https://odysee.com/$/rss/@Odysee:8");
        assert_eq!(feed("odysee.com/@Odysee:8/some-video:3?r=x"), "https://odysee.com/$/rss/@Odysee:8");
        assert_eq!(feed("https://odysee.com/$/rss/@Odysee:8"), "https://odysee.com/$/rss/@Odysee:8");
        assert_eq!(lookup("https://odysee.com/channel-roundup:62c3"), "https://odysee.com/channel-roundup:62c3");
        assert_eq!(lookup("https://odysee.com/@Odysee"), "https://odysee.com/@Odysee");

        assert_eq!(feed("https://vimeo.com/staff"), "https://vimeo.com/staff/videos/rss");
        assert_eq!(feed("https://www.vimeo.com/user223755871/videos"), "https://vimeo.com/user223755871/videos/rss");
        assert_eq!(feed("vimeo.com/channels/staffpicks"), "https://vimeo.com/channels/staffpicks/videos/rss");
        assert_eq!(lookup("https://vimeo.com/channels/staffpicks/1231622682"), "https://vimeo.com/channels/staffpicks/1231622682");
        assert_eq!(lookup("https://vimeo.com/1231622682"), "https://vimeo.com/1231622682");
        assert_eq!(lookup("https://player.vimeo.com/video/1231622682?h=c9"), "https://vimeo.com/1231622682");
        assert!(matches!(feed_link("https://vimeo.com/showcase/123"), Some(Err(_))));

        assert_eq!(feed("https://framatube.org/a/framasoft/videos"), "https://framatube.org/feeds/videos.xml?accountName=framasoft");
        assert_eq!(feed("https://framatube.org/c/interviews"), "https://framatube.org/feeds/videos.xml?videoChannelName=interviews");
        assert_eq!(feed("https://framatube.org/video-channels/interviews"), "https://framatube.org/feeds/videos.xml?videoChannelName=interviews");
        assert_eq!(lookup("https://framatube.org/w/e6TjfMBXc5jAsLs1co4zHh"), "https://framatube.org/w/e6TjfMBXc5jAsLs1co4zHh");
        assert_eq!(feed("https://framatube.org/feeds/videos.xml?accountName=framasoft"), "https://framatube.org/feeds/videos.xml?accountName=framasoft");
        assert!(matches!(feed_link("https://example.com/some/page"), Some(Err(_))));

        // YouTube and handles are not this module's.
        for other in ["https://www.youtube.com/c/Kurzgesagt", "youtu.be/abc", "@kurzgesagt", "UCsXVk37bltHxD1rDPwtNM8Q", "m.youtube.com/watch?v=x", "two words"] {
            assert_eq!(feed_link(other), None, "{other}");
        }
    }

    #[test]
    fn sites_and_names() {
        assert_eq!(site("https://odysee.com/$/rss/@Odysee:8"), Site::Odysee);
        assert_eq!(site("https://vimeo.com/staff/videos/rss"), Site::Vimeo);
        assert_eq!(site("https://framatube.org/feeds/videos.xml?accountName=framasoft"), Site::PeerTube);
        assert_eq!(channel_name("Odysee on Odysee"), "Odysee");
        assert_eq!(channel_name("Vimeo / Vimeo’s videos"), "Vimeo");
        assert_eq!(channel_name("Vimeo / Vimeo Staff Picks"), "Vimeo Staff Picks");
        assert_eq!(channel_name("Framasoft"), "Framasoft");
    }

    const ODYSEE_FEED: &str = r#"<?xml version="1.0" encoding="UTF-8"?><rss xmlns:itunes="http://www.itunes.com/dtds/podcast-1.0.dtd" version="2.0"><channel><title><![CDATA[Odysee on Odysee]]></title><link>odysee.com</link><image><url>https://thumbs.odycdn.com/avatar.webp</url><title>Odysee on Odysee</title></image><item><title><![CDATA[Channel Roundup: November 2026]]></title><description><![CDATA[<p><img src="https://thumbs.odycdn.com/post.webp" /></p>]]></description><link>https://odysee.com/roundup:62c3</link><guid isPermaLink="true">https://odysee.com/roundup:62c3</guid><pubDate>Thu, 03 Dec 2026 18:45:16 GMT</pubDate><enclosure url="https://odysee.com/x.md" length="6600" type="text/markdown"/></item><item><title><![CDATA[Channel Roundup: May 2026]]></title><description><![CDATA[<p><img src="https://thumbs.odycdn.com/may.webp" width="480" /></p>A &amp; B]]></description><link>https://odysee.com/may:ee58</link><guid isPermaLink="true">https://odysee.com/may:ee58</guid><pubDate>Fri, 05 Jun 2026 16:00:00 GMT</pubDate><enclosure url="https://x/y.mp4" length="1" type="video/mp4"/><itunes:duration>413</itunes:duration><itunes:image href="https://thumbs.odycdn.com/may-cover.webp"/></item></channel></rss>"#;

    const VIMEO_FEED: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:media="http://search.yahoo.com/mrss/"><channel><title>Vimeo / Vimeo Staff Picks</title><link>https://vimeo.com/channels/staffpicks/videos</link><image><url>https://i.vimeocdn.com/channel/578363_980?mh=250&amp;sig=6b</url></image>
<item><title>shiritori</title><pubDate>Sat, 05 Dec 2026 12:31:26 -0500</pubDate><link>https://vimeo.com/channels/staffpicks/1231622682</link><description>Sixty clips&amp;hellip;</description><guid isPermaLink="false">tag:vimeo,2026-12-05:clip1231622682</guid><media:content medium="video" duration="129"><media:thumbnail height="540" width="960" url="https://i.vimeocdn.com/video/2206835087-d_960?region=us"/></media:content></item>
</channel></rss>"#;

    const PEERTUBE_FEED: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<rss version="2.0" xmlns:media="http://search.yahoo.com/mrss/" xmlns:content="http://purl.org/rss/1.0/modules/content/">
    <channel>
        <title>Framasoft</title>
        <image><title>Framasoft</title><url>https://framatube.org/lazy-static/avatars/5bcd.png</url></image>
        <item>
            <title><![CDATA[Indépendance numérique]]></title>
            <link>https://framatube.org/w/e6TjfMBXc5jAsLs1co4zHh</link>
            <guid>https://framatube.org/w/e6TjfMBXc5jAsLs1co4zHh</guid>
            <pubDate>Wed, 24 Jun 2026 22:00:00 GMT</pubDate>
            <description><![CDATA["On n'a jamais viré un DSI..."]]></description>
            <enclosure length="1056906000" type="video/mp4" url="https://framatube.org/download/videos/generate/6a19"/>
            <media:group>
                <media:content type="audio/mp4" medium="video" duration="3361" isDefault="true"/>
            </media:group>
            <media:thumbnail url="https://framatube.org/lazy-static/thumbnails/00b8.jpg" height="1400" width="1400"/>
        </item>
    </channel>
</rss>"#;

    #[test]
    fn reads_odysee_skipping_posts() {
        let f = parse(ODYSEE_FEED, "https://odysee.com/$/rss/@Odysee:8", 7).unwrap();
        assert_eq!(f.name, "Odysee");
        assert_eq!(f.avatar.as_deref(), Some("https://thumbs.odycdn.com/avatar.webp"));
        assert_eq!(f.items.len(), 1, "the markdown post is not a video");
        let it = &f.items[0];
        assert_eq!((it.title.as_str(), it.url.as_str()), ("Channel Roundup: May 2026", "https://odysee.com/may:ee58"));
        assert_eq!((it.platform, it.channel_id.as_str(), it.channel_name.as_str()), (Platform::Rss, "https://odysee.com/$/rss/@Odysee:8", "Odysee"));
        assert_eq!((it.published_at, it.duration_secs, it.fetched_at), (1_780_675_200, Some(413), 7));
        assert_eq!(it.thumbnail_url.as_deref(), Some("https://thumbs.odycdn.com/may-cover.webp"));
        assert_eq!(it.description, "A & B");
    }

    #[test]
    fn reads_vimeo_and_peertube() {
        let f = parse(VIMEO_FEED, "https://vimeo.com/channels/staffpicks/videos/rss", 0).unwrap();
        assert_eq!(f.name, "Vimeo Staff Picks");
        assert_eq!(f.avatar.as_deref(), Some("https://i.vimeocdn.com/channel/578363_980?mh=250&sig=6b"));
        let it = &f.items[0];
        assert_eq!(it.external_id, "tag:vimeo,2026-12-05:clip1231622682");
        assert_eq!((it.published_at, it.duration_secs), (1_796_491_886, Some(129)));
        assert_eq!(it.thumbnail_url.as_deref(), Some("https://i.vimeocdn.com/video/2206835087-d_960?region=us"));
        assert_eq!(it.description, "Sixty clips…");

        let f = parse(PEERTUBE_FEED, "https://framatube.org/feeds/videos.xml?accountName=framasoft", 0).unwrap();
        assert_eq!((f.name.as_str(), f.items.len()), ("Framasoft", 1));
        let it = &f.items[0];
        assert_eq!((it.title.as_str(), it.duration_secs), ("Indépendance numérique", Some(3361)));
        assert_eq!(it.thumbnail_url.as_deref(), Some("https://framatube.org/lazy-static/thumbnails/00b8.jpg"));
        assert_eq!(it.published_at, 1_782_338_400);
    }

    #[test]
    fn refuses_what_is_not_a_channel_feed() {
        assert!(parse("The RSS URL is invalid or is not associated with any channel.", "u", 0).is_err());
        assert!(parse(r#"<?xml version="1.0"?><feed><title>Atom</title></feed>"#, "u", 0).is_err());
        assert!(parse("<rss><channel><title></title></channel></rss>", "u", 0).is_err());
    }

    #[test]
    fn clock_durations() {
        assert_eq!(clock_secs("413"), Some(413));
        assert_eq!(clock_secs("6:53"), Some(413));
        assert_eq!(clock_secs("1:02:03"), Some(3723));
        assert_eq!(clock_secs(""), None);
        assert_eq!(clock_secs("n/a"), None);
    }
}
