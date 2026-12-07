//! Disk cache for thumbnails (handover section 6). YouTube files are keyed by video id; other images
//! (Twitch) by a hash of their URL. The UI decodes them itself at display size and keeps its own small
//! in-memory set.
//!
//! YouTube uses the predictable `mqdefault.jpg` (320x180) and Twitch URLs are filled in at 320x180, about
//! the size of a feed card, so there is no need to fetch a larger image and scale it down. Odysee, PeerTube
//! and Vimeo images come at whatever size the uploader chose (PeerTube's: 1400x1400); the app shrinks those
//! once they are on disk (src/thumb_view.rs).

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::http::HttpFetcher;

/// mqdefault files are 10-30 KB, other sites' images up to a few hundred; this only stops a broken
/// response from filling the disk.
const MAX_THUMB: u64 = 2 * 1024 * 1024;

pub struct ThumbCache {
    dir: PathBuf,
    http: HttpFetcher,
}

/// YouTube ids are `[A-Za-z0-9_-]`. Anything else is refused, so an id can never leave the cache folder.
pub fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub fn youtube_url(video_id: &str) -> String {
    format!("https://i.ytimg.com/vi/{video_id}/mqdefault.jpg")
}

impl ThumbCache {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        ThumbCache { dir: dir.into(), http: HttpFetcher::new() }
    }

    pub fn path(&self, video_id: &str) -> PathBuf {
        cache_path(&self.dir, video_id)
    }

    /// The cached file for a video, downloading it first if needed. Blocking; call it off the UI thread.
    pub fn fetch(&self, video_id: &str) -> Result<PathBuf, String> {
        if !valid_id(video_id) {
            return Err("invalid video id".into());
        }
        let path = self.path(video_id);
        if path.is_file() {
            return Ok(path);
        }
        let bytes = self.http.get_bytes(&youtube_url(video_id), MAX_THUMB)?;
        write_atomic(&self.dir, &path, &bytes)?;
        Ok(path)
    }

    /// The cached file for an image URL (`https://` only), downloading it when missing or older than
    /// `max_age` (live previews change under the same URL). Blocking; call it off the UI thread.
    pub fn fetch_url(&self, url: &str, max_age: Option<Duration>) -> Result<PathBuf, String> {
        if !url.starts_with("https://") {
            return Err("not an https URL".into());
        }
        let path = self.dir.join(format!("u-{:016x}.jpg", fnv1a(url)));
        let fresh = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .is_ok_and(|t| max_age.is_none_or(|max| t.elapsed().is_ok_and(|age| age < max)));
        if fresh {
            return Ok(path);
        }
        let bytes = self.http.get_bytes(url, MAX_THUMB)?;
        write_atomic(&self.dir, &path, &bytes)?;
        Ok(path)
    }
}

/// Write then rename, so a half-written file is never taken for a cached one.
fn write_atomic(dir: &Path, path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("part");
    std::fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

/// A file name that stays the same across builds (std's hasher may change between Rust versions).
fn fnv1a(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

fn cache_path(dir: &Path, video_id: &str) -> PathBuf {
    dir.join(format!("yt-{video_id}.jpg"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_cannot_escape_the_cache() {
        assert!(valid_id("Vl9xPl93HgE"));
        assert!(valid_id("a-b_c"));
        assert!(!valid_id(""));
        assert!(!valid_id("../evil"));
        assert!(!valid_id("a/b"));
        assert!(!valid_id("a\\b"));
        assert!(!valid_id(&"x".repeat(65)));
        let cache = ThumbCache::new("cache");
        assert_eq!(cache.path("abc"), Path::new("cache").join("yt-abc.jpg"));
    }
}
