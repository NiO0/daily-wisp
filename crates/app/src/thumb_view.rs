//! Thumbnails for feed and search cards (handover section 6: lazy, small LRU, 2-4 downloads at once).
//!
//! Cards ask for their image through the pure `Thumbs.get(id, version)` callback, which only runs for
//! cards that exist, and the Scrollers only build rows near the view. So only those thumbnails are
//! fetched and decoded. A miss queues the id for two download threads (newest request first, so what is on
//! screen now wins over what scrolled past). When a file lands, the UI thread decodes it and bumps
//! `version`, which makes every existing card ask again.
//!
//! An id is a YouTube video id or an image URL (Twitch). A URL ending in `#<anything>` is a live preview:
//! its file is refetched once older than `LIVE_MAX_AGE`, and the page changes the part after `#` to make
//! the cards ask again.
//!
//! Memory: decoded images are kept for the last `KEEP` ids used (a 320x180 thumbnail is ~230 KB as
//! RGBA), plus every id asked for since the last bump. Those are never evicted: the built rows reach
//! about three screens, which on a big window is more than `KEEP` cards and avatars, and evicting one of
//! them blanks it, it reloads, evicts the next, and the whole grid flashes without end.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use minimal_feed_core::thumbs::ThumbCache;
use slint::{ComponentHandle, Image, SharedString};

use crate::{MainWindow, Thumbs};

const KEEP: usize = 48;
const WORKERS: usize = 2;
/// Twitch updates live previews every few minutes.
const LIVE_MAX_AGE: Duration = Duration::from_secs(240);

type Queue = Arc<(Mutex<Vec<String>>, Condvar)>;

struct Loader {
    queue: Queue,
    /// Decoded images with the round they were last asked for.
    images: HashMap<String, (Image, u64)>,
    /// Advances on the first request after a `version` bump, so the cards built now all ask in the same
    /// round (a render pass runs to the end before the next download reports back).
    round: u64,
    /// `version` changed and no card has asked since.
    bumped: bool,
    /// Queued or downloading; no second request until it reports back.
    pending: HashSet<String>,
    /// Ids whose download failed (bad id, 404, offline). Not retried this session.
    failed: HashSet<String>,
}

pub fn install(ui: &MainWindow, cache_dir: PathBuf) {
    let queue: Queue = Arc::default();
    let cache = Arc::new(ThumbCache::new(cache_dir));
    for _ in 0..WORKERS {
        let (queue, cache, ui) = (queue.clone(), cache.clone(), ui.as_weak());
        std::thread::spawn(move || loop {
            let id = {
                let (lock, cvar) = &*queue;
                let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
                // Sleeps until there is work: idle threads cost nothing.
                loop {
                    if let Some(id) = q.pop() {
                        break id;
                    }
                    q = cvar.wait(q).unwrap_or_else(|e| e.into_inner());
                }
            };
            let fetched = match id.split_once('#') {
                Some((url, _)) => cache.fetch_url(url, Some(LIVE_MAX_AGE)),
                None if id.starts_with("https://") => cache.fetch_url(&id, None),
                None => cache.fetch(&id),
            };
            let path = fetched.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
            let ui = ui.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui.upgrade() {
                    ui.global::<Thumbs>().invoke_ready(id.into(), path.into());
                }
            });
        });
    }

    let loader = Rc::new(RefCell::new(Loader {
        queue,
        images: HashMap::new(),
        round: 0,
        bumped: false,
        pending: HashSet::new(),
        failed: HashSet::new(),
    }));
    let g = ui.global::<Thumbs>();
    g.on_get({
        let loader = loader.clone();
        move |id, _version| loader.borrow_mut().get(&id)
    });
    g.on_ready({
        let ui = ui.as_weak();
        move |id, path| {
            {
                let mut l = loader.borrow_mut();
                l.loaded(&id, &path);
                l.bumped = true;
            }
            if let Some(ui) = ui.upgrade() {
                let g = ui.global::<Thumbs>();
                g.set_version(g.get_version().wrapping_add(1));
            }
        }
    });
}

impl Loader {
    fn get(&mut self, id: &SharedString) -> Image {
        if id.is_empty() {
            return Image::default();
        }
        if self.bumped {
            self.bumped = false;
            self.round += 1;
        }
        if let Some((img, used)) = self.images.get_mut(id.as_str()) {
            *used = self.round;
            return img.clone();
        }
        if !self.failed.contains(id.as_str()) && self.pending.insert(id.to_string()) {
            let (lock, cvar) = &*self.queue;
            lock.lock().unwrap_or_else(|e| e.into_inner()).push(id.to_string());
            cvar.notify_one();
        }
        Image::default()
    }

    fn loaded(&mut self, id: &str, path: &str) {
        self.pending.remove(id);
        let img = if path.is_empty() { None } else { Image::load_from_path(std::path::Path::new(path)).ok() };
        let Some(img) = img else {
            self.failed.insert(id.to_string());
            return;
        };
        // Only ids no card asked for in the current round can go; the rest may still be on screen.
        while self.images.len() >= KEEP {
            let oldest = self
                .images
                .iter()
                .filter(|(_, (_, used))| *used < self.round)
                .min_by_key(|(_, (_, used))| *used)
                .map(|(k, _)| k.clone());
            let Some(oldest) = oldest else { break };
            self.images.remove(&oldest);
        }
        self.images.insert(id.to_string(), (img, self.round));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loader() -> Loader {
        Loader {
            queue: Arc::default(),
            images: HashMap::new(),
            round: 0,
            bumped: false,
            pending: HashSet::new(),
            failed: HashSet::new(),
        }
    }

    /// One `version` bump and the render pass after it: every card on screen asks once.
    fn pass(l: &mut Loader, ids: &[String]) -> usize {
        ids.iter().filter(|id| l.get(&id.as_str().into()).size().width > 0).count()
    }

    #[test]
    fn more_cards_than_keep_stay_loaded() {
        // A 1x1 PNG is enough for the decoder.
        let png: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52, 0x00,
            0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00,
            0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0xF8, 0xCF, 0xC0, 0xF0, 0x1F, 0x00, 0x05,
            0x00, 0x01, 0xFF, 0x89, 0x99, 0x3D, 0x1D, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42,
            0x60, 0x82,
        ];
        let path = std::env::temp_dir().join(format!("mf-thumb-test-{}.png", std::process::id()));
        std::fs::write(&path, png).unwrap();
        let path = path.to_string_lossy().into_owned();

        let mut l = loader();
        let on_screen: Vec<String> = (0..KEEP * 2).map(|i| format!("v{i}")).collect();
        assert_eq!(pass(&mut l, &on_screen), 0);
        // Downloads report back one at a time, each followed by a bump and a pass.
        for id in &on_screen {
            l.loaded(id, &path);
            l.bumped = true;
            pass(&mut l, &on_screen);
        }
        l.bumped = true;
        assert_eq!(pass(&mut l, &on_screen), on_screen.len(), "a card on screen lost its image");
        assert!(l.pending.is_empty(), "a card on screen asked again");

        // Scrolled away: the old cards stop asking, so a load after the next pass trims back to KEEP.
        let next: Vec<String> = vec!["w0".into(), "w1".into()];
        pass(&mut l, &next);
        l.loaded("w0", &path);
        l.bumped = true;
        pass(&mut l, &next);
        l.loaded("w1", &path);
        assert_eq!(l.images.len(), KEEP);
        assert!(l.images.contains_key("w0") && l.images.contains_key("w1"));
        let _ = std::fs::remove_file(&path);
    }
}
