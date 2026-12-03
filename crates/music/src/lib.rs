//! Music module: where the songs and stations come from, and what is kept.
//!
//! Pure crate, like diary: it builds request URLs and parses JSON responses, the app does the HTTP.
//! Songs come from YouTube Music's unofficial web API (no account): [`search_request`] and
//! [`radio_request`] describe the POSTs, [`parse_search`] and [`parse_radio`] read the answers.
//! Internet radio comes from radio-browser.info (free, open): the `*_url` helpers and
//! [`parse_stations`]. Liked songs, saved stations and recently played live in the `music_` tables.

use minimal_feed_core::rusqlite::params;
use minimal_feed_core::{Result, Store};
use serde_json::{json, Value};

/// Module name used for migrations and the `music_` table prefix.
pub const MODULE: &str = "music";

const MIGRATIONS: &[&str] = &["
CREATE TABLE music_liked (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    artist TEXT NOT NULL,
    album TEXT NOT NULL,
    secs INTEGER NOT NULL,
    art TEXT NOT NULL,
    liked_at INTEGER NOT NULL
);
CREATE TABLE music_stations (
    uuid TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    url TEXT NOT NULL,
    favicon TEXT NOT NULL,
    tags TEXT NOT NULL,
    country TEXT NOT NULL,
    bitrate INTEGER NOT NULL,
    codec TEXT NOT NULL,
    saved_at INTEGER NOT NULL
);
CREATE TABLE music_recent (
    key TEXT PRIMARY KEY,
    kind INTEGER NOT NULL,
    data TEXT NOT NULL,
    played_at INTEGER NOT NULL
);
"];

/// Creates or upgrades the module's tables.
pub fn enable(store: &mut Store) -> Result<()> {
    store.migrate_module(MODULE, MIGRATIONS)
}

// ---------------------------------------------------------------- YouTube Music

const YTM_HEADERS: [(&str, &str); 2] =
    [("Content-Type", "application/json"), ("Origin", "https://music.youtube.com")];
const SONGS_FILTER: &str = "EgWKAQIIAWoKEAkQBRAKEAMQBA==";

/// A POST the app should send.
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub url: String,
    pub headers: Vec<(&'static str, &'static str)>,
    pub body: String,
}

/// One song.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Track {
    /// YouTube video id.
    pub id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    /// Length in seconds, 0 when unknown.
    pub secs: u32,
    /// https thumbnail URL, may be empty.
    pub art: String,
}

fn context() -> Value {
    json!({"client": {"clientName": "WEB_REMIX", "clientVersion": "1.20241111.01.00", "hl": "en"}})
}

/// Song search (the "songs" filter).
pub fn search_request(query: &str) -> Request {
    let body = json!({"context": context(), "query": query, "params": SONGS_FILTER});
    Request {
        url: "https://music.youtube.com/youtubei/v1/search?prettyPrint=false".into(),
        headers: YTM_HEADERS.to_vec(),
        body: body.to_string(),
    }
}

/// Song radio: an endless mix that starts from one song.
pub fn radio_request(video_id: &str) -> Request {
    let body = json!({
        "context": context(),
        "videoId": video_id,
        "playlistId": format!("RDAMVM{video_id}"),
        "isAudioOnly": true,
    });
    Request {
        url: "https://music.youtube.com/youtubei/v1/next?prettyPrint=false".into(),
        headers: YTM_HEADERS.to_vec(),
        body: body.to_string(),
    }
}

fn runs_text(v: &Value) -> String {
    v.get("runs")
        .and_then(Value::as_array)
        .map(|r| r.iter().filter_map(|x| x.get("text").and_then(Value::as_str)).collect::<String>())
        .unwrap_or_default()
}

fn last_thumb(v: &Value) -> String {
    v.as_array()
        .and_then(|a| a.last())
        .and_then(|t| t.get("url"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn is_year(s: &str) -> bool {
    s.len() == 4 && s.bytes().all(|b| b.is_ascii_digit())
}

/// Songs from a search response. Never fails: unreadable parts are skipped.
pub fn parse_search(json: &str) -> Vec<Track> {
    let Ok(root) = serde_json::from_str::<Value>(json) else { return Vec::new() };
    let sections = root
        .pointer("/contents/tabbedSearchResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents")
        .and_then(Value::as_array);
    let mut out = Vec::new();
    for section in sections.into_iter().flatten() {
        let Some(items) = section.pointer("/musicShelfRenderer/contents").and_then(Value::as_array) else {
            continue;
        };
        for item in items {
            let Some(r) = item.get("musicResponsiveListItemRenderer") else { continue };
            let Some(id) = r.pointer("/playlistItemData/videoId").and_then(Value::as_str) else { continue };
            let col = |i: usize| {
                r.pointer(&format!("/flexColumns/{i}/musicResponsiveListItemFlexColumnRenderer/text"))
                    .map(runs_text)
                    .unwrap_or_default()
            };
            let title = col(0);
            let line = col(1);
            let mut parts: Vec<&str> = line.split(" • ").map(str::trim).collect();
            if parts.len() > 1 && (parts[0] == "Song" || parts[0] == "Video") {
                parts.remove(0);
            }
            let artist = parts.first().copied().unwrap_or_default().to_string();
            let (album, secs) = match parts.len() {
                0 | 1 => (String::new(), 0),
                2 => match duration_secs(parts[1]) {
                    0 => (parts[1].to_string(), 0),
                    s => (String::new(), s),
                },
                n => (parts[1].to_string(), duration_secs(parts[n - 1])),
            };
            let art = r
                .pointer("/thumbnail/musicThumbnailRenderer/thumbnail/thumbnails")
                .map(last_thumb)
                .unwrap_or_default();
            out.push(Track { id: id.into(), title, artist, album, secs, art });
        }
    }
    out
}

/// Songs from a song-radio response. Never fails: unreadable parts are skipped.
pub fn parse_radio(json: &str) -> Vec<Track> {
    let Ok(root) = serde_json::from_str::<Value>(json) else { return Vec::new() };
    let items = root
        .pointer("/contents/singleColumnMusicWatchNextResultsRenderer/tabbedRenderer/watchNextTabbedResultsRenderer/tabs/0/tabRenderer/content/musicQueueRenderer/content/playlistPanelRenderer/contents")
        .and_then(Value::as_array);
    let mut out = Vec::new();
    for item in items.into_iter().flatten() {
        let Some(r) = item.get("playlistPanelVideoRenderer") else { continue };
        let Some(id) = r.get("videoId").and_then(Value::as_str) else { continue };
        let title = r.pointer("/title/runs/0/text").and_then(Value::as_str).unwrap_or_default().to_string();
        let line = r.get("longBylineText").map(runs_text).unwrap_or_default();
        let parts: Vec<&str> = line.split(" • ").map(str::trim).collect();
        let artist = parts.first().copied().unwrap_or_default().to_string();
        let album = match parts.len() {
            0 | 1 => "",
            2 if is_year(parts[1]) => "",
            _ => parts[1],
        }
        .to_string();
        let secs = r.pointer("/lengthText/runs/0/text").and_then(Value::as_str).map(duration_secs).unwrap_or(0);
        let art = r.get("thumbnail").and_then(|t| t.get("thumbnails")).map(last_thumb).unwrap_or_default();
        out.push(Track { id: id.into(), title, artist, album, secs, art });
    }
    out
}

/// Resizes a googleusercontent art URL (`...=w120-h120-l90-rj`) to `size` square. Others are unchanged.
pub fn art_url(url: &str, size: u32) -> String {
    if url.contains("i.ytimg.com") {
        return url.to_string();
    }
    match url.rfind("=w") {
        Some(i) if url.contains("googleusercontent.com") => format!("{}=w{size}-h{size}-l90-rj", &url[..i]),
        _ => url.to_string(),
    }
}

/// "5:38" is 338, "1:02:03" is 3723, anything else 0.
pub fn duration_secs(text: &str) -> u32 {
    let parts: Vec<&str> = text.trim().split(':').collect();
    if parts.len() > 3 {
        return 0;
    }
    let mut total = 0u32;
    for p in parts {
        let Ok(n) = p.trim().parse::<u32>() else { return 0 };
        total = total.saturating_mul(60).saturating_add(n);
    }
    total
}

/// The page that plays a song.
pub fn watch_url(id: &str) -> String {
    format!("https://www.youtube.com/watch?v={id}")
}

// ---------------------------------------------------------------- Internet radio

/// One internet radio station.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Station {
    pub uuid: String,
    pub name: String,
    /// `url_resolved`, else `url`.
    pub url: String,
    pub favicon: String,
    /// Comma list as given by the API.
    pub tags: String,
    /// Country code.
    pub country: String,
    pub bitrate: u32,
    pub codec: String,
}

/// radio-browser.info's load-balanced host.
pub const BASE: &str = "https://all.api.radio-browser.info";

/// Mood chips: (label, search field, value). The field is a radio-browser search filter (`tag`, `language`).
pub const MOODS: [(&str, &str, &str); 9] = [
    ("Lo-fi", "tag", "lofi"),
    ("Jazz", "tag", "jazz"),
    ("Classical", "tag", "classical"),
    ("Ambient", "tag", "ambient"),
    ("Chill", "tag", "chillout"),
    ("Electronic", "tag", "electronic"),
    ("Rock", "tag", "rock"),
    ("News", "tag", "news"),
    ("Arabic", "language", "arabic"),
];

fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.trim().bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Stations whose name matches, most clicked first.
pub fn stations_by_name_url(name: &str, limit: u32) -> String {
    format!(
        "{BASE}/json/stations/search?name={}&limit={limit}&hidebroken=true&order=clickcount&reverse=true",
        encode(name)
    )
}

/// Stations with a tag, most clicked first.
pub fn stations_by_tag_url(tag: &str, limit: u32) -> String {
    stations_by_url("tag", tag, limit)
}

/// Stations matching one search filter (`tag`, `language`, ...), most clicked first.
pub fn stations_by_url(field: &str, value: &str, limit: u32) -> String {
    format!(
        "{BASE}/json/stations/search?{}={}&limit={limit}&hidebroken=true&order=clickcount&reverse=true",
        encode(field),
        encode(value)
    )
}

/// The most clicked stations.
pub fn top_stations_url(limit: u32) -> String {
    format!("{BASE}/json/stations/topclick/{limit}?hidebroken=true")
}

/// GET this when a station starts, as the API asks (it counts the click).
pub fn click_url(uuid: &str) -> String {
    format!("{BASE}/json/url/{}", encode(uuid))
}

/// Stations from a radio-browser response, skipping those with no usable url.
pub fn parse_stations(json: &str) -> Vec<Station> {
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(json) else { return Vec::new() };
    let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().trim().to_string();
    items
        .iter()
        .filter_map(|v| {
            let mut url = text(v, "url_resolved");
            if url.is_empty() {
                url = text(v, "url");
            }
            if url.is_empty() {
                return None;
            }
            Some(Station {
                uuid: text(v, "stationuuid"),
                name: text(v, "name"),
                url,
                favicon: text(v, "favicon"),
                tags: text(v, "tags"),
                country: text(v, "countrycode"),
                bitrate: v.get("bitrate").and_then(Value::as_u64).unwrap_or(0) as u32,
                codec: text(v, "codec"),
            })
        })
        .collect()
}

// ---------------------------------------------------------------- Storage

/// Likes a song (or refreshes its details and moves it to the top).
pub fn like(store: &Store, t: &Track, now: i64) -> Result<()> {
    store.connection().execute(
        "INSERT OR REPLACE INTO music_liked (id, title, artist, album, secs, art, liked_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![t.id, t.title, t.artist, t.album, t.secs, t.art, now],
    )?;
    Ok(())
}

/// Removes a like.
pub fn unlike(store: &Store, id: &str) -> Result<()> {
    store.connection().execute("DELETE FROM music_liked WHERE id = ?1", params![id])?;
    Ok(())
}

/// Whether the song is liked.
pub fn is_liked(store: &Store, id: &str) -> Result<bool> {
    let n: i64 =
        store.connection().query_row("SELECT COUNT(*) FROM music_liked WHERE id = ?1", params![id], |r| r.get(0))?;
    Ok(n > 0)
}

/// Liked songs, newest first.
pub fn liked(store: &Store) -> Result<Vec<Track>> {
    let mut stmt = store.connection().prepare(
        "SELECT id, title, artist, album, secs, art FROM music_liked ORDER BY liked_at DESC, rowid DESC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(Track { id: r.get(0)?, title: r.get(1)?, artist: r.get(2)?, album: r.get(3)?, secs: r.get(4)?, art: r.get(5)? })
    })?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// Saves a station (or refreshes it and moves it to the top).
pub fn save_station(store: &Store, s: &Station, now: i64) -> Result<()> {
    store.connection().execute(
        "INSERT OR REPLACE INTO music_stations (uuid, name, url, favicon, tags, country, bitrate, codec, saved_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![s.uuid, s.name, s.url, s.favicon, s.tags, s.country, s.bitrate, s.codec, now],
    )?;
    Ok(())
}

/// Removes a saved station.
pub fn unsave_station(store: &Store, uuid: &str) -> Result<()> {
    store.connection().execute("DELETE FROM music_stations WHERE uuid = ?1", params![uuid])?;
    Ok(())
}

/// Whether the station is saved.
pub fn is_saved(store: &Store, uuid: &str) -> Result<bool> {
    let n: i64 = store
        .connection()
        .query_row("SELECT COUNT(*) FROM music_stations WHERE uuid = ?1", params![uuid], |r| r.get(0))?;
    Ok(n > 0)
}

/// Saved stations, newest first.
pub fn saved_stations(store: &Store) -> Result<Vec<Station>> {
    let mut stmt = store.connection().prepare(
        "SELECT uuid, name, url, favicon, tags, country, bitrate, codec FROM music_stations
         ORDER BY saved_at DESC, rowid DESC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(Station {
            uuid: r.get(0)?,
            name: r.get(1)?,
            url: r.get(2)?,
            favicon: r.get(3)?,
            tags: r.get(4)?,
            country: r.get(5)?,
            bitrate: r.get(6)?,
            codec: r.get(7)?,
        })
    })?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// Something that was played.
#[derive(Debug, Clone, PartialEq)]
pub enum Played {
    Track(Track),
    Station(Station),
}

const RECENT_KEEP: i64 = 50;

/// Notes that something played now, then keeps only the newest 50.
pub fn record_played(store: &Store, p: &Played, now: i64) -> Result<()> {
    let (key, kind, data) = match p {
        Played::Track(t) => (
            format!("t:{}", t.id),
            0,
            json!({"id": t.id, "title": t.title, "artist": t.artist, "album": t.album, "secs": t.secs, "art": t.art}),
        ),
        Played::Station(s) => (
            format!("s:{}", s.uuid),
            1,
            json!({"uuid": s.uuid, "name": s.name, "url": s.url, "favicon": s.favicon, "tags": s.tags,
                   "country": s.country, "bitrate": s.bitrate, "codec": s.codec}),
        ),
    };
    let conn = store.connection();
    conn.execute(
        "INSERT OR REPLACE INTO music_recent (key, kind, data, played_at) VALUES (?1, ?2, ?3, ?4)",
        params![key, kind, data.to_string(), now],
    )?;
    conn.execute(
        "DELETE FROM music_recent WHERE key NOT IN
         (SELECT key FROM music_recent ORDER BY played_at DESC, rowid DESC LIMIT ?1)",
        params![RECENT_KEEP],
    )?;
    Ok(())
}

/// Recently played, newest first. Rows whose data no longer parses are skipped.
pub fn recent(store: &Store, limit: usize) -> Result<Vec<Played>> {
    let mut stmt = store
        .connection()
        .prepare("SELECT kind, data FROM music_recent ORDER BY played_at DESC, rowid DESC")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
    let mut out = Vec::new();
    for row in rows {
        if out.len() >= limit {
            break;
        }
        let (kind, data) = row?;
        if let Some(p) = parse_played(kind, &data) {
            out.push(p);
        }
    }
    Ok(out)
}

fn parse_played(kind: i64, data: &str) -> Option<Played> {
    let v: Value = serde_json::from_str(data).ok()?;
    let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    let n = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0) as u32;
    if kind == 0 {
        Some(Played::Track(Track {
            id: s("id")?,
            title: s("title")?,
            artist: s("artist").unwrap_or_default(),
            album: s("album").unwrap_or_default(),
            secs: n("secs"),
            art: s("art").unwrap_or_default(),
        }))
    } else {
        Some(Played::Station(Station {
            uuid: s("uuid")?,
            name: s("name")?,
            url: s("url")?,
            favicon: s("favicon").unwrap_or_default(),
            tags: s("tags").unwrap_or_default(),
            country: s("country").unwrap_or_default(),
            bitrate: n("bitrate"),
            codec: s("codec").unwrap_or_default(),
        }))
    }
}

/// Fills an empty library with real songs and stations for the app's `--demo` screenshots.
/// Does nothing when anything is already liked.
pub fn seed_demo(store: &Store, now: i64) -> Result<()> {
    let n: i64 = store.connection().query_row("SELECT COUNT(*) FROM music_liked", [], |r| r.get(0))?;
    if n > 0 {
        return Ok(());
    }
    let g = "https://yt3.googleusercontent.com/";
    let track = |id: &str, title: &str, artist: &str, album: &str, secs: u32, art: &str| Track {
        id: id.into(),
        title: title.into(),
        artist: artist.into(),
        album: album.into(),
        secs,
        art: art_url(&format!("{g}{art}=w120-h120-l90-rj"), 226),
    };
    let tracks = [
        track("khnokW3Mw24", "Instant Crush (feat. Julian Casablancas)", "Daft Punk", "Random Access Memories", 338,
            "N55arCGj69gtw6thXK8JUPisxoVYiwuIEQ7I6SGlkEyNcSJ7xIWPe76Vuu1SiUqRyx5w9qvR_zV8fV3CWQ"),
        track("mqgEYRtWMJU", "The Son of Flynn (From \"TRON: Legacy\"/Score)", "Daft Punk", "TRON: Legacy", 96,
            "wY7kATQ2X8UkxWku6-JuLMCfjoIP4V5Mc9B24wV_bNcombU5iOTEPIgRax9iuIpgGcBbsTuF2lhsSyPO"),
        track("qe8Q7mjxjig", "Veridis Quo", "Daft Punk", "Something About Us (Love Theme from Interstella)", 346,
            "KWKJfEfasVPd53ha--VXKCrjQPtCYMbjtTAg25IhmODgYDud5bqPgZXwzaLY4Mhq1MTEjjvyFRbLSuw"),
        track("Rgrt_8mXrK8", "Get Lucky (Radio Edit - feat. Pharrell Williams and Nile Rodgers)", "Daft Punk",
            "Get Lucky (Radio Edit - feat. Pharrell Williams and Nile Rodgers)", 249,
            "HqegqT4tr2u0IsOqAmUgILJunBwHHkjl9s5L7t02ZFcGsRQpqKtmM7YlkeqzDdXi926mNvAn2UJu48s"),
        track("TvdpKWNFFMw", "11th Dimension", "Julian Casablancas", "Phrazes For The Young", 244,
            "zzKZpa3265NQsRuPKD2BFn4Qcy1kGBk8KM5HjKDP3s2faePv0XzCdWPfUp-cKXrimpnf_yOJG9WON4A"),
        track("RmYCOm4ehKs", "Save Your Tears", "The Weeknd", "After Hours", 216,
            "JDKz3Anlyo49xBhFcFx13QD_Tk4-kqdiYTo15gtkL93nE8biWyZ7o0BPyW6RnXVxcXaJ5DgU5nJ_0NjJ"),
    ];
    for (i, t) in tracks.iter().enumerate() {
        like(store, t, now - 3600 * i as i64)?;
    }
    let station = |uuid: &str, name: &str, url: &str, tags: &str, country: &str, bitrate: u32, codec: &str| Station {
        uuid: uuid.into(),
        name: name.into(),
        url: url.into(),
        favicon: String::new(),
        tags: tags.into(),
        country: country.into(),
        bitrate,
        codec: codec.into(),
    };
    let stations = [
        station("4260f1f5-d5b3-44d5-9666-355da4da0b21", "Lofi 24/7", "http://usa9.fastcast4u.com/proxy/jamz?mp=/1",
            "chillout,lofi", "US", 128, "MP3"),
        station("31074f8a-e6f4-11e9-a96c-52543be04c81", "France Info", "http://icecast.radiofrance.fr/franceinfo-hifi.aac",
            "aac,information,public radio,radio france", "FR", 192, "AAC"),
        station("b1201e74-2979-44d8-866e-02f74347a8d0", "Radio Armisa", "https://onair.armisa.it/listen/armisa/radio.mp3",
            "dance,folk,oldies,pop", "IT", 0, "MP3"),
        station("042d3140-227c-4fac-9387-4903b692d5f2", "RTL",
            "https://live.m6radio.quortex.io/webM89Hc99XApzgfhXNX8ASN5/grouprtl/national/short/audio-64000/index.m3u8",
            "generaliste", "FR", 64, "AAC"),
    ];
    for (i, s) in stations.iter().enumerate() {
        save_station(store, s, now - 3600 * i as i64)?;
    }
    record_played(store, &Played::Station(stations[0].clone()), now - 600)?;
    record_played(store, &Played::Track(tracks[3].clone()), now - 1800)?;
    record_played(store, &Played::Track(tracks[0].clone()), now - 2400)?;
    record_played(store, &Played::Track(tracks[5].clone()), now - 5400)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEARCH: &str = r#"{"contents":{"tabbedSearchResultsRenderer":{"tabs":[{"tabRenderer":{"content":{"sectionListRenderer":{"contents":[{"musicShelfRenderer":{"contents":[
      {"musicResponsiveListItemRenderer":{"playlistItemData":{"videoId":"khnokW3Mw24"},
        "flexColumns":[{"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"Instant Crush (feat. Julian Casablancas)"}]}}},
          {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"Daft Punk"},{"text":" & "},{"text":"Julian Casablancas"},{"text":" • "},{"text":"Random Access Memories"},{"text":" • "},{"text":"5:38"}]}}}],
        "thumbnail":{"musicThumbnailRenderer":{"thumbnail":{"thumbnails":[{"url":"https://yt3.googleusercontent.com/AAA=w60-h60-l90-rj"},{"url":"https://yt3.googleusercontent.com/AAA=w120-h120-l90-rj"}]}}}}},
      {"musicResponsiveListItemRenderer":{"playlistItemData":{"videoId":"qe8Q7mjxjig"},
        "flexColumns":[{"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"Veridis Quo"}]}}},
          {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"Song"},{"text":" • "},{"text":"Daft Punk"},{"text":" • "},{"text":"Discovery"},{"text":" • "},{"text":"1:02:03"}]}}}]}},
      {"musicResponsiveListItemRenderer":{"flexColumns":[]}}
    ]}}]}}}}]}}}"#;

    const RADIO: &str = r#"{"contents":{"singleColumnMusicWatchNextResultsRenderer":{"tabbedRenderer":{"watchNextTabbedResultsRenderer":{"tabs":[{"tabRenderer":{"content":{"musicQueueRenderer":{"content":{"playlistPanelRenderer":{"contents":[
      {"playlistPanelVideoRenderer":{"videoId":"Rgrt_8mXrK8","title":{"runs":[{"text":"Get Lucky"}]},
        "longBylineText":{"runs":[{"text":"Daft Punk"},{"text":", "},{"text":"Pharrell Williams"},{"text":" • "},{"text":"Random Access Memories"},{"text":" • "},{"text":"2013"}]},
        "lengthText":{"runs":[{"text":"4:09"}]},
        "thumbnail":{"thumbnails":[{"url":"https://yt3.googleusercontent.com/BBB=w60-h60-l90-rj"},{"url":"https://yt3.googleusercontent.com/BBB=w180-h180-l90-rj"}]}}},
      {"playlistPanelVideoRenderer":{"videoId":"RmYCOm4ehKs","title":{"runs":[{"text":"Save Your Tears"}]},
        "longBylineText":{"runs":[{"text":"The Weeknd"},{"text":" • "},{"text":"2020"}]},"lengthText":{"runs":[{"text":"3:36"}]}}},
      {"automixPreviewVideoRenderer":{}}
    ]}}}}}}]}}}}}"#;

    #[test]
    fn parses_search() {
        let t = parse_search(SEARCH);
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].id, "khnokW3Mw24");
        assert_eq!(t[0].artist, "Daft Punk & Julian Casablancas");
        assert_eq!(t[0].album, "Random Access Memories");
        assert_eq!(t[0].secs, 338);
        assert!(t[0].art.ends_with("=w120-h120-l90-rj"));
        assert_eq!((t[1].artist.as_str(), t[1].album.as_str(), t[1].secs), ("Daft Punk", "Discovery", 3723));
        assert_eq!(t[1].art, "");
    }

    #[test]
    fn parses_radio() {
        let t = parse_radio(RADIO);
        assert_eq!(t.len(), 2);
        assert_eq!(
            (t[0].artist.as_str(), t[0].album.as_str(), t[0].secs),
            ("Daft Punk, Pharrell Williams", "Random Access Memories", 249)
        );
        assert!(t[0].art.contains("w180"));
        assert_eq!((t[1].artist.as_str(), t[1].album.as_str()), ("The Weeknd", ""));
    }

    #[test]
    fn bad_json_gives_nothing() {
        assert!(parse_search("nope").is_empty());
        assert!(parse_radio("{}").is_empty());
        assert!(parse_stations("{\"a\":1}").is_empty());
    }

    #[test]
    fn durations() {
        assert_eq!(duration_secs("5:38"), 338);
        assert_eq!(duration_secs("1:02:03"), 3723);
        assert_eq!(duration_secs("abc"), 0);
        assert_eq!(duration_secs(""), 0);
        assert_eq!(duration_secs("1:2:3:4"), 0);
    }

    #[test]
    fn art_urls() {
        assert_eq!(
            art_url("https://yt3.googleusercontent.com/AAA=w60-h60-l90-rj", 544),
            "https://yt3.googleusercontent.com/AAA=w544-h544-l90-rj"
        );
        let y = "https://i.ytimg.com/vi/x/hq720.jpg?sqp=w=1";
        assert_eq!(art_url(y, 544), y);
        assert_eq!(art_url("https://example.com/a.png", 100), "https://example.com/a.png");
    }

    #[test]
    fn requests() {
        let r = search_request("say \"hi\"");
        assert!(r.url.contains("/youtubei/v1/search"));
        let v: Value = serde_json::from_str(&r.body).unwrap();
        assert_eq!(v["query"], "say \"hi\"");
        assert!(r.body.contains("\\\"hi\\\""));
        assert_eq!(r.headers.len(), 2);
        let n: Value = serde_json::from_str(&radio_request("abc").body).unwrap();
        assert_eq!(n["playlistId"], "RDAMVMabc");
        assert_eq!(n["videoId"], "abc");
        assert_eq!(watch_url("abc"), "https://www.youtube.com/watch?v=abc");
    }

    #[test]
    fn station_urls_and_parse() {
        assert_eq!(
            stations_by_name_url(" lo fi&", 5),
            "https://all.api.radio-browser.info/json/stations/search?name=lo+fi%26&limit=5&hidebroken=true&order=clickcount&reverse=true"
        );
        assert!(stations_by_tag_url("lofi", 3).contains("?tag=lofi&limit=3"));
        assert!(stations_by_url("language", "arabic", 3).contains("?language=arabic&limit=3"));
        assert_eq!(top_stations_url(10), "https://all.api.radio-browser.info/json/stations/topclick/10?hidebroken=true");
        assert_eq!(click_url("u-1"), "https://all.api.radio-browser.info/json/url/u-1");
        let s = parse_stations(
            r#"[{"stationuuid":"a","name":"  Lofi 24/7 ","url":"http://x/1","url_resolved":"","favicon":"","tags":"lofi","countrycode":"US","bitrate":128,"codec":"MP3"},
                {"stationuuid":"b","name":"B","url":"http://old","url_resolved":"http://new","bitrate":0},
                {"stationuuid":"c","name":"No url","url":"","url_resolved":""}]"#,
        );
        assert_eq!(s.len(), 2);
        assert_eq!((s[0].name.as_str(), s[0].url.as_str(), s[0].bitrate), ("Lofi 24/7", "http://x/1", 128));
        assert_eq!(s[1].url, "http://new");
    }

    fn store() -> Store {
        let mut s = Store::open_in_memory().unwrap();
        enable(&mut s).unwrap();
        s
    }

    fn tr(id: &str) -> Track {
        Track { id: id.into(), title: format!("T {id}"), artist: "A".into(), album: "B".into(), secs: 10, art: "u".into() }
    }

    fn st(id: &str) -> Station {
        Station { uuid: id.into(), name: format!("S {id}"), url: "http://s".into(), bitrate: 64, ..Default::default() }
    }

    #[test]
    fn likes() {
        let s = store();
        like(&s, &tr("a"), 1).unwrap();
        like(&s, &tr("b"), 2).unwrap();
        assert!(is_liked(&s, "a").unwrap());
        assert_eq!(liked(&s).unwrap().iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["b", "a"]);
        like(&s, &tr("a"), 3).unwrap();
        assert_eq!(liked(&s).unwrap()[0], tr("a"));
        assert_eq!(liked(&s).unwrap().len(), 2);
        unlike(&s, "a").unwrap();
        assert!(!is_liked(&s, "a").unwrap());
    }

    #[test]
    fn stations() {
        let s = store();
        save_station(&s, &st("a"), 1).unwrap();
        save_station(&s, &st("b"), 2).unwrap();
        assert!(is_saved(&s, "b").unwrap());
        assert_eq!(saved_stations(&s).unwrap(), vec![st("b"), st("a")]);
        unsave_station(&s, "b").unwrap();
        assert!(!is_saved(&s, "b").unwrap());
    }

    #[test]
    fn recent_plays() {
        let s = store();
        record_played(&s, &Played::Track(tr("a")), 1).unwrap();
        record_played(&s, &Played::Station(st("x")), 2).unwrap();
        record_played(&s, &Played::Track(tr("a")), 3).unwrap();
        let r = recent(&s, 10).unwrap();
        assert_eq!(r, vec![Played::Track(tr("a")), Played::Station(st("x"))]);
        assert_eq!(recent(&s, 1).unwrap().len(), 1);
        s.connection().execute("UPDATE music_recent SET data = 'junk' WHERE key = 't:a'", []).unwrap();
        assert_eq!(recent(&s, 10).unwrap(), vec![Played::Station(st("x"))]);
        for i in 0..60 {
            record_played(&s, &Played::Track(tr(&format!("t{i}"))), 10 + i).unwrap();
        }
        let n: i64 = s.connection().query_row("SELECT COUNT(*) FROM music_recent", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 50);
        assert_eq!(recent(&s, 1).unwrap(), vec![Played::Track(tr("t59"))]);
    }

    #[test]
    fn demo_seed_once() {
        let s = store();
        seed_demo(&s, 1_000_000).unwrap();
        assert_eq!(liked(&s).unwrap().len(), 6);
        assert_eq!(saved_stations(&s).unwrap().len(), 4);
        assert_eq!(recent(&s, 10).unwrap().len(), 4);
        unlike(&s, "khnokW3Mw24").unwrap();
        seed_demo(&s, 2_000_000).unwrap();
        assert_eq!(liked(&s).unwrap().len(), 5);
    }
}
