//! YouTube subscription import (ui/import.slint): file picker, reading on a thread, and the merge preview.
//!
//! Flow: "Open file…" shows the system file dialog and reads the file on a background thread (a Takeout ZIP
//! can be large). The result comes back through `file-read`: an error fills the banner over the first-run
//! steps, a channel list opens "Review import" with the merge from `Store::preview_import_diff`. Nothing is
//! written until the user confirms; then the new channels are fetched right away.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use daily_wisp_core::import::{self, ImportDiff, ImportError, ImportFile};
use daily_wisp_core::{Platform, Store};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::deck_view::unix_now;
use crate::feed_view::{self, FeedView};
use crate::{ImportRow, MainWindow, YtImport};

const TAKEOUT_URL: &str = "https://takeout.google.com/";
/// The app's own Firefox exporter (a separate project, published on addons.mozilla.org 9 Dec 2026). Empty would
/// make the link say "coming soon". It should save Takeout's CSV (`Channel Id,Channel Url,Channel Title`), which
/// the importer reads.
const FIREFOX_EXTENSION_URL: &str = "https://addons.mozilla.org/en-US/firefox/addon/subs-exporter-for-youtube/";
/// A third-party Chrome extension that saves the subscriptions as CSV or JSON ("Youtube Subs & Playlist
/// Saver"). Swap it if a better one turns up; the importer finds channel ids in any column or JSON key.
const CHROME_EXTENSION_URL: &str =
    "https://chromewebstore.google.com/detail/youtube-subs-playlist-sav/pjlflkbibofdjgecmjkpcbapocalmmgo";
/// Files a drop on the window is read as (anything else is ignored).
const DROP_TYPES: [&str; 6] = ["zip", "csv", "opml", "xml", "json", "txt"];

type Inbox = Arc<Mutex<Option<(PathBuf, Result<ImportFile, ImportError>)>>>;

struct Review {
    source: String,
    diff: ImportDiff,
    add: Vec<bool>,
    remove: Vec<bool>,
    keep_manual: bool,
    /// Visible row -> (0 new / 1 removed, index into the diff list). Headers map to None.
    rows: Vec<Option<(i32, usize)>>,
}

pub struct ImportView {
    store: Rc<Store>,
    feed: Rc<RefCell<FeedView>>,
    ui: slint::Weak<MainWindow>,
    inbox: Inbox,
    review: Option<Review>,
}

/// Returns the view; the callbacks only hold weak references, so the caller keeps it alive.
pub fn install(ui: &MainWindow, store: Rc<Store>, feed: Rc<RefCell<FeedView>>) -> Rc<RefCell<ImportView>> {
    let view = Rc::new(RefCell::new(ImportView { store, feed, ui: ui.as_weak(), inbox: Arc::default(), review: None }));
    let g = ui.global::<YtImport>();
    g.on_open_takeout(|| feed_view::open_url(TAKEOUT_URL));
    g.set_firefox_ready(!FIREFOX_EXTENSION_URL.is_empty());
    g.on_open_extension(|i| feed_view::open_url(if i == 0 { FIREFOX_EXTENSION_URL } else { CHROME_EXTENSION_URL }));
    g.on_import_text({
        let v = Rc::downgrade(&view);
        move |text| {
            if let Some(v) = v.upgrade() {
                v.borrow_mut().paste(&text);
            }
        }
    });
    install_drop(ui, Rc::downgrade(&view));
    // `--import-method takeout` opens the steps on the Takeout tab, for screenshots.
    if std::env::args().skip_while(|a| a != "--import-method").nth(1).as_deref() == Some("takeout") {
        g.set_method(1);
    }

    let with = |f: fn(&mut ImportView)| {
        let v = Rc::downgrade(&view);
        move || {
            if let Some(v) = v.upgrade() {
                f(&mut v.borrow_mut());
            }
        }
    };
    g.on_pick_file(with(ImportView::pick_file));
    g.on_file_read(with(ImportView::file_read));
    g.on_import_path({
        let v = Rc::downgrade(&view);
        move |path| {
            if let Some(v) = v.upgrade() {
                v.borrow_mut().read(Some(PathBuf::from(path.as_str())));
            }
        }
    });
    g.on_toggle_keep_manual(with(|v| {
        if let Some(r) = &mut v.review {
            r.keep_manual = !r.keep_manual;
        }
        v.publish();
    }));
    g.on_cancel(with(|v| {
        v.review = None;
        v.publish();
    }));
    g.on_toggle_row({
        let v = Rc::downgrade(&view);
        move |row| {
            let Some(v) = v.upgrade() else { return };
            let mut v = v.borrow_mut();
            if let Some(r) = &mut v.review {
                match r.rows.get(row as usize).copied().flatten() {
                    Some((0, i)) => r.add[i] = !r.add[i],
                    Some((_, i)) => r.remove[i] = !r.remove[i],
                    None => return,
                }
            }
            v.publish();
        }
    });
    // Needs the Rc itself, to hand the feed view to `after_import` once the borrow is released.
    g.on_confirm({
        let v = Rc::downgrade(&view);
        move || {
            let Some(v) = v.upgrade() else { return };
            let feed = {
                let mut v = v.borrow_mut();
                if !v.confirm() {
                    return;
                }
                v.feed.clone()
            };
            feed_view::after_import(&feed);
        }
    });
    view
}

/// A subscriptions file dropped anywhere on the window opens "Review import", wherever the user is; the
/// drop card on the first-run steps lights up while one is dragged over. Other files are ignored.
fn install_drop(ui: &MainWindow, view: std::rc::Weak<RefCell<ImportView>>) {
    use slint::winit_030::winit::event::WindowEvent;
    use slint::winit_030::{EventResult, WinitWindowAccessor};
    let weak = ui.as_weak();
    let importable = |p: &std::path::Path| {
        p.extension().and_then(|e| e.to_str()).is_some_and(|e| DROP_TYPES.contains(&e.to_ascii_lowercase().as_str()))
    };
    ui.window().on_winit_window_event(move |_, event| {
        let set_over = |on: bool| {
            if let Some(ui) = weak.upgrade() {
                ui.global::<YtImport>().set_drag_over(on);
            }
        };
        match event {
            WindowEvent::HoveredFile(path) => set_over(importable(path)),
            WindowEvent::HoveredFileCancelled => set_over(false),
            WindowEvent::DroppedFile(path) => {
                set_over(false);
                // Several files dropped at once: the first one is read, the rest find the reader busy.
                if let Some(v) = view.upgrade().filter(|_| importable(path)) {
                    v.borrow_mut().read(Some(path.clone()));
                }
            }
            _ => {}
        }
        EventResult::Propagate
    });
}

impl ImportView {
    fn pick_file(&mut self) {
        self.read(None);
    }

    /// Reads `path`, or the file the user picks when None.
    fn read(&mut self, path: Option<PathBuf>) {
        let Some(ui) = self.ui.upgrade() else { return };
        let g = ui.global::<YtImport>();
        if g.get_busy() {
            return;
        }
        g.set_busy(true);
        let (inbox, weak) = (self.inbox.clone(), self.ui.clone());
        // The dialog blocks its thread until closed, and reading a large ZIP takes a moment; neither runs
        // on the UI thread.
        std::thread::spawn(move || {
            let picked = path.or_else(|| {
                rfd::FileDialog::new()
                    .set_title("Import YouTube subscriptions")
                    .add_filter("Takeout ZIP or subscriptions export", &["zip", "csv", "opml", "xml", "json"])
                    .add_filter("All files", &["*"])
                    .pick_file()
            });
            if let Some(path) = picked {
                let result = import::read_subscriptions(&path);
                *inbox.lock().unwrap_or_else(|e| e.into_inner()) = Some((path, result));
            }
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.global::<YtImport>().invoke_file_read();
                }
            });
        });
    }

    /// "Paste list": a list an extension copied instead of saving.
    fn paste(&mut self, text: &str) {
        if text.trim().is_empty() {
            return self.show_error(
                "The clipboard is empty.",
                "Copy the list in the extension first, or save it as a file and drop it here.",
                5,
            );
        }
        match import::parse_text(text) {
            Ok(file) => self.show_result(Ok((file.source.clone(), file))),
            // The same banner as a file of handles.
            Err(e @ ImportError::NoChannels { handles: 1.. }) => self.show_result(Err(e)),
            Err(_) => self.show_error(
                "No channels in what you pasted.",
                "The copied text has no channel links. Lists that only have @handles can’t be read yet; save a CSV instead.",
                5,
            ),
        }
    }

    /// The reading thread is done (or the dialog was cancelled, leaving the inbox empty).
    fn file_read(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        ui.global::<YtImport>().set_busy(false);
        let Some((path, result)) = self.inbox.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
        self.show_result(result.map(|file| (source_label(&path, &file.source), file)));
    }

    /// Opens "Review import" for a list read from `source`, or shows why there is none.
    fn show_result(&mut self, result: Result<(String, ImportFile), ImportError>) {
        let (title, body, step) = match result {
            Ok((source, file)) => {
                let diff = match self.store.preview_import_diff(Platform::YouTube, &file.channels) {
                    Ok(d) => d,
                    Err(e) => return self.show_error("Couldn’t compare with your channels.", &e.to_string(), 0),
                };
                self.show_error("", "", 0);
                self.review = Some(Review {
                    source,
                    add: vec![true; diff.new.len()],
                    remove: vec![true; diff.removed.len()],
                    diff,
                    keep_manual: true,
                    rows: Vec::new(),
                });
                return self.publish();
            }
            Err(ImportError::NoSubscriptions { files }) => (
                "No subscriptions list in that ZIP.".to_string(),
                format!(
                    "It has {files} file{} but none lists your channels. Redo step 2 and make sure subscriptions is ticked.",
                    if files == 1 { "" } else { "s" }
                ),
                2,
            ),
            // An extension export that names channels by @handle only (YouTube's channel list links them
            // that way): say so, rather than that the file is empty. The banner is one line high: keep it short.
            Err(ImportError::NoChannels { handles: handles @ 1.. }) => (
                "This list has @handles but no channel IDs.".to_string(),
                format!(
                    "It names {handles} channel{} by @handle, which the app can’t read yet. Use Google Takeout, or an export with channel IDs.",
                    if handles == 1 { "" } else { "s" }
                ),
                5,
            ),
            Err(ImportError::NoChannels { .. }) => (
                "No channels in that file.".to_string(),
                "Pick the Takeout ZIP, or a CSV, OPML or JSON export of your subscriptions. Lists that only have @handles can’t be read yet.".to_string(),
                5,
            ),
            Err(ImportError::Unreadable(e)) => ("Couldn’t read that file.".to_string(), e, 0),
        };
        self.show_error(&title, &body, step);
    }

    fn show_error(&self, title: &str, body: &str, step: i32) {
        let Some(ui) = self.ui.upgrade() else { return };
        let g = ui.global::<YtImport>();
        g.set_error_title(title.into());
        g.set_error_body(body.into());
        g.set_error_step(step);
    }

    /// Applies the checked rows. False if nothing was applied (the dialog then stays as it is).
    fn confirm(&mut self) -> bool {
        let Some(r) = &self.review else { return false };
        let add: Vec<_> = r.diff.new.iter().zip(&r.add).filter(|(_, on)| **on).map(|(c, _)| c.clone()).collect();
        let remove: Vec<String> = r
            .diff
            .removed
            .iter()
            .zip(&r.remove)
            .filter(|(c, on)| **on && !(r.keep_manual && c.manual))
            .map(|(c, _)| c.external_id.clone())
            .collect();
        let result = self.store.apply_import(Platform::YouTube, &add, &remove, unix_now());
        self.review = None;
        self.publish();
        match result {
            Ok(()) => true,
            Err(e) => {
                self.show_error("Couldn’t save the import.", &e.to_string(), 0);
                false
            }
        }
    }

    /// Pushes the review state to the dialog.
    fn publish(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let g = ui.global::<YtImport>();
        let Some(r) = &mut self.review else {
            g.set_open(false);
            g.set_rows(ModelRc::default());
            return;
        };
        let header = |id: &str, name: String| ImportRow {
            kind: 2,
            id: id.into(),
            name: name.into(),
            initial: SharedString::new(),
            checked: false,
        };
        let row = |kind: i32, id: &str, name: &str, checked: bool| ImportRow {
            kind,
            id: id.into(),
            name: name.into(),
            initial: name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default().into(),
            checked,
        };
        let mut rows = Vec::new();
        r.rows.clear();
        if !r.diff.new.is_empty() {
            rows.push(header("new", format!("+  {} new", r.diff.new.len())));
            r.rows.push(None);
            for (i, c) in r.diff.new.iter().enumerate() {
                let name = if c.name.is_empty() { &c.external_id } else { &c.name };
                rows.push(row(0, &c.external_id, name, r.add[i]));
                r.rows.push(Some((0, i)));
            }
        }
        let shown: Vec<usize> =
            (0..r.diff.removed.len()).filter(|&i| !(r.keep_manual && r.diff.removed[i].manual)).collect();
        let shown_count = shown.len();
        if !shown.is_empty() {
            rows.push(header("removed", format!("−  {} not in the file · their saved videos stay in search", shown.len())));
            r.rows.push(None);
            for i in shown {
                let c = &r.diff.removed[i];
                rows.push(row(1, &c.external_id, &c.name, r.remove[i]));
                r.rows.push(Some((1, i)));
            }
        }
        let manual = r.diff.removed.iter().filter(|c| c.manual).count();
        let add_count = r.add.iter().filter(|on| **on).count();
        let remove_count = r
            .diff
            .removed
            .iter()
            .zip(&r.remove)
            .filter(|(c, on)| **on && !(r.keep_manual && c.manual))
            .count();
        g.set_source(r.source.as_str().into());
        g.set_new_count(r.diff.new.len() as i32);
        g.set_removed_count(shown_count as i32);
        g.set_unchanged_count(r.diff.unchanged.len() as i32);
        g.set_manual_count(manual as i32);
        g.set_keep_manual(r.keep_manual);
        g.set_add_count(add_count as i32);
        g.set_remove_count(remove_count as i32);
        g.set_rows(ModelRc::new(VecModel::from(rows)));
        g.set_open(true);
    }
}

/// "subscriptions.csv in takeout-2026….zip", or just the file name for a loose file.
fn source_label(path: &std::path::Path, entry: &str) -> String {
    let file = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    // Windows tools (PowerShell's Compress-Archive) write `\` into entry paths.
    let inner = entry.rsplit(['/', '\\']).next().unwrap_or(entry);
    if inner == file {
        file
    } else {
        format!("{inner} in {file}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_names_the_entry_and_the_zip() {
        // Built with this system's separator: a Windows path is one file name to Linux.
        let zip = std::path::Path::new("Downloads").join("takeout-001.zip");
        let zip = zip.as_path();
        assert_eq!(source_label(zip, "Takeout/YouTube/subscriptions/subscriptions.csv"), "subscriptions.csv in takeout-001.zip");
        assert_eq!(source_label(std::path::Path::new("subs.opml"), "subs.opml"), "subs.opml");
    }
}
