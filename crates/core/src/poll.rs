//! One polling pass for a channel: conditional GET, adaptive interval,
//! backoff and jitter (handover section 8).
//!
//! The HTTP client sits behind [`Fetcher`] so this logic is tested without a
//! network, and the scheduler (build step 6) decides threads and concurrency.
//! A failing channel never returns `Err`: it backs off and the next one runs.
//! `Err` is reserved for the local database.

use std::hash::{DefaultHasher, Hash, Hasher};

use crate::model::{Item, Platform};
use crate::store::Store;
use crate::{rss, youtube, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub url: String,
    /// Sent as `If-None-Match`.
    pub etag: Option<String>,
    /// Sent as `If-Modified-Since`.
    pub last_modified: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Response {
    pub status: u16,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    /// `Retry-After` in seconds, if the server sent one.
    pub retry_after: Option<i64>,
    pub body: String,
}

/// The network part: one GET with optional validators. Errors are transport
/// failures (DNS, TLS, timeout), already turned into a short message.
pub trait Fetcher {
    fn get(&self, req: &Request) -> std::result::Result<Response, String>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollOutcome {
    /// 200: feed parsed and stored.
    Updated { new_items: usize },
    /// 304: nothing changed, almost free.
    NotModified,
    /// Network error, bad status or unparsable body. The channel is kept
    /// (a single 404 does not mean it was removed, handover 4.1).
    Failed { reason: String },
}

#[derive(Debug, Clone, Copy)]
pub struct PollConfig {
    /// Interval for channels that uploaded in the last two days. This is the
    /// "Check for new videos" setting (default 15 min).
    pub base_interval: i64,
    /// Upper bound for any interval, including backoff.
    pub max_interval: i64,
    /// Tries per check for a 404, a 5xx or a transport error. YouTube's feeds fail at random (Nov 2026:
    /// about 2 in 3 requests got 404 or 500 for channels that exist), and an immediate retry often works.
    pub attempts: u32,
    /// Pause between those tries.
    pub retry_pause: std::time::Duration,
}

impl Default for PollConfig {
    fn default() -> Self {
        PollConfig {
            base_interval: 15 * 60,
            max_interval: 24 * 3600,
            attempts: 1,
            retry_pause: std::time::Duration::ZERO,
        }
    }
}

const DAY: i64 = 24 * 3600;
const YOUTUBE_CACHE_SECS: i64 = 15 * 60;
/// Odysee and Vimeo serve their feeds with max-age=3600 (checked 6 Dec 2026): checking more often only gets
/// the same answer.
const RSS_CACHE_SECS: i64 = 3600;

/// Seconds until the next check. Active channels are polled often, dormant
/// ones rarely; failures double the wait; ±10% jitter spreads requests out.
pub fn next_interval(
    cfg: &PollConfig,
    now: i64,
    last_upload: Option<i64>,
    fail_count: u32,
    jitter_seed: &str,
) -> i64 {
    let age = last_upload.map(|t| now.saturating_sub(t));
    let factor = match age {
        None => 1, // nothing stored yet: keep it short until the first success
        Some(a) if a < 2 * DAY => 1,
        Some(a) if a < 14 * DAY => 4,
        Some(a) if a < 60 * DAY => 12,
        Some(_) => 48,
    };
    let backoff = 1i64 << fail_count.min(10);
    let interval = cfg
        .base_interval
        .saturating_mul(factor)
        .saturating_mul(backoff)
        .min(cfg.max_interval);
    interval + jitter(interval, now, jitter_seed)
}

/// Deterministic jitter in [-10%, +10%] of `interval`, from the channel id and
/// the time, so no random-number dependency is needed.
fn jitter(interval: i64, now: i64, seed: &str) -> i64 {
    let span = interval / 10;
    if span == 0 {
        return 0;
    }
    let mut h = DefaultHasher::new();
    (seed, now).hash(&mut h);
    (h.finish() % (2 * span as u64 + 1)) as i64 - span
}

/// Checks one YouTube channel's feed and stores what changed.
pub fn poll_youtube(
    store: &mut Store,
    fetcher: &dyn Fetcher,
    cfg: &PollConfig,
    channel_id: &str,
    hide_shorts: bool,
    now: i64,
) -> Result<PollOutcome> {
    // YouTube serves these feeds with max-age=900 and no ETag/Last-Modified
    // (checked Nov 2026), so polling faster than 15 min only refetches its cache.
    let cfg = &PollConfig { base_interval: cfg.base_interval.max(YOUTUBE_CACHE_SECS), ..*cfg };
    let url = youtube::feed_url(channel_id, hide_shorts);
    poll_feed(store, fetcher, cfg, Platform::YouTube, channel_id, url, now, &|body| {
        let feed = youtube::parse_feed(body, now)?;
        Ok(Fetched { name: feed.channel.name, avatar: None, items: feed.items })
    })
}

/// Checks one Odysee, PeerTube or Vimeo channel, whose id is its feed URL, and stores what changed. The feed
/// also brings the channel's name and picture.
pub fn poll_rss(store: &mut Store, fetcher: &dyn Fetcher, cfg: &PollConfig, feed_url: &str, now: i64) -> Result<PollOutcome> {
    let cfg = &PollConfig { base_interval: cfg.base_interval.max(RSS_CACHE_SECS), ..*cfg };
    poll_feed(store, fetcher, cfg, Platform::Rss, feed_url, feed_url.to_string(), now, &|body| {
        let feed = rss::parse(body, feed_url, now)?;
        Ok(Fetched { name: feed.name, avatar: feed.avatar, items: feed.items })
    })
}

/// What a channel's feed says: its name and picture (when the feed has them) and its items.
struct Fetched {
    name: String,
    avatar: Option<String>,
    items: Vec<Item>,
}

/// One check of a channel's feed at `url`: a conditional GET (retried per `cfg`), the parsed items stored, and
/// the next check scheduled.
#[allow(clippy::too_many_arguments)]
fn poll_feed(
    store: &mut Store,
    fetcher: &dyn Fetcher,
    cfg: &PollConfig,
    platform: Platform,
    channel_id: &str,
    url: String,
    now: i64,
    parse: &dyn Fn(&str) -> Result<Fetched>,
) -> Result<PollOutcome> {
    let mut state = store.poll_state(platform, channel_id)?.unwrap_or_default();
    let req = Request {
        url,
        etag: state.etag.clone(),
        last_modified: state.last_modified.clone(),
    };

    let mut retry_after = None;
    let mut response = fetcher.get(&req);
    for _ in 1..cfg.attempts.max(1) {
        let flaky = match &response {
            Err(_) => true,
            Ok(r) => r.status == 404 || r.status >= 500,
        };
        if !flaky {
            break;
        }
        std::thread::sleep(cfg.retry_pause);
        response = fetcher.get(&req);
    }
    let outcome = match response {
        Err(e) => PollOutcome::Failed { reason: e },
        Ok(resp) if resp.status == 304 => PollOutcome::NotModified,
        Ok(resp) if resp.status == 200 => match parse(&resp.body) {
            Ok(feed) => {
                let new_items = store.upsert_items(&feed.items)?;
                // Channels added by id or import get their real name from the feed.
                if !feed.name.is_empty() {
                    store.rename_channel(platform, channel_id, &feed.name)?;
                }
                if let Some(avatar) = &feed.avatar {
                    store.set_channel_avatar(platform, channel_id, avatar)?;
                }
                // Only remember validators for a body we managed to store.
                state.etag = resp.etag;
                state.last_modified = resp.last_modified;
                PollOutcome::Updated { new_items }
            }
            Err(e) => PollOutcome::Failed { reason: format!("unreadable feed: {e}") },
        },
        Ok(resp) => {
            retry_after = resp.retry_after;
            PollOutcome::Failed { reason: format!("HTTP {}", resp.status) }
        }
    };

    state.last_checked = Some(now);
    state.fail_count = match outcome {
        PollOutcome::Failed { .. } => state.fail_count.saturating_add(1),
        _ => 0,
    };
    let last_upload = store.last_upload(platform, channel_id)?;
    let wait = next_interval(cfg, now, last_upload, state.fail_count, channel_id);
    state.next_due = now + retry_after.map_or(wait, |r| wait.max(r));
    store.save_poll_state(platform, channel_id, &state)?;
    Ok(outcome)
}

/// Like [`poll_youtube`], but when the feed fails, `fallback` lists the channel's uploads another way
/// (the app passes yt-dlp). A working fallback counts as a successful check: no backoff.
pub fn poll_youtube_or(
    store: &mut Store,
    fetcher: &dyn Fetcher,
    cfg: &PollConfig,
    channel_id: &str,
    now: i64,
    fallback: &dyn Fn(&str) -> std::result::Result<Vec<Item>, String>,
) -> Result<PollOutcome> {
    let outcome = poll_youtube(store, fetcher, cfg, channel_id, false, now)?;
    let PollOutcome::Failed { reason } = outcome else { return Ok(outcome) };
    let items = match fallback(channel_id) {
        Ok(items) if !items.is_empty() => items,
        Ok(_) => return Ok(PollOutcome::Failed { reason }),
        Err(e) => return Ok(PollOutcome::Failed { reason: format!("{reason}; fallback: {e}") }),
    };
    let new_items = store.upsert_items(&items)?;
    if let Some(name) = items.iter().map(|i| i.channel_name.as_str()).find(|n| !n.is_empty()) {
        store.rename_channel(Platform::YouTube, channel_id, name)?;
    }
    let cfg = &PollConfig { base_interval: cfg.base_interval.max(YOUTUBE_CACHE_SECS), ..*cfg };
    let mut state = store.poll_state(Platform::YouTube, channel_id)?.unwrap_or_default();
    state.fail_count = 0;
    let last_upload = store.last_upload(Platform::YouTube, channel_id)?;
    state.next_due = now + next_interval(cfg, now, last_upload, 0, channel_id);
    store.save_poll_state(Platform::YouTube, channel_id, &state)?;
    Ok(PollOutcome::Updated { new_items })
}

/// Polls every YouTube channel that is due, one after another, up to `limit`.
/// The scheduler will replace this loop with a small concurrent pool.
pub fn poll_due_youtube(
    store: &mut Store,
    fetcher: &dyn Fetcher,
    cfg: &PollConfig,
    hide_shorts: bool,
    now: i64,
    limit: u32,
) -> Result<Vec<(String, PollOutcome)>> {
    let due = store.due_channels(Platform::YouTube, now, limit)?;
    let mut out = Vec::with_capacity(due.len());
    for id in due {
        let outcome = poll_youtube(store, fetcher, cfg, &id, hide_shorts, now)?;
        out.push((id, outcome));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::model::{Channel, FeedFilter, PollState};

    const CH: &str = "UCsXVk37bltHxD1rDPwtNM8Q";
    const NOW: i64 = 1_794_700_000;

    fn feed(video_id: &str, published: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns:yt="http://www.youtube.com/xml/schemas/2015" xmlns:media="http://search.yahoo.com/mrss/" xmlns="http://www.w3.org/2005/Atom">
 <yt:channelId>sXVk37bltHxD1rDPwtNM8Q</yt:channelId>
 <title>Kurzgesagt</title>
 <entry>
  <yt:videoId>{video_id}</yt:videoId>
  <yt:channelId>{CH}</yt:channelId>
  <title>Video {video_id}</title>
  <link rel="alternate" href="https://www.youtube.com/watch?v={video_id}"/>
  <author><name>Kurzgesagt</name></author>
  <published>{published}</published>
 </entry>
</feed>"#
        )
    }

    /// Replays canned responses and records the requests it saw.
    struct FakeFetcher {
        responses: RefCell<Vec<std::result::Result<Response, String>>>,
        seen: RefCell<Vec<Request>>,
    }

    impl FakeFetcher {
        fn new(mut responses: Vec<std::result::Result<Response, String>>) -> Self {
            responses.reverse();
            FakeFetcher { responses: RefCell::new(responses), seen: RefCell::default() }
        }
    }

    impl Fetcher for FakeFetcher {
        fn get(&self, req: &Request) -> std::result::Result<Response, String> {
            self.seen.borrow_mut().push(req.clone());
            self.responses.borrow_mut().pop().expect("unexpected request")
        }
    }

    fn ok(body: String, etag: &str) -> std::result::Result<Response, String> {
        Ok(Response { status: 200, etag: Some(etag.into()), body, ..Default::default() })
    }

    fn status(code: u16) -> std::result::Result<Response, String> {
        Ok(Response { status: code, ..Default::default() })
    }

    fn store_with_channel() -> Store {
        let store = Store::open_in_memory().unwrap();
        let ch = Channel { platform: Platform::YouTube, external_id: CH.into(), name: "K".into() };
        store.upsert_channel(&ch, NOW).unwrap();
        store
    }

    #[test]
    fn a_failed_feed_falls_back_and_does_not_back_off() {
        let mut store = Store::open_in_memory().unwrap();
        store.upsert_channel(&Channel { platform: Platform::YouTube, external_id: CH.into(), name: CH.into() }, NOW).unwrap();
        let f = FakeFetcher::new(vec![status(404)]);
        let fallback = |id: &str| {
            let feed = youtube::parse_feed(&feed("v9", "2026-11-14T00:00:00+00:00"), NOW).unwrap();
            assert_eq!(id, CH);
            Ok(feed.items)
        };
        let out = poll_youtube_or(&mut store, &f, &PollConfig::default(), CH, NOW, &fallback).unwrap();
        assert_eq!(out, PollOutcome::Updated { new_items: 1 });
        assert_eq!(store.poll_state(Platform::YouTube, CH).unwrap().unwrap().fail_count, 0);
        assert_eq!(store.list_channels(Platform::YouTube).unwrap()[0].channel.name, "Kurzgesagt");

        // Both failing: an ordinary failure with both reasons.
        let f = FakeFetcher::new(vec![status(500)]);
        let out = poll_youtube_or(&mut store, &f, &PollConfig::default(), CH, NOW + 4000, &|_: &str| Err("no yt-dlp".to_string())).unwrap();
        assert_eq!(out, PollOutcome::Failed { reason: "HTTP 500; fallback: no yt-dlp".into() });
    }

    #[test]
    fn flaky_404s_are_retried_within_one_check() {
        let mut store = Store::open_in_memory().unwrap();
        store.upsert_channel(&Channel { platform: Platform::YouTube, external_id: CH.into(), name: String::new() }, NOW).unwrap();
        let cfg = PollConfig { attempts: 3, ..Default::default() };
        let f = FakeFetcher::new(vec![status(404), status(500), ok(feed("v1", "2026-11-14T10:00:00+00:00"), "e")]);
        let out = poll_youtube(&mut store, &f, &cfg, CH, false, NOW).unwrap();
        assert_eq!(out, PollOutcome::Updated { new_items: 1 });
        assert_eq!(f.seen.borrow().len(), 3);
        // A 429 is not retried: the server asked to wait.
        let f = FakeFetcher::new(vec![status(429)]);
        poll_youtube(&mut store, &f, &cfg, CH, false, NOW + 2000).unwrap();
        assert_eq!(f.seen.borrow().len(), 1);
    }

    #[test]
    fn interval_adapts_to_activity_and_backs_off() {
        let cfg = PollConfig::default();
        let iv = |last: Option<i64>, fails| next_interval(&cfg, NOW, last, fails, "x");
        let near = |v: i64, target: i64| (v - target).abs() <= target / 10;

        assert!(near(iv(Some(NOW - 3600), 0), 900));
        assert!(near(iv(Some(NOW - 5 * DAY), 0), 3600));
        assert!(near(iv(Some(NOW - 30 * DAY), 0), 3 * 3600));
        assert!(near(iv(Some(NOW - 400 * DAY), 0), 12 * 3600));
        assert!(near(iv(Some(NOW - 3600), 3), 900 * 8));
        // Backoff never exceeds the cap (plus jitter).
        assert!(near(iv(Some(NOW - 400 * DAY), 9), DAY));
    }

    #[test]
    fn jitter_stays_in_range_and_varies_by_channel() {
        let cfg = PollConfig::default();
        let values: Vec<i64> =
            (0..50).map(|i| next_interval(&cfg, NOW, None, 0, &format!("UC{i}"))).collect();
        assert!(values.iter().all(|v| (810..=990).contains(v)));
        assert!(values.iter().any(|v| *v != values[0]));
    }

    #[test]
    fn stores_items_then_sends_validators_and_handles_304() {
        let mut store = store_with_channel();
        let cfg = PollConfig::default();
        let fetcher = FakeFetcher::new(vec![
            ok(feed("vid00000001", "2026-11-14T08:00:00+00:00"), "\"v1\""),
            status(304),
        ]);

        let first = poll_youtube(&mut store, &fetcher, &cfg, CH, false, NOW).unwrap();
        assert_eq!(first, PollOutcome::Updated { new_items: 1 });
        let channels = store.list_channels(Platform::YouTube).unwrap();
        assert_eq!(channels[0].channel.name, "Kurzgesagt", "name comes from the feed");
        let st = store.poll_state(Platform::YouTube, CH).unwrap().unwrap();
        assert_eq!(st.etag.as_deref(), Some("\"v1\""));
        assert!(st.next_due > NOW);

        let second = poll_youtube(&mut store, &fetcher, &cfg, CH, false, st.next_due).unwrap();
        assert_eq!(second, PollOutcome::NotModified);
        let sent = fetcher.seen.borrow();
        assert_eq!(sent[0].etag, None);
        assert_eq!(sent[1].etag.as_deref(), Some("\"v1\""));
        // The 304 keeps the stored validator.
        let st = store.poll_state(Platform::YouTube, CH).unwrap().unwrap();
        assert_eq!(st.etag.as_deref(), Some("\"v1\""));
        assert_eq!(st.fail_count, 0);
    }

    #[test]
    fn failures_back_off_keep_the_channel_and_reset_on_success() {
        let mut store = store_with_channel();
        let cfg = PollConfig::default();
        let fetcher = FakeFetcher::new(vec![
            status(404),
            Err("timed out".into()),
            ok("<not a feed".into(), "\"bad\""),
            ok(feed("vid00000002", "2026-11-14T08:00:00+00:00"), "\"v2\""),
        ]);

        let mut waits = Vec::new();
        let mut t = NOW;
        for _ in 0..3 {
            let out = poll_youtube(&mut store, &fetcher, &cfg, CH, false, t).unwrap();
            assert!(matches!(out, PollOutcome::Failed { .. }), "{out:?}");
            let st = store.poll_state(Platform::YouTube, CH).unwrap().unwrap();
            waits.push(st.next_due - t);
            t = st.next_due;
        }
        assert!(waits[0] < waits[1] && waits[1] < waits[2], "{waits:?}");
        let st = store.poll_state(Platform::YouTube, CH).unwrap().unwrap();
        assert_eq!(st.fail_count, 3);
        assert_eq!(st.etag, None, "a broken body must not store its etag");
        assert_eq!(store.list_channels(Platform::YouTube).unwrap().len(), 1);

        let out = poll_youtube(&mut store, &fetcher, &cfg, CH, false, t).unwrap();
        assert_eq!(out, PollOutcome::Updated { new_items: 1 });
        assert_eq!(store.poll_state(Platform::YouTube, CH).unwrap().unwrap().fail_count, 0);
    }

    #[test]
    fn youtube_is_never_polled_faster_than_its_cache() {
        let mut store = store_with_channel();
        let fast = PollConfig { base_interval: 60, ..Default::default() };
        let fetcher = FakeFetcher::new(vec![status(500)]);
        poll_youtube(&mut store, &fetcher, &fast, CH, false, NOW).unwrap();
        let st = store.poll_state(Platform::YouTube, CH).unwrap().unwrap();
        // One failure doubles the 15 min floor, minus at most 10% jitter.
        assert!(st.next_due - NOW >= 2 * 900 * 9 / 10);
    }

    #[test]
    fn rss_channels_get_name_picture_and_an_hourly_floor() {
        const URL: &str = "https://framatube.org/feeds/videos.xml?accountName=framasoft";
        let mut store = Store::open_in_memory().unwrap();
        store.upsert_channel(&Channel { platform: Platform::Rss, external_id: URL.into(), name: URL.into() }, NOW).unwrap();
        let body = r#"<?xml version="1.0"?><rss version="2.0" xmlns:media="http://search.yahoo.com/mrss/"><channel><title>Framasoft</title>
<image><url>https://framatube.org/a.png</url></image>
<item><title>Talk</title><link>https://framatube.org/w/abc</link><guid>https://framatube.org/w/abc</guid>
<pubDate>Wed, 24 Jun 2026 22:00:00 GMT</pubDate><media:thumbnail url="https://framatube.org/t.jpg"/></item></channel></rss>"#;
        let f = FakeFetcher::new(vec![ok(body.into(), "W/\"1\"")]);
        let out = poll_rss(&mut store, &f, &PollConfig::default(), URL, NOW).unwrap();
        assert_eq!(out, PollOutcome::Updated { new_items: 1 });
        assert_eq!(f.seen.borrow()[0].url, URL);
        let ch = &store.list_channels(Platform::Rss).unwrap()[0];
        assert_eq!((ch.channel.name.as_str(), ch.avatar_url.as_deref()), ("Framasoft", Some("https://framatube.org/a.png")));
        let feed = store.get_feed(Platform::Rss, &FeedFilter::default(), None, 10).unwrap();
        assert_eq!(feed.items[0].item.url, "https://framatube.org/w/abc");
        let st = store.poll_state(Platform::Rss, URL).unwrap().unwrap();
        assert!(st.next_due - NOW >= 3600 * 9 / 10, "{}", st.next_due - NOW);
    }

    #[test]
    fn retry_after_is_respected() {
        let mut store = store_with_channel();
        let fetcher = FakeFetcher::new(vec![Ok(Response {
            status: 429,
            retry_after: Some(6 * 3600),
            ..Default::default()
        })]);
        poll_youtube(&mut store, &fetcher, &PollConfig::default(), CH, false, NOW).unwrap();
        let st = store.poll_state(Platform::YouTube, CH).unwrap().unwrap();
        assert!(st.next_due - NOW >= 6 * 3600);
    }

    #[test]
    fn only_due_channels_are_polled() {
        let mut store = store_with_channel();
        let other = Channel {
            platform: Platform::YouTube,
            external_id: "UC_other_channel_000000".into(),
            name: "Other".into(),
        };
        store.upsert_channel(&other, NOW).unwrap();
        let later = PollState { next_due: NOW + 600, ..Default::default() };
        store.save_poll_state(Platform::YouTube, &other.external_id, &later).unwrap();

        let fetcher = FakeFetcher::new(vec![status(304)]);
        let polled =
            poll_due_youtube(&mut store, &fetcher, &PollConfig::default(), false, NOW, 10).unwrap();
        assert_eq!(polled.len(), 1);
        assert_eq!(polled[0].0, CH);
        assert!(store.next_due(Platform::YouTube).unwrap().unwrap() > NOW);
    }
}
