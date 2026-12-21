//! Downloads: the player's Download button saves a YouTube video with yt-dlp at the player's quality, and
//! the Downloads page lists, plays and deletes what was saved (table `downloads_items`).
//!
//! YouTube serves picture and sound apart above 360p, and yt-dlp needs ffmpeg to join them. With ffmpeg
//! (`find_ffmpeg`) each download is one file, chapters included. Without it the two are saved side by
//! side (`Title [id].f308.webm` and `Title [id].f251.webm`) and the app's player opens them together
//! (`player::Mpv::load_file`); another player shows the picture without sound.
//!
//! yt-dlp reports through `--print` and `--progress-template` lines that start with a marker of the app's
//! own (`DWFMT`, `DWPROG`, `DWFILE`), so its other output never reads as progress.

use std::path::{Path, PathBuf};

use rusqlite::{params, OptionalExtension, Row};

use crate::error::Result;
use crate::player::Quality;
use crate::store::Store;

pub const MODULE: &str = "downloads";
const MIGRATIONS: &[&str] = &[r#"
CREATE TABLE downloads_items (
    id         INTEGER PRIMARY KEY,
    video_id   TEXT NOT NULL UNIQUE,
    url        TEXT NOT NULL,
    title      TEXT NOT NULL,
    channel    TEXT NOT NULL,
    channel_id TEXT NOT NULL,
    quality    TEXT NOT NULL,
    state      INTEGER NOT NULL,
    dir        TEXT NOT NULL,
    file       TEXT,
    audio      TEXT,
    bytes      INTEGER NOT NULL DEFAULT 0,
    height     INTEGER,
    duration   INTEGER,
    error      TEXT NOT NULL DEFAULT '',
    added_at   INTEGER NOT NULL,
    done_at    INTEGER
);
CREATE INDEX downloads_items_by_added ON downloads_items (added_at DESC);
"#];

/// The reason shown for downloads the app was closed in the middle of (yt-dlp ends with the app).
pub const INTERRUPTED: &str = "Stopped when the app closed. Retry picks up where it stopped.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// In line behind the downloads that are running.
    Waiting,
    Running,
    Done,
    Failed,
}

impl State {
    fn code(self) -> i64 {
        match self {
            State::Waiting => 0,
            State::Running => 1,
            State::Done => 2,
            State::Failed => 3,
        }
    }

    fn from_code(code: i64) -> State {
        match code {
            0 => State::Waiting,
            1 => State::Running,
            2 => State::Done,
            _ => State::Failed,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Download {
    pub id: i64,
    pub video_id: String,
    /// The video's watch link.
    pub url: String,
    pub title: String,
    pub channel: String,
    pub channel_id: String,
    pub quality: Quality,
    pub state: State,
    /// The folder it was saved in.
    pub dir: PathBuf,
    /// What the player opens: the video, or only its picture when `audio` is set, or the sound alone
    /// (Audio only). None until done.
    pub file: Option<PathBuf>,
    /// The sound, when it was saved apart (no ffmpeg).
    pub audio: Option<PathBuf>,
    pub bytes: u64,
    /// The picture's height; None for sound only.
    pub height: Option<u32>,
    /// Seconds.
    pub duration: Option<u32>,
    /// Why it failed.
    pub error: String,
    pub added_at: i64,
    pub done_at: Option<i64>,
}

impl Download {
    /// Done, but a file it saved is gone (deleted or moved outside the app).
    pub fn missing(&self) -> bool {
        self.state == State::Done && (self.file.is_none() || [&self.file, &self.audio].into_iter().flatten().any(|f| !f.is_file()))
    }
}

/// What a finished download saved.
#[derive(Debug, Clone, PartialEq)]
pub struct Saved {
    pub file: PathBuf,
    pub audio: Option<PathBuf>,
    pub bytes: u64,
    pub height: Option<u32>,
    pub duration: Option<u32>,
}

/// A download to add.
pub struct NewDownload<'a> {
    pub url: &'a str,
    pub video_id: &'a str,
    pub title: &'a str,
    pub channel: &'a str,
    pub channel_id: &'a str,
    pub quality: Quality,
    pub dir: &'a Path,
}

/// Creates the table, and marks downloads the app was closed in the middle of as failed, so Retry can
/// carry on from yt-dlp's partial files.
pub fn enable(store: &mut Store) -> Result<()> {
    store.migrate_module(MODULE, MIGRATIONS)?;
    store
        .connection()
        .execute("UPDATE downloads_items SET state = 3, error = ?1 WHERE state IN (0, 1)", [INTERRUPTED])?;
    Ok(())
}

const COLUMNS: &str =
    "id, video_id, url, title, channel, channel_id, quality, state, dir, file, audio, bytes, height, duration, error, added_at, done_at";

fn from_row(r: &Row) -> rusqlite::Result<Download> {
    let path = |i: usize| r.get::<_, Option<String>>(i).map(|p| p.map(PathBuf::from));
    let small = |i: usize| r.get::<_, Option<i64>>(i).map(|n| n.and_then(|n| u32::try_from(n).ok()));
    Ok(Download {
        id: r.get(0)?,
        video_id: r.get(1)?,
        url: r.get(2)?,
        title: r.get(3)?,
        channel: r.get(4)?,
        channel_id: r.get(5)?,
        quality: Quality::from_key(&r.get::<_, String>(6)?).unwrap_or(Quality::P1080),
        state: State::from_code(r.get(7)?),
        dir: PathBuf::from(r.get::<_, String>(8)?),
        file: path(9)?,
        audio: path(10)?,
        bytes: u64::try_from(r.get::<_, i64>(11)?).unwrap_or(0),
        height: small(12)?,
        duration: small(13)?,
        error: r.get(14)?,
        added_at: r.get(15)?,
        done_at: r.get(16)?,
    })
}

/// Adds a download, waiting its turn. A video already in the list (one that failed, or a second press) is
/// put back in line at this quality and folder instead: one row per video. Returns its id.
pub fn add(store: &Store, d: &NewDownload, now: i64) -> Result<i64> {
    Ok(store.connection().query_row(
        "INSERT INTO downloads_items (video_id, url, title, channel, channel_id, quality, state, dir, added_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, ?8)
         ON CONFLICT (video_id) DO UPDATE SET
             url = excluded.url, title = excluded.title, channel = excluded.channel, channel_id = excluded.channel_id,
             quality = excluded.quality, state = 0, dir = excluded.dir, file = NULL, audio = NULL, bytes = 0,
             error = '', added_at = excluded.added_at, done_at = NULL
         RETURNING id",
        params![d.video_id, d.url, d.title, d.channel, d.channel_id, d.quality.key(), d.dir.to_string_lossy(), now],
        |r| r.get(0),
    )?)
}

/// Every download, the newest first.
pub fn list(store: &Store) -> Result<Vec<Download>> {
    let mut stmt =
        store.connection().prepare_cached(&format!("SELECT {COLUMNS} FROM downloads_items ORDER BY added_at DESC, id DESC"))?;
    let rows = stmt.query_map([], from_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn get(store: &Store, id: i64) -> Result<Option<Download>> {
    let sql = format!("SELECT {COLUMNS} FROM downloads_items WHERE id = ?1");
    Ok(store.connection().query_row(&sql, [id], from_row).optional()?)
}

/// The download of a YouTube video, if it has one.
pub fn by_video(store: &Store, video_id: &str) -> Result<Option<Download>> {
    let sql = format!("SELECT {COLUMNS} FROM downloads_items WHERE video_id = ?1");
    Ok(store.connection().query_row(&sql, [video_id], from_row).optional()?)
}

/// The download whose turn is next: the one waiting longest.
pub fn next_waiting(store: &Store) -> Result<Option<Download>> {
    let sql = format!("SELECT {COLUMNS} FROM downloads_items WHERE state = 0 ORDER BY added_at, id LIMIT 1");
    Ok(store.connection().query_row(&sql, [], from_row).optional()?)
}

fn set_state(store: &Store, id: i64, state: State, error: &str) -> Result<()> {
    store
        .connection()
        .execute("UPDATE downloads_items SET state = ?2, error = ?3 WHERE id = ?1", params![id, state.code(), error])?;
    Ok(())
}

pub fn set_running(store: &Store, id: i64) -> Result<()> {
    set_state(store, id, State::Running, "")
}

/// Back in line (Retry).
pub fn set_waiting(store: &Store, id: i64) -> Result<()> {
    set_state(store, id, State::Waiting, "")
}

pub fn fail(store: &Store, id: i64, error: &str) -> Result<()> {
    set_state(store, id, State::Failed, error)
}

pub fn finish(store: &Store, id: i64, saved: &Saved, now: i64) -> Result<()> {
    store.connection().execute(
        "UPDATE downloads_items SET state = 2, error = '', file = ?2, audio = ?3, bytes = ?4, height = ?5, duration = ?6,
             done_at = ?7
         WHERE id = ?1",
        params![
            id,
            saved.file.to_string_lossy(),
            saved.audio.as_ref().map(|a| a.to_string_lossy().into_owned()),
            i64::try_from(saved.bytes).unwrap_or(i64::MAX),
            saved.height,
            saved.duration,
            now
        ],
    )?;
    Ok(())
}

/// Takes a download off the list and returns it; its files stay (`delete_files`).
pub fn remove(store: &Store, id: i64) -> Result<Option<Download>> {
    let d = get(store, id)?;
    store.connection().execute("DELETE FROM downloads_items WHERE id = ?1", [id])?;
    Ok(d)
}

/// Files yt-dlp keeps while it works: partial downloads and their resume state.
fn is_partial(name: &str) -> bool {
    name.ends_with(".part") || name.ends_with(".ytdl") || name.ends_with(".temp") || name.contains(".part-Frag")
}

/// Deletes what a download saved or left half done: its files, plus yt-dlp's partial files for the video
/// in its folder and the separate streams of a join that did not finish (`Title [id].f308.webm`). Files
/// of other videos, and a whole `Title [id].ext` the app did not save, are never touched. Files already
/// gone are fine.
pub fn delete_files(d: &Download) -> std::io::Result<()> {
    let gone = |r: std::io::Result<()>| match r {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    };
    for f in [&d.file, &d.audio].into_iter().flatten() {
        gone(std::fs::remove_file(f))?;
    }
    let tag = format!("[{}].", d.video_id);
    let stream = format!("[{}].f", d.video_id);
    if let Ok(entries) = std::fs::read_dir(&d.dir) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.contains(&tag) && (is_partial(&name) || name.contains(&stream)) && e.path().is_file() {
                gone(std::fs::remove_file(e.path()))?;
            }
        }
    }
    Ok(())
}

const FORMAT_MARK: &str = "DWFMT ";
const PROGRESS_MARK: &str = "DWPROG ";
const FILE_MARK: &str = "DWFILE ";

/// yt-dlp's arguments for downloading `url` into `dir` at `quality`. With ffmpeg, the format the player
/// uses (`Quality::ytdl_format`), joined into one file with the video's chapters. Without, the same
/// picture and the best sound as two files, since yt-dlp can't join them.
pub fn args(url: &str, quality: Quality, dir: &Path, ffmpeg: Option<&Path>) -> Vec<String> {
    let mut args: Vec<String> = [
        "--newline",
        "--no-colors",
        "--no-playlist",
        // `--print` makes yt-dlp quiet, progress included; this brings the progress back.
        "--progress",
        // The file's date is the day it was saved, not the upload date, so the folder sorts by download.
        "--no-mtime",
    ]
    .map(String::from)
    .into();
    args.extend([
        "--progress-template".into(),
        format!(
            "download:{PROGRESS_MARK}%(info.vcodec)s %(progress.downloaded_bytes)s %(progress.total_bytes)s \
             %(progress.total_bytes_estimate)s %(progress.speed)s %(progress.eta)s"
        ),
        "--print".into(),
        format!("before_dl:{FORMAT_MARK}%(vcodec)s %(acodec)s %(height)s %(duration)s"),
        "--print".into(),
        format!("after_move:{FILE_MARK}%(filepath)s"),
        "-P".into(),
        dir.to_string_lossy().into_owned(),
    ]);
    match ffmpeg {
        Some(ffmpeg) => args.extend([
            "--ffmpeg-location".into(),
            ffmpeg.to_string_lossy().into_owned(),
            "--embed-chapters".into(),
            "-f".into(),
            quality.ytdl_format(),
            "-o".into(),
            // A long title is cut to 150 bytes, which keeps the path well under Windows' 260 characters.
            "%(title).150B [%(id)s].%(ext)s".into(),
        ]),
        None => args.extend(["-f".into(), separate_format(quality), "-o".into(), "%(title).150B [%(id)s].f%(format_id)s.%(ext)s".into()]),
    }
    // `--` so a link can never be read as an option.
    args.extend(["--".into(), url.into()]);
    args
}

/// The format for saving without ffmpeg: the picture `Quality::ytdl_format` would pick (AV1 only when
/// nothing else fits) and, after the comma, the sound as a download of its own.
fn separate_format(quality: Quality) -> String {
    match quality.height() {
        _ if quality == Quality::Audio => "ba/b".into(),
        Some(h) => format!("bv[height<=?{h}][vcodec!^=av01]/bv[height<=?{h}]/b[height<=?{h}]/b,ba"),
        None => "bv[vcodec!^=av01]/bv/b,ba".into(),
    }
}

/// One line of yt-dlp's output that the app asked for.
#[derive(Debug, Clone, PartialEq)]
enum Line {
    /// A format is about to download (a joined download prints one for both streams).
    Format { video: bool, audio: bool, height: Option<u32>, duration: Option<u32> },
    /// Progress of the stream downloading: picture (or a joined format's picture) or sound.
    Progress { video: bool, done: f64, total: Option<f64>, speed: Option<f64>, eta: Option<f64> },
    /// A file is in its final place.
    File(PathBuf),
}

/// yt-dlp prints `NA` for fields it doesn't know.
fn number(field: Option<&str>) -> Option<f64> {
    field.and_then(|f| f.parse::<f64>().ok()).filter(|n| n.is_finite() && *n >= 0.0)
}

/// A codec field: `none` means the format has no such stream; `NA` (unknown) counts as having one.
fn has(codec: Option<&str>) -> bool {
    codec.is_some_and(|c| c != "none")
}

fn parse(line: &str) -> Option<Line> {
    if let Some(path) = line.strip_prefix(FILE_MARK) {
        return (!path.trim().is_empty()).then(|| Line::File(PathBuf::from(path.trim())));
    }
    if let Some(rest) = line.strip_prefix(FORMAT_MARK) {
        let mut f = rest.split(' ');
        let (video, audio) = (has(f.next()), has(f.next()));
        let height = number(f.next()).map(|h| h as u32);
        let duration = number(f.next()).map(|d| d.round() as u32);
        return Some(Line::Format { video, audio, height, duration });
    }
    let rest = line.strip_prefix(PROGRESS_MARK)?;
    let mut f = rest.split(' ');
    let video = has(f.next());
    let done = number(f.next())?;
    let (total, estimate) = (number(f.next()), number(f.next()));
    Some(Line::Progress { video, done, total: total.or(estimate), speed: number(f.next()), eta: number(f.next()) })
}

/// Where a running download is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Progress {
    /// Of the whole download, 0 to 1.
    pub fraction: f32,
    /// Bytes per second, when yt-dlp knows.
    pub speed: Option<f64>,
    /// Seconds left of the stream downloading.
    pub eta: Option<u64>,
}

/// The picture's share of a download whose sound comes apart: 4K60 VP9 was 18.5 Mbit/s and 1080p 2-4
/// against ~0.13 for Opus sound [checked 21 Dec 2026]; lower qualities shift it a little, which only moves
/// the bar.
const PICTURE_SHARE: f32 = 0.95;

/// Turns yt-dlp's lines into the download's progress and, at the end, what it saved.
#[derive(Debug)]
struct Tracker {
    audio_only: bool,
    /// The share of the download in streams already fetched.
    done_share: f32,
    /// The stream fetching now: whether it is the picture, its size, bytes so far.
    current: Option<(bool, Option<f64>, f64)>,
    /// What the last format line said: picture, sound.
    format: (bool, bool),
    /// Files saved, with what the format line before each said they hold.
    files: Vec<(bool, bool, PathBuf)>,
    height: Option<u32>,
    duration: Option<u32>,
}

impl Tracker {
    fn new(quality: Quality) -> Tracker {
        Tracker {
            audio_only: quality == Quality::Audio,
            done_share: 0.0,
            current: None,
            format: (false, false),
            files: Vec::new(),
            height: None,
            duration: None,
        }
    }

    fn share(&self, video: bool) -> f32 {
        match (self.audio_only, video) {
            (true, _) => 1.0,
            (false, true) => PICTURE_SHARE,
            (false, false) => 1.0 - PICTURE_SHARE,
        }
    }

    fn line(&mut self, line: Line) -> Option<Progress> {
        match line {
            Line::Format { video, audio, height, duration } => {
                self.format = (video, audio);
                if video {
                    self.height = self.height.max(height);
                }
                self.duration = self.duration.or(duration);
                None
            }
            Line::Progress { video, done, total, speed, eta } => {
                // The next stream: the other kind, or the same kind starting over at another size.
                if let Some((was_video, was_total, was_done)) = self.current {
                    if was_video != video || (was_total != total && done < was_done) {
                        self.done_share += self.share(was_video);
                    }
                }
                self.current = Some((video, total, done));
                let part = total.filter(|t| *t > 0.0).map_or(0.0, |t| (done / t).clamp(0.0, 1.0)) as f32;
                let fraction = (self.done_share + self.share(video) * part).clamp(0.0, 1.0);
                Some(Progress { fraction, speed, eta: eta.map(|e| e.round() as u64) })
            }
            Line::File(path) => {
                self.files.push((self.format.0, self.format.1, path));
                None
            }
        }
    }

    /// What was saved: the file with the picture (with its sound, or the sound apart), or the sound alone.
    /// Without yt-dlp's file lines (a video it had already saved), the video's files in `dir`.
    fn saved(mut self, dir: &Path, video_id: &str) -> Option<Saved> {
        if self.files.is_empty() {
            self.files = files_of(dir, video_id);
        }
        let main = self.files.iter().find(|f| f.0).or_else(|| self.files.first())?;
        let audio = (!main.1).then(|| self.files.iter().find(|f| !f.0 && f.1 && f.2 != main.2)).flatten();
        let (file, audio) = (main.2.clone(), audio.map(|a| a.2.clone()));
        let bytes = [Some(&file), audio.as_ref()].into_iter().flatten().filter_map(|f| std::fs::metadata(f).ok()).map(|m| m.len()).sum();
        Some(Saved { file, audio, bytes, height: self.height, duration: self.duration })
    }
}

/// A video's saved files in `dir`, as (picture, sound, path): one file holds both; of two streams saved
/// apart, the larger is the picture.
fn files_of(dir: &Path, video_id: &str) -> Vec<(bool, bool, PathBuf)> {
    let tag = format!("[{video_id}].");
    let mut found: Vec<(u64, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.contains(&tag) && !is_partial(&name)
        })
        .filter_map(|e| Some((e.metadata().ok().filter(|m| m.is_file())?.len(), e.path())))
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0));
    match found.len() {
        1 => vec![(true, true, found.remove(0).1)],
        _ => found.into_iter().take(2).enumerate().map(|(i, (_, p))| (i == 0, i == 1, p)).collect(),
    }
}

/// Downloads one video with yt-dlp into `dir`: blocking, minutes for a long video, so off the UI thread.
/// `on_progress` gets each step. Stops yt-dlp once `cancelled` returns true (its partial files stay for
/// `delete_files` or a retry).
pub fn run(
    url: &str,
    video_id: &str,
    quality: Quality,
    dir: &Path,
    ffmpeg: Option<&Path>,
    cancelled: &dyn Fn() -> bool,
    on_progress: &mut dyn FnMut(Progress),
) -> std::result::Result<Saved, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("Couldn't create the folder {}: {e}", dir.display()))?;
    let mut tracker = Tracker::new(quality);
    crate::ytdlp::run_lines(&args(url, quality, dir, ffmpeg), cancelled, &mut |line| {
        if let Some(p) = parse(line).and_then(|l| tracker.line(l)) {
            on_progress(p);
        }
    })
    .map_err(|e| short_error(&e))?;
    tracker.saved(dir, video_id).ok_or_else(|| "yt-dlp finished without saving a file.".into())
}

/// yt-dlp's error without the prefixes ("yt-dlp failed: ERROR: [youtube] abc: Video unavailable" becomes
/// "Video unavailable").
pub fn short_error(e: &str) -> String {
    let e = e.strip_prefix("yt-dlp failed: ").unwrap_or(e);
    let e = e.strip_prefix("ERROR: ").unwrap_or(e);
    // "[youtube] abc: " names the extractor and the video, which the row already shows.
    let e = match e.strip_prefix('[').and_then(|r| r.split_once("] ")) {
        Some((_, rest)) => rest.split_once(": ").map_or(rest, |(_, msg)| msg),
        None => e,
    };
    e.trim().to_string()
}

/// ffmpeg, which yt-dlp needs to join picture and sound: PATH, then where winget (its Links folder, or a
/// package folder such as `Gyan.FFmpeg.Essentials_…\ffmpeg-9.0.2-essentials_build\bin`), Scoop and
/// Chocolatey put it, then next to yt-dlp. The app's PATH is the one it started with, so an install made
/// while it runs is found through those folders.
pub fn find_ffmpeg() -> Option<PathBuf> {
    let exe = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
    let on_path = std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join(exe)).find(|p| p.is_file()));
    if on_path.is_some() {
        return on_path;
    }
    let env = |k: &str| std::env::var_os(k).map(PathBuf::from);
    let mut dirs = Vec::new();
    if let Some(local) = env("LOCALAPPDATA") {
        let winget = local.join("Microsoft").join("WinGet");
        dirs.push(winget.join("Links"));
        let packages = std::fs::read_dir(winget.join("Packages")).into_iter().flatten().flatten();
        for p in packages.filter(|e| e.file_name().to_string_lossy().to_lowercase().contains("ffmpeg")) {
            dirs.push(p.path());
            dirs.push(p.path().join("bin"));
            dirs.extend(std::fs::read_dir(p.path()).into_iter().flatten().flatten().map(|e| e.path().join("bin")));
        }
    }
    dirs.extend(env("USERPROFILE").map(|p| p.join("scoop").join("shims")));
    dirs.extend(env("ProgramData").map(|p| p.join("chocolatey").join("bin")));
    dirs.extend(env("ProgramFiles").map(|p| p.join("ffmpeg").join("bin")));
    dirs.extend(crate::ytdlp::find_ytdlp().and_then(|y| y.parent().map(Path::to_path_buf)));
    dirs.into_iter().map(|d| d.join(exe)).find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        let mut s = Store::open_in_memory().unwrap();
        enable(&mut s).unwrap();
        s
    }

    fn new<'a>(id: &'a str, dir: &'a Path) -> NewDownload<'a> {
        NewDownload { url: "https://www.youtube.com/watch?v=x", video_id: id, title: "T", channel: "C", channel_id: "UCx", quality: Quality::P1440, dir }
    }

    #[test]
    fn args_join_with_ffmpeg_and_save_apart_without() {
        let dir = Path::new(r"C:\Videos\Daily Wisp");
        let a = args("https://www.youtube.com/watch?v=x", Quality::P1440, dir, Some(Path::new(r"C:\ff\ffmpeg.exe")));
        let after = |flag: &str| a.iter().position(|x| x == flag).map(|i| a[i + 1].clone());
        assert_eq!(after("-f"), Some(Quality::P1440.ytdl_format()));
        assert_eq!(after("-P").as_deref(), Some(r"C:\Videos\Daily Wisp"));
        assert_eq!(after("--ffmpeg-location").as_deref(), Some(r"C:\ff\ffmpeg.exe"));
        assert!(a.contains(&"--embed-chapters".to_string()));
        assert_eq!(a[a.len() - 2..], ["--".to_string(), "https://www.youtube.com/watch?v=x".to_string()]);
        let a = args("https://www.youtube.com/watch?v=x", Quality::P2160, dir, None);
        let after = |flag: &str| a.iter().position(|x| x == flag).map(|i| a[i + 1].clone());
        assert_eq!(after("-f").as_deref(), Some("bv[height<=?2160][vcodec!^=av01]/bv[height<=?2160]/b[height<=?2160]/b,ba"));
        // Two streams of one video need names of their own.
        assert!(after("-o").unwrap().contains(".f%(format_id)s."));
        assert!(!a.iter().any(|x| x == "--embed-chapters" || x == "--ffmpeg-location"));
        assert_eq!(separate_format(Quality::Audio), "ba/b");
        assert_eq!(separate_format(Quality::Best), "bv[vcodec!^=av01]/bv/b,ba");
    }

    #[test]
    fn reads_yt_dlps_lines() {
        // As yt-dlp 2026.12.12 printed them for a two-stream download [21 Dec 2026].
        assert_eq!(
            parse("DWFMT vp9 none 240 19"),
            Some(Line::Format { video: true, audio: false, height: Some(240), duration: Some(19) })
        );
        assert_eq!(parse("DWFMT none opus NA 19"), Some(Line::Format { video: false, audio: true, height: None, duration: Some(19) }));
        assert_eq!(
            parse("DWPROG vp9 1024 293080 NA 302803.6728708404 0"),
            Some(Line::Progress { video: true, done: 1024.0, total: Some(293080.0), speed: Some(302803.6728708404), eta: Some(0.0) })
        );
        // Size unknown: the estimate stands in.
        assert_eq!(
            parse("DWPROG none 10 NA 2000.5 NA NA"),
            Some(Line::Progress { video: false, done: 10.0, total: Some(2000.5), speed: None, eta: None })
        );
        assert_eq!(
            parse(r"DWFILE C:\v\Me at the zoo [jNQXAC9IVRw].f242.webm"),
            Some(Line::File(PathBuf::from(r"C:\v\Me at the zoo [jNQXAC9IVRw].f242.webm")))
        );
        assert_eq!(parse("[download]  45.0% of 10MiB"), None);
        assert_eq!(parse("DWPROG vp9 NA NA NA NA NA"), None);
    }

    #[test]
    fn progress_covers_both_streams_and_finds_the_files() {
        let dir = std::env::temp_dir().join(format!("dw-dl-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (v, a) = (dir.join("T [abc].f308.webm"), dir.join("T [abc].f251.webm"));
        std::fs::write(&v, vec![0u8; 900]).unwrap();
        std::fs::write(&a, vec![0u8; 100]).unwrap();
        let mut t = Tracker::new(Quality::P1440);
        let mut step = |line: &str| parse(line).and_then(|l| t.line(l)).map(|p| (p.fraction * 1000.0).round() / 1000.0);
        assert_eq!(step("DWFMT vp9 none 1440 600"), None);
        assert_eq!(step("DWPROG vp9 0 1000 NA NA NA"), Some(0.0));
        assert_eq!(step("DWPROG vp9 500 1000 NA 10 5"), Some(0.475));
        assert_eq!(step("DWPROG vp9 1000 1000 NA NA 0"), Some(0.95));
        assert_eq!(step(&format!("DWFILE {}", v.display())), None);
        assert_eq!(step("DWFMT none opus NA 600"), None);
        assert_eq!(step("DWPROG none 50 100 NA NA NA"), Some(0.975));
        assert_eq!(step("DWPROG none 100 100 NA NA NA"), Some(1.0));
        assert_eq!(step(&format!("DWFILE {}", a.display())), None);
        let saved = t.saved(&dir, "abc").unwrap();
        assert_eq!(saved, Saved { file: v.clone(), audio: Some(a.clone()), bytes: 1000, height: Some(1440), duration: Some(600) });

        // Joined by ffmpeg: one format line for both streams, one file.
        let mut t = Tracker::new(Quality::P1080);
        for l in ["DWFMT vp9 opus 1080 600", "DWPROG vp9 1000 1000 NA NA NA", "DWPROG none 0 100 NA NA NA"] {
            t.line(parse(l).unwrap());
        }
        let p = t.line(parse("DWPROG none 100 100 NA NA NA").unwrap()).unwrap();
        assert!((p.fraction - 1.0).abs() < 1e-6);
        t.line(Line::File(v.clone()));
        assert_eq!(t.saved(&dir, "abc").map(|s| (s.file, s.audio)), Some((v.clone(), None)));

        // Sound only is the whole bar.
        let mut t = Tracker::new(Quality::Audio);
        t.line(parse("DWFMT none opus NA 600").unwrap());
        assert_eq!(t.line(parse("DWPROG none 50 100 NA NA NA").unwrap()).map(|p| p.fraction), Some(0.5));

        // No file lines (already saved): the video's files in the folder, the larger as the picture.
        let saved = Tracker::new(Quality::P1440).saved(&dir, "abc").unwrap();
        assert_eq!((saved.file, saved.audio), (v, Some(a)));
        assert!(Tracker::new(Quality::P1440).saved(&dir, "other").is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn one_row_per_video_through_its_states() {
        let s = store();
        let dir = Path::new(r"C:\v");
        let id = add(&s, &new("abc", dir), 100).unwrap();
        let other = add(&s, &new("def", dir), 200).unwrap();
        assert_eq!(list(&s).unwrap().iter().map(|d| d.id).collect::<Vec<_>>(), [other, id]);
        assert_eq!(next_waiting(&s).unwrap().map(|d| d.id), Some(id));
        set_running(&s, id).unwrap();
        assert_eq!(next_waiting(&s).unwrap().map(|d| d.id), Some(other));
        let saved = Saved { file: dir.join("a.webm"), audio: Some(dir.join("a.f251.webm")), bytes: 5, height: Some(1440), duration: Some(9) };
        finish(&s, id, &saved, 300).unwrap();
        let d = by_video(&s, "abc").unwrap().unwrap();
        assert_eq!((d.state, d.file.clone(), d.audio.clone(), d.bytes, d.height, d.done_at), (State::Done, Some(saved.file), saved.audio, 5, Some(1440), Some(300)));
        assert_eq!(d.quality, Quality::P1440);
        // The files aren't on disk.
        assert!(d.missing());
        fail(&s, other, "Video unavailable").unwrap();
        let d = get(&s, other).unwrap().unwrap();
        assert_eq!((d.state, d.error.as_str()), (State::Failed, "Video unavailable"));
        // Downloading it again reuses its row, in line again and at the top.
        let again = add(&s, &NewDownload { quality: Quality::P720, ..new("def", dir) }, 400).unwrap();
        assert_eq!(again, other);
        let d = get(&s, other).unwrap().unwrap();
        assert_eq!((d.state, d.quality, d.error.as_str(), d.added_at), (State::Waiting, Quality::P720, "", 400));
        assert_eq!(remove(&s, other).unwrap().map(|d| d.id), Some(other));
        assert_eq!(get(&s, other).unwrap(), None);
        assert_eq!(list(&s).unwrap().len(), 1);
    }

    #[test]
    fn closing_the_app_stops_downloads_for_a_retry() {
        let mut s = store();
        let dir = Path::new("v");
        let (a, b, c) = (add(&s, &new("a", dir), 1).unwrap(), add(&s, &new("b", dir), 2).unwrap(), add(&s, &new("c", dir), 3).unwrap());
        set_running(&s, a).unwrap();
        finish(&s, c, &Saved { file: dir.join("c"), audio: None, bytes: 1, height: None, duration: None }, 4).unwrap();
        enable(&mut s).unwrap();
        let state = |id| get(&s, id).unwrap().map(|d| (d.state, d.error));
        assert_eq!(state(a), Some((State::Failed, INTERRUPTED.into())));
        assert_eq!(state(b), Some((State::Failed, INTERRUPTED.into())));
        assert_eq!(state(c), Some((State::Done, String::new())));
    }

    #[test]
    fn deleting_takes_the_videos_files_only() {
        let dir = std::env::temp_dir().join(format!("dw-del-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let names = [
            "T [abc].webm",              // the saved file
            "T [abc].f308.webm.part",    // a partial stream
            "T [abc].f251.webm",         // a stream left by a join that didn't finish
            "T [abc].f308.webm.ytdl",
            "T [abcd].f308.webm.part",   // another video
            "U [xyz].webm",
            "notes [abc].txt",           // not the app's
        ];
        for n in names {
            std::fs::write(dir.join(n), b"x").unwrap();
        }
        let d = Download {
            id: 1,
            video_id: "abc".into(),
            url: String::new(),
            title: "T".into(),
            channel: String::new(),
            channel_id: String::new(),
            quality: Quality::P1080,
            state: State::Done,
            dir: dir.clone(),
            file: Some(dir.join("T [abc].webm")),
            audio: Some(dir.join("gone.webm")),
            bytes: 0,
            height: None,
            duration: None,
            error: String::new(),
            added_at: 0,
            done_at: None,
        };
        delete_files(&d).unwrap();
        let mut left: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, ["T [abcd].f308.webm.part", "U [xyz].webm", "notes [abc].txt"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn errors_lose_yt_dlps_prefixes() {
        assert_eq!(short_error("yt-dlp failed: ERROR: [youtube] abc: Video unavailable"), "Video unavailable");
        assert_eq!(short_error("yt-dlp failed: ERROR: unable to write data"), "unable to write data");
        assert_eq!(short_error("yt-dlp isn't installed or isn't on PATH."), "yt-dlp isn't installed or isn't on PATH.");
    }

    /// Saves YouTube's first video (19 s) with the yt-dlp and ffmpeg found on this PC.
    /// `cargo test -p daily-wisp-core --lib -- --ignored live_download --nocapture`
    #[test]
    #[ignore]
    fn live_download() {
        let dir = std::env::temp_dir().join(format!("daily-wisp-download-test-{}", std::process::id()));
        let ffmpeg = find_ffmpeg();
        let mut steps = Vec::new();
        let saved = run("https://www.youtube.com/watch?v=jNQXAC9IVRw", "jNQXAC9IVRw", Quality::P360, &dir, ffmpeg.as_deref(), &|| false, &mut |p| {
            steps.push(p.fraction)
        });
        println!("ffmpeg {ffmpeg:?}\nsaved {saved:?}\n{} progress steps, last {:?}", steps.len(), steps.last());
        let saved = saved.unwrap();
        assert!(saved.file.is_file() && saved.bytes > 0);
        assert_eq!(saved.audio.is_some(), ffmpeg.is_none());
        assert!(steps.windows(2).all(|w| w[0] <= w[1] + 1e-6), "progress went back: {steps:?}");
        assert!(steps.last().is_some_and(|f| *f > 0.99));
        assert_eq!(saved.duration, Some(19));
        // Cancelled at once: no file, an error.
        let other = dir.join("cancelled");
        assert!(run("https://www.youtube.com/watch?v=jNQXAC9IVRw", "jNQXAC9IVRw", Quality::P360, &other, None, &|| true, &mut |_| {}).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
