//! The Downloads page (ui/downloads.slint) and the player's Download button, over the core's `downloads`.
//!
//! The button saves the open YouTube video at the player's quality. Each download runs yt-dlp on a thread
//! of its own, `MAX_RUNNING` at a time, the rest waiting their turn; the threads report back on the UI
//! thread, which owns the database. Saved videos play in the app's player on this page, show in Explorer,
//! or are deleted with their files. New downloads go to the Videos folder's `Daily Wisp`, or the folder
//! picked with "Change…".

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use daily_wisp_core::downloads::{self, Download, NewDownload, Progress, Saved, State};
use daily_wisp_core::player::Quality;
use daily_wisp_core::{youtube_play, Store};
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::deck_view::unix_now;
use crate::player_setup::{run_winget, Tool};
use crate::player_view::{LocalMedia, PlayRequest, PlayerView};
use crate::{DownloadRow, Downloads, MainWindow, Player};

/// Downloads at a time. Two keep a queue moving without starving the video that plays [estimate]; each
/// yt-dlp takes about 50 MB while it runs.
const MAX_RUNNING: usize = 2;
/// Settings key: the folder picked with "Change…". Unset, the Videos folder's `Daily Wisp`.
pub(crate) const DIR_KEY: &str = "download_dir";
/// The page (app.slint `page`).
pub(crate) const PAGE: i32 = 8;
/// "Install ffmpeg": Gyan's essentials build, a portable winget package (no permission prompt) whose
/// ffmpeg.exe winget links into its Links folder, where `downloads::find_ffmpeg` looks.
const FFMPEG: Tool = ("Gyan.FFmpeg.Essentials", "ffmpeg", "ffmpeg.org");
/// How often a download's row and the button move: yt-dlp prints many more steps than a bar needs.
const PROGRESS_EVERY: Duration = Duration::from_millis(250);
/// Deleting the video that plays: more tries while the closed player lets go of its files (2 s in all).
const DELETE_RETRIES: u32 = 8;
const DELETE_RETRY_EVERY: Duration = Duration::from_millis(250);

// Downloads.ffmpeg
const FFMPEG_FOUND: i32 = 0;
const FFMPEG_MISSING: i32 = 1;
const FFMPEG_INSTALLING: i32 = 2;
const FFMPEG_FAILED: i32 = 3;

// Player.download-state
const BUTTON_HIDDEN: i32 = 0;
const BUTTON_DOWNLOAD: i32 = 1;
const BUTTON_RUNNING: i32 = 2;
const BUTTON_DONE: i32 = 3;
const BUTTON_WAITING: i32 = 4;

// DownloadRow.state
const ROW_WAITING: i32 = 0;
const ROW_RUNNING: i32 = 1;
const ROW_DONE: i32 = 2;
const ROW_FAILED: i32 = 3;

/// A download yt-dlp is working on.
struct Running {
    cancel: Arc<AtomicBool>,
    progress: Option<Progress>,
}

pub struct DownloadsView {
    ui: slint::Weak<MainWindow>,
    store: Rc<Store>,
    player: Rc<RefCell<PlayerView>>,
    running: HashMap<i64, Running>,
    /// Cancelled while yt-dlp ran: their partial files go once it has let go of them.
    cancelled: HashMap<i64, Download>,
    /// A line that replaces a row's details for now (a delete that failed).
    notes: HashMap<i64, String>,
    ffmpeg: Option<PathBuf>,
    ffmpeg_state: i32,
    ffmpeg_error: String,
    rows: Rc<VecModel<DownloadRow>>,
}

thread_local! {
    /// The view, for what the download threads report (`on_view`).
    static VIEW: RefCell<Weak<RefCell<DownloadsView>>> = RefCell::new(Weak::new());
}

/// Runs `f` on the view on the UI thread, from any thread. Later, not now: the caller may hold the view.
fn on_view(f: impl FnOnce(&mut DownloadsView) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(v) = VIEW.with(|v| v.borrow().upgrade()) {
            f(&mut v.borrow_mut());
        }
    });
}

pub fn install(ui: &MainWindow, store: Rc<Store>, player: Rc<RefCell<PlayerView>>) -> Rc<RefCell<DownloadsView>> {
    let rows = Rc::new(VecModel::default());
    let g = ui.global::<Downloads>();
    g.set_rows(ModelRc::from(rows.clone()));
    let ffmpeg = downloads::find_ffmpeg();
    let view = Rc::new(RefCell::new(DownloadsView {
        ui: ui.as_weak(),
        store,
        player,
        running: HashMap::new(),
        cancelled: HashMap::new(),
        notes: HashMap::new(),
        ffmpeg_state: if ffmpeg.is_some() { FFMPEG_FOUND } else { FFMPEG_MISSING },
        ffmpeg,
        ffmpeg_error: String::new(),
        rows,
    }));
    VIEW.with(|v| *v.borrow_mut() = Rc::downgrade(&view));

    let by_id = |f: fn(&mut DownloadsView, i64)| {
        let weak = Rc::downgrade(&view);
        move |id: i32| {
            if let Some(v) = weak.upgrade() {
                f(&mut v.borrow_mut(), i64::from(id));
            }
        }
    };
    g.on_play(by_id(DownloadsView::play));
    g.on_show_file(by_id(DownloadsView::show_file));
    g.on_cancel(by_id(DownloadsView::cancel));
    g.on_retry(by_id(DownloadsView::retry));
    g.on_delete(by_id(DownloadsView::delete));
    let plain = |f: fn(&mut DownloadsView)| {
        let weak = Rc::downgrade(&view);
        move || {
            if let Some(v) = weak.upgrade() {
                f(&mut v.borrow_mut());
            }
        }
    };
    g.on_open_folder(plain(DownloadsView::open_folder));
    g.on_change_folder(plain(DownloadsView::change_folder));
    g.on_install_ffmpeg(plain(DownloadsView::install_ffmpeg));
    g.on_shown(plain(DownloadsView::shown));
    let p = ui.global::<Player>();
    p.on_download(plain(DownloadsView::download_current));
    // The player opened another video, or a saved copy: from Slint's change handlers, which never run
    // while the view is busy, but deferred anyway in case one day they do.
    let weak = Rc::downgrade(&view);
    p.on_check_download(move || {
        if let Some(v) = weak.upgrade() {
            match v.try_borrow() {
                Ok(v) => v.update_button(),
                Err(_) => on_view(|v| v.update_button()),
            }
        }
    });
    view.borrow_mut().publish();
    view
}

impl DownloadsView {
    /// The Download button: saves the open video at the player's quality. Once it is in the list (waiting,
    /// downloading or saved), the button opens this page instead.
    fn download_current(&mut self) {
        let (req, quality) = {
            let p = self.player.borrow();
            let Some(r) = p.current().filter(|r| r.local.is_none()) else { return };
            ((r.url.clone(), r.title.clone(), r.channel.clone(), r.channel_id.clone()), p.quality())
        };
        let (url, title, channel, channel_id) = req;
        let Some(video_id) = youtube_play::video_id(&url).map(str::to_string) else { return };
        if let Ok(Some(d)) = downloads::by_video(&self.store, &video_id) {
            if d.state != State::Failed && !d.missing() {
                return self.open_page();
            }
        }
        // The plain watch link: no playlist or start time riding along.
        let url = format!("https://www.youtube.com/watch?v={video_id}");
        let dir = download_dir(&self.store);
        let new = NewDownload { url: &url, video_id: &video_id, title: &title, channel: &channel, channel_id: &channel_id, quality, dir: &dir };
        if let Err(e) = downloads::add(&self.store, &new, unix_now()) {
            eprintln!("Couldn't add the download: {e}");
            return;
        }
        self.pump();
        self.publish();
    }

    fn open_page(&self) {
        if let Some(ui) = self.ui.upgrade() {
            ui.set_page(PAGE);
        }
    }

    /// Starts waiting downloads while fewer than `MAX_RUNNING` run.
    fn pump(&mut self) {
        while self.running.len() < MAX_RUNNING {
            let Ok(Some(d)) = downloads::next_waiting(&self.store) else { break };
            if downloads::set_running(&self.store, d.id).is_err() {
                break;
            }
            self.start(d);
        }
    }

    fn start(&mut self, d: Download) {
        let id = d.id;
        let cancel = Arc::new(AtomicBool::new(false));
        self.running.insert(id, Running { cancel: cancel.clone(), progress: None });
        // Looked for again: an ffmpeg installed since the app started counts.
        self.ffmpeg = downloads::find_ffmpeg();
        let ffmpeg = self.ffmpeg.clone();
        let spawned = std::thread::Builder::new().name(format!("download-{id}")).spawn(move || {
            let mut last: Option<Instant> = None;
            let cancelled = || cancel.load(Ordering::Relaxed);
            let result = downloads::run(&d.url, &d.video_id, d.quality, &d.dir, ffmpeg.as_deref(), &cancelled, &mut |p| {
                if last.is_none_or(|t| t.elapsed() >= PROGRESS_EVERY) || p.fraction >= 1.0 {
                    last = Some(Instant::now());
                    on_view(move |v| v.on_progress(id, p));
                }
            });
            let was_cancelled = cancelled();
            on_view(move |v| v.on_finished(id, result, was_cancelled));
        });
        if spawned.is_err() {
            self.running.remove(&id);
            let _ = downloads::fail(&self.store, id, "Couldn’t start the download.");
        }
    }

    fn on_progress(&mut self, id: i64, p: Progress) {
        let Some(r) = self.running.get_mut(&id) else { return };
        r.progress = Some(p);
        // Only this row changes, in place: rebuilding the list would reset the rows' hover and press.
        if let Some(i) = self.rows.iter().position(|r| i64::from(r.id) == id) {
            if let Some(mut row) = self.rows.row_data(i) {
                row.state = ROW_RUNNING;
                row.progress = p.fraction;
                row.detail = progress_text(Some(p)).into();
                self.rows.set_row_data(i, row);
            }
        }
        self.update_button();
    }

    fn on_finished(&mut self, id: i64, result: Result<Saved, String>, cancelled: bool) {
        self.running.remove(&id);
        if let Some(d) = self.cancelled.remove(&id) {
            if let Err(e) = downloads::delete_files(&d) {
                eprintln!("Couldn't delete a cancelled download's files: {e}");
            }
        } else if !cancelled {
            let saved = match result {
                Ok(saved) => downloads::finish(&self.store, id, &saved, unix_now()),
                Err(e) => downloads::fail(&self.store, id, &e),
            };
            if let Err(e) = saved {
                eprintln!("Couldn't save the download's state: {e}");
            }
        }
        self.pump();
        self.publish();
    }

    /// Cancel: stops the download and takes it off the list with its partial files.
    fn cancel(&mut self, id: i64) {
        let Ok(Some(d)) = downloads::remove(&self.store, id) else { return };
        match self.running.get(&id) {
            // yt-dlp holds its partial file open; it goes once yt-dlp has stopped (`on_finished`).
            Some(r) => {
                r.cancel.store(true, Ordering::Relaxed);
                self.cancelled.insert(id, d);
            }
            None => {
                let _ = downloads::delete_files(&d);
            }
        }
        self.publish();
    }

    /// Retry: back in line, at the quality and in the folder it had. yt-dlp carries on from partial files.
    fn retry(&mut self, id: i64) {
        self.notes.remove(&id);
        if downloads::set_waiting(&self.store, id).is_ok() {
            self.pump();
        }
        self.publish();
    }

    /// Delete (confirmed on the row): the files and the row.
    fn delete(&mut self, id: i64) {
        if self.running.contains_key(&id) {
            return self.cancel(id);
        }
        let Ok(Some(d)) = downloads::get(&self.store, id) else { return };
        // mpv keeps the file open while it plays, and Windows can't delete an open file. Closing ends mpv
        // here (this page keeps no idle mpv): mpv.exe at once, the built-in libmpv a moment later on its own
        // thread, hence the few more tries.
        let playing = [&d.file, &d.audio].into_iter().flatten().any(|f| self.player.borrow().plays_file(f));
        if playing {
            self.player.borrow_mut().close();
        }
        self.delete_files(d, if playing { DELETE_RETRIES } else { 0 });
    }

    /// Deletes a download's files, then its row. A file still open (in another program, most likely) keeps
    /// the row, saying so, once `retries` more tries have failed too.
    fn delete_files(&mut self, d: Download, retries: u32) {
        match downloads::delete_files(&d) {
            Ok(()) => {
                self.notes.remove(&d.id);
                let _ = downloads::remove(&self.store, d.id);
            }
            Err(_) if retries > 0 => {
                slint::Timer::single_shot(DELETE_RETRY_EVERY, move || {
                    if let Some(v) = VIEW.with(|v| v.borrow().upgrade()) {
                        v.borrow_mut().delete_files(d, retries - 1);
                    }
                });
                return;
            }
            Err(e) => {
                self.notes.insert(d.id, format!("Couldn’t delete it: {e}"));
            }
        }
        self.publish();
    }

    /// Plays a saved video in the app's player, on this page.
    fn play(&mut self, id: i64) {
        let Ok(Some(d)) = downloads::get(&self.store, id) else { return };
        let Some(file) = d.file.clone().filter(|_| d.state == State::Done && !d.missing()) else {
            return self.publish();
        };
        self.player.borrow_mut().play(PlayRequest {
            url: d.url.clone(),
            title: d.title.clone(),
            channel: d.channel.clone(),
            channel_id: d.channel_id.clone(),
            page: PAGE,
            local: Some(LocalMedia { file, audio: d.audio.clone() }),
        });
    }

    fn show_file(&mut self, id: i64) {
        if let Ok(Some(file)) = downloads::get(&self.store, id).map(|d| d.and_then(|d| d.file)) {
            show_in_explorer(&file);
        }
    }

    fn open_folder(&mut self) {
        let dir = download_dir(&self.store);
        let _ = std::fs::create_dir_all(&dir);
        open_in_explorer(&dir);
    }

    /// "Change…": a folder dialog on a thread of its own (it blocks until closed); the choice comes back here.
    fn change_folder(&mut self) {
        let start = download_dir(&self.store);
        let _ = std::thread::Builder::new().name("download-folder".into()).spawn(move || {
            let mut dialog = rfd::FileDialog::new().set_title("Save downloads in");
            if start.is_dir() {
                dialog = dialog.set_directory(&start);
            }
            if let Some(dir) = dialog.pick_folder() {
                on_view(move |v| v.set_folder(&dir));
            }
        });
    }

    fn set_folder(&mut self, dir: &Path) {
        if let Err(e) = self.store.set_setting(DIR_KEY, &dir.to_string_lossy()) {
            eprintln!("Couldn't save the download folder: {e}");
        }
        self.publish();
    }

    fn install_ffmpeg(&mut self) {
        if self.ffmpeg_state == FFMPEG_INSTALLING {
            return;
        }
        self.ffmpeg_state = FFMPEG_INSTALLING;
        self.publish_header();
        let _ = std::thread::Builder::new().name("ffmpeg-install".into()).spawn(|| {
            let result = run_winget(FFMPEG);
            on_view(move |v| v.ffmpeg_installed(result));
        });
    }

    fn ffmpeg_installed(&mut self, result: Result<(), String>) {
        self.ffmpeg = downloads::find_ffmpeg();
        (self.ffmpeg_state, self.ffmpeg_error) = match (result, &self.ffmpeg) {
            (_, Some(_)) => (FFMPEG_FOUND, String::new()),
            (Ok(()), None) => (FFMPEG_FAILED, "winget finished, but ffmpeg.exe wasn’t found. Restarting the app may help.".into()),
            (Err(e), None) => (FFMPEG_FAILED, e),
        };
        self.publish_header();
    }

    /// The page opened: files deleted outside the app show as missing, and an ffmpeg installed meanwhile counts.
    fn shown(&mut self) {
        if self.ffmpeg_state != FFMPEG_INSTALLING {
            self.ffmpeg = downloads::find_ffmpeg();
            if self.ffmpeg.is_some() {
                self.ffmpeg_state = FFMPEG_FOUND;
            } else if self.ffmpeg_state == FFMPEG_FOUND {
                self.ffmpeg_state = FFMPEG_MISSING;
            }
        }
        self.publish();
    }

    /// The whole list, the header and the button.
    fn publish(&mut self) {
        let list = downloads::list(&self.store).unwrap_or_else(|e| {
            eprintln!("Couldn't read the downloads: {e}");
            Vec::new()
        });
        self.notes.retain(|id, _| list.iter().any(|d| d.id == *id));
        let rows: Vec<DownloadRow> = list.iter().map(|d| self.row(d)).collect();
        self.rows.set_vec(rows);
        if let Some(ui) = self.ui.upgrade() {
            let done: Vec<&Download> = list.iter().filter(|d| d.state == State::Done).collect();
            let summary = match done.len() {
                0 => String::new(),
                n => format!("{n} {} · {}", if n == 1 { "video" } else { "videos" }, size_text(done.iter().map(|d| d.bytes).sum())),
            };
            ui.global::<Downloads>().set_summary(summary.into());
        }
        self.publish_header();
        self.update_button();
    }

    fn publish_header(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let g = ui.global::<Downloads>();
        g.set_folder(download_dir(&self.store).display().to_string().into());
        g.set_ffmpeg(self.ffmpeg_state);
        g.set_ffmpeg_error(self.ffmpeg_error.as_str().into());
    }

    fn row(&self, d: &Download) -> DownloadRow {
        let progress = self.running.get(&d.id).and_then(|r| r.progress);
        let (state, mut detail, fraction) = match d.state {
            State::Waiting => (ROW_WAITING, format!("Waiting · {}", d.quality.label()), 0.0),
            State::Running => (ROW_RUNNING, progress_text(progress), progress.map_or(0.0, |p| p.fraction)),
            State::Done if d.missing() => (ROW_DONE, "The saved file is gone: moved or deleted outside the app.".into(), 1.0),
            State::Done => (ROW_DONE, done_text(d), 1.0),
            State::Failed if d.error == downloads::INTERRUPTED => (ROW_FAILED, d.error.clone(), 0.0),
            State::Failed => (ROW_FAILED, format!("Couldn’t download: {}", d.error), 0.0),
        };
        if let Some(note) = self.notes.get(&d.id) {
            detail = note.clone();
        }
        DownloadRow {
            id: i32::try_from(d.id).unwrap_or(i32::MAX),
            title: d.title.as_str().into(),
            channel: d.channel.as_str().into(),
            thumb_id: d.video_id.as_str().into(),
            state,
            progress: fraction,
            detail: detail.into(),
            missing: d.state == State::Done && d.missing(),
        }
    }

    /// The player's Download button for the open video: hidden for anything but a YouTube stream.
    fn update_button(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let p = ui.global::<Player>();
        let url = p.get_url();
        let video_id = youtube_play::video_id(&url).filter(|_| !p.get_local());
        let (state, progress) = match video_id.map(|id| downloads::by_video(&self.store, id)) {
            None => (BUTTON_HIDDEN, 0.0),
            Some(Ok(Some(d))) => match d.state {
                State::Waiting => (BUTTON_WAITING, 0.0),
                State::Running => {
                    (BUTTON_RUNNING, self.running.get(&d.id).and_then(|r| r.progress).map_or(0.0, |p| p.fraction))
                }
                State::Done if !d.missing() => (BUTTON_DONE, 1.0),
                _ => (BUTTON_DOWNLOAD, 0.0),
            },
            Some(_) => (BUTTON_DOWNLOAD, 0.0),
        };
        p.set_download_state(state);
        p.set_download_progress(progress);
    }
}

/// Where new downloads go: the folder picked with "Change…", else the Videos folder's `Daily Wisp`.
fn download_dir(store: &Store) -> PathBuf {
    store
        .setting(DIR_KEY)
        .ok()
        .flatten()
        .filter(|d| !d.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| videos_folder().join("Daily Wisp"))
}

/// The user's Videos folder, wherever it was moved (OneDrive, another drive).
#[cfg(windows)]
fn videos_folder() -> PathBuf {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{FOLDERID_Videos, SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    let mut path: windows_sys::core::PWSTR = std::ptr::null_mut();
    // SAFETY: `path` receives a NUL-terminated string the shell allocates, read up to its NUL and freed
    // once, also when the call fails (as its documentation asks).
    let found = unsafe {
        let ok = SHGetKnownFolderPath(&FOLDERID_Videos, KF_FLAG_DEFAULT as u32, std::ptr::null_mut(), &mut path) >= 0;
        let found = (ok && !path.is_null()).then(|| {
            let len = (0..).take_while(|&i| *path.add(i) != 0).count();
            PathBuf::from(std::ffi::OsString::from_wide(std::slice::from_raw_parts(path, len)))
        });
        CoTaskMemFree(path as *const _);
        found
    };
    found.unwrap_or_else(|| home().join("Videos"))
}

#[cfg(not(windows))]
fn videos_folder() -> PathBuf {
    home().join("Videos")
}

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
}

/// Opens Explorer on the file's folder with the file selected.
fn show_in_explorer(file: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Explorer reads `/select,"path"` itself, so the quotes go in as they are (a path has no `"`).
        let _ = std::process::Command::new("explorer").raw_arg(format!("/select,\"{}\"", file.display())).spawn();
    }
    #[cfg(not(windows))]
    open_in_explorer(file.parent().unwrap_or(file));
}

fn open_in_explorer(dir: &Path) {
    let program = if cfg!(windows) { "explorer" } else { "xdg-open" };
    let _ = std::process::Command::new(program).arg(dir).spawn();
}

/// "1.2 GB", as Explorer counts (1024-based).
fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    let mut n = bytes as f64 / 1024.0;
    let mut unit = 0;
    while n >= 1000.0 && unit < UNITS.len() - 1 {
        n /= 1024.0;
        unit += 1;
    }
    if n < 10.0 && unit > 0 {
        format!("{n:.1} {}", UNITS[unit])
    } else {
        format!("{} {}", n.round().max(1.0), UNITS[unit])
    }
}

/// "12:32", or "1:02:33".
fn duration_text(secs: u32) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// "40 s left", "3 min left", "1 h 5 min left".
fn eta_text(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs} s left"),
        60..3600 => format!("{} min left", secs.div_ceil(60)),
        _ => format!("{} h {} min left", secs / 3600, secs % 3600 / 60),
    }
}

/// A running download's details: "45% · 3.1 MB/s · 2 min left".
fn progress_text(p: Option<Progress>) -> String {
    let Some(p) = p else { return "Starting…".into() };
    if p.fraction >= 0.999 {
        return "Finishing…".into();
    }
    let mut parts = vec![format!("{}%", (p.fraction * 100.0).floor() as u32)];
    parts.extend(p.speed.filter(|s| *s > 0.0).map(|s| format!("{}/s", size_text(s as u64))));
    parts.extend(p.eta.map(eta_text));
    parts.join(" · ")
}

/// The picture's size as the quality menu names it: "4K", "1440p".
fn height_text(height: u32) -> String {
    match height {
        4320 => "8K".into(),
        2160 => "4K".into(),
        h => format!("{h}p"),
    }
}

/// A saved video's details: "1440p · 1.2 GB · 12:32", plus "2 files" when its sound is a file of its own.
fn done_text(d: &Download) -> String {
    let mut parts = Vec::new();
    match (d.quality, d.height) {
        (Quality::Audio, _) => parts.push("Sound only".to_string()),
        (_, Some(h)) => parts.push(height_text(h)),
        (_, None) => {}
    }
    parts.push(size_text(d.bytes));
    parts.extend(d.duration.map(duration_text));
    if d.audio.is_some() {
        parts.push("2 files".into());
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_times_and_progress_read_like_explorer() {
        assert_eq!(size_text(0), "1 KB");
        assert_eq!(size_text(545_262), "532 KB");
        assert_eq!(size_text(3_250_000), "3.1 MB");
        assert_eq!(size_text(1_288_490_189), "1.2 GB");
        assert_eq!(size_text(150 << 20), "150 MB");
        assert_eq!(duration_text(752), "12:32");
        assert_eq!(duration_text(3753), "1:02:33");
        assert_eq!(eta_text(40), "40 s left");
        assert_eq!(eta_text(61), "2 min left");
        assert_eq!(eta_text(3900), "1 h 5 min left");
        assert_eq!(progress_text(None), "Starting…");
        let p = Progress { fraction: 0.457, speed: Some(3_250_000.0), eta: Some(100) };
        assert_eq!(progress_text(Some(p)), "45% · 3.1 MB/s · 2 min left");
        assert_eq!(progress_text(Some(Progress { fraction: 0.2, speed: None, eta: None })), "20%");
        assert_eq!(progress_text(Some(Progress { fraction: 1.0, speed: None, eta: None })), "Finishing…");
    }

    #[test]
    fn saved_videos_say_their_quality_size_and_length() {
        let d = Download {
            id: 1,
            video_id: "x".into(),
            url: String::new(),
            title: String::new(),
            channel: String::new(),
            channel_id: String::new(),
            quality: Quality::P2160,
            state: State::Done,
            dir: PathBuf::new(),
            file: Some("a".into()),
            audio: None,
            bytes: 1_288_490_189,
            height: Some(2160),
            duration: Some(752),
            error: String::new(),
            added_at: 0,
            done_at: None,
        };
        assert_eq!(done_text(&d), "4K · 1.2 GB · 12:32");
        let apart = Download { height: Some(1440), audio: Some("b".into()), ..d.clone() };
        assert_eq!(done_text(&apart), "1440p · 1.2 GB · 12:32 · 2 files");
        let sound = Download { quality: Quality::Audio, height: None, duration: None, ..d };
        assert_eq!(done_text(&sound), "Sound only · 1.2 GB");
    }
}
