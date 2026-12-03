//! Twitch through the official Helix API (handover 4.2 and 5).
//!
//! Login is the Device Code Grant for a **public** client: the user registers their own Twitch app (no
//! secret), the app shows a code, and the user approves it on twitch.tv/activate. The only scope is
//! `user:read:follows`. Verified against Twitch's docs (Nov 2026): access tokens last about 4 hours;
//! a public client's refresh tokens expire after 30 days and are **single use**, so refresh in one place
//! and store the new pair right away.
//!
//! Live streams are transient and never stored; past broadcasts (VODs) are stored as `ItemKind::Vod`
//! items, polled per channel with the same adaptive intervals as YouTube.
//!
//! JSON parsing is pure and tested; the network calls need the `http` feature.

use serde_json::Value;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use crate::import::ImportedChannel;
use crate::model::{Item, ItemKind, Platform};
use crate::poll::{next_interval, PollConfig, PollOutcome};
use crate::store::Store;

pub const SCOPES: &str = "user:read:follows";
pub const DEVICE_URL: &str = "https://id.twitch.tv/oauth2/device";
pub const TOKEN_URL: &str = "https://id.twitch.tv/oauth2/token";
pub const VALIDATE_URL: &str = "https://id.twitch.tv/oauth2/validate";
pub const HELIX: &str = "https://api.twitch.tv/helix";
/// Size requested for thumbnails: about a feed card, like YouTube's mqdefault.
const THUMB_W: &str = "320";
const THUMB_H: &str = "180";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceCode {
    pub device_code: String,
    /// What the user types on twitch.tv/activate.
    pub user_code: String,
    /// twitch.tv/activate with the code already filled in.
    pub verification_uri: String,
    pub expires_at: i64,
    /// Seconds between token polls.
    pub interval: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tokens {
    pub access: String,
    pub refresh: String,
    pub expires_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenPoll {
    /// The user has not approved yet.
    Pending,
    Granted(Tokens),
    /// Expired, denied or unknown: start over with a new code.
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub user_id: String,
    pub login: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveStream {
    pub user_id: String,
    pub login: String,
    pub name: String,
    pub title: String,
    pub game: String,
    pub viewers: u32,
    pub started_at: i64,
    /// Changes every few minutes on Twitch's side under the same URL (handover 6).
    pub thumbnail_url: String,
}

impl LiveStream {
    pub fn url(&self) -> String {
        format!("https://www.twitch.tv/{}", self.login)
    }
}

/// One "Search Channels" result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelResult {
    pub id: String,
    pub login: String,
    pub name: String,
    pub game: String,
    pub live: bool,
    /// The stream title (Twitch keeps the last one while offline).
    pub title: String,
    /// Profile picture.
    pub avatar_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiError {
    /// 401: the token is invalid or expired. Refresh, or log in again.
    Unauthorized,
    Other(String),
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ApiError::Unauthorized => write!(f, "Twitch login expired"),
            ApiError::Other(e) => write!(f, "{e}"),
        }
    }
}

fn json(body: &str) -> Result<Value, ApiError> {
    serde_json::from_str(body).map_err(|e| ApiError::Other(format!("unreadable reply: {e}")))
}

fn text(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or_default().to_string()
}

fn time(s: &str) -> Option<i64> {
    OffsetDateTime::parse(s, &Rfc3339).ok().map(|t| t.unix_timestamp())
}

pub fn parse_device_code(body: &str, now: i64) -> Result<DeviceCode, ApiError> {
    let v = json(body)?;
    let code = DeviceCode {
        device_code: text(&v, "device_code"),
        user_code: text(&v, "user_code"),
        verification_uri: text(&v, "verification_uri"),
        expires_at: now + v.get("expires_in").and_then(Value::as_i64).unwrap_or(1800),
        interval: v.get("interval").and_then(Value::as_u64).unwrap_or(5).max(1),
    };
    if code.device_code.is_empty() || code.user_code.is_empty() {
        return Err(ApiError::Other(error_message(&v).unwrap_or_else(|| "no device code in reply".into())));
    }
    Ok(code)
}

fn error_message(v: &Value) -> Option<String> {
    v.get("message").and_then(Value::as_str).map(str::to_string)
}

/// Token endpoint reply, for both the device-code poll and a refresh.
pub fn parse_token_reply(status: u16, body: &str, now: i64) -> TokenPoll {
    let Ok(v) = serde_json::from_str::<Value>(body) else {
        return TokenPoll::Failed(format!("HTTP {status}"));
    };
    let access = text(&v, "access_token");
    if status == 200 && !access.is_empty() {
        return TokenPoll::Granted(Tokens {
            access,
            refresh: text(&v, "refresh_token"),
            expires_at: now + v.get("expires_in").and_then(Value::as_i64).unwrap_or(3600),
        });
    }
    match error_message(&v) {
        Some(m) if m == "authorization_pending" => TokenPoll::Pending,
        Some(m) => TokenPoll::Failed(m),
        None => TokenPoll::Failed(format!("HTTP {status}")),
    }
}

pub fn parse_account(body: &str) -> Result<Account, ApiError> {
    let v = json(body)?;
    let account = Account { user_id: text(&v, "user_id"), login: text(&v, "login") };
    if account.user_id.is_empty() {
        return Err(ApiError::Other("no user in reply".into()));
    }
    Ok(account)
}

/// `{width}` / `%{width}` placeholders filled with the card size. Empty stays None (a VOD still recording).
pub fn thumbnail(url: &str) -> Option<String> {
    if url.is_empty() {
        return None;
    }
    let url = url.replace("%{width}", THUMB_W).replace("%{height}", THUMB_H);
    Some(url.replace("{width}", THUMB_W).replace("{height}", THUMB_H))
}

/// Helix VOD durations: "3h8m33s", "45m2s", "59s".
pub fn parse_duration(s: &str) -> Option<u32> {
    let mut total = 0u32;
    let mut n = 0u32;
    let mut any = false;
    for c in s.chars() {
        match c {
            '0'..='9' => n = n.checked_mul(10)?.checked_add(c.to_digit(10)?)?,
            'h' => { total += n * 3600; n = 0; any = true; }
            'm' => { total += n * 60; n = 0; any = true; }
            's' => { total += n; n = 0; any = true; }
            _ => return None,
        }
    }
    any.then_some(total)
}

/// One page of a Helix list: its `data` array and the cursor for the next page.
fn page(body: &str) -> Result<(Vec<Value>, Option<String>), ApiError> {
    let v = json(body)?;
    let data = v.get("data").and_then(Value::as_array).cloned().unwrap_or_default();
    let cursor = v.pointer("/pagination/cursor").and_then(Value::as_str).filter(|c| !c.is_empty()).map(str::to_string);
    Ok((data, cursor))
}

/// `channels/followed` page: broadcaster id and display name.
pub fn parse_follows(body: &str) -> Result<(Vec<ImportedChannel>, Option<String>), ApiError> {
    let (data, cursor) = page(body)?;
    let channels = data
        .iter()
        .map(|d| ImportedChannel { external_id: text(d, "broadcaster_id"), name: text(d, "broadcaster_name") })
        .filter(|c| !c.external_id.is_empty())
        .collect();
    Ok((channels, cursor))
}

pub fn parse_streams(body: &str) -> Result<(Vec<LiveStream>, Option<String>), ApiError> {
    let (data, cursor) = page(body)?;
    let streams = data
        .iter()
        .filter(|d| text(d, "type") == "live")
        .map(|d| LiveStream {
            user_id: text(d, "user_id"),
            login: text(d, "user_login"),
            name: text(d, "user_name"),
            title: text(d, "title"),
            game: text(d, "game_name"),
            viewers: d.get("viewer_count").and_then(Value::as_u64).unwrap_or(0) as u32,
            started_at: time(&text(d, "started_at")).unwrap_or(0),
            thumbnail_url: thumbnail(&text(d, "thumbnail_url")).unwrap_or_default(),
        })
        .collect();
    Ok((streams, cursor))
}

pub fn parse_channel_search(body: &str) -> Result<Vec<ChannelResult>, ApiError> {
    let (data, _) = page(body)?;
    Ok(data
        .iter()
        .map(|d| ChannelResult {
            id: text(d, "id"),
            login: text(d, "broadcaster_login"),
            name: text(d, "display_name"),
            game: text(d, "game_name"),
            live: d.get("is_live").and_then(Value::as_bool).unwrap_or(false),
            title: text(d, "title"),
            avatar_url: text(d, "thumbnail_url"),
        })
        .filter(|c| !c.id.is_empty())
        .collect())
}

/// The channel login in what was typed: a name, `@name`, or a channel link (any tab). Twitch logins are
/// letters, digits and `_`, at most 25 long. A video link names no channel and is refused.
pub fn parse_login(input: &str) -> Result<String, String> {
    let s = input.trim();
    let s = s.strip_prefix("https://").or_else(|| s.strip_prefix("http://")).unwrap_or(s);
    let s = ["www.twitch.tv/", "m.twitch.tv/", "twitch.tv/"].iter().find_map(|p| s.strip_prefix(p)).unwrap_or(s);
    let s = s.strip_prefix('@').unwrap_or(s);
    let login = s.split(['/', '?', '#']).next().unwrap_or_default().to_lowercase();
    let valid = (1..=25).contains(&login.len()) && login.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if !valid || ["videos", "directory", "search"].contains(&login.as_str()) || s.contains(' ') {
        return Err("Type a Twitch channel's name (like gamesdonequick) or paste its link.".into());
    }
    Ok(login)
}

/// Percent-encodes a query string value (RFC 3986 unreserved characters stay as they are).
pub fn encode_query(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

pub fn parse_videos(body: &str, now: i64) -> Result<Vec<Item>, ApiError> {
    let (data, _) = page(body)?;
    Ok(data
        .iter()
        .filter_map(|d| {
            let id = text(d, "id");
            let published_at = time(&text(d, "created_at"))?;
            (!id.is_empty()).then(|| Item {
                platform: Platform::Twitch,
                url: text(d, "url"),
                external_id: id,
                channel_id: text(d, "user_id"),
                channel_name: text(d, "user_name"),
                title: text(d, "title"),
                description: text(d, "description"),
                published_at,
                kind: ItemKind::Vod,
                thumbnail_url: thumbnail(&text(d, "thumbnail_url")),
                duration_secs: parse_duration(&text(d, "duration")),
                seen: false,
                fetched_at: now,
            })
        })
        .collect())
}

/// Makes the followed Twitch channels match `follows`: adds new ones, renames known ones, and removes
/// those no longer followed on Twitch, except channels added by hand. Returns (added, removed).
pub fn sync_follows(store: &Store, follows: &[ImportedChannel], now: i64) -> crate::Result<(usize, usize)> {
    let diff = store.preview_import_diff(Platform::Twitch, follows)?;
    let remove: Vec<String> = diff.removed.iter().filter(|c| !c.manual).map(|c| c.external_id.clone()).collect();
    store.apply_import(Platform::Twitch, &diff.new, &remove, now)?;
    for c in follows.iter().filter(|c| !c.name.is_empty()) {
        store.rename_channel(Platform::Twitch, &c.external_id, &c.name)?;
    }
    Ok((diff.new.len(), remove.len()))
}

/// Checks one channel's past broadcasts with `fetch` and stores them, with the same poll state, adaptive
/// interval and backoff as YouTube channels. A failed fetch never returns `Err` (that is the database).
pub fn poll_vods(
    store: &mut Store,
    cfg: &PollConfig,
    channel_id: &str,
    now: i64,
    fetch: &dyn Fn(&str) -> Result<Vec<Item>, ApiError>,
) -> crate::Result<PollOutcome> {
    let mut state = store.poll_state(Platform::Twitch, channel_id)?.unwrap_or_default();
    let outcome = match fetch(channel_id) {
        Ok(items) => PollOutcome::Updated { new_items: store.upsert_items(&items)? },
        Err(e) => PollOutcome::Failed { reason: e.to_string() },
    };
    state.last_checked = Some(now);
    state.fail_count = match outcome {
        PollOutcome::Failed { .. } => state.fail_count.saturating_add(1),
        _ => 0,
    };
    let last_upload = store.last_upload(Platform::Twitch, channel_id)?;
    state.next_due = now + next_interval(cfg, now, last_upload, state.fail_count, channel_id);
    store.save_poll_state(Platform::Twitch, channel_id, &state)?;
    Ok(outcome)
}

/// Blocking Helix client for one registered app. Call it off the UI thread.
#[cfg(feature = "http")]
pub struct Helix {
    http: crate::http::HttpFetcher,
    client_id: String,
}

#[cfg(feature = "http")]
impl Helix {
    pub fn new(client_id: &str) -> Self {
        Helix { http: crate::http::HttpFetcher::new(), client_id: client_id.trim().to_string() }
    }

    /// `Unauthorized` here means Twitch does not accept the Client ID (400 "invalid client").
    pub fn start_device_login(&self, now: i64) -> Result<DeviceCode, ApiError> {
        let (status, body) = self
            .http
            .post_form(DEVICE_URL, &[("client_id", &self.client_id), ("scopes", SCOPES)])
            .map_err(ApiError::Other)?;
        match parse_device_code(&body, now) {
            Err(_) if status == 400 => Err(ApiError::Unauthorized),
            r => r,
        }
    }

    /// One poll of the token endpoint; wait `DeviceCode::interval` seconds between calls.
    pub fn poll_device_login(&self, code: &DeviceCode, now: i64) -> TokenPoll {
        let form = [
            ("client_id", self.client_id.as_str()),
            ("scopes", SCOPES),
            ("device_code", code.device_code.as_str()),
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
        ];
        match self.http.post_form(TOKEN_URL, &form) {
            Ok((status, body)) => parse_token_reply(status, &body, now),
            // Offline for a moment: keep waiting, the code is still valid.
            Err(_) => TokenPoll::Pending,
        }
    }

    /// Public clients refresh without a secret. The old refresh token stops working once this succeeds.
    /// `Unauthorized` means Twitch refused it (expired after 30 days, or revoked): log in again. `Other`
    /// is a network problem; the stored tokens are still good.
    pub fn refresh(&self, refresh_token: &str, now: i64) -> Result<Tokens, ApiError> {
        let form = [
            ("client_id", self.client_id.as_str()),
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
        ];
        let (status, body) = self.http.post_form(TOKEN_URL, &form).map_err(ApiError::Other)?;
        match parse_token_reply(status, &body, now) {
            TokenPoll::Granted(t) => Ok(t),
            _ if status == 400 || status == 401 => Err(ApiError::Unauthorized),
            TokenPoll::Pending => Err(ApiError::Other(format!("HTTP {status}"))),
            TokenPoll::Failed(m) => Err(ApiError::Other(m)),
        }
    }

    /// Who the token belongs to.
    pub fn validate(&self, access: &str) -> Result<Account, ApiError> {
        let auth = format!("OAuth {access}");
        let (status, body) = self.http.get_text(VALIDATE_URL, &[("Authorization", &auth)]).map_err(ApiError::Other)?;
        if status == 401 {
            return Err(ApiError::Unauthorized);
        }
        parse_account(&body)
    }

    fn get(&self, path: &str, access: &str) -> Result<String, ApiError> {
        let auth = format!("Bearer {access}");
        let url = format!("{HELIX}/{path}");
        let (status, body) = self
            .http
            .get_text(&url, &[("Client-Id", &self.client_id), ("Authorization", &auth)])
            .map_err(ApiError::Other)?;
        match status {
            200 => Ok(body),
            401 => Err(ApiError::Unauthorized),
            s => Err(ApiError::Other(format!("HTTP {s}"))),
        }
    }

    /// Every channel the user follows (100 per request).
    pub fn followed_channels(&self, user_id: &str, access: &str) -> Result<Vec<ImportedChannel>, ApiError> {
        let mut all = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let mut path = format!("channels/followed?user_id={user_id}&first=100");
            if let Some(c) = &after {
                path += &format!("&after={c}");
            }
            let (channels, cursor) = parse_follows(&self.get(&path, access)?)?;
            all.extend(channels);
            match cursor {
                Some(c) if Some(&c) != after.as_ref() => after = Some(c),
                _ => return Ok(all),
            }
        }
    }

    /// Followed channels that are live now, most viewers first (Twitch's order).
    pub fn followed_streams(&self, user_id: &str, access: &str) -> Result<Vec<LiveStream>, ApiError> {
        let mut all = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let mut path = format!("streams/followed?user_id={user_id}&first=100");
            if let Some(c) = &after {
                path += &format!("&after={c}");
            }
            let (streams, cursor) = parse_streams(&self.get(&path, access)?)?;
            all.extend(streams);
            match cursor {
                Some(c) if Some(&c) != after.as_ref() => after = Some(c),
                _ => return Ok(all),
            }
        }
    }

    /// Which of these channels are live, one request per 100 ids. Covers channels added in the app as well
    /// as those followed on Twitch (`streams/followed` only knows the latter).
    pub fn streams_for(&self, user_ids: &[String], access: &str) -> Result<Vec<LiveStream>, ApiError> {
        let mut all = Vec::new();
        for chunk in user_ids.chunks(100) {
            let ids: Vec<String> = chunk.iter().map(|id| format!("user_id={}", encode_query(id))).collect();
            let (streams, _) = parse_streams(&self.get(&format!("streams?first=100&{}", ids.join("&")), access)?)?;
            all.extend(streams);
        }
        // Most viewers first, like Twitch's own order within one request.
        all.sort_by_key(|s| std::cmp::Reverse(s.viewers));
        Ok(all)
    }

    /// Twitch channels matching `query`, live ones included.
    pub fn search_channels(&self, query: &str, access: &str, count: u32) -> Result<Vec<ChannelResult>, ApiError> {
        let path = format!("search/channels?query={}&first={count}", encode_query(query));
        parse_channel_search(&self.get(&path, access)?)
    }

    /// Live streams for a search, most viewers first. Helix has no stream or video search, so this finds
    /// live channels matching `query` and then asks for their streams (thumbnail, viewers, start time).
    pub fn search_live(&self, query: &str, access: &str, count: u32) -> Result<Vec<LiveStream>, ApiError> {
        let path = format!("search/channels?query={}&first={count}&live_only=true", encode_query(query));
        let ids: Vec<String> = parse_channel_search(&self.get(&path, access)?)?
            .into_iter()
            .filter(|c| c.live)
            .map(|c| c.id)
            .collect();
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        self.streams_for(&ids, access)
    }

    /// A channel's latest past broadcasts.
    pub fn videos(&self, user_id: &str, access: &str, count: u32, now: i64) -> Result<Vec<Item>, ApiError> {
        let body = self.get(&format!("videos?user_id={user_id}&type=archive&first={count}"), access)?;
        parse_videos(&body, now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Channel;

    #[test]
    fn logins_from_names_and_links() {
        for input in ["kiwo", "@Kiwo", " https://www.twitch.tv/kiwo ", "twitch.tv/kiwo/videos?filter=archives", "m.twitch.tv/kiwo"] {
            assert_eq!(parse_login(input).as_deref(), Ok("kiwo"), "{input}");
        }
        for input in ["", "two words", "https://www.twitch.tv/videos/123", "twitch.tv/directory", "a-b"] {
            assert!(parse_login(input).is_err(), "{input}");
        }
    }

    #[test]
    fn device_code_and_token_replies() {
        let body = r#"{"device_code":"ike3","expires_in":1800,"interval":5,"user_code":"ABCDEFGH",
            "verification_uri":"https://www.twitch.tv/activate?public=true&device-code=ABCDEFGH"}"#;
        let code = parse_device_code(body, 100).unwrap();
        assert_eq!((code.user_code.as_str(), code.expires_at, code.interval), ("ABCDEFGH", 1900, 5));
        assert!(parse_device_code(r#"{"status":400,"message":"invalid client"}"#, 0).is_err());

        assert_eq!(parse_token_reply(400, r#"{"status":400,"message":"authorization_pending"}"#, 0), TokenPoll::Pending);
        assert_eq!(
            parse_token_reply(400, r#"{"status":400,"message":"invalid device code"}"#, 0),
            TokenPoll::Failed("invalid device code".into())
        );
        let ok = r#"{"access_token":"a","expires_in":14820,"refresh_token":"r","scope":["user:read:follows"],"token_type":"bearer"}"#;
        assert_eq!(
            parse_token_reply(200, ok, 10),
            TokenPoll::Granted(Tokens { access: "a".into(), refresh: "r".into(), expires_at: 14830 })
        );
        assert_eq!(parse_token_reply(502, "<html>", 0), TokenPoll::Failed("HTTP 502".into()));
    }

    #[test]
    fn durations_and_thumbnails() {
        assert_eq!(parse_duration("3h8m33s"), Some(3 * 3600 + 8 * 60 + 33));
        assert_eq!(parse_duration("59s"), Some(59));
        assert_eq!(parse_duration(""), None);
        assert_eq!(parse_duration("1x"), None);
        assert_eq!(
            thumbnail("https://static-cdn.jtvnw.net/cf_vods/x/thumb0-%{width}x%{height}.jpg").unwrap(),
            "https://static-cdn.jtvnw.net/cf_vods/x/thumb0-320x180.jpg"
        );
        assert_eq!(
            thumbnail("https://static-cdn.jtvnw.net/previews-ttv/live_user_a-{width}x{height}.jpg").unwrap(),
            "https://static-cdn.jtvnw.net/previews-ttv/live_user_a-320x180.jpg"
        );
        assert_eq!(thumbnail(""), None);
    }

    #[test]
    fn helix_lists() {
        let follows = r#"{"total":2,"data":[{"broadcaster_id":"11","broadcaster_login":"a","broadcaster_name":"A","followed_at":"2022-05-24T22:22:08Z"},
            {"broadcaster_id":"22","broadcaster_login":"b","broadcaster_name":"B"}],"pagination":{"cursor":"xyz"}}"#;
        let (list, cursor) = parse_follows(follows).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(cursor.as_deref(), Some("xyz"));
        assert_eq!(parse_follows(r#"{"data":[],"pagination":{}}"#).unwrap().1, None);

        let streams = r#"{"data":[{"id":"1","user_id":"11","user_login":"a","user_name":"A","game_name":"Minecraft","type":"live",
            "title":"day 41","viewer_count":864,"started_at":"2026-11-15T10:00:00Z",
            "thumbnail_url":"https://static-cdn.jtvnw.net/previews-ttv/live_user_a-{width}x{height}.jpg"}],"pagination":{}}"#;
        let (live, _) = parse_streams(streams).unwrap();
        assert_eq!((live[0].viewers, live[0].url()), (864, "https://www.twitch.tv/a".to_string()));
        assert!(live[0].thumbnail_url.ends_with("-320x180.jpg"));

        let videos = r#"{"data":[{"id":"335921245","user_id":"11","user_name":"A","title":"Ranked grind","description":"",
            "created_at":"2026-11-14T18:00:00Z","url":"https://www.twitch.tv/videos/335921245","thumbnail_url":"",
            "duration":"6h41m10s","type":"archive"}]}"#;
        let items = parse_videos(videos, 0).unwrap();
        assert_eq!(items[0].kind, ItemKind::Vod);
        assert_eq!((items[0].thumbnail_url.clone(), items[0].duration_secs), (None, Some(6 * 3600 + 41 * 60 + 10)));
        assert!(matches!(parse_videos("nope", 0), Err(ApiError::Other(_))));
    }

    #[test]
    fn channel_search() {
        let body = r#"{"data":[{"broadcaster_language":"en","broadcaster_login":"loserfruit","display_name":"Loserfruit",
            "game_id":"498000","game_name":"House Flipper","id":"41245072","is_live":false,"tag_ids":[],"tags":[],
            "thumbnail_url":"https://static-cdn.jtvnw.net/jtv_user_pictures/x-profile_image-300x300.png",
            "title":"loserfruit","started_at":""},{"id":"","display_name":"broken"}],"pagination":{}}"#;
        let r = parse_channel_search(body).unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!((r[0].name.as_str(), r[0].live, r[0].game.as_str()), ("Loserfruit", false, "House Flipper"));
        assert_eq!(encode_query("日本 a&b"), "%E6%97%A5%E6%9C%AC%20a%26b");
    }

    #[test]
    fn follow_sync_keeps_hand_added_channels() {
        let s = Store::open_in_memory().unwrap();
        let ch = |id: &str, name: &str| ImportedChannel { external_id: id.into(), name: name.into() };
        assert_eq!(sync_follows(&s, &[ch("1", "One"), ch("2", "Two")], 0).unwrap(), (2, 0));
        s.upsert_channel(&Channel { platform: Platform::Twitch, external_id: "9".into(), name: "Mine".into() }, 0)
            .unwrap();
        assert_eq!(sync_follows(&s, &[ch("2", "Two renamed"), ch("3", "Three")], 0).unwrap(), (1, 1));
        let names: Vec<_> = s.list_channels(Platform::Twitch).unwrap().into_iter().map(|c| c.channel.name).collect();
        assert_eq!(names, ["Mine", "Three", "Two renamed"]);
    }

    #[test]
    fn vod_poll_backs_off_on_failure() {
        let mut s = Store::open_in_memory().unwrap();
        let cfg = PollConfig::default();
        let failed = poll_vods(&mut s, &cfg, "11", 1000, &|_| Err(ApiError::Other("HTTP 500".into()))).unwrap();
        assert!(matches!(failed, PollOutcome::Failed { .. }));
        let st = s.poll_state(Platform::Twitch, "11").unwrap().unwrap();
        assert_eq!(st.fail_count, 1);
        assert!(st.next_due > 1000 + cfg.base_interval);

        let videos = r#"{"data":[{"id":"5","user_id":"11","user_name":"A","title":"t","created_at":"2026-11-14T18:00:00Z",
            "url":"u","thumbnail_url":"","duration":"1h"}]}"#;
        let ok = poll_vods(&mut s, &cfg, "11", 2000, &|_| parse_videos(videos, 2000)).unwrap();
        assert_eq!(ok, PollOutcome::Updated { new_items: 1 });
        assert_eq!(s.poll_state(Platform::Twitch, "11").unwrap().unwrap().fail_count, 0);
    }
}