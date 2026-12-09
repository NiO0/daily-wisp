//! YouTube subscription import (handover section 5): Google Takeout ZIP, or a loose CSV, OPML or JSON file.
//!
//! Takeout's file name and column headers follow the Google account's language, so nothing here relies on
//! them. Inside a ZIP, files with "subscriptions" in the name are tried first, then every other CSV, OPML,
//! XML or JSON file. In any file, a channel is whatever carries a `UC...` channel id, and the format is
//! recognised from the content, not the extension.
//!
//! Formats seen in the wild:
//! - Takeout CSV: `Channel Id,Channel Url,Channel Title` (headers translated).
//! - OPML (older Takeout, Invidious, most feed readers): `<outline title=".." xmlUrl="..channel_id=UC..">`.
//! - NewPipe JSON: `{"subscriptions": [{"url": ".../channel/UC..", "name": ".."}]}`.
//! - Invidious JSON: `{"subscriptions": ["UC..", ..]}` (ids only; the first poll fills in the names).
//! - Browser extensions: CSV, tab-separated rows (a spreadsheet-style copy) where the id may sit only inside
//!   the channel link, or plain lines of links. Links by `@handle` carry no id and are left out; a list with
//!   nothing else says how many handles it has (`ImportError::NoChannels`).
//!   The app's own Firefox exporter should write Takeout's CSV: `Channel Id,Channel Url,Channel Title`.
//! - Any of these re-saved as UTF-16: Excel's "Unicode Text", PowerShell 5.1's `>` and `Out-File`.

use std::borrow::Cow;
use std::collections::HashSet;
use std::io::Read;
use std::path::Path;

use quick_xml::events::Event;
use quick_xml::Reader;

/// Takeout subscriptions files are a few KB; anything bigger is not one (and could be a ZIP bomb).
const MAX_FILE: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedChannel {
    pub external_id: String,
    /// Empty when the file has no names (Invidious JSON).
    pub name: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ImportError {
    /// A ZIP with no file that lists channels. `files` is how many files it held, for the error message
    /// ("this archive has 214 files but no subscriptions": the user ticked more than subscriptions).
    NoSubscriptions { files: usize },
    /// A single file (or pasted list) that lists no channels. `handles` counts the channels it names by
    /// `@handle` alone, which can't be imported (an extension export without ids).
    NoChannels { handles: usize },
    Unreadable(String),
}

impl std::fmt::Display for ImportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ImportError::NoSubscriptions { files } => {
                let s = if *files == 1 { "" } else { "s" };
                write!(f, "The archive has {files} file{s} but no subscriptions list.")
            }
            ImportError::NoChannels { handles: 0 } => write!(f, "The file lists no YouTube channels."),
            ImportError::NoChannels { handles } => {
                let s = if *handles == 1 { "" } else { "s" };
                write!(f, "The file names {handles} channel{s} by @handle only, without channel IDs.")
            }
            ImportError::Unreadable(e) => write!(f, "Couldn't read the file: {e}"),
        }
    }
}

impl std::error::Error for ImportError {}

#[derive(Debug, PartialEq, Eq)]
pub struct ImportFile {
    /// The file the channels came from (the entry path inside a ZIP).
    pub source: String,
    pub channels: Vec<ImportedChannel>,
}

/// A followed channel as the merge preview shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FollowedChannel {
    pub external_id: String,
    pub name: String,
    /// Added by hand rather than by an import: "never remove channels I added by hand" keeps these.
    pub manual: bool,
}

/// What an import would change ("12 new, 3 removed"). Nothing is applied until the user confirms.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ImportDiff {
    /// In the file, not followed yet. File order.
    pub new: Vec<ImportedChannel>,
    /// Followed, but no longer in the file. By name.
    pub removed: Vec<FollowedChannel>,
    /// In both. By name.
    pub unchanged: Vec<FollowedChannel>,
}

/// Reads a Takeout ZIP or a loose subscriptions file.
pub fn read_subscriptions(path: &Path) -> Result<ImportFile, ImportError> {
    let unreadable = |e: std::io::Error| ImportError::Unreadable(e.to_string());
    let mut file = std::fs::File::open(path).map_err(unreadable)?;
    let mut magic = [0u8; 4];
    let n = file.read(&mut magic).map_err(unreadable)?;
    drop(file);
    if magic[..n] == *b"PK\x03\x04" {
        return read_zip(path);
    }
    let bytes = read_limited(std::fs::File::open(path).map_err(unreadable)?)?;
    let source = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    list_of(source, &decode(&bytes))
}

/// The channels in `text`, or why there are none.
fn list_of(source: String, text: &str) -> Result<ImportFile, ImportError> {
    let channels = parse_str(text);
    if channels.is_empty() {
        return Err(ImportError::NoChannels { handles: count_handles(text) });
    }
    Ok(ImportFile { source, channels })
}

fn read_zip(path: &Path) -> Result<ImportFile, ImportError> {
    let file = std::fs::File::open(path).map_err(|e| ImportError::Unreadable(e.to_string()))?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| ImportError::Unreadable(e.to_string()))?;
    let names: Vec<String> = zip.file_names().map(str::to_string).collect();
    let supported = |n: &str| {
        let n = n.to_ascii_lowercase();
        [".csv", ".opml", ".xml", ".json"].iter().any(|ext| n.ends_with(ext))
    };
    let named = |n: &str| n.to_lowercase().contains("subscriptions");
    let mut candidates: Vec<&String> = names.iter().filter(|n| named(n) && supported(n)).collect();
    candidates.extend(names.iter().filter(|n| !named(n) && supported(n)));
    for name in candidates {
        let Ok(entry) = zip.by_name(name) else { continue };
        if entry.size() > MAX_FILE {
            continue;
        }
        let Ok(bytes) = read_limited(entry) else { continue };
        let channels = parse(&bytes);
        if !channels.is_empty() {
            return Ok(ImportFile { source: name.clone(), channels });
        }
    }
    Err(ImportError::NoSubscriptions { files: names.iter().filter(|n| !n.ends_with('/')).count() })
}

/// Reads at most `MAX_FILE` bytes; a declared size can lie, so the limit is enforced on the stream too.
fn read_limited(r: impl Read) -> Result<Vec<u8>, ImportError> {
    let mut bytes = Vec::new();
    r.take(MAX_FILE + 1).read_to_end(&mut bytes).map_err(|e| ImportError::Unreadable(e.to_string()))?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(ImportError::Unreadable("file is too large".into()));
    }
    Ok(bytes)
}

/// A list pasted from the clipboard (browser extensions that copy the list instead of saving a file).
pub fn parse_text(text: &str) -> Result<ImportFile, ImportError> {
    list_of("Pasted list".into(), text)
}

/// Channels listed in one file, in file order, without duplicates. Empty if it is not a subscriptions list.
pub fn parse(bytes: &[u8]) -> Vec<ImportedChannel> {
    parse_str(&decode(bytes))
}

/// A file's text: UTF-16 when it starts with a UTF-16 byte order mark or looks like UTF-16 without one,
/// else UTF-8 (invalid bytes replaced; a UTF-8 BOM is dropped by `parse_str`).
fn decode(bytes: &[u8]) -> Cow<'_, str> {
    let utf16 = |body: &[u8], big_endian: bool| -> Cow<'_, str> {
        let units = body.as_chunks::<2>().0.iter().map(|&pair| {
            if big_endian { u16::from_be_bytes(pair) } else { u16::from_le_bytes(pair) }
        });
        char::decode_utf16(units).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)).collect::<String>().into()
    };
    match bytes {
        [0xFF, 0xFE, body @ ..] => utf16(body, false),
        [0xFE, 0xFF, body @ ..] => utf16(body, true),
        _ => match utf16_without_bom(bytes) {
            Some(big_endian) => utf16(bytes, big_endian),
            None => String::from_utf8_lossy(bytes),
        },
    }
}

/// Some(big endian) when the start of `bytes` reads as UTF-16 without a byte order mark. A subscriptions
/// list is mostly ASCII (ids, links), which in UTF-16 is a zero byte in most pairs, always on the same side;
/// UTF-8 text has no zero bytes at all.
fn utf16_without_bom(bytes: &[u8]) -> Option<bool> {
    let head = &bytes[..bytes.len().min(512) & !1];
    let pairs = head.len() / 2;
    let zeros = |side: usize| head.iter().skip(side).step_by(2).filter(|&&b| b == 0).count();
    let (first, second) = (zeros(0), zeros(1));
    if pairs < 2 {
        None
    } else if second * 2 > pairs && first == 0 {
        Some(false)
    } else if first * 2 > pairs && second == 0 {
        Some(true)
    } else {
        None
    }
}

/// Distinct channels named by `@handle`: `youtube.com/@name` links, or a field that is just `@name`
/// (start of the text, after a separator, a space or a quote). A handle is 3-30 letters, digits, `_`, `-`
/// or `.`; an e-mail address is not one.
fn count_handles(text: &str) -> usize {
    let starts_field = |c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';');
    let mut seen = HashSet::new();
    for (at, _) in text.match_indices('@') {
        let before = &text[..at];
        let link = before.get(before.len().saturating_sub(12)..).is_some_and(|s| s.eq_ignore_ascii_case("youtube.com/"));
        if !link && !before.chars().next_back().is_none_or(starts_field) {
            continue;
        }
        let name: String = text[at + 1..]
            .chars()
            .take_while(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
            .flat_map(char::to_lowercase)
            .collect();
        if (3..=30).contains(&name.chars().count()) {
            seen.insert(name);
        }
    }
    seen.len()
}

fn parse_str(text: &str) -> Vec<ImportedChannel> {
    let text = text.trim_start_matches('\u{feff}').trim_start();
    let found = if text.starts_with('<') {
        parse_opml(text)
    } else if text.starts_with('{') || text.starts_with('[') {
        parse_json(text)
    } else {
        parse_csv(text)
    };
    let mut seen = HashSet::new();
    found.into_iter().filter(|c| seen.insert(c.external_id.clone())).collect()
}

fn parse_csv(text: &str) -> Vec<ImportedChannel> {
    // A spreadsheet paste is tab-separated; a CSV file uses commas.
    let first = text.lines().find(|l| !l.trim().is_empty()).unwrap_or_default();
    let sep = if first.contains('\t') { '\t' } else { ',' };
    csv_rows(text, sep)
        .into_iter()
        .filter_map(|row| {
            // A bare id column wins (Takeout also has the URL column), else the id inside a link. The header
            // row has no id, so it drops out here. The title is the last field that is neither an id nor a link.
            let id = row
                .iter()
                .map(|f| f.trim())
                .find(|f| is_channel_id(f))
                .or_else(|| row.iter().find_map(|f| find_channel_id(f)))?;
            let name = row
                .iter()
                .rev()
                .map(|f| f.trim())
                .find(|f| !f.is_empty() && find_channel_id(f).is_none() && !f.contains("://"))
                .unwrap_or_default();
            Some(ImportedChannel { external_id: id.to_string(), name: name.to_string() })
        })
        .collect()
}

/// RFC 4180 rows: quoted fields may hold the separator, doubled quotes and line breaks.
fn csv_rows(text: &str, sep: char) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let (mut row, mut field) = (Vec::new(), String::new());
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            c if c == sep && !quoted => row.push(std::mem::take(&mut field)),
            '\n' if !quoted => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            '\r' if !quoted => {}
            _ => field.push(c),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

fn parse_opml(text: &str) -> Vec<ImportedChannel> {
    let mut reader = Reader::from_str(text);
    let mut out = Vec::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) if e.local_name().as_ref() == b"outline" => {
                let (mut id, mut title, mut text) = (None, String::new(), String::new());
                for attr in e.attributes().flatten() {
                    let value = attr.unescape_value().map(|v| v.into_owned()).unwrap_or_default();
                    match attr.key.local_name().as_ref() {
                        b"xmlUrl" | b"htmlUrl" | b"url" if id.is_none() => {
                            id = find_channel_id(&value).map(str::to_string)
                        }
                        b"title" => title = value,
                        b"text" => text = value,
                        _ => {}
                    }
                }
                if let Some(external_id) = id {
                    let name = if title.is_empty() { text } else { title };
                    out.push(ImportedChannel { external_id, name });
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    out
}

fn parse_json(text: &str) -> Vec<ImportedChannel> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else { return Vec::new() };
    let mut out = Vec::new();
    walk_json(&value, &mut out);
    out
}

/// Any object with a channel id in `url`/`channel_id`/`channelId`/`id`, plus bare id strings in arrays.
fn walk_json(value: &serde_json::Value, out: &mut Vec<ImportedChannel>) {
    use serde_json::Value;
    match value {
        Value::Object(map) => {
            let id = ["url", "channel_id", "channelId", "channelUrl", "channel_url", "link", "href", "id", "authorId"]
                .iter()
                .filter_map(|k| map.get(*k)?.as_str())
                .find_map(find_channel_id);
            if let Some(id) = id {
                let name = ["name", "title", "author", "channelName", "channelTitle"]
                    .iter()
                    .find_map(|k| map.get(*k)?.as_str())
                    .unwrap_or_default();
                out.push(ImportedChannel { external_id: id.to_string(), name: name.trim().to_string() });
            } else {
                map.values().for_each(|v| walk_json(v, out));
            }
        }
        Value::Array(items) => items.iter().for_each(|v| match v.as_str() {
            Some(s) if is_channel_id(s) => out.push(ImportedChannel { external_id: s.into(), name: String::new() }),
            _ => walk_json(v, out),
        }),
        _ => {}
    }
}

fn id_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'-'
}

/// `UC` followed by 22 id characters.
fn is_channel_id(s: &str) -> bool {
    s.len() == 24 && s.starts_with("UC") && s.bytes().all(id_char)
}

/// The first whole `UC...` channel id inside a string such as a URL.
fn find_channel_id(s: &str) -> Option<&str> {
    let b = s.as_bytes();
    (0..b.len().saturating_sub(23)).find_map(|i| {
        let whole = (i == 0 || !id_char(b[i - 1])) && b.get(i + 24).is_none_or(|&c| !id_char(c));
        let cand = s.get(i..i + 24)?;
        (whole && is_channel_id(cand)).then_some(cand)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "UCsXVk37bltHxD1rDPwtNM8Q";
    const B: &str = "UC68TLK0mAEzUyHx5x5k-S1Q";

    fn ids(c: &[ImportedChannel]) -> Vec<(&str, &str)> {
        c.iter().map(|c| (c.external_id.as_str(), c.name.as_str())).collect()
    }

    #[test]
    fn extension_exports_and_pastes() {
        // Tab-separated copy: name, then the link; a link by handle has no id and is left out.
        let tsv = format!(
            "Name\tURL\nKurzgesagt, in a nutshell\thttps://www.youtube.com/channel/{A}\nOnly handle\thttps://www.youtube.com/@x\n"
        );
        assert_eq!(ids(&parse(tsv.as_bytes())), [(A, "Kurzgesagt, in a nutshell")]);
        // CSV whose only id is inside the link column.
        let csv = format!("title,url\n\"Tom & Co\",https://youtube.com/channel/{B}/videos\n");
        assert_eq!(ids(&parse(csv.as_bytes())), [(B, "Tom & Co")]);
        // Plain lines of links.
        let lines = format!("https://www.youtube.com/channel/{A}\r\nhttps://www.youtube.com/channel/{B}\r\n");
        assert_eq!(ids(&parse_text(&lines).unwrap().channels), [(A, ""), (B, "")]);
        // JSON with extension-style keys.
        let json = format!(r#"[{{"channelTitle":"T","channelUrl":"https://www.youtube.com/channel/{A}"}}]"#);
        assert_eq!(ids(&parse(json.as_bytes())), [(A, "T")]);
        assert_eq!(parse_text("nothing here"), Err(ImportError::NoChannels { handles: 0 }));
    }

    fn utf16(text: &str, big_endian: bool, bom: bool) -> Vec<u8> {
        let units = bom.then_some(0xFEFF).into_iter().chain(text.encode_utf16());
        units.flat_map(|u| if big_endian { u.to_be_bytes() } else { u.to_le_bytes() }).collect()
    }

    #[test]
    fn utf16_files() {
        // Excel's "Unicode Text" (tab-separated, UTF-16 LE with a BOM) and the other UTF-16 forms.
        let takeout = format!(
            "Channel Id\tChannel Url\tChannel Title\r\n{A}\thttp://www.youtube.com/channel/{A}\tKurzgesagt – Ünïcode\r\n\
             {B}\thttp://www.youtube.com/channel/{B}\tJeff Nippard\r\n"
        );
        for (big_endian, bom) in [(false, true), (true, true), (false, false), (true, false)] {
            assert_eq!(
                ids(&parse(&utf16(&takeout, big_endian, bom))),
                [(A, "Kurzgesagt – Ünïcode"), (B, "Jeff Nippard")],
                "big endian {big_endian}, BOM {bom}"
            );
        }
        // UTF-8 stays UTF-8, accents included (no zero bytes, so never taken for UTF-16).
        let csv = format!("{A},http://www.youtube.com/channel/{A},Ünïcode\n");
        assert_eq!(ids(&parse(csv.as_bytes())), [(A, "Ünïcode")]);
    }

    #[test]
    fn handle_only_lists_say_how_many_handles() {
        // Links and bare handles, one repeated in another case; an e-mail address and a lone @ are not handles.
        let csv = "Name,URL,Handle\n\
                   Kurzgesagt,https://www.youtube.com/@kurzgesagt,@kurzgesagt\n\
                   Jeff,https://m.youtube.com/@JeffNippard,\n\
                   Contact,mail me at someone@example.com,\n\
                   Tom @ Home,,@KURZGESAGT\n";
        assert_eq!(parse_text(csv), Err(ImportError::NoChannels { handles: 2 }));
        let path = std::env::temp_dir().join(format!("mf-import-handles-{}.csv", std::process::id()));
        std::fs::write(&path, utf16(csv, false, true)).unwrap();
        let got = read_subscriptions(&path);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(got, Err(ImportError::NoChannels { handles: 2 }));
        // A list with ids imports them, whatever handles sit beside them.
        let mixed = format!("{csv}Kurz,https://www.youtube.com/channel/{A}\n");
        assert_eq!(ids(&parse_text(&mixed).unwrap().channels), [(A, "Kurz")]);
    }

    #[test]
    fn takeout_csv_in_any_language() {
        // French headers, a BOM, CRLF, a quoted title with a comma and a doubled quote, a duplicate row.
        let csv = format!(
            "\u{feff}ID des chaînes,URL des chaînes,Titres des chaînes\r\n\
             {A},http://www.youtube.com/channel/{A},\"Kurzgesagt, \"\"In a Nutshell\"\"\"\r\n\
             {B},http://www.youtube.com/channel/{B},Jeff Nippard\r\n\
             {B},http://www.youtube.com/channel/{B},Jeff Nippard\r\n\r\n"
        );
        assert_eq!(
            ids(&parse(csv.as_bytes())),
            [(A, "Kurzgesagt, \"In a Nutshell\""), (B, "Jeff Nippard")]
        );
    }

    #[test]
    fn opml_from_takeout_and_feed_readers() {
        let opml = format!(
            r#"<?xml version="1.0"?><opml version="1.1"><body><outline text="YouTube Subscriptions">
            <outline text="Tom &amp; Co" title="Tom &amp; Co" type="rss" xmlUrl="https://www.youtube.com/feeds/videos.xml?channel_id={A}"/>
            <outline text="Only text" xmlUrl="https://www.youtube.com/feeds/videos.xml?channel_id={B}"/>
            <outline text="A blog" xmlUrl="https://example.com/rss"/>
            </outline></body></opml>"#
        );
        assert_eq!(ids(&parse(opml.as_bytes())), [(A, "Tom & Co"), (B, "Only text")]);
    }

    #[test]
    fn newpipe_and_invidious_json() {
        let newpipe = format!(
            r#"{{"app_version":"0.27.0","subscriptions":[{{"service_id":0,"url":"https://www.youtube.com/channel/{A}","name":"Kurzgesagt"}}]}}"#
        );
        assert_eq!(ids(&parse(newpipe.as_bytes())), [(A, "Kurzgesagt")]);
        let invidious = format!(r#"{{"subscriptions":["{A}","{B}"],"watch_history":[]}}"#);
        assert_eq!(ids(&parse(invidious.as_bytes())), [(A, ""), (B, "")]);
    }

    #[test]
    fn other_files_list_nothing() {
        assert!(parse(b"Video ID,Title\nabc,Hello\n").is_empty());
        assert!(parse(b"{\"watch_history\": []}").is_empty());
        // Too long, too short, or glued to other id characters.
        assert_eq!(find_channel_id(&format!("x{A}")), None);
        assert_eq!(find_channel_id(&format!("{A}x")), None);
        assert_eq!(find_channel_id(&format!("/channel/{A}?x")), Some(A));
    }

    fn zip_with(files: &[(&str, &str)]) -> std::path::PathBuf {
        use std::io::Write;
        let path = std::env::temp_dir().join(format!("mf-import-{}-{}.zip", std::process::id(), files.len()));
        let mut w = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        for (name, body) in files {
            w.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            w.write_all(body.as_bytes()).unwrap();
        }
        w.finish().unwrap();
        path
    }

    #[test]
    fn takeout_zip_finds_the_list_wherever_it_is() {
        let csv = format!("Channel Id,Channel Url,Channel Title\n{A},http://www.youtube.com/channel/{A},Kurzgesagt\n");
        // Localized file name ("abonnements"), next to unrelated files.
        let path = zip_with(&[
            ("Takeout/archive_browser.html", "<html></html>"),
            ("Takeout/YouTube et YouTube Music/historique/historique.json", "[]"),
            ("Takeout/YouTube et YouTube Music/abonnements/abonnements.csv", &csv),
        ]);
        let got = read_subscriptions(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(got.source, "Takeout/YouTube et YouTube Music/abonnements/abonnements.csv");
        assert_eq!(ids(&got.channels), [(A, "Kurzgesagt")]);
    }

    #[test]
    fn zip_without_subscriptions_says_how_many_files() {
        let path = zip_with(&[("Takeout/a.html", "x"), ("Takeout/b.json", "[]"), ("Takeout/c.mp4", "x"), ("Takeout/d.csv", "a,b\n")]);
        let got = read_subscriptions(&path);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(got, Err(ImportError::NoSubscriptions { files: 4 }));
    }
}
