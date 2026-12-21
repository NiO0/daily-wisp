//! mpv as a child process (handover 9). mpv resolves streams through its own yt-dlp hook and draws its
//! own controls; the app only picks the quality and, on Windows, the native window mpv draws into.
//! Twitch links are resolved here first (twitch_play), which is faster; yt-dlp is the fallback.
//!
//! The app talks to mpv over its JSON IPC (a named pipe on Windows, a Unix socket elsewhere), on two
//! connections with a thread each: one only reads events, the other runs commands in the order they were
//! given. A synchronous Windows pipe handle cannot be read on one thread while another writes to it.
//!
//! One mpv can stay idle between videos and preload the next one paused (`load` with `paused`), so a
//! click only has to unpause it.
//!
//! Only the newest load counts (`Tickets`): resolving a YouTube link takes seconds, and before this a
//! click waited behind every card the pointer had rested on, which then played first.

use std::io::{self, BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// How long mpv gets to open its IPC server after starting.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Seconds of video a paused preload buffers: enough to start at once, little data per hovered card.
const PRELOAD_SECS: f64 = 5.0;
/// mpv's default read-ahead (1000 hours: in practice the cache size limits it).
const FULL_CACHE_SECS: f64 = 3_600_000.0;
/// Error lines mpv logged before a failure, kept for the error details.
const LOG_LINES: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quality {
    Best,
    /// 4K. YouTube serves it, and 1440p, as VP9 or AV1 only (no H.264), so these need a GPU that decodes
    /// VP9 to stay light; AV1 is still avoided while VP9 exists (`ytdl_format`).
    P2160,
    P1440,
    P1080,
    P720,
    P480,
    P360,
    Audio,
}

impl Quality {
    /// Menu order: best first.
    pub const ALL: [Quality; 8] = [
        Quality::Best,
        Quality::P2160,
        Quality::P1440,
        Quality::P1080,
        Quality::P720,
        Quality::P480,
        Quality::P360,
        Quality::Audio,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Quality::Best => "Best",
            Quality::P2160 => "4K",
            Quality::P1440 => "1440p",
            Quality::P1080 => "1080p",
            Quality::P720 => "720p",
            Quality::P480 => "480p",
            Quality::P360 => "360p",
            Quality::Audio => "Audio only",
        }
    }

    /// Stored in settings.
    pub fn key(self) -> &'static str {
        match self {
            Quality::Best => "best",
            Quality::P2160 => "2160",
            Quality::P1440 => "1440",
            Quality::P1080 => "1080",
            Quality::P720 => "720",
            Quality::P480 => "480",
            Quality::P360 => "360",
            Quality::Audio => "audio",
        }
    }

    pub fn from_key(key: &str) -> Option<Quality> {
        Quality::ALL.into_iter().find(|q| q.key() == key)
    }

    pub(crate) fn height(self) -> Option<u32> {
        match self {
            Quality::P2160 => Some(2160),
            Quality::P1440 => Some(1440),
            Quality::P1080 => Some(1080),
            Quality::P720 => Some(720),
            Quality::P480 => Some(480),
            Quality::P360 => Some(360),
            Quality::Best | Quality::Audio => None,
        }
    }

    /// The next lower video quality, offered after a failure. Best skips to 1080p: 4K is what Best
    /// usually got.
    pub fn lower(self) -> Option<Quality> {
        match self {
            Quality::Best => Some(Quality::P1080),
            Quality::P2160 => Some(Quality::P1440),
            Quality::P1440 => Some(Quality::P1080),
            Quality::P1080 => Some(Quality::P720),
            Quality::P720 => Some(Quality::P480),
            Quality::P480 => Some(Quality::P360),
            Quality::P360 | Quality::Audio => None,
        }
    }

    /// yt-dlp format selector. AV1 is avoided while another codec exists, since older laptop GPUs cannot
    /// decode it in hardware (handover 9). Each selector ends in a plain fallback so something always plays.
    pub fn ytdl_format(self) -> String {
        match (self, self.height()) {
            (Quality::Audio, _) => "ba/b".into(),
            (_, Some(h)) => format!("bv*[height<=?{h}][vcodec!^=av01]+ba/b[height<=?{h}]/bv*[height<=?{h}]+ba/b"),
            (_, None) => "bv*[vcodec!^=av01]+ba/b".into(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct MpvOptions {
    pub mpv: PathBuf,
    /// Native window to draw into (`--wid`). None opens mpv's own window.
    pub wid: Option<i64>,
    /// Forward demuxer cache. mpv's default is about 150 MB (handover 9).
    pub cache_mb: u32,
    /// Where mpv keeps its cache on disk (`--cache-on-disk`). Then the back buffer, which lets seeking back
    /// replay without downloading again, can be large without costing memory. None keeps it in memory.
    pub cache_dir: Option<PathBuf>,
    /// Back buffer, used only with `cache_dir`; in memory it is a quarter of `cache_mb`.
    pub back_mb: u32,
    /// The app's own mpv config folder (`--config-dir`): the ModernZ controls. None leaves mpv
    /// with the user's config and its built-in controls.
    pub config_dir: Option<PathBuf>,
    /// Starting volume (0-100), the one the user last set: mpv's `--volume`.
    pub volume: u32,
}

/// Free space the video cache always leaves on its drive (the user's rule: cache only above 5 GB free).
pub const KEEP_FREE: u64 = 5 << 30;
/// The most one video's cache takes, about an hour of 1080p at YouTube's usual 4-8 Mbit/s [estimate]; 4K
/// VP9 runs at 15-20 Mbit/s (18.5 on a 60 fps test video, 21 Dec 2026), so about half an hour of it.
const CACHE_CAP: u64 = 4 << 30;

/// mpv's cache for the next file (`Mpv::set_cache`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheSize {
    pub on_disk: bool,
    /// Read-ahead limit.
    pub forward_mb: u32,
    /// What stays behind the playback position, for seeking back without downloading again.
    pub back_mb: u32,
}

impl CacheSize {
    /// In memory, about a minute ahead: the drive is nearly full, or its free space is unknown.
    pub const SMALL: CacheSize = CacheSize { on_disk: false, forward_mb: 64, back_mb: 16 };

    /// With more than `KEEP_FREE` free (`free` bytes on the cache drive), a disk cache big enough to read
    /// the whole video ahead while it plays, so a jump on the timeline usually lands in data already
    /// fetched. It never takes the drive below `KEEP_FREE`.
    pub fn for_free_space(free: Option<u64>) -> CacheSize {
        let Some(spare) = free.and_then(|f| f.checked_sub(KEEP_FREE)) else { return Self::SMALL };
        let mb = u32::try_from(spare.min(CACHE_CAP) >> 20).unwrap_or(u32::MAX);
        if mb < 2 * Self::SMALL.forward_mb {
            return Self::SMALL;
        }
        CacheSize { on_disk: true, forward_mb: mb / 2, back_mb: mb / 2 }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum MpvEvent {
    /// A file's first frame is up (also after a reload for another quality, and after seeks).
    Playing,
    /// A file could not be played: mpv's reason plus the errors it logged just before.
    Failed(String),
    /// mpv's fullscreen option changed (its button, double-click, `f`, Esc). An embedded mpv cannot go
    /// fullscreen itself, so the app does it.
    Fullscreen(bool),
    /// mpv's pause changed (its own button, space, or `set_paused`): the Windows media session follows.
    Paused(bool),
    /// mpv's volume changed (its slider, the wheel, the keys).
    Volume(f64),
    /// A quality was picked in mpv's right-click menu (`QUALITY_MESSAGE`).
    Quality(Quality),
    /// The watched file downloads slower than it plays (`SlowCheck`); `Mpv::refetch` gets a fresh
    /// link. Reported once per file.
    Slow,
    /// mpv is gone: quit by the user (`q`) or crashed.
    Exited,
}

/// Options for every mpv the app starts (video and music) that some mpv versions lack. They go in a config
/// file passed with `--include`, not on the command line: an unknown option on the command line stops
/// mpv, while one in an included file is skipped.
/// - `media-controls=no` (mpv 0.38+): mpv's own Windows media session off. The app shows one itself (the
///   app's src/media_session.rs), and mpv's would be a second entry on the phone and in the flyout, even
///   for hidden preloads.
/// - `curl-enabled=no` (mpv 0.42+): https through ffmpeg again, not mpv's own curl reader. The options the
///   app gives ffmpeg's reader (`stream-lavf-o`) do nothing in curl's, and without `request_size`
///   googlevideo throttles YouTube streams: measured 8 Dec 2026 with mpv 0.42 on a 1080p video, first
///   frame 9.1-9.3 s and 0.3 MiB in 10 s, against 0.2-0.3 s and ~14 MiB/s with this line.
const INCLUDED_CONF: &str = "media-controls=no\ncurl-enabled=no\n";

/// `--include` of `INCLUDED_CONF`, or None when the file can't be written. Checked at every mpv start, not
/// once per run: a temp cleaner (Storage Sense, Disk Cleanup) can delete the file while the app is open, and
/// mpv then starts without it, so YouTube plays throttled.
pub(crate) fn include_arg() -> Option<String> {
    // Linux shares its temp folder between users, where someone else's file of the same name could block
    // this one or point it elsewhere. The runtime folder is the user's own.
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|_| cfg!(unix))
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    include_arg_in(&dir)
}

fn include_arg_in(dir: &std::path::Path) -> Option<String> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    // Named after its content and written only when it differs: copies of the app with the same options (an
    // edition, a `--demo` run, a test run) share the file and never cut it short while one of their mpvs
    // reads it, and a build with other options, older or newer, has a file of its own.
    let mut hash = DefaultHasher::new();
    INCLUDED_CONF.hash(&mut hash);
    let path = dir.join(format!("daily-wisp-mpv-{:016x}.conf", hash.finish()));
    if std::fs::read_to_string(&path).ok().as_deref() != Some(INCLUDED_CONF) {
        if let Err(e) = std::fs::write(&path, INCLUDED_CONF) {
            eprintln!("mpv starts without its options file, so YouTube may play throttled: {}: {e}", path.display());
            return None;
        }
    }
    Some(format!("--include={}", path.display()))
}

/// `ytdl_hook-exclude` pattern for googlevideo streams, the links youtube_play resolved. With
/// `try_ytdl_first`, mpv's hook ran yt-dlp on them as well, only to hear "direct URL": 1.9 s of a 2.9 s
/// start from `loadfile` to the first frame, on every YouTube video, preloads and songs included
/// [measured 8 Dec 2026, mpv 0.42].
pub(crate) const GOOGLEVIDEO: &str = "^[^/]*%.googlevideo%.com/";

/// `--script-opts` for mpv's yt-dlp hook: yt-dlp first for web links (mpv's own probing of a web page
/// only fails first), except links matching an `exclude` pattern (Lua, matched after `http(s)://`),
/// which are already streams. The value is in mpv's `%length%text` quoting: a bare `%`, `[` or `|`
/// fails the whole option.
pub(crate) fn ytdl_hook_arg(exclude: &[&str]) -> String {
    format!("--script-opts=ytdl_hook-try_ytdl_first=yes,{}", opt("ytdl_hook-exclude", &exclude.join("|")))
}

/// Unpauses the file just loaded: sent after `loadfile`, not only before. When the last file has ended
/// (`keep-open`), an unpause before the load makes mpv look past that end and pause again, and the new
/// file then starts paused (seen every time with saved files, an idle-mpv test).
fn unpause_after_load() -> Value {
    json!(["set_property", "pause", false])
}

/// mpv's command line. `ipc` is the pipe or socket path. Without a URL mpv starts idle.
pub fn mpv_args(opts: &MpvOptions, url: Option<&str>, quality: Quality, ipc: &str) -> Vec<String> {
    let mut args = vec![
        "--no-terminal".into(),
        format!("--input-ipc-server={ipc}"),
        // Stay alive at the end and after errors, so a quality change or retry can reuse the process.
        "--idle=yes".into(),
        "--keep-open=yes".into(),
        "--hwdec=auto-safe".into(),
        // A drag on the picture moves mpv's own window inside our slot and uncovers the black behind it.
        "--no-window-dragging".into(),
        format!("--ytdl-format={}", quality.ytdl_format()),
        // Playlists the app resolved itself (twitch_play) are already streams, like googlevideo's.
        ytdl_hook_arg(&["%.m3u8", GOOGLEVIDEO]),
        format!("--demuxer-max-bytes={}MiB", opts.cache_mb),
        format!("--volume={}", opts.volume.min(100)),
    ];
    args.extend(include_arg());
    match &opts.cache_dir {
        Some(dir) => args.extend([
            "--cache-on-disk=yes".into(),
            format!("--demuxer-cache-dir={}", dir.display()),
            "--demuxer-seekable-cache=yes".into(),
            format!("--demuxer-max-back-bytes={}MiB", opts.back_mb),
        ]),
        None => args.push(format!("--demuxer-max-back-bytes={}MiB", (opts.cache_mb / 4).max(1))),
    }
    match opts.wid {
        // Keep mpv's window when a file has no picture (an Audio only stream that `audio_picture` could not
        // give one): without it mpv closes its window, the slot shows through to the desktop behind the app,
        // and the controls go with it.
        Some(wid) => args.extend([format!("--wid={wid}"), "--force-window=yes".into()]),
        None => args.push("--force-window=immediate".into()),
    }
    if let Some(dir) = &opts.config_dir {
        args.push(format!("--config-dir={}", dir.display()));
    }
    if let Some(url) = url {
        // `--` so a URL can never be read as an option.
        args.push("--".into());
        args.push(url.into());
    }
    args
}

/// The right-click menu's Quality items (crates/app/mpv/menu.conf) send `script-message <this> <Quality::key>`;
/// mpv passes it on to IPC clients as a `client-message` event.
pub const QUALITY_MESSAGE: &str = "daily-wisp-quality";
/// The quality of the file mpv has, as a `Quality::key`, for the menu's checkmarks (`p["user-data/..."]`).
const QUALITY_PROPERTY: &str = "user-data/daily-wisp-quality";

/// Turns one IPC line into an event. Error log lines are collected in `log` and attached to the next
/// failure, because mpv's own reason ("loading failed") does not say why.
pub fn parse_event(line: &str, log: &mut Vec<String>) -> Option<MpvEvent> {
    event(&serde_json::from_str(line).ok()?, log)
}

fn event(v: &Value, log: &mut Vec<String>) -> Option<MpvEvent> {
    match v["event"].as_str()? {
        "playback-restart" => Some(MpvEvent::Playing),
        "end-file" if v["reason"] == "error" => {
            let mut text = v["file_error"].as_str().unwrap_or("unknown error").to_string();
            for l in log.drain(..) {
                text.push('\n');
                text.push_str(&l);
            }
            Some(MpvEvent::Failed(text))
        }
        "log-message" if v["level"] == "error" || v["level"] == "fatal" => {
            let prefix = v["prefix"].as_str().unwrap_or("mpv");
            let text = v["text"].as_str().unwrap_or("").trim();
            if !text.is_empty() {
                if log.len() == LOG_LINES {
                    log.remove(0);
                }
                log.push(format!("[{prefix}] {text}"));
            }
            None
        }
        "property-change" if v["name"] == "fullscreen" => v["data"].as_bool().map(MpvEvent::Fullscreen),
        "property-change" if v["name"] == "pause" => v["data"].as_bool().map(MpvEvent::Paused),
        "property-change" if v["name"] == "volume" => v["data"].as_f64().map(MpvEvent::Volume),
        "client-message" if v["args"][0] == QUALITY_MESSAGE => v["args"][1].as_str().and_then(Quality::from_key).map(MpvEvent::Quality),
        _ => None,
    }
}

/// What plays: the app's own `libmpv-2.dll` when it ships one (no mpv install needed), else mpv.exe
/// (`find_mpv`). None when there is neither.
pub fn find_player(configured: Option<&str>) -> Option<PathBuf> {
    crate::libmpv::find().or_else(|| find_mpv(configured))
}

/// The mpv executable: the configured path, then PATH, then the usual Windows install folders.
pub fn find_mpv(configured: Option<&str>) -> Option<PathBuf> {
    if let Some(p) = configured.map(PathBuf::from).filter(|p| p.is_file()) {
        return Some(p);
    }
    let exe = if cfg!(windows) { "mpv.exe" } else { "mpv" };
    if let Some(p) = std::env::var_os("PATH")
        .into_iter()
        .flat_map(|paths| std::env::split_paths(&paths).collect::<Vec<_>>())
        .map(|dir| dir.join(exe))
        .find(|p| p.is_file())
    {
        return Some(p);
    }
    let env = |k: &str| std::env::var_os(k).map(PathBuf::from);
    [
        env("ProgramFiles").map(|p| p.join("MPV Player")),
        env("ProgramFiles").map(|p| p.join("mpv")),
        env("LOCALAPPDATA").map(|p| p.join("Programs").join("mpv")),
        env("USERPROFILE").map(|p| p.join("scoop").join("apps").join("mpv").join("current")),
    ]
    .into_iter()
    .flatten()
    .map(|dir| dir.join(exe))
    .find(|p| p.is_file())
}

#[cfg(windows)]
pub(crate) type Conn = std::fs::File;
#[cfg(unix)]
pub(crate) type Conn = std::os::unix::net::UnixStream;

#[cfg(windows)]
fn connect(ipc: &str) -> io::Result<Conn> {
    std::fs::OpenOptions::new().read(true).write(true).open(ipc)
}
#[cfg(unix)]
fn connect(ipc: &str) -> io::Result<Conn> {
    Conn::connect(ipc)
}

pub(crate) fn ipc_path() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let name = format!("daily-wisp-mpv-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
    if cfg!(windows) {
        format!(r"\\.\pipe\{name}")
    } else {
        std::env::temp_dir().join(name).to_string_lossy().into_owned()
    }
}

pub(crate) fn send(conn: &mut Conn, command: Value) -> io::Result<()> {
    let mut line = command.to_string();
    line.push('\n');
    conn.write_all(line.as_bytes())
}

/// Sends one command and waits for its reply, skipping events that arrive in between.
pub(crate) fn request(conn: &mut Conn, reader: &mut impl BufRead, args: Value) -> io::Result<Value> {
    send(conn, json!({ "command": args, "request_id": 1 }))?;
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        if v["request_id"] == 1 {
            return Ok(v);
        }
    }
}

/// Connects to mpv's IPC server, waiting while mpv is still starting.
pub(crate) fn connect_waiting(ipc: &str) -> io::Result<Conn> {
    let started = Instant::now();
    loop {
        match connect(ipc) {
            Ok(c) => return Ok(c),
            Err(e) if started.elapsed() > CONNECT_TIMEOUT => return Err(e),
            Err(_) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

/// How long the app's own stream lookup may take before yt-dlp gets the URL instead.
#[cfg(feature = "http")]
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(4);

/// Size of each ranged read for YouTube streams the app resolved (youtube_play): small enough to stay
/// clear of googlevideo's throttling of big ranges, big enough that the per-request latency (~0.45 s)
/// costs little. An ffmpeg option, so it needs mpv's curl reader off (`INCLUDED_CONF`).
const REQUEST_SIZE: u32 = 4 << 20;

/// What mpv should open: a URL plus per-file options for `loadfile`.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Playable {
    pub(crate) file: String,
    pub(crate) options: Vec<String>,
    /// Subtitle tracks to add once the file plays (`Tickets::subs`), not with the file: mpv would fetch
    /// them before the first frame.
    pub(crate) subs: Vec<crate::youtube_play::Subtitle>,
}

/// `key=value` for a loadfile option list, quoted so commas and `=` in the value stay in it.
pub(crate) fn opt(key: &str, value: &str) -> String {
    format!("{key}=%{}%{value}", value.len())
}

#[cfg(feature = "http")]
fn youtube_playable(s: crate::youtube_play::Streams) -> Playable {
    let mut options = vec![opt("stream-lavf-o", &format!("request_size={REQUEST_SIZE}")), opt("force-media-title", &s.title)];
    if let Some(a) = &s.audio {
        // `-append` takes the value as one item: the plain list option splits it at the path separator,
        // which is `:` on Linux and macOS, so `https://...` would become two paths.
        options.push(opt("audio-files-append", a));
    }
    if let Some(path) = chapters_file(&s) {
        options.push(opt("chapters-file", &path.to_string_lossy()));
    }
    Playable { file: s.main, options, subs: s.subtitles }
}

/// Writes a video's chapters where `--chapters-file` reads them: one small file per video in the temp
/// folder, rewritten on each load. None when there are none or the file can't be written (it then plays
/// without them). mpv's yt-dlp hook adds chapters itself, so only videos the app resolved need this.
#[cfg(feature = "http")]
fn chapters_file(s: &crate::youtube_play::Streams) -> Option<PathBuf> {
    let id: String = s.id.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')).collect();
    if s.chapters.is_empty() || id.is_empty() {
        return None;
    }
    let dir = std::env::temp_dir().join("daily-wisp-chapters");
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(format!("{id}.ffmeta"));
    std::fs::write(&path, crate::youtube_play::ffmetadata(&s.chapters)).ok()?;
    Some(path)
}

/// One `sub-add` for the IPC as a plain command line with mpv's `async` prefix, so mpv fetches the track on
/// a worker thread and playback does not wait (each fetch took 80-200 ms on the core thread). Not as a
/// JSON message with `"async": true`: mpv 0.42 on Windows hangs up the IPC connection on that (tested 12
/// Dec 2026), and the app took the lost connection for mpv quitting and closed the video at its first
/// frame. Plain lines get no reply.
/// `select` turns the track on ("select"); otherwise it is only listed ("auto").
pub(crate) fn sub_add_line(s: &crate::youtube_play::Subtitle, select: bool) -> String {
    let quote = |v: &str| {
        let escaped: String = v
            .chars()
            .filter(|c| !c.is_control())
            .flat_map(|c| match c {
                '"' | '\\' => vec!['\\', c],
                c => vec![c],
            })
            .collect();
        format!("\"{escaped}\"")
    };
    let flag = if select { "select" } else { "auto" };
    format!("async sub-add {} {flag} {} {}\n", quote(&s.url), quote(&s.title), quote(&s.lang))
}

/// What the window shows for an Audio only file, as `loadfile` options: the video's thumbnail as cover art
/// for YouTube (one still image, nothing to decode per frame), else a small waveform ffmpeg draws at a low
/// frame rate. Other qualities show the video and get nothing.
pub(crate) fn audio_picture(url: &str, quality: Quality) -> Vec<String> {
    if quality != Quality::Audio {
        return Vec::new();
    }
    let id = crate::youtube_play::video_id(url)
        .filter(|id| id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')));
    if let Some(id) = id {
        // `-append`: one item, never split at `:` (see `youtube_playable`).
        return vec![opt("cover-art-files-append", &format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"))];
    }
    let color = if url.contains("twitch.tv") { "0xB57EE6" } else { "0xF06A6A" };
    vec![opt("lavfi-complex", &format!("[aid1]asplit[ao][w];[w]showwaves=s=640x240:mode=cline:rate=15:colors={color}[vo]"))]
}

/// Finds stream URLs the app can resolve better than mpv's yt-dlp hook (Twitch: faster; YouTube: no
/// throttling, see youtube_play). Created on first use, and kept so later lookups reuse its connections.
#[derive(Default)]
pub(crate) struct Resolver {
    #[cfg(feature = "http")]
    http: Option<crate::http::HttpFetcher>,
}

impl Resolver {
    /// What mpv should open for `url`: a direct stream when the lookup works, else `url` for yt-dlp.
    /// The YouTube lookup stops early once `cancelled` returns true.
    pub(crate) fn playable(&mut self, url: &str, quality: Quality, cancelled: &dyn Fn() -> bool) -> Playable {
        #[cfg(feature = "http")]
        {
            let http = self.http.get_or_insert_with(|| crate::http::HttpFetcher::with_timeout(RESOLVE_TIMEOUT));
            if crate::twitch_play::target(url).is_some() {
                if let Ok(direct) = crate::twitch_play::resolve(http, url, quality) {
                    return Playable { file: direct, ..Default::default() };
                }
            } else if crate::youtube_play::is_video(url) {
                match crate::youtube_play::resolve(http, url, quality, cancelled) {
                    Ok(s) => return youtube_playable(s),
                    Err(_) if cancelled() => {}
                    Err(e) => eprintln!("YouTube lookup failed, mpv's yt-dlp hook takes over: {e}"),
                }
            }
        }
        let _ = (quality, cancelled);
        Playable { file: url.into(), ..Default::default() }
    }
}

/// Which load the app wants, shared by the `Mpv` handle and its two threads. Every `load`, `set_quality`
/// and `stop` takes the next ticket, so a load that is still queued or resolving when a newer one comes
/// is dropped, and the events of a file the app no longer wants are not passed on.
#[derive(Default)]
pub(crate) struct Tickets {
    /// The newest load (or stop) the app asked for.
    pub(crate) wanted: AtomicU64,
    /// The load whose `loadfile` was sent last.
    pub(crate) sent: AtomicU64,
    /// Subtitle tracks for a load (its ticket), added by the event thread at that file's first frame, and
    /// the title of the one to turn on (the track that was on before a reload).
    pub(crate) subs: std::sync::Mutex<Option<(u64, Vec<crate::youtube_play::Subtitle>, Option<String>)>>,
    /// The file is being watched, not preloaded: only then does a slow download count (`SlowCheck`). A
    /// preload stops reading ahead after a few seconds on purpose.
    pub(crate) watching: std::sync::atomic::AtomicBool,
}

impl Tickets {
    pub(crate) fn next(&self) -> u64 {
        self.wanted.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub(crate) fn wanted(&self, ticket: u64) -> bool {
        self.wanted.load(Ordering::SeqCst) == ticket
    }

    /// Keeps `subs` for the load `ticket`, replacing any earlier load's. `selected` is the title of the track
    /// to turn on when they are added.
    pub(crate) fn set_subs(&self, ticket: u64, subs: Vec<crate::youtube_play::Subtitle>, selected: Option<String>) {
        *self.subs.lock().unwrap_or_else(|e| e.into_inner()) = Some((ticket, subs, selected));
    }

    /// The subtitle tracks kept for the load `ticket`, each with whether to turn it on, once: another load's
    /// are left alone.
    pub(crate) fn take_subs(&self, ticket: u64) -> Vec<(crate::youtube_play::Subtitle, bool)> {
        let mut kept = self.subs.lock().unwrap_or_else(|e| e.into_inner());
        match kept.take() {
            Some((t, subs, selected)) if t == ticket => {
                // Only the first track with that title, so two are never on at once.
                let mut pending = selected;
                subs.into_iter()
                    .map(|s| {
                        let on = pending.as_deref() == Some(s.title.as_str());
                        if on {
                            pending = None;
                        }
                        (s, on)
                    })
                    .collect()
            }
            other => {
                *kept = other;
                Vec::new()
            }
        }
    }
}

/// How long a download has to stay slow before `SlowCheck` calls it slow.
const SLOW_WINDOW_SECS: f64 = 10.0;
/// Seconds of media fetched per second below which a download counts as slow: slower than it plays, so it
/// will stall. YouTube hands out some stream links that it serves at a crawl (measured 12 Dec 2026:
/// 0.07-0.13 MiB/s on one link, 2-3 MiB/s on a fresh link for the same video a while later), so a fresh link
/// usually helps. Not higher: a download a little faster than playback still plays without stalls, and when
/// the connection itself is the limit (a high quality on a slow line) a fresh link only adds a reload.
const SLOW_RATE: f64 = 1.0;
/// With this much read ahead, playback is safe however fast the rest comes.
const ENOUGH_AHEAD_SECS: f64 = 30.0;

/// Watches a playing file's read-ahead (mpv's `demuxer-cache-state`) for a download that keeps up with
/// playback at less than `SLOW_RATE` for `SLOW_WINDOW_SECS`. Times are in seconds from any fixed point.
#[derive(Debug, Default)]
pub(crate) struct SlowCheck {
    /// The window's start: (time, the media time the cache reached then).
    start: Option<(f64, f64)>,
}

impl SlowCheck {
    /// Starts over: a new file, a seek, or after reporting.
    pub(crate) fn reset(&mut self) {
        self.start = None;
    }

    /// One cache sample: `end` is the media time the cache reaches, `ahead` the seconds read ahead of the
    /// playback position, `downloading` false when mpv has stopped reading (the cache is full or the file
    /// is all in). True when the download has been slow for the whole window.
    pub(crate) fn sample(&mut self, now: f64, end: f64, ahead: f64, downloading: bool) -> bool {
        if !downloading || ahead >= ENOUGH_AHEAD_SECS {
            self.start = None;
            return false;
        }
        let Some((t0, e0)) = self.start.filter(|&(_, e0)| end >= e0) else {
            // The first sample, or the cache now ends earlier (a seek elsewhere): a new window.
            self.start = Some((now, end));
            return false;
        };
        let elapsed = now - t0;
        if elapsed < SLOW_WINDOW_SECS {
            return false;
        }
        let slow = (end - e0) / elapsed < SLOW_RATE;
        self.start = if slow { None } else { Some((now, end)) };
        slow
    }
}

/// Work for the command thread.
enum Cmd {
    Run(Vec<Value>),
    /// Loads a URL, resolving it first (`Resolver`), which needs the command thread's time.
    Load { ticket: u64, url: String, quality: Quality, paused: bool },
    /// Reloads a URL at another quality, keeping a video's position (needs mpv's replies).
    Reload { ticket: u64, url: String, quality: Quality },
    /// Plays a file on disk as it is: nothing to resolve.
    LoadFile { ticket: u64, playable: Playable },
}

/// What mpv opens for a saved file (`Mpv::load_file`): the file, its sound when that was saved apart, and
/// the title to show.
pub(crate) fn file_playable(file: &std::path::Path, audio: Option<&std::path::Path>, title: &str) -> Playable {
    let mut options = vec![opt("force-media-title", title)];
    // `-append` adds one path as it is. `audio-files` splits its value at `;` (`:` elsewhere), which is
    // common in titles: "Part 2; …" lost its sound that way [checked 21 Dec 2026, mpv 0.42].
    if let Some(a) = audio {
        options.push(opt("audio-files-append", &a.to_string_lossy()));
    }
    Playable { file: file.to_string_lossy().into_owned(), options, subs: Vec::new() }
}

/// Where an mpv runs (the video player's and the music player's): inside the app through libmpv when the
/// app ships `libmpv-2.dll` (`libmpv::find`), otherwise as an mpv.exe child process.
pub(crate) enum Engine {
    Process(Child),
    Embedded(Arc<Core>),
}

/// An embedded core still to start: `Engine::launch` leaves that to the caller's event thread, so the
/// app's UI never waits for it.
pub(crate) struct PendingCore {
    core: Arc<Core>,
    dll: PathBuf,
    args: Vec<String>,
}

impl PendingCore {
    pub(crate) fn start(self) -> io::Result<()> {
        self.core.start(&self.dll, &self.args)
    }
}

impl Engine {
    /// Starts mpv with `args` (a command line), as mpv.exe at `exe` or embedded.
    pub(crate) fn launch(exe: &std::path::Path, args: Vec<String>) -> io::Result<(Engine, Option<PendingCore>)> {
        if let Some(dll) = crate::libmpv::find() {
            // Inside this process mpv's ytdl hook starts yt-dlp with the app's PATH.
            if let Some(path) = crate::ytdlp::path_with_ytdlp() {
                std::env::set_var("PATH", path);
            }
            let core = Arc::new(Core::default());
            return Ok((Engine::Embedded(core.clone()), Some(PendingCore { core, dll, args })));
        }
        let mut cmd = Command::new(exe);
        cmd.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        // A yt-dlp installed while the app runs is not on its PATH yet; mpv's ytdl hook needs to find it.
        if let Some(path) = crate::ytdlp::path_with_ytdlp() {
            cmd.env("PATH", path);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        Ok((Engine::Process(cmd.spawn()?), None))
    }

    pub(crate) fn is_embedded(&self) -> bool {
        matches!(self, Engine::Embedded(_))
    }

    /// The mpv.exe process, e.g. to tie its lifetime to the app's with a job object. None when mpv runs
    /// inside the app, which already ends with it.
    #[cfg(windows)]
    pub(crate) fn process_handle(&self) -> Option<std::os::windows::io::RawHandle> {
        use std::os::windows::io::AsRawHandle;
        match self {
            Engine::Process(child) => Some(child.as_raw_handle()),
            Engine::Embedded(_) => None,
        }
    }

    /// Kills mpv.exe (nothing to save, so no graceful quit: immediate, and cannot hang on a stuck mpv), or
    /// ends the embedded core in the background.
    pub(crate) fn end(&mut self) {
        match self {
            Engine::Process(child) => {
                let _ = child.kill();
                let _ = child.wait();
            }
            Engine::Embedded(core) => core.end(),
        }
    }
}

/// An embedded core, started and ended off the caller's thread: libmpv's start (~130 ms) and end
/// (~100 ms) would otherwise freeze the app's UI each time.
#[derive(Default)]
pub(crate) struct Core {
    /// The core once started, and whether `Mpv` was dropped meanwhile.
    slot: std::sync::Mutex<(Option<crate::libmpv::Embedded>, bool)>,
}

impl Core {
    /// Starts the core (on the event thread). A core whose `Mpv` is already gone is ended at once.
    fn start(&self, dll: &std::path::Path, args: &[String]) -> io::Result<()> {
        let core = crate::libmpv::Embedded::start(dll, args)?;
        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        if slot.1 {
            drop(slot);
            drop(core);
            return Err(io::Error::other("mpv was closed while it started"));
        }
        slot.0 = Some(core);
        Ok(())
    }

    /// Ends the core, if it started, in the background.
    fn end(&self) {
        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        slot.1 = true;
        if let Some(core) = slot.0.take() {
            // Returns at once: the core ends on libmpv's own thread.
            drop(core);
        }
    }
}

/// Told once the event thread is connected and listening; the command thread waits for it before its
/// first command (closed without a message: mpv is gone). Without it, a load sent the moment mpv was up
/// (a link already resolved) started before the event thread had connected: its `start-file` was never
/// seen, so the file counted as one the app no longer wanted and its first frame was dropped. With libmpv
/// this happened on the second song of a session [13 Dec 2026]; with mpv.exe it was only less likely.
pub(crate) type EventsReady = mpsc::Receiver<()>;

/// A running mpv. Dropping it kills the process.
pub struct Mpv {
    engine: Engine,
    ipc: String,
    cmds: mpsc::Sender<Cmd>,
    tickets: Arc<Tickets>,
}

impl Mpv {
    /// Starts mpv, on `url` or idle. `on_event` runs on a background thread for as long as mpv lives, and
    /// gets `Exited` last (also when mpv never opened its IPC server).
    pub fn start(
        opts: &MpvOptions,
        url: Option<&str>,
        quality: Quality,
        mut on_event: impl FnMut(MpvEvent) + Send + 'static,
    ) -> io::Result<Mpv> {
        let ipc = ipc_path();
        // An embedded core starts on the event thread, which then reads its events.
        let (engine, pending) = Engine::launch(&opts.mpv, mpv_args(opts, url, quality, &ipc))?;
        // The command thread sends nothing before the event thread listens (`EventsReady`).
        let (ready, events_ready) = mpsc::channel::<()>();
        let tickets = Arc::new(Tickets::default());
        let path = ipc.clone();
        let t = tickets.clone();
        std::thread::Builder::new().name("mpv-events".into()).spawn(move || {
            if let Some(pending) = pending {
                if let Err(e) = pending.start() {
                    on_event(MpvEvent::Failed(format!("Couldn’t start mpv: {e}")));
                    on_event(MpvEvent::Exited);
                    return;
                }
            }
            if let Err(e) = Self::read_events(&path, &t, &mut on_event, ready) {
                on_event(MpvEvent::Failed(format!("Lost contact with mpv: {e}")));
            }
            on_event(MpvEvent::Exited);
        })?;
        let (cmds, rx) = mpsc::channel();
        let path = ipc.clone();
        let t = tickets.clone();
        std::thread::Builder::new().name("mpv-commands".into()).spawn(move || {
            // An error means mpv is gone; the event thread reports that.
            let _ = Self::run_commands(&path, &t, rx, events_ready);
        })?;
        Ok(Mpv {
            engine,
            ipc,
            cmds,
            tickets,
        })
    }

    /// True when mpv runs inside the app (libmpv).
    pub fn is_embedded(&self) -> bool {
        self.engine.is_embedded()
    }

    fn run_commands(ipc: &str, tickets: &Tickets, rx: mpsc::Receiver<Cmd>, events_ready: EventsReady) -> io::Result<()> {
        // Connect only once there is work, so an mpv that is never used costs no extra connection.
        let mut link: Option<(Conn, BufReader<Conn>)> = None;
        let mut resolver = Resolver::default();
        for cmd in rx {
            let (conn, reader) = match &mut link {
                Some(l) => l,
                None => {
                    if events_ready.recv().is_err() {
                        return Ok(());
                    }
                    let mut conn = connect_waiting(ipc)?;
                    let reader = BufReader::new(conn.try_clone()?);
                    // Events go to the event connection; here they would only pile up unread.
                    send(&mut conn, json!({ "command": ["disable_event", "all"] }))?;
                    link.insert((conn, reader))
                }
            };
            match cmd {
                Cmd::Run(list) => {
                    for c in list {
                        request(conn, reader, c)?;
                    }
                }
                Cmd::Load { ticket, url, quality, paused } => {
                    // A newer load came while this one waited in the queue or resolved.
                    let stale = || !tickets.wanted(ticket);
                    if stale() {
                        continue;
                    }
                    let mut p = resolver.playable(&url, quality, &stale);
                    if stale() {
                        continue;
                    }
                    p.options.extend(audio_picture(&url, quality));
                    let secs = if paused { PRELOAD_SECS } else { FULL_CACHE_SECS };
                    tickets.set_subs(ticket, std::mem::take(&mut p.subs), None);
                    tickets.sent.store(ticket, Ordering::SeqCst);
                    for c in [
                        json!(["set_property", "pause", paused]),
                        json!(["set_property", "cache-secs", secs]),
                        json!(["set_property", "ytdl-format", quality.ytdl_format()]),
                        json!(["set_property", QUALITY_PROPERTY, quality.key()]),
                        json!(["loadfile", p.file, "replace", -1, p.options.join(",")]),
                    ] {
                        request(conn, reader, c)?;
                    }
                    if !paused {
                        request(conn, reader, unpause_after_load())?;
                    }
                }
                Cmd::Reload { ticket, url, quality } => {
                    let stale = || !tickets.wanted(ticket);
                    if stale() {
                        continue;
                    }
                    let mut p = resolver.playable(&url, quality, &stale);
                    if stale() {
                        continue;
                    }
                    // Read once the new link is in hand: the video plays on while yt-dlp works (2-4 s), and a
                    // position read before would jump back that far.
                    let pos = request(conn, reader, json!(["get_property", "time-pos"]))?["data"].as_f64();
                    let live = request(conn, reader, json!(["get_property", "duration"]))?["data"].is_null();
                    // The caption track that is on, turned on again once the reloaded file has its tracks.
                    let sub = request(conn, reader, json!(["get_property", "current-tracks/sub/title"]))?["data"]
                        .as_str()
                        .map(String::from);
                    p.options.extend(audio_picture(&url, quality));
                    request(conn, reader, json!(["set_property", "ytdl-format", quality.ytdl_format()]))?;
                    request(conn, reader, json!(["set_property", QUALITY_PROPERTY, quality.key()]))?;
                    if let Some(pos) = pos.filter(|_| !live) {
                        p.options.push(format!("start={pos:.1}"));
                    }
                    // The reloaded file starts without the old one's subtitle tracks.
                    tickets.set_subs(ticket, std::mem::take(&mut p.subs), sub);
                    tickets.sent.store(ticket, Ordering::SeqCst);
                    request(conn, reader, json!(["loadfile", p.file, "replace", -1, p.options.join(",")]))?;
                }
                Cmd::LoadFile { ticket, playable: p } => {
                    if !tickets.wanted(ticket) {
                        continue;
                    }
                    // No captions to add: drops any a stream's load left for its first frame.
                    tickets.set_subs(ticket, Vec::new(), None);
                    tickets.sent.store(ticket, Ordering::SeqCst);
                    for c in [
                        json!(["set_property", "cache-secs", FULL_CACHE_SECS]),
                        json!(["loadfile", p.file, "replace", -1, p.options.join(",")]),
                        unpause_after_load(),
                    ] {
                        request(conn, reader, c)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn run(&self, commands: Vec<Value>) {
        // Fails only when the command thread ended, i.e. mpv is gone and the event thread says so.
        let _ = self.cmds.send(Cmd::Run(commands));
    }

    /// Loads `url`, replacing what mpv has. `paused` preloads it: mpv resolves the stream, shows the first
    /// frame (`Playing`) and buffers only a few seconds until `resume`.
    pub fn load(&self, url: &str, quality: Quality, paused: bool) {
        let ticket = self.tickets.next();
        self.tickets.watching.store(!paused, Ordering::SeqCst);
        // Fails only when the command thread ended, i.e. mpv is gone and the event thread says so.
        let _ = self.cmds.send(Cmd::Load { ticket, url: url.into(), quality, paused });
    }

    /// Plays a saved file (a download), replacing what mpv has. `audio` is its sound when that is a file
    /// of its own. Failures show up as events, like a load's.
    pub fn load_file(&self, file: &std::path::Path, audio: Option<&std::path::Path>, title: &str) {
        let ticket = self.tickets.next();
        let _ = self.cmds.send(Cmd::LoadFile { ticket, playable: file_playable(file, audio, title) });
    }

    /// Sets one script option (`script-opts`), such as the skin's colors. Scripts that watch their options
    /// (ModernZ does) apply it at once. Runs before any load sent after it.
    pub fn set_script_opt(&self, key: &str, value: &str) {
        // `append` takes one key=value as is, so commas in the value cannot split it.
        self.run(vec![json!(["change-list", "script-opts", "append", format!("{key}={value}")])]);
    }

    /// The cache for the files loaded after this (sizes also apply to the file playing). Runs before any
    /// load sent after it.
    pub fn set_cache(&self, c: CacheSize) {
        self.run(vec![
            json!(["set_property", "cache-on-disk", if c.on_disk { "yes" } else { "no" }]),
            json!(["set_property", "demuxer-max-bytes", format!("{}MiB", c.forward_mb)]),
            json!(["set_property", "demuxer-max-back-bytes", format!("{}MiB", c.back_mb)]),
        ]);
    }

    /// Plays a preloaded file, with the full cache again.
    pub fn resume(&self) {
        self.tickets.watching.store(true, Ordering::SeqCst);
        self.run(vec![json!(["set_property", "cache-secs", FULL_CACHE_SECS]), json!(["set_property", "pause", false])]);
    }

    /// Pauses or resumes the current file (the Windows media session's buttons).
    pub fn set_paused(&self, paused: bool) {
        self.run(vec![json!(["set_property", "pause", paused])]);
    }

    /// For a window nobody can see: mpv decodes only keyframes and so draws almost nothing, while the sound
    /// plays on; `on` decodes every frame again. Measured on a 1080p YouTube video [13 Dec 2026, mpv 0.42]:
    /// CPU 8-10% → 2.6%, GPU 6-8% → 0, and the picture is back at once, clean. Turning the video track off
    /// (`vid=no`) saved the last 2.6% too, but taking it back made mpv fetch the video again and seek to
    /// line it up: about 1 s without a picture, then picture and sound stopped for half a second.
    pub fn set_video(&self, on: bool) {
        self.run(vec![json!(["set_property", "vd-lavc-skipframe", if on { "default" } else { "nonkey" }])]);
    }

    /// The IPC pipe or socket, for probes that open a connection of their own.
    #[doc(hidden)]
    pub fn ipc_path(&self) -> &str {
        &self.ipc
    }

    /// Runs raw IPC commands, for probes and experiments.
    #[doc(hidden)]
    pub fn run_raw(&self, commands: Vec<Value>) {
        self.run(commands);
    }

    /// Stops playback and leaves mpv idle, ready for the next file. Drops any load not sent yet.
    pub fn stop(&self) {
        self.tickets.next();
        self.tickets.watching.store(false, Ordering::SeqCst);
        self.run(vec![json!(["stop"])]);
    }

    fn read_events(
        ipc: &str,
        tickets: &Tickets,
        on_event: &mut impl FnMut(MpvEvent),
        ready: mpsc::Sender<()>,
    ) -> io::Result<()> {
        let mut conn = connect_waiting(ipc)?;
        send(&mut conn, json!({ "command": ["observe_property", 1, "fullscreen"] }))?;
        send(&mut conn, json!({ "command": ["observe_property", 2, "pause"] }))?;
        send(&mut conn, json!({ "command": ["observe_property", 3, "volume"] }))?;
        // For `SlowCheck`: the read-ahead, and the length (none for a live stream, which can only read as
        // fast as it is broadcast).
        send(&mut conn, json!({ "command": ["observe_property", 4, "demuxer-cache-state"] }))?;
        send(&mut conn, json!({ "command": ["observe_property", 5, "duration"] }))?;
        send(&mut conn, json!({ "command": ["request_log_messages", "error"] }))?;
        let _ = ready.send(());
        // For `sub-add`, written between reads on this thread (their replies have no "event" and are skipped).
        let mut writer = conn.try_clone()?;
        let mut log = Vec::new();
        // The ticket of the file mpv is on (0: one given on the command line).
        let mut file = 0;
        let mut slow = SlowCheck::default();
        // The slow check runs from the file's first frame until it reports once; only for files with a length.
        let mut armed = false;
        let mut reported = false;
        let mut has_length = false;
        let clock = Instant::now();
        for line in BufReader::new(conn).lines() {
            let Ok(v) = serde_json::from_str::<Value>(&line?) else { continue };
            // mpv runs commands in order, so a file that starts is the one the last `loadfile` sent.
            if v["event"] == "start-file" {
                file = tickets.sent.load(Ordering::SeqCst);
                armed = false;
                reported = false;
                slow.reset();
            }
            match v["event"].as_str() {
                Some("playback-restart") if !armed && !reported => {
                    armed = tickets.wanted(file);
                    slow.reset();
                }
                Some("seek") => slow.reset(),
                Some("property-change") if v["name"] == "duration" => has_length = v["data"].as_f64().is_some(),
                Some("property-change") if v["name"] == "demuxer-cache-state" && armed && has_length => {
                    let s = &v["data"];
                    let watching = tickets.watching.load(Ordering::SeqCst) && tickets.wanted(file);
                    let downloading = !s["idle"].as_bool().unwrap_or(true) && !s["eof"].as_bool().unwrap_or(false);
                    if let (true, Some(end), Some(ahead)) = (watching, s["cache-end"].as_f64(), s["cache-duration"].as_f64()) {
                        if slow.sample(clock.elapsed().as_secs_f64(), end, ahead, downloading) {
                            armed = false;
                            reported = true;
                            on_event(MpvEvent::Slow);
                        }
                    }
                }
                _ => {}
            }
            // The subtitle tracks come once the file plays, so they never delay its first frame, and load in
            // the background (`sub_add_line`). "auto" lists a track without turning it on.
            if v["event"] == "playback-restart" && tickets.wanted(file) {
                for (s, on) in tickets.take_subs(file) {
                    writer.write_all(sub_add_line(&s, on).as_bytes())?;
                }
            }
            match event(&v, &mut log) {
                // A file the app no longer wants: a preload replaced by a click, or one before a stop.
                Some(MpvEvent::Playing | MpvEvent::Failed(_)) if !tickets.wanted(file) => {}
                Some(e) => on_event(e),
                None => {}
            }
        }
        Ok(())
    }

    /// mpv's process handle, e.g. to tie its lifetime to the app's with a job object. None when mpv runs
    /// inside the app, which already ends with it.
    #[cfg(windows)]
    pub fn process_handle(&self) -> Option<std::os::windows::io::RawHandle> {
        self.engine.process_handle()
    }

    /// Reloads `url` (the file playing) at another quality, keeping the position of a video (live streams
    /// have none worth keeping). Failures show up as events.
    pub fn set_quality(&self, url: &str, quality: Quality) {
        let ticket = self.tickets.next();
        let _ = self.cmds.send(Cmd::Reload { ticket, url: url.into(), quality });
    }

    /// After `MpvEvent::Slow`: drops what was resolved for `url` and reloads it at the same position, so
    /// yt-dlp hands out a fresh stream link.
    pub fn refetch(&self, url: &str, quality: Quality) {
        #[cfg(feature = "http")]
        crate::youtube_play::forget(url);
        self.set_quality(url, quality);
    }
}

impl Drop for Mpv {
    fn drop(&mut self) {
        self.engine.end();
        #[cfg(unix)]
        let _ = std::fs::remove_file(&self.ipc);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_downloads_are_caught_and_fast_ones_are_not() {
        // Fetching half a second of media per second with 3 s read ahead: slow once the window has passed, once.
        let mut c = SlowCheck::default();
        let caught: Vec<bool> = (0..=12).map(|t| c.sample(t as f64, 3.0 + 0.5 * t as f64, 3.0, true)).collect();
        assert_eq!(caught.iter().filter(|&&s| s).count(), 1);
        assert!(caught[10]);
        // A little faster than it plays (a high quality on a line just fast enough): plays fine, never.
        let mut c = SlowCheck::default();
        assert!((0..=30).all(|t| !c.sample(t as f64, 3.0 + 1.1 * t as f64, 3.0, true)));
        // Three times faster than it plays: never.
        let mut c = SlowCheck::default();
        assert!((0..=30).all(|t| !c.sample(t as f64, 3.0 * t as f64, 2.0 * t as f64 % 29.0, true)));
        // Slow, but mpv stopped reading (cache full, file all in) or enough is read ahead: never.
        let mut c = SlowCheck::default();
        assert!((0..=30).all(|t| !c.sample(t as f64, t as f64, 3.0, false)));
        let mut c = SlowCheck::default();
        assert!((0..=30).all(|t| !c.sample(t as f64, t as f64, 45.0, true)));
        // A seek back (the cache now ends earlier) starts a new window.
        let mut c = SlowCheck::default();
        assert!(!c.sample(0.0, 100.0, 3.0, true));
        assert!(!c.sample(9.0, 104.5, 3.0, true));
        assert!(!c.sample(10.0, 20.0, 3.0, true));
        assert!(!c.sample(19.0, 24.5, 3.0, true));
        assert!(c.sample(20.0, 25.0, 3.0, true));
    }

    #[test]
    fn sub_add_is_a_quoted_async_line() {
        let s = crate::youtube_play::Subtitle { url: "https://x/t?a=1&b=2".into(), title: "Say \"hi\" \\ (auto)\n".into(), lang: "en".into() };
        assert_eq!(sub_add_line(&s, false), "async sub-add \"https://x/t?a=1&b=2\" auto \"Say \\\"hi\\\" \\\\ (auto)\" \"en\"\n");
        assert!(sub_add_line(&s, true).starts_with("async sub-add \"https://x/t?a=1&b=2\" select "));
    }

    #[test]
    fn subtitles_go_only_to_their_own_load() {
        let sub = |lang: &str| crate::youtube_play::Subtitle { url: format!("{lang}.vtt"), title: lang.into(), lang: lang.into() };
        let t = Tickets::default();
        t.set_subs(3, vec![sub("en")], None);
        // Another load's first frame (a preload replaced by a click) neither gets nor spends them.
        assert!(t.take_subs(2).is_empty());
        assert_eq!(t.take_subs(3), vec![(sub("en"), false)]);
        // Once: a seek's `playback-restart` adds nothing again.
        assert!(t.take_subs(3).is_empty());
        // A newer load replaces what an older one left.
        t.set_subs(4, vec![sub("de")], None);
        t.set_subs(5, vec![], None);
        assert!(t.take_subs(4).is_empty());
        // After a reload, the track that was on is turned on again, only once.
        t.set_subs(6, vec![sub("en"), sub("de"), sub("de")], Some("de".into()));
        assert_eq!(t.take_subs(6), vec![(sub("en"), false), (sub("de"), true), (sub("de"), false)]);
    }

    #[test]
    fn quality_keys_round_trip() {
        for q in Quality::ALL {
            assert_eq!(Quality::from_key(q.key()), Some(q));
        }
        assert_eq!(Quality::from_key("4320"), None);
        assert_eq!(Quality::from_key("2160"), Some(Quality::P2160));
        assert_eq!(Quality::P720.lower(), Some(Quality::P480));
        assert_eq!(Quality::P2160.lower(), Some(Quality::P1440));
        assert_eq!(Quality::P1440.lower(), Some(Quality::P1080));
        assert_eq!(Quality::Audio.lower(), None);
        // The menu goes from the most pixels to the fewest, then sound only.
        let heights: Vec<u32> = Quality::ALL.iter().filter_map(|q| q.height()).collect();
        assert_eq!(heights, [2160, 1440, 1080, 720, 480, 360]);
        assert_eq!(Quality::P2160.label(), "4K");
    }

    #[test]
    fn formats_cap_height_and_avoid_av1() {
        let f = Quality::P720.ytdl_format();
        assert!(f.starts_with("bv*[height<=?720][vcodec!^=av01]+ba/"));
        assert!(f.ends_with("/b"));
        assert!(Quality::P1440.ytdl_format().starts_with("bv*[height<=?1440][vcodec!^=av01]+ba/"));
        assert!(Quality::P2160.ytdl_format().starts_with("bv*[height<=?2160][vcodec!^=av01]+ba/"));
        assert_eq!(Quality::Audio.ytdl_format(), "ba/b");
        // Commas would split mpv's option lists.
        assert!(Quality::ALL.iter().all(|q| !q.ytdl_format().contains(',')));
    }

    #[test]
    fn cache_grows_only_above_five_gb_free() {
        const GB: u64 = 1 << 30;
        assert_eq!(CacheSize::for_free_space(None), CacheSize::SMALL);
        assert_eq!(CacheSize::for_free_space(Some(4 * GB)), CacheSize::SMALL);
        assert_eq!(CacheSize::for_free_space(Some(5 * GB + (100 << 20))), CacheSize::SMALL);
        // 1 GB spare: all of it, half ahead and half behind.
        assert_eq!(
            CacheSize::for_free_space(Some(6 * GB)),
            CacheSize { on_disk: true, forward_mb: 512, back_mb: 512 }
        );
        // Plenty of space: capped at 4 GB.
        assert_eq!(
            CacheSize::for_free_space(Some(200 * GB)),
            CacheSize { on_disk: true, forward_mb: 2048, back_mb: 2048 }
        );
    }

    #[test]
    fn args_embed_or_open_a_window() {
        let mut opts = MpvOptions { mpv: "mpv".into(), wid: Some(42), cache_mb: 64, cache_dir: None, back_mb: 0, config_dir: None, volume: 100 };
        let a = mpv_args(&opts, Some("https://www.youtube.com/watch?v=x"), Quality::P1080, "pipe");
        assert!(a.contains(&"--wid=42".to_string()));
        assert!(a.contains(&"--no-window-dragging".to_string()));
        assert!(a.contains(&"--demuxer-max-bytes=64MiB".to_string()));
        // Embedded, the window stays for files without a picture; the last volume carries over.
        assert!(a.contains(&"--force-window=yes".to_string()));
        assert!(a.contains(&"--volume=100".to_string()));
        assert_eq!(a[a.len() - 2..], ["--".to_string(), "https://www.youtube.com/watch?v=x".to_string()]);
        opts.wid = None;
        let a = mpv_args(&opts, None, Quality::Best, "pipe");
        assert!(a.contains(&"--force-window=immediate".to_string()));
        // Idle: no file and no `--`.
        assert!(!a.contains(&"--".to_string()));
        // On disk, the back buffer is its own size; in memory, a quarter of the forward cache.
        assert!(a.contains(&"--demuxer-max-back-bytes=16MiB".to_string()));
        opts.cache_dir = Some("cache".into());
        opts.back_mb = 1024;
        let a = mpv_args(&opts, None, Quality::Best, "pipe");
        assert!(a.contains(&"--cache-on-disk=yes".to_string()));
        assert!(a.contains(&"--demuxer-max-back-bytes=1024MiB".to_string()));
        assert!(!a.iter().any(|s| s.starts_with("--config-dir")));
        // The app's skin folder is mpv's config dir.
        opts.config_dir = Some("skin".into());
        let a = mpv_args(&opts, None, Quality::Best, "pipe");
        assert!(a.contains(&"--config-dir=skin".to_string()));
    }

    #[test]
    fn ytdl_hook_leaves_resolved_streams_alone() {
        // Quoted as `%length%`: unquoted, the `%`, `[` and `|` would fail the whole option.
        let video = "--script-opts=ytdl_hook-try_ytdl_first=yes,ytdl_hook-exclude=%32%%.m3u8|^[^/]*%.googlevideo%.com/";
        let opts = MpvOptions { mpv: "mpv".into(), wid: None, cache_mb: 64, cache_dir: None, back_mb: 0, config_dir: None, volume: 100 };
        assert!(mpv_args(&opts, None, Quality::Best, "pipe").contains(&video.to_string()));
        let music = "--script-opts=ytdl_hook-try_ytdl_first=yes,ytdl_hook-exclude=%25%^[^/]*%.googlevideo%.com/";
        assert!(crate::audio::audio_args("pipe", 50).contains(&music.to_string()));
    }

    #[test]
    fn every_mpv_gets_the_included_options() {
        // Without `curl-enabled=no`, mpv 0.42+ ignores `request_size` and YouTube streams crawl.
        assert!(INCLUDED_CONF.lines().any(|l| l == "curl-enabled=no"));
        assert!(INCLUDED_CONF.lines().any(|l| l == "media-controls=no"));
        // A folder of the test's own, so a running app's file is left alone.
        let dir = std::env::temp_dir().join(format!("daily-wisp-include-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let arg = include_arg_in(&dir).expect("options file written");
        let path = PathBuf::from(arg.strip_prefix("--include=").unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), INCLUDED_CONF);
        // Deleted by a temp cleaner, or damaged: the next mpv start writes it again.
        std::fs::remove_file(&path).unwrap();
        assert_eq!(include_arg_in(&dir), Some(arg.clone()));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), INCLUDED_CONF);
        std::fs::write(&path, "").unwrap();
        assert_eq!(include_arg_in(&dir), Some(arg));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), INCLUDED_CONF);
        std::fs::remove_dir_all(&dir).unwrap();
        let include = include_arg().expect("options file written to the temp folder");
        let opts = MpvOptions { mpv: "mpv".into(), wid: None, cache_mb: 64, cache_dir: None, back_mb: 0, config_dir: None, volume: 100 };
        assert!(mpv_args(&opts, None, Quality::Best, "pipe").contains(&include));
        assert!(crate::audio::audio_args("pipe", 50).contains(&include));
    }

    #[test]
    fn audio_only_gets_a_picture() {
        let yt = "https://www.youtube.com/watch?v=abc_DEF-123";
        assert!(audio_picture(yt, Quality::P720).is_empty());
        assert_eq!(audio_picture(yt, Quality::Audio), vec!["cover-art-files-append=%48%https://i.ytimg.com/vi/abc_DEF-123/hqdefault.jpg".to_string()]);
        let twitch = audio_picture("https://www.twitch.tv/someone", Quality::Audio);
        assert!(twitch[0].starts_with("lavfi-complex=%") && twitch[0].contains("showwaves") && twitch[0].contains("[ao]"));
    }

    #[test]
    fn saved_files_keep_their_sound_whole() {
        use std::path::Path;
        let p = file_playable(Path::new(r"C:\v\Part 2; a,b [x].f308.webm"), Some(Path::new(r"C:\v\Part 2; a,b [x].f251.webm")), "Part 2; a,b");
        assert_eq!(p.file, r"C:\v\Part 2; a,b [x].f308.webm");
        // Quoted by length, so the commas stay in the value, and appended whole, so the `;` does too.
        assert_eq!(p.options, ["force-media-title=%11%Part 2; a,b", r"audio-files-append=%30%C:\v\Part 2; a,b [x].f251.webm"]);
        assert_eq!(file_playable(Path::new("a.mp4"), None, "t").options.len(), 1);
    }

    #[test]
    fn events() {
        let mut log = Vec::new();
        assert_eq!(parse_event(r#"{"event":"playback-restart"}"#, &mut log), Some(MpvEvent::Playing));
        assert_eq!(
            parse_event(r#"{"event":"property-change","id":3,"name":"volume","data":45.0}"#, &mut log),
            Some(MpvEvent::Volume(45.0))
        );
        assert_eq!(
            parse_event(r#"{"event":"client-message","args":["daily-wisp-quality","720"]}"#, &mut log),
            Some(MpvEvent::Quality(Quality::P720))
        );
        assert_eq!(parse_event(r#"{"event":"client-message","args":["daily-wisp-quality","4k"]}"#, &mut log), None);
        assert_eq!(parse_event(r#"{"event":"client-message","args":["other","720"]}"#, &mut log), None);
        assert_eq!(
            parse_event(r#"{"event":"property-change","id":1,"name":"fullscreen","data":true}"#, &mut log),
            Some(MpvEvent::Fullscreen(true))
        );
        assert_eq!(parse_event(r#"{"event":"end-file","reason":"eof"}"#, &mut log), None);
        assert_eq!(parse_event("not json", &mut log), None);
        for i in 0..4 {
            let line = format!(r#"{{"event":"log-message","prefix":"ytdl_hook","level":"error","text":"ERROR: {i}\n"}}"#);
            assert_eq!(parse_event(&line, &mut log), None);
        }
        assert_eq!(
            parse_event(r#"{"event":"end-file","reason":"error","file_error":"loading failed"}"#, &mut log),
            Some(MpvEvent::Failed(
                "loading failed\n[ytdl_hook] ERROR: 1\n[ytdl_hook] ERROR: 2\n[ytdl_hook] ERROR: 3".into()
            ))
        );
        assert!(log.is_empty());
    }
}
