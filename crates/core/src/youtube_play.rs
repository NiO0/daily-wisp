//! YouTube streams for mpv, resolved by the app instead of mpv's yt-dlp hook (handover 9).
//!
//! Measured 18 Nov 2026 on a 7.5 h video: googlevideo throttles a request for a large or open-ended
//! byte range to about 55 KiB/s, while ranges of a few MB come at 1-7 MiB/s. mpv's ffmpeg reads one
//! open-ended range, so start-up took ~7 s and seeking back (replay) on a long video crawled.
//! ffmpeg's `request_size` splits the reads into ranges, but after googlevideo's redirect its seeks
//! failed with HTTP 400; on the final (redirected) URL they work. So the app asks yt-dlp once for every
//! format (`-J`), picks the streams itself, follows the redirects, and gives mpv the final URLs with
//! `request_size` set. The same answer carries the video's chapters, which mpv's hook would have added.

use serde_json::Value;

use crate::player::Quality;

/// What mpv plays for one YouTube video.
#[derive(Debug, Clone, PartialEq)]
pub struct Streams {
    /// Video (or the only stream: audio-only quality, or a format with both).
    pub main: String,
    /// Separate audio, when `main` has none.
    pub audio: Option<String>,
    pub id: String,
    pub title: String,
    pub chapters: Vec<Chapter>,
    /// Subtitle tracks, added to mpv once the video plays (`subtitles`).
    pub subtitles: Vec<Subtitle>,
}

/// A subtitle track YouTube offers for a video, for mpv's `sub-add`.
#[derive(Debug, Clone, PartialEq)]
pub struct Subtitle {
    /// A WebVTT file.
    pub url: String,
    /// What the menu shows, e.g. "English" or "English (auto)".
    pub title: String,
    /// Language code, e.g. "en" or "pt-BR".
    pub lang: String,
}

/// The automatic-captions key worth offering: the captions in the video's own language. yt-dlp marks
/// them `<lang>-orig`; without that mark the video's `language`, then English. The ~150 other keys are
/// machine translations of these, too many for a menu.
fn original_captions(info: &Value) -> Option<&str> {
    let auto = info["automatic_captions"].as_object()?;
    let lang = text(info, "language");
    auto.keys()
        .find(|k| k.ends_with("-orig"))
        .or_else(|| auto.keys().find(|k| !lang.is_empty() && *k == lang))
        .or_else(|| auto.keys().find(|k| *k == "en"))
        .map(String::as_str)
}

/// The WebVTT entry (mpv reads it, and YouTube serves it for every language) of one language's formats.
fn vtt(formats: &Value) -> Option<&Value> {
    formats.as_array()?.iter().find(|f| text(f, "ext") == "vtt" && !text(f, "url").is_empty())
}

/// The subtitles to list for a video: every language the uploader added, then the automatic captions in
/// the video's own language (`original_captions`). Languages without WebVTT, and the live chat replay
/// yt-dlp lists among them, are left out.
pub fn subtitles(info: &Value) -> Vec<Subtitle> {
    let mut list = Vec::new();
    for (lang, formats) in info["subtitles"].as_object().into_iter().flatten() {
        if let Some(f) = vtt(formats).filter(|_| lang != "live_chat") {
            let name = text(f, "name");
            let title = if name.is_empty() { lang.clone() } else { name.to_string() };
            list.push(Subtitle { url: text(f, "url").into(), title, lang: lang.clone() });
        }
    }
    if let Some(key) = original_captions(info) {
        if let Some(f) = vtt(&info["automatic_captions"][key]) {
            let lang = key.strip_suffix("-orig").unwrap_or(key);
            // yt-dlp names them "English (Original)": the language is what matters in a menu.
            let name = text(f, "name").trim_end_matches(" (Original)");
            let name = if name.is_empty() { lang } else { name };
            list.push(Subtitle { url: text(f, "url").into(), title: format!("{name} (auto)"), lang: lang.into() });
        }
    }
    list
}

/// One of a video's timeline chapters (the uploader's, or the timestamps in its description: yt-dlp
/// reads both).
#[derive(Debug, Clone, PartialEq)]
pub struct Chapter {
    /// Seconds from the start.
    pub start: f64,
    pub end: Option<f64>,
    pub title: String,
}

/// The chapters in yt-dlp's answer, in order. Entries without a start are skipped.
pub fn chapters(info: &Value) -> Vec<Chapter> {
    let mut list: Vec<Chapter> = info["chapters"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let start = c["start_time"].as_f64()?;
            Some(Chapter { start, end: c["end_time"].as_f64(), title: text(c, "title").trim().to_string() })
        })
        .collect();
    list.sort_by(|a, b| a.start.total_cmp(&b.start));
    list
}

/// The chapters as an FFmpeg metadata file, which mpv reads with `--chapters-file`.
pub fn ffmetadata(chapters: &[Chapter]) -> String {
    // `=`, `;`, `#` and `\` are special in values; a line break would end one.
    let escape = |t: &str| {
        let mut out = String::with_capacity(t.len());
        for ch in t.chars() {
            match ch {
                '=' | ';' | '#' | '\\' => {
                    out.push('\\');
                    out.push(ch);
                }
                '\n' | '\r' => out.push(' '),
                _ => out.push(ch),
            }
        }
        out
    };
    let ms = |s: f64| (s * 1000.0).round() as i64;
    let mut out = String::from(";FFMETADATA1\n");
    for (i, c) in chapters.iter().enumerate() {
        // Without an end time, a chapter ends where the next starts.
        let end = c.end.or_else(|| chapters.get(i + 1).map(|n| n.start)).unwrap_or(c.start).max(c.start);
        out.push_str(&format!(
            "[CHAPTER]\nTIMEBASE=1/1000\nSTART={}\nEND={}\ntitle={}\n",
            ms(c.start),
            ms(end),
            escape(&c.title)
        ));
    }
    out
}

/// A youtube.com or youtu.be video link.
pub fn is_video(url: &str) -> bool {
    let s = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")).unwrap_or(url);
    ["www.youtube.com/watch", "youtube.com/watch", "m.youtube.com/watch", "youtu.be/", "www.youtube.com/shorts/", "youtube.com/shorts/"]
        .iter()
        .any(|p| s.starts_with(p))
}

fn text<'a>(f: &'a Value, key: &str) -> &'a str {
    f[key].as_str().unwrap_or("")
}

fn num(f: &Value, key: &str) -> f64 {
    f[key].as_f64().unwrap_or(0.0)
}

/// Plain HTTPS formats only: HLS and DASH manifests are what the hook path is for.
fn plain(f: &Value) -> bool {
    text(f, "protocol") == "https" && !text(f, "url").is_empty() && !f["has_drm"].as_bool().unwrap_or(false)
}

fn has_video(f: &Value) -> bool {
    !matches!(text(f, "vcodec"), "none" | "")
}

fn has_audio(f: &Value) -> bool {
    !matches!(text(f, "acodec"), "none" | "")
}

fn by<'a>(it: impl Iterator<Item = &'a Value>, key: impl Fn(&Value) -> (f64, f64, f64)) -> Option<&'a Value> {
    it.max_by(|a, b| key(a).partial_cmp(&key(b)).unwrap_or(std::cmp::Ordering::Equal))
}

/// Picks (main, audio) URLs from yt-dlp's `-J` output, by the same rules as
/// `Quality::ytdl_format`: the best video up to the quality's height, AV1 only when nothing else
/// exists, plus the best audio. None for live streams and anything without plain HTTPS formats.
pub fn pick(info: &Value, quality: Quality) -> Option<(String, Option<String>)> {
    if info["is_live"].as_bool().unwrap_or(false) {
        return None;
    }
    let formats: Vec<&Value> = info["formats"].as_array()?.iter().filter(|f| plain(f)).collect();
    let url = |f: &Value| text(f, "url").to_string();
    // The original language first: videos with YouTube's AI dubs list one copy of each audio format per
    // language, the original marked `language_preference` 10 and the dubs -1, and a dub's bitrate is
    // often a little higher (checked 18 Nov 2026), so ranking by bitrate alone played a Russian or Hindi dub.
    // Then Opus (WebM): seeking a 7.5 h video's audio took 1.1-1.5 s against 2.8-4.6 s for m4a.
    let audio = by(formats.iter().copied().filter(|f| has_audio(f) && !has_video(f)), |f| {
        (num(f, "language_preference"), if text(f, "acodec") == "opus" { 1.0 } else { 0.0 }, num(f, "abr").max(num(f, "tbr")))
    });
    let video_only: Vec<&Value> = formats.iter().copied().filter(|f| has_video(f) && !has_audio(f)).collect();
    if quality == Quality::Audio {
        let a = audio.or_else(|| by(formats.iter().copied().filter(|f| has_audio(f)), |f| (-num(f, "height"), num(f, "tbr"), 0.0)))?;
        return Some((url(a), None));
    }
    let fits = |f: &&Value| quality.height().is_none_or(|h| num(f, "height") <= h as f64);
    let rank = |f: &Value| (num(f, "height"), num(f, "fps"), num(f, "tbr"));
    let not_av1 = |f: &&Value| !text(f, "vcodec").starts_with("av01");
    let fitting: Vec<&Value> = video_only.iter().copied().filter(fits).collect();
    let video = by(fitting.iter().copied().filter(not_av1), rank).or_else(|| by(fitting.iter().copied(), rank));
    match (video, audio) {
        (Some(v), Some(a)) => Some((url(v), Some(url(a)))),
        _ => {
            let both: Vec<&Value> = formats.iter().copied().filter(|f| has_video(f) && has_audio(f)).collect();
            let b = by(both.iter().copied().filter(fits), rank).or_else(|| by(both.iter().copied(), |f| (-num(f, "height"), 0.0, 0.0)))?;
            Some((url(b), None))
        }
    }
}

/// The video id in a youtube.com or youtu.be link.
pub fn video_id(url: &str) -> Option<&str> {
    let s = url.split_once("://").map_or(url, |(_, rest)| rest);
    let s = s.strip_prefix("www.").or_else(|| s.strip_prefix("m.")).unwrap_or(s);
    let id = match s.strip_prefix("youtube.com/watch?") {
        Some(query) => query.split('&').find_map(|p| p.strip_prefix("v="))?,
        None => s.strip_prefix("youtu.be/").or_else(|| s.strip_prefix("youtube.com/shorts/"))?,
    };
    let id = id.split(['?', '&', '#', '/']).next().unwrap_or("");
    (!id.is_empty()).then_some(id)
}

/// The parts of yt-dlp's answer that `pick`, `chapters` and `subtitles` read: about 1 MB becomes a few KB per
/// kept video. Of the subtitles only the WebVTT entries stay, and of the automatic captions only the original
/// language's.
fn trim(info: &Value) -> Value {
    let only_vtt = |formats: &Value| -> Value {
        vtt(formats).map(|f| serde_json::json!([{ "ext": "vtt", "url": f["url"], "name": f["name"] }])).unwrap_or(serde_json::json!([]))
    };
    let subtitles: serde_json::Map<String, Value> = info["subtitles"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(lang, _)| *lang != "live_chat")
        .map(|(lang, formats)| (lang.clone(), only_vtt(formats)))
        .collect();
    let captions: serde_json::Map<String, Value> = original_captions(info)
        .map(|key| (key.to_string(), only_vtt(&info["automatic_captions"][key])))
        .into_iter()
        .collect();
    const KEYS: [&str; 10] = ["url", "protocol", "has_drm", "vcodec", "acodec", "height", "fps", "tbr", "abr", "language_preference"];
    let formats: Vec<Value> = info["formats"]
        .as_array()
        .map(|all| {
            all.iter()
                .filter(|f| plain(f))
                .map(|f| KEYS.iter().filter(|k| !f[**k].is_null()).map(|k| (k.to_string(), f[*k].clone())).collect())
                .collect()
        })
        .unwrap_or_default();
    serde_json::json!({
        "id": info["id"], "title": info["title"], "is_live": info["is_live"], "chapters": info["chapters"], "formats": formats,
        "language": info["language"], "subtitles": subtitles, "automatic_captions": captions,
    })
}

/// Resolved videos, shared by the player and the background `Prefetcher`, so a click on a video resolved
/// in the background skips yt-dlp and the redirects.
#[cfg(feature = "http")]
mod cache {
    use std::collections::HashMap;
    use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
    use std::time::{Duration, Instant};

    use serde_json::Value;

    /// How long a resolved video is used: googlevideo links expire about 6 h after yt-dlp got them.
    pub const KEEP: Duration = Duration::from_secs(5 * 3600);

    #[derive(Default)]
    pub struct Cache {
        /// Video id -> trimmed yt-dlp answer.
        videos: HashMap<String, (Instant, Arc<Value>)>,
        /// googlevideo link -> where its redirect ends.
        finals: HashMap<String, (Instant, String)>,
    }

    static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Mutex::default);

    pub fn lock() -> MutexGuard<'static, Cache> {
        CACHE.lock().unwrap_or_else(|e| e.into_inner())
    }

    impl Cache {
        pub fn video(&self, id: &str) -> Option<Arc<Value>> {
            self.videos.get(id).filter(|(at, _)| at.elapsed() < KEEP).map(|(_, v)| v.clone())
        }

        pub fn has(&self, id: &str) -> bool {
            self.video(id).is_some()
        }

        pub fn keep_video(&mut self, id: &str, info: Arc<Value>) {
            self.videos.retain(|_, (at, _)| at.elapsed() < KEEP);
            self.videos.insert(id.to_string(), (Instant::now(), info));
        }

        pub fn final_url(&self, url: &str) -> Option<String> {
            self.finals.get(url).filter(|(at, _)| at.elapsed() < KEEP).map(|(_, f)| f.clone())
        }

        pub fn keep_final(&mut self, url: String, fin: String) {
            self.finals.retain(|_, (at, _)| at.elapsed() < KEEP);
            self.finals.insert(url, (Instant::now(), fin));
        }

        /// Drops a video and its redirects, e.g. after mpv failed to play them.
        pub fn forget(&mut self, id: &str) {
            if let Some((_, info)) = self.videos.remove(id) {
                for f in info["formats"].as_array().into_iter().flatten() {
                    self.finals.remove(f["url"].as_str().unwrap_or(""));
                }
            }
        }
    }
}

/// Forgets what was resolved for `url`, so the next load asks yt-dlp again (mpv failed to play it).
#[cfg(feature = "http")]
pub fn forget(url: &str) {
    if let Some(id) = video_id(url) {
        cache::lock().forget(id);
    }
}

/// Keeps a video yt-dlp answered for, unless it is live (its formats change, and it goes to mpv's hook).
#[cfg(feature = "http")]
fn keep(info: &Value) -> std::sync::Arc<Value> {
    let info = std::sync::Arc::new(trim(info));
    if let Some(id) = info["id"].as_str().filter(|_| !info["is_live"].as_bool().unwrap_or(false)) {
        cache::lock().keep_video(id, info.clone());
    }
    info
}

/// Where a googlevideo link's redirect ends, kept for later. A stream whose redirect can't be followed
/// is still playable from its first URL.
#[cfg(feature = "http")]
fn final_url(http: &crate::http::HttpFetcher, url: String) -> String {
    if let Some(fin) = cache::lock().final_url(&url) {
        return fin;
    }
    match http.final_url(&url) {
        Ok(fin) => {
            cache::lock().keep_final(url, fin.clone());
            fin
        }
        Err(_) => url,
    }
}

/// The chosen streams with their redirects followed, in parallel.
#[cfg(feature = "http")]
fn streams(http: &crate::http::HttpFetcher, info: &Value, quality: Quality) -> Result<Streams, String> {
    let (main, audio) = pick(info, quality).ok_or("no plain HTTPS formats")?;
    let fin = |u: String| final_url(http, u);
    let (main, audio) = std::thread::scope(|s| {
        let a = s.spawn(|| audio.map(fin));
        (fin(main), a.join().ok().flatten())
    });
    let (id, title) = (text(info, "id").to_string(), text(info, "title").to_string());
    Ok(Streams { main, audio, id, title, chapters: chapters(info), subtitles: subtitles(info) })
}

/// Resolves a YouTube link: one yt-dlp call, then each chosen stream's redirect, in parallel; at once
/// when the `Prefetcher` (or an earlier load) already did. Blocking, a few seconds, cut short once
/// `cancelled` returns true. An error means mpv should get the link and use its yt-dlp hook.
#[cfg(feature = "http")]
pub fn resolve(
    http: &crate::http::HttpFetcher,
    url: &str,
    quality: Quality,
    cancelled: &dyn Fn() -> bool,
) -> Result<Streams, String> {
    let id = video_id(url);
    let cached = || id.and_then(|id| cache::lock().video(id));
    let info = match cached() {
        Some(info) => info,
        None => {
            // A `Prefetcher` may already be looking this video up: its answer is taken if it comes first, and
            // this yt-dlp stopped (a click on a card that was still resolving waited for a second lookup).
            let looked_up = crate::ytdlp::video_json(url, &|| cancelled() || cached().is_some())
                .and_then(|json| serde_json::from_str::<Value>(&json).map_err(|e| e.to_string()));
            match looked_up {
                Ok(info) => keep(&info),
                Err(e) => match cached() {
                    Some(info) if !cancelled() => info,
                    _ => return Err(e),
                },
            }
        }
    };
    if cancelled() {
        return Err("cancelled".into());
    }
    streams(http, &info, quality)
}

/// Resolves videos in the background before they are clicked (`want`): the yt-dlp answer and the
/// redirects of the streams for the given quality, kept for `resolve`. Measured 18 Nov 2026: resolving
/// took 2.6-3.1 s per click; from the cache it is a lookup.
#[cfg(feature = "http")]
pub struct Prefetcher {
    queue: std::sync::Arc<(std::sync::Mutex<Wanted>, std::sync::Condvar)>,
}

#[cfg(feature = "http")]
#[derive(Default)]
struct Wanted {
    /// Links still to resolve, most wanted first.
    urls: std::collections::VecDeque<String>,
    quality: Option<Quality>,
    /// Video ids a worker is resolving now.
    busy: std::collections::HashSet<String>,
}

/// Videos per yt-dlp run: they share one start-up, and a newer `want` (the user scrolled) still gets
/// its turn within seconds.
#[cfg(feature = "http")]
const BATCH: usize = 3;
/// yt-dlp runs at a time.
#[cfg(feature = "http")]
const WORKERS: usize = 2;

#[cfg(feature = "http")]
impl Prefetcher {
    pub fn new() -> Prefetcher {
        let queue = std::sync::Arc::new((std::sync::Mutex::new(Wanted::default()), std::sync::Condvar::new()));
        for i in 0..WORKERS {
            let q = queue.clone();
            // A worker that can't start only means fewer videos resolve ahead.
            let _ = std::thread::Builder::new().name(format!("yt-prefetch-{i}")).spawn(move || Self::work(&q));
        }
        Prefetcher { queue }
    }

    /// Resolves these links in the background, first ones first, instead of the ones asked for before.
    /// Videos already resolved, and links that aren't YouTube videos, are skipped.
    pub fn want(&self, urls: Vec<String>, quality: Quality) {
        let (lock, wake) = &*self.queue;
        let mut w = lock.lock().unwrap_or_else(|e| e.into_inner());
        w.urls = urls.into_iter().filter(|u| video_id(u).is_some()).collect();
        w.quality = Some(quality);
        wake.notify_all();
    }

    fn work(queue: &(std::sync::Mutex<Wanted>, std::sync::Condvar)) {
        let http = crate::http::HttpFetcher::with_timeout(std::time::Duration::from_secs(4));
        loop {
            let (batch, quality) = {
                let (lock, wake) = queue;
                let mut w = lock.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    let mut batch = Vec::new();
                    while batch.len() < BATCH {
                        let Some(url) = w.urls.pop_front() else { break };
                        let Some(id) = video_id(&url).map(str::to_string) else { continue };
                        if !w.busy.contains(&id) && !cache::lock().has(&id) {
                            w.busy.insert(id);
                            batch.push(url);
                        }
                    }
                    if let (false, Some(quality)) = (batch.is_empty(), w.quality) {
                        break (batch, quality);
                    }
                    w = wake.wait(w).unwrap_or_else(|e| e.into_inner());
                }
            };
            let _ = crate::ytdlp::each_video_json(&batch, |json| {
                if let Ok(info) = serde_json::from_str::<Value>(json) {
                    let info = keep(&info);
                    let _ = streams(&http, &info, quality);
                }
            });
            let mut w = queue.0.lock().unwrap_or_else(|e| e.into_inner());
            for url in &batch {
                if let Some(id) = video_id(url) {
                    w.busy.remove(id);
                }
            }
        }
    }
}

#[cfg(feature = "http")]
impl Default for Prefetcher {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fmt(id: &str, vcodec: &str, acodec: &str, height: f64, tbr: f64, protocol: &str) -> Value {
        json!({ "format_id": id, "url": format!("u{id}"), "vcodec": vcodec, "acodec": acodec, "height": height,
                "fps": 30, "tbr": tbr, "abr": if vcodec == "none" { tbr } else { 0.0 }, "protocol": protocol })
    }

    fn info() -> Value {
        json!({ "title": "T", "formats": [
            fmt("602", "vp09.00.10.08", "none", 144.0, 2289.0, "m3u8_native"),
            fmt("160", "avc1.4D400C", "none", 144.0, 69.0, "https"),
            fmt("278", "vp9", "none", 144.0, 104.0, "https"),
            fmt("394", "av01.0.00M.08", "none", 144.0, 47.0, "https"),
            fmt("136", "avc1.4d401f", "none", 720.0, 1500.0, "https"),
            fmt("247", "vp9", "none", 720.0, 1200.0, "https"),
            fmt("303", "vp9", "none", 1080.0, 4000.0, "https"),
            fmt("399", "av01.0.08M.08", "none", 1080.0, 2000.0, "https"),
            fmt("140", "none", "mp4a.40.2", 0.0, 129.0, "https"),
            fmt("251", "none", "opus", 0.0, 140.0, "https"),
            fmt("18", "avc1.42001E", "mp4a.40.2", 360.0, 500.0, "https"),
        ]})
    }

    #[test]
    fn picks_streams_like_the_format_selector() {
        let (main, audio) = pick(&info(), Quality::P720).unwrap();
        assert_eq!(main, "u136"); // 720p, not AV1; H.264 136 outranks VP9 247 on bitrate
        assert_eq!(audio.as_deref(), Some("u251"));
        assert_eq!(pick(&info(), Quality::Best).unwrap().0, "u303");
        assert_eq!(pick(&info(), Quality::Audio).unwrap(), ("u251".into(), None));
    }

    #[test]
    fn picks_1440p_and_4k_without_av1() {
        // Above 1080p YouTube has no H.264: VP9 and AV1 only, here AV1 alone at 4K (as some videos do).
        let mut info = info();
        let formats = info["formats"].as_array_mut().unwrap();
        formats.push(fmt("308", "vp9", "none", 1440.0, 6579.0, "https"));
        formats.push(fmt("400", "av01.0.12M.08", "none", 1440.0, 4111.0, "https"));
        formats.push(fmt("401", "av01.0.13M.08", "none", 2160.0, 8844.0, "https"));
        assert_eq!(pick(&info, Quality::P1440).unwrap().0, "u308");
        // 4K exists only as AV1, so the best VP9 under it plays, as with `Best`.
        assert_eq!(pick(&info, Quality::P2160).unwrap().0, "u308");
        assert_eq!(pick(&info, Quality::Best).unwrap().0, "u308");
        info["formats"].as_array_mut().unwrap().push(fmt("315", "vp9", "none", 2160.0, 18518.0, "https"));
        assert_eq!(pick(&info, Quality::P2160).unwrap().0, "u315");
        assert_eq!(pick(&info, Quality::P1440).unwrap().0, "u308");
        assert_eq!(pick(&info, Quality::P1080).unwrap().0, "u303");
    }

    #[test]
    fn picks_the_original_audio_over_ai_dubs() {
        let lang =|id: &str, tbr: f64, pref: f64| {
            let mut f = fmt(id, "none", "opus", 0.0, tbr, "https");
            f["language_preference"] = json!(pref);
            f
        };
        let dubbed = json!({ "formats": [
            fmt("136", "avc1.4d401f", "none", 720.0, 1500.0, "https"),
            lang("251-1", 126.0, -1.0), // Russian dub
            lang("251-22", 134.0, -1.0), // Indonesian dub, highest bitrate
            lang("251-23", 125.0, 10.0), // original
        ]});
        assert_eq!(pick(&dubbed, Quality::P720).unwrap().1.as_deref(), Some("u251-23"));
    }

    #[test]
    fn falls_back_to_a_muxed_format_and_skips_live() {
        let only_muxed = json!({ "formats": [fmt("18", "avc1", "mp4a", 360.0, 500.0, "https")] });
        assert_eq!(pick(&only_muxed, Quality::P1080).unwrap().0, "u18");
        assert!(pick(&json!({ "is_live": true, "formats": info()["formats"] }), Quality::P720).is_none());
        assert!(pick(&json!({ "formats": [fmt("602", "vp9", "none", 144.0, 1.0, "m3u8_native")] }), Quality::P720).is_none());
        assert!(is_video("https://www.youtube.com/watch?v=abc") && is_video("https://youtu.be/abc"));
        assert!(!is_video("https://www.twitch.tv/x"));
    }

    #[test]
    fn reads_video_ids_and_trims_answers() {
        assert_eq!(video_id("https://www.youtube.com/watch?v=abc&t=4"), Some("abc"));
        assert_eq!(video_id("https://www.youtube.com/watch?list=x&v=abc"), Some("abc"));
        assert_eq!(video_id("https://youtu.be/abc?si=1"), Some("abc"));
        assert_eq!(video_id("https://m.youtube.com/shorts/abc"), Some("abc"));
        assert_eq!(video_id("https://www.youtube.com/watch?v="), None);
        assert_eq!(video_id("https://www.twitch.tv/x"), None);
        // The trimmed answer picks the same streams, without the HLS formats.
        let t = trim(&info());
        assert_eq!(pick(&t, Quality::P720), pick(&info(), Quality::P720));
        assert_eq!(t["formats"].as_array().unwrap().len(), info()["formats"].as_array().unwrap().len() - 1);
    }

    #[test]
    fn lists_uploaded_subtitles_and_only_the_original_captions() {
        let f = |ext: &str, lang: &str, name: &str| json!({ "ext": ext, "url": format!("{lang}.{ext}"), "name": name });
        let info = json!({ "language": "en", "formats": [],
            "subtitles": {
                "de-DE": [f("json3", "de-DE", "German"), f("vtt", "de-DE", "German")],
                "en": [f("srv3", "en", "English"), f("vtt", "en", "English")],
                "ja": [f("srv3", "ja", "Japanese")], // no WebVTT
                "live_chat": [f("vtt", "live_chat", "")],
            },
            "automatic_captions": {
                "af": [f("vtt", "af", "Afrikaans")],
                "en-orig": [f("vtt", "en-orig", "English (Original)")],
                "en": [f("vtt", "en", "English")],
            },
        });
        let sub = |url: &str, title: &str, lang: &str| Subtitle { url: url.into(), title: title.into(), lang: lang.into() };
        let want = vec![sub("de-DE.vtt", "German", "de-DE"), sub("en.vtt", "English", "en"), sub("en-orig.vtt", "English (auto)", "en")];
        assert_eq!(subtitles(&info), want);
        // The cached answer keeps exactly what's needed for the same list.
        let t = trim(&info);
        assert_eq!(subtitles(&t), want);
        assert_eq!(t["automatic_captions"].as_object().unwrap().len(), 1);
        // Without an `-orig` key: the video's language, then English; nothing when neither exists.
        let auto = |keys: &[&str], language: &str| {
            let map: serde_json::Map<String, Value> = keys.iter().map(|k| (k.to_string(), json!([f("vtt", k, "")]))).collect();
            subtitles(&json!({ "language": language, "automatic_captions": map }))
        };
        assert_eq!(auto(&["fr", "es", "en"], "es"), vec![sub("es.vtt", "es (auto)", "es")]);
        assert_eq!(auto(&["fr", "en"], ""), vec![sub("en.vtt", "en (auto)", "en")]);
        assert!(auto(&["fr", "de"], "").is_empty());
        assert!(subtitles(&json!({})).is_empty());
    }

    #[test]
    fn reads_chapters_and_writes_ffmetadata() {
        let info = json!({ "chapters": [
            { "start_time": 95.5, "end_time": 300.0, "title": "Part 2; a=b #1" },
            { "start_time": 0.0, "end_time": 95.5, "title": " Intro " },
            { "title": "no start" },
        ], "formats": [] });
        let list = chapters(&info);
        let got: Vec<(f64, &str)> = list.iter().map(|c| (c.start, c.title.as_str())).collect();
        assert_eq!(got, [(0.0, "Intro"), (95.5, "Part 2; a=b #1")]);
        assert_eq!(chapters(&trim(&info)), list); // kept in the cache
        assert_eq!(
            ffmetadata(&list),
            ";FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=95500\ntitle=Intro\n\
             [CHAPTER]\nTIMEBASE=1/1000\nSTART=95500\nEND=300000\ntitle=Part 2\\; a\\=b \\#1\n"
        );
        let open = [Chapter { start: 0.0, end: None, title: "a".into() }, Chapter { start: 5.0, end: None, title: "b\nc".into() }];
        let text = ffmetadata(&open);
        assert!(text.contains("START=0\nEND=5000\ntitle=a\n"));
        assert!(text.ends_with("START=5000\nEND=5000\ntitle=b c\n"));
        assert!(chapters(&json!({})).is_empty());
    }
}
