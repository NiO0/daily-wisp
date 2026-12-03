//! Twitch stream URLs without yt-dlp: one GQL request for a playback token, one for the master playlist,
//! then the variant for the chosen quality goes straight to mpv. About 1 s instead of yt-dlp's 2+ s
//! [measured 17 Nov 2026: 615 ms + 332 ms with curl, yt-dlp 2236 ms].
//!
//! The requests copy yt-dlp's Twitch extractor (Nov 2026: its web client ID, `playerType: "site"`). Twitch
//! changes these from time to time; any failure here falls back to yt-dlp, which gets fixed upstream.
//! Only H.264 is requested, for the same reason the YouTube formats avoid AV1 (handover 9).
//!
//! Parsing is pure and tested; the network calls need the `http` feature.

use serde_json::{json, Value};

use crate::player::Quality;
use crate::twitch::encode_query;

pub const GQL_URL: &str = "https://gql.twitch.tv/gql";
pub const USHER: &str = "https://usher.ttvnw.net";
/// The web player's public client ID, as yt-dlp sends it (not the user's own Helix app).
pub const WEB_CLIENT_ID: &str = "ue6666qo983tsx6so1t0vnawi233wa";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A channel's live stream, by login.
    Live(String),
    /// A past broadcast, by video id.
    Vod(String),
}

/// What a twitch.tv link plays: `twitch.tv/<login>` or `twitch.tv/videos/<id>`. Anything else is None.
pub fn target(url: &str) -> Option<Target> {
    let s = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
    let s = ["www.twitch.tv/", "m.twitch.tv/", "twitch.tv/"].iter().find_map(|p| s.strip_prefix(p))?;
    let mut parts = s.split(['?', '#']).next().unwrap_or_default().split('/');
    let first = parts.next().unwrap_or_default();
    if first == "videos" {
        let id = parts.next().unwrap_or_default();
        return (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then(|| Target::Vod(id.into()));
    }
    let login = first.to_lowercase();
    let valid = (1..=25).contains(&login.len()) && login.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    let rest = parts.next().unwrap_or_default();
    (valid && rest.is_empty() && !["directory", "search", "settings"].contains(&login.as_str())).then_some(Target::Live(login))
}

fn token_field(target: &Target) -> &'static str {
    match target {
        Target::Live(_) => "streamPlaybackAccessToken",
        Target::Vod(_) => "videoPlaybackAccessToken",
    }
}

/// The GQL request body for a playback token. Logins and ids are checked by `target`, so they need no
/// escaping inside the query.
pub fn token_request(target: &Target) -> String {
    let (param, id) = match target {
        Target::Live(login) => ("channelName", login),
        Target::Vod(id) => ("id", id),
    };
    let query = format!(
        r#"{{{}({param}:"{id}",params:{{platform:"web",playerBackend:"mediaplayer",playerType:"site"}}){{value signature}}}}"#,
        token_field(target)
    );
    json!({ "query": query }).to_string()
}

/// The token's (value, signature). A missing token means the channel or video does not exist.
pub fn parse_token(body: &str, target: &Target) -> Result<(String, String), String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("Twitch sent a bad token reply: {e}"))?;
    let t = &v["data"][token_field(target)];
    match (t["value"].as_str(), t["signature"].as_str()) {
        (Some(value), Some(sig)) => Ok((value.into(), sig.into())),
        _ => Err("Twitch sent no playback token".into()),
    }
}

/// The master playlist URL. `p` is a cache buster, as the web player sends it.
pub fn usher_url(target: &Target, value: &str, sig: &str, p: u32) -> String {
    let path = match target {
        Target::Live(login) => format!("api/channel/hls/{login}.m3u8"),
        Target::Vod(id) => format!("vod/{id}.m3u8"),
    };
    format!(
        "{USHER}/{path}?allow_source=true&allow_audio_only=true&platform=web&player=twitchweb\
         &supported_codecs=h264&playlist_include_framerate=true&p={p}&sig={}&token={}",
        encode_query(sig),
        encode_query(value)
    )
}

/// One entry of a master playlist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variant {
    /// None for audio only.
    pub height: Option<u32>,
    pub bandwidth: u64,
    pub url: String,
}

/// An `#EXT-X-STREAM-INF` attribute. Values here hold no commas except quoted CODECS, which is skipped.
fn attr<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let i = line.find(&format!("{key}="))? + key.len() + 1;
    let rest = &line[i..];
    match rest.strip_prefix('"') {
        Some(q) => q.split('"').next(),
        None => rest.split(',').next(),
    }
}

/// The variants of a master playlist, each the `#EXT-X-STREAM-INF` line plus the URL after it.
pub fn parse_master(body: &str) -> Vec<Variant> {
    let mut out = Vec::new();
    let mut lines = body.lines().map(str::trim);
    while let Some(line) = lines.next() {
        let Some(inf) = line.strip_prefix("#EXT-X-STREAM-INF:") else { continue };
        let Some(url) = lines.next().filter(|l| l.starts_with("http")) else { continue };
        let audio_only = attr(inf, "VIDEO") == Some("audio_only");
        let height = attr(inf, "RESOLUTION").and_then(|r| r.split('x').nth(1)?.parse().ok()).filter(|_| !audio_only);
        let bandwidth = attr(inf, "BANDWIDTH").and_then(|b| b.parse().ok()).unwrap_or(0);
        out.push(Variant { height, bandwidth, url: url.into() });
    }
    out
}

/// The variant for `quality`: the best one within its height, the smallest video when none fits, and
/// audio only (or else the smallest) for `Audio`.
pub fn pick(variants: &[Variant], quality: Quality) -> Option<&Variant> {
    let video = || variants.iter().filter(|v| v.height.is_some());
    let smallest = || video().min_by_key(|v| (v.height, v.bandwidth));
    match (quality, quality.height()) {
        (Quality::Audio, _) => variants.iter().find(|v| v.height.is_none()).or_else(smallest),
        (_, Some(h)) => video().filter(|v| v.height <= Some(h)).max_by_key(|v| (v.height, v.bandwidth)).or_else(smallest),
        (_, None) => video().max_by_key(|v| (v.height, v.bandwidth)),
    }
}

/// The playlist URL mpv can open directly for a Twitch link, or why there is none (not a Twitch link,
/// offline, a network error). Blocking: two requests.
#[cfg(feature = "http")]
pub fn resolve(http: &crate::http::HttpFetcher, url: &str, quality: Quality) -> Result<String, String> {
    let target = target(url).ok_or("not a Twitch stream link")?;
    let headers = [("Client-ID", WEB_CLIENT_ID), ("Content-Type", "text/plain;charset=UTF-8")];
    let (status, body) = http.post_text(GQL_URL, &headers, &token_request(&target))?;
    if status != 200 {
        return Err(format!("Twitch token request: HTTP {status}"));
    }
    let (value, sig) = parse_token(&body, &target)?;
    // Any number works; the clock is random enough for a cache buster.
    let p = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    let (status, body) = http.get_text(&usher_url(&target, &value, &sig, p % 9_000_000 + 1_000_000), &[])?;
    // 404: offline (live) or gone (VOD); 403: subscriber-only.
    if status != 200 {
        return Err(format!("Twitch playlist: HTTP {status}"));
    }
    let variants = parse_master(&body);
    pick(&variants, quality).map(|v| v.url.clone()).ok_or_else(|| "Twitch sent an empty playlist".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_from_links() {
        assert_eq!(target("https://www.twitch.tv/GamesDoneQuick"), Some(Target::Live("gamesdonequick".into())));
        assert_eq!(target("https://twitch.tv/videos/335921245?t=1h"), Some(Target::Vod("335921245".into())));
        assert_eq!(target("https://m.twitch.tv/some_one#chat"), Some(Target::Live("some_one".into())));
        for url in [
            "https://www.youtube.com/watch?v=x",
            "https://www.twitch.tv/videos/abc",
            "https://www.twitch.tv/someone/clip/Abc",
            "https://www.twitch.tv/directory",
            "twitch.tv/someone",
        ] {
            assert_eq!(target(url), None, "{url}");
        }
    }

    #[test]
    fn token_request_and_reply() {
        let live = Target::Live("abc".into());
        let body: Value = serde_json::from_str(&token_request(&live)).unwrap();
        assert!(body["query"].as_str().unwrap().starts_with(r#"{streamPlaybackAccessToken(channelName:"abc","#));
        let vod = Target::Vod("12".into());
        assert!(token_request(&vod).contains(r#"videoPlaybackAccessToken(id:\"12\""#));

        let reply = r#"{"data":{"streamPlaybackAccessToken":{"value":"{\"a\":1}","signature":"s1"}}}"#;
        assert_eq!(parse_token(reply, &live), Ok((r#"{"a":1}"#.into(), "s1".into())));
        assert!(parse_token(r#"{"data":{"streamPlaybackAccessToken":null}}"#, &live).is_err());
        assert!(parse_token("<html>", &live).is_err());

        let u = usher_url(&live, r#"{"a":1}"#, "s1", 1234567);
        assert!(u.starts_with("https://usher.ttvnw.net/api/channel/hls/abc.m3u8?"));
        assert!(u.ends_with("&p=1234567&sig=s1&token=%7B%22a%22%3A1%7D"));
        assert!(usher_url(&vod, "v", "s", 1).starts_with("https://usher.ttvnw.net/vod/12.m3u8?"));
    }

    /// Shape of a real master playlist (17 Nov 2026), URLs shortened.
    const MASTER: &str = r#"#EXTM3U
#EXT-X-TWITCH-INFO:NODE="x",SERVER-TIME="1794869236.27"
#EXT-X-MEDIA:TYPE=VIDEO,GROUP-ID="1080p60",NAME="1080p60",AUTOSELECT=YES,DEFAULT=YES
#EXT-X-STREAM-INF:BANDWIDTH=8042999,RESOLUTION=1920x1080,CODECS="avc1.4D401F,mp4a.40.2",VIDEO="1080p60",FRAME-RATE=60.000
https://euc11.playlist.ttvnw.net/v1/playlist/1080.m3u8
#EXT-X-MEDIA:TYPE=VIDEO,GROUP-ID="720p60",NAME="720p60",AUTOSELECT=YES,DEFAULT=YES
#EXT-X-STREAM-INF:BANDWIDTH=3322199,RESOLUTION=1280x720,CODECS="avc1.4D401F,mp4a.40.2",VIDEO="720p60",FRAME-RATE=60.000
https://euc11.playlist.ttvnw.net/v1/playlist/720.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=627900,RESOLUTION=640x360,CODECS="avc1.4D401F,mp4a.40.2",VIDEO="360p30",FRAME-RATE=30.000
https://euc11.playlist.ttvnw.net/v1/playlist/360.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=216299,RESOLUTION=284x160,CODECS="avc1.4D401F,mp4a.40.2",VIDEO="160p30",FRAME-RATE=30.000
https://euc11.playlist.ttvnw.net/v1/playlist/160.m3u8
#EXT-X-MEDIA:TYPE=VIDEO,GROUP-ID="audio_only",NAME="audio_only",AUTOSELECT=NO,DEFAULT=NO
#EXT-X-STREAM-INF:BANDWIDTH=160000,CODECS="mp4a.40.2",VIDEO="audio_only"
https://euc11.playlist.ttvnw.net/v1/playlist/audio.m3u8
"#;

    #[test]
    fn master_playlist_and_quality() {
        let v = parse_master(MASTER);
        assert_eq!(v.len(), 5);
        assert_eq!(v[0], Variant { height: Some(1080), bandwidth: 8042999, url: "https://euc11.playlist.ttvnw.net/v1/playlist/1080.m3u8".into() });
        assert_eq!(v[4].height, None);
        let picked = |q| pick(&v, q).map(|v| v.url.rsplit('/').next().unwrap().to_string());
        assert_eq!(picked(Quality::Best).as_deref(), Some("1080.m3u8"));
        assert_eq!(picked(Quality::P1080).as_deref(), Some("1080.m3u8"));
        assert_eq!(picked(Quality::P720).as_deref(), Some("720.m3u8"));
        // No 480p variant: the best below it.
        assert_eq!(picked(Quality::P480).as_deref(), Some("360.m3u8"));
        assert_eq!(picked(Quality::Audio).as_deref(), Some("audio.m3u8"));
        // Nothing small enough: the smallest video.
        let big = &v[..2];
        assert_eq!(pick(big, Quality::P360).map(|v| v.height), Some(Some(720)));
        assert_eq!(pick(&[], Quality::Best), None);
    }
}
