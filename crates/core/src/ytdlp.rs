//! YouTube search through yt-dlp's `ytsearch` (handover 7, option b: no API key, slower, may break).
//!
//! Runs yt-dlp with `--flat-playlist`, which reads only the search page: one request, no per-video
//! lookups. Flat results carry no upload date, so the UI shows views instead.

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::Duration;

use crate::model::{Item, ItemKind, Platform};
use crate::twitch::LiveStream;
use crate::{rss, youtube};

/// Field separator in yt-dlp's output. Titles contain `|` and tabs; they never contain this.
const SEP: char = '\u{1f}';

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchResult {
    pub video_id: String,
    pub title: String,
    pub channel: String,
    pub channel_id: String,
    pub duration_secs: Option<u32>,
    pub views: Option<u64>,
    pub live: bool,
}

impl SearchResult {
    pub fn url(&self) -> String {
        format!("https://www.youtube.com/watch?v={}", self.video_id)
    }
}

/// Arguments for a search returning up to `count` videos. The query is one argument (no shell).
pub fn search_args(query: &str, count: u32) -> Vec<String> {
    let fields = ["id", "title", "channel", "channel_id", "duration", "view_count", "live_status"];
    let template = fields.map(|f| format!("%({f})s")).join(&SEP.to_string());
    vec![
        "--flat-playlist".into(),
        "--no-warnings".into(),
        "--ignore-config".into(),
        "--print".into(),
        template,
        format!("ytsearch{count}:{query}"),
    ]
}

/// One result per line; yt-dlp prints `NA` for missing fields. Lines without a video id are skipped.
pub fn parse_search(stdout: &str) -> Vec<SearchResult> {
    let field = |s: &str| if s == "NA" { String::new() } else { s.to_string() };
    stdout
        .lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split(SEP).collect();
            if f.len() != 7 || f[0].is_empty() || f[0] == "NA" {
                return None;
            }
            Some(SearchResult {
                video_id: f[0].to_string(),
                title: field(f[1]),
                channel: field(f[2]),
                channel_id: field(f[3]),
                // Durations come as "1296" or "1296.0".
                duration_secs: f[4].parse::<f64>().ok().map(|d| d as u32),
                views: f[5].parse().ok(),
                live: f[6] == "is_live",
            })
        })
        .collect()
}

/// Runs the search. Blocking (a few seconds); call it off the UI thread.
pub fn search(query: &str, count: u32) -> Result<Vec<SearchResult>, String> {
    Ok(parse_search(&run(&search_args(query, count))?))
}

/// Arguments for a channel's latest uploads (the Videos tab: no Shorts, no streams). The fallback when the
/// channel's RSS feed fails, which it often does (Nov 2026). `approximate_date` makes the flat listing carry a
/// timestamp, rounded to the day (midnight UTC); one request, about 1.5 s.
pub fn uploads_args(channel_id: &str, count: u32) -> Vec<String> {
    let fields = ["id", "title", "playlist_channel", "timestamp", "duration", "live_status"];
    let template = fields.map(|f| format!("%({f})s")).join(&SEP.to_string());
    vec![
        "--flat-playlist".into(),
        "--no-warnings".into(),
        "--ignore-config".into(),
        "--extractor-args".into(),
        "youtubetab:approximate_date".into(),
        "-I".into(),
        format!("1:{count}"),
        "--print".into(),
        template,
        format!("https://www.youtube.com/channel/{channel_id}/videos"),
    ]
}

/// Uploads in feed form. Entries without an id or a date (upcoming premieres) are skipped.
pub fn parse_uploads(stdout: &str, channel_id: &str, now: i64) -> Vec<Item> {
    let field = |s: &str| if s == "NA" { String::new() } else { s.to_string() };
    stdout
        .lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split(SEP).collect();
            if f.len() != 6 || f[0].is_empty() || f[0] == "NA" {
                return None;
            }
            let published_at: i64 = f[3].parse().ok()?;
            Some(Item {
                platform: Platform::YouTube,
                external_id: f[0].to_string(),
                channel_id: channel_id.to_string(),
                channel_name: field(f[2]),
                title: field(f[1]),
                description: String::new(),
                published_at,
                kind: if f[5] == "is_live" { ItemKind::Live } else { ItemKind::Upload },
                url: format!("https://www.youtube.com/watch?v={}", f[0]),
                thumbnail_url: Some(youtube::thumbnail_url(f[0])),
                duration_secs: f[4].parse::<f64>().ok().map(|d| d as u32),
                seen: false,
                fetched_at: now,
            })
        })
        .collect()
}

/// A channel's latest `count` uploads. Blocking; call it off the UI thread.
pub fn channel_uploads(channel_id: &str, count: u32, now: i64) -> Result<Vec<Item>, String> {
    Ok(parse_uploads(&run(&uploads_args(channel_id, count))?, channel_id, now))
}

/// Arguments that print the channel id and name behind a channel tab or a video page. A channel tab lists
/// its videos as playlist entries (the channel is in `playlist_channel*`); a video page has it in `channel*`.
/// Only the first entry is read: about 1.8 s for a Videos tab [measured Nov 2026].
pub fn lookup_args(url: &str) -> Vec<String> {
    let fields = ["playlist_channel_id", "playlist_channel", "channel_id", "channel"];
    let template = fields.map(|f| format!("%({f})s")).join(&SEP.to_string());
    vec![
        "--flat-playlist".into(),
        "--no-warnings".into(),
        "--ignore-config".into(),
        "--playlist-items".into(),
        "1".into(),
        "--print".into(),
        template,
        url.into(),
    ]
}

/// The (id, name) from `lookup_args` output, or None when the page listed nothing.
pub fn parse_lookup(stdout: &str) -> Option<(String, String)> {
    stdout.lines().find_map(|line| {
        let f: Vec<&str> = line.split(SEP).collect();
        let pick = |id: &str, name: &str| {
            youtube::is_channel_id(id).then(|| (id.to_string(), if name == "NA" { String::new() } else { name.to_string() }))
        };
        match f.as_slice() {
            [pid, pname, cid, cname] => pick(pid, pname).or_else(|| pick(cid, cname)),
            _ => None,
        }
    })
}

/// The channel behind a pasted link: (id, name). A channel id needs no lookup; its name comes with the
/// first feed check. Blocking (about 2 s for a lookup); call it off the UI thread.
pub fn resolve_channel(input: &str) -> Result<(String, String), String> {
    let url = match youtube::parse_channel_ref(input)? {
        youtube::ChannelRef::Id(id) => return Ok((id, String::new())),
        youtube::ChannelRef::Lookup(url) => url,
    };
    let first = run(&lookup_args(&url));
    // A channel without a Videos tab (only Shorts or streams) fails there; its main page still names it.
    let found = match (&first, url.strip_suffix("/videos")) {
        (Ok(out), _) if parse_lookup(out).is_some() => parse_lookup(out),
        // No such channel: the main page would 404 too.
        (Err(e), _) if e.contains("404") => None,
        (_, Some(base)) => run(&lookup_args(base)).ok().and_then(|out| parse_lookup(&out)),
        _ => None,
    };
    found.ok_or_else(|| match first {
        Err(e) if e.contains("404") => "YouTube has no channel at that address.".to_string(),
        Err(e) if e.contains("isn't installed") => e,
        _ => "Couldn't find a channel there. Check the link and try again.".to_string(),
    })
}

/// Arguments that print the channel and uploader pages behind an Odysee, PeerTube or Vimeo video (or the first
/// video of a channel page). Not flat: those sites' listings carry neither.
pub fn channel_page_args(url: &str) -> Vec<String> {
    vec![
        "--no-warnings".into(),
        "--ignore-config".into(),
        "--skip-download".into(),
        "--playlist-items".into(),
        "1".into(),
        "--print".into(),
        format!("%(channel_url)s{SEP}%(uploader_url)s"),
        url.into(),
    ]
}

/// The channel page from `channel_page_args` output. A Vimeo "channel" is a curated collection, so there the
/// uploader (the person) comes first; elsewhere the channel does (a PeerTube account has several).
pub fn parse_channel_page(stdout: &str, site: rss::Site) -> Option<String> {
    let line = stdout.lines().find(|l| l.contains(SEP))?;
    let (channel, uploader) = line.split_once(SEP)?;
    let (first, second) = if site == rss::Site::Vimeo { (uploader, channel) } else { (channel, uploader) };
    [first, second].into_iter().map(str::trim).find(|u| u.starts_with("https://")).map(str::to_string)
}

/// The channel page behind a video on Odysee, PeerTube or Vimeo. Blocking, 5–10 s [measured 6 Dec 2026].
pub fn channel_page(url: &str, site: rss::Site) -> Result<String, String> {
    match run(&channel_page_args(url)) {
        Ok(out) => parse_channel_page(&out, site).ok_or_else(|| format!("Couldn't find the channel of that {} video.", site.name())),
        Err(e) if e.contains("isn't installed") => Err(e),
        Err(_) => Err(format!("Couldn't open that {} link. Check it and try again.", site.name())),
    }
}

/// A past broadcast from a Twitch channel's Videos page, read without a Twitch login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TwitchVod {
    /// The numeric video id.
    pub id: String,
    pub title: String,
    pub duration_secs: Option<u32>,
    pub views: Option<u64>,
    /// Read from the thumbnail's path; the flat listing carries no date.
    pub started_at: Option<i64>,
    pub thumbnail_url: String,
}

impl TwitchVod {
    pub fn url(&self) -> String {
        format!("https://www.twitch.tv/videos/{}", self.id)
    }
}

/// Arguments for a channel's latest past broadcasts, newest first: one request, about 2 s [measured Nov 2026].
pub fn twitch_vods_args(login: &str, count: u32) -> Vec<String> {
    let fields = ["id", "title", "duration", "view_count", "thumbnail"];
    let template = fields.map(|f| format!("%({f})s")).join(&SEP.to_string());
    vec![
        "--flat-playlist".into(),
        "--no-warnings".into(),
        "--ignore-config".into(),
        "-I".into(),
        format!("1:{count}"),
        "--print".into(),
        template,
        format!("https://www.twitch.tv/{login}/videos?filter=archives&sort=time"),
    ]
}

pub fn parse_twitch_vods(stdout: &str) -> Vec<TwitchVod> {
    let field = |s: &str| if s == "NA" { String::new() } else { s.to_string() };
    stdout
        .lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split(SEP).collect();
            let [id, title, duration, views, thumb] = f.as_slice() else { return None };
            let id = id.strip_prefix('v').unwrap_or(id);
            if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            Some(TwitchVod {
                id: id.to_string(),
                title: field(title),
                duration_secs: duration.parse::<f64>().ok().map(|d| d as u32),
                views: views.parse().ok(),
                started_at: vod_start(thumb),
                thumbnail_url: field(thumb),
            })
        })
        .collect()
}

/// VOD thumbnails sit under `…/{hash}_{login}_{stream id}_{start, unix seconds}//thumb/…` [inferred from Nov 2026
/// URLs: the last number matched each broadcast's start]. None when the path looks different.
fn vod_start(thumb: &str) -> Option<i64> {
    let dir = &thumb[..thumb.find("//thumb")?];
    let start: i64 = dir.rsplit('_').next()?.parse().ok()?;
    // 2010 to 2100: anything else is not a timestamp.
    (1_262_304_000..4_102_444_800).contains(&start).then_some(start)
}

/// Arguments for a channel's live stream. yt-dlp fails with "not currently live" when it is offline.
pub fn twitch_live_args(login: &str) -> Vec<String> {
    let fields = ["uploader_id", "uploader", "description", "timestamp", "thumbnail"];
    let template = fields.map(|f| format!("%({f})s")).join(&SEP.to_string());
    vec![
        "--no-warnings".into(),
        "--ignore-config".into(),
        "--print".into(),
        template,
        format!("https://www.twitch.tv/{login}"),
    ]
}

/// The stream from `twitch_live_args` output. yt-dlp gives no viewer count or game, and no user id, so the
/// stream cannot be followed from here. The stream title is in `description` (`title` is "Name (live) date").
pub fn parse_twitch_live(stdout: &str, login: &str) -> Option<LiveStream> {
    let field = |s: &str| if s == "NA" { String::new() } else { s.to_string() };
    let line = stdout.lines().find(|l| l.contains(SEP))?;
    let [id, name, title, started, thumb] = line.split(SEP).collect::<Vec<_>>()[..] else { return None };
    let login = if id == "NA" { login.to_string() } else { id.to_lowercase() };
    Some(LiveStream {
        user_id: String::new(),
        name: if name == "NA" { login.clone() } else { name.to_string() },
        login,
        title: field(title),
        game: String::new(),
        viewers: 0,
        started_at: started.parse().unwrap_or(0),
        // The template comes back filled with 0x0, which serves a full-size frame.
        thumbnail_url: field(thumb).replace("-0x0.", "-320x180."),
    })
}

/// A channel's live stream (None while offline) and latest past broadcasts, both fetched at once. Blocking
/// (about 2 s); call it off the UI thread.
pub fn twitch_channel(login: &str, count: u32) -> Result<(Option<LiveStream>, Vec<TwitchVod>), String> {
    let (live, vods) = std::thread::scope(|s| {
        let live = s.spawn(|| run(&twitch_live_args(login)));
        let vods = run(&twitch_vods_args(login, count));
        (live.join().unwrap_or_else(|_| Err("yt-dlp failed".into())), vods)
    });
    let live = match live {
        Ok(out) => parse_twitch_live(&out, login),
        Err(e) if e.contains("does not exist") => return Err(format!("Twitch has no channel named “{login}”.")),
        Err(e) if e.contains("isn't installed") => return Err(e),
        // "not currently live", or a failure the broadcasts below may still get past.
        Err(_) => None,
    };
    match vods {
        Ok(out) => Ok((live, parse_twitch_vods(&out))),
        Err(_) if live.is_some() => Ok((live, Vec::new())),
        Err(e) => Err(format!("Couldn't load “{login}” from Twitch ({e}).")),
    }
}

/// What yt-dlp says when it was installed with pip and so cannot update itself.
const PIP_INSTALL: &str = "installed yt-dlp with pip";

/// Updates yt-dlp, which breaks when YouTube changes (handover 9). The app's own folder build is replaced
/// by GitHub's latest release (`install_own`), and fetched when the app has none yet. Without it (another
/// system, or GitHub out of reach before the first download), the yt-dlp found otherwise is updated: the
/// standalone build updates itself (`-U`); a pip install refuses that, so it is updated with pip through
/// the `py` launcher (`python` on PATH can be the Microsoft Store stub), with the `default` extras: they
/// include yt-dlp-ejs, the challenge solver scripts. Blocking (up to a few minutes for a download); call
/// it off the UI thread. Returns what was done.
pub fn update() -> Result<String, String> {
    #[cfg(feature = "http")]
    if OWN_DIR.get().is_some() && folder_asset().is_some() {
        match install_own() {
            Ok(release) => return Ok(format!("folder build {release}")),
            Err(e) if own_ytdlp().is_some() => return Err(e),
            Err(e) => eprintln!("Couldn't get yt-dlp's folder build, updating the installed yt-dlp instead: {e}"),
        }
    }
    match run(&["-U".into()]) {
        Ok(out) => Ok(last_line(&out).to_string()),
        Err(e) if e.contains(PIP_INSTALL) => {
            // Only update the Python that has yt-dlp; on another one, pip would install a second copy.
            spawn("py", &["-I", "-c", "import yt_dlp"]).map_err(|_| "the py launcher can't find yt-dlp".to_string())?;
            spawn("py", &["-I", "-m", "pip", "install", "-U", "--quiet", "--disable-pip-version-check", "yt-dlp[default]"])?;
            Ok("checked with pip".into())
        }
        Err(e) => Err(e),
    }
}

/// Everything yt-dlp knows about one video (`-J`): every format with its URL, the title, whether it is live.
/// Stops yt-dlp as soon as `cancelled` returns true (the player no longer wants this video).
pub fn video_json(url: &str, cancelled: &dyn Fn() -> bool) -> Result<String, String> {
    let args = ["--no-warnings", "--no-playlist", "--extractor-args", SKIP_MANIFESTS, "-J", "--", url];
    run_until(&args.map(String::from), cancelled)
}

/// Skips the HLS and DASH manifests: `youtube_play` only uses plain HTTPS formats and hands live streams
/// to mpv's hook, and not fetching them cut a `-J` call from 3.6-4.3 s to 3.0 s [checked 18 Nov 2026].
const SKIP_MANIFESTS: &str = "youtube:skip=hls,dash";

/// `video_json` for several videos in one run, so they share yt-dlp's start-up (~1.1 s). Calls `on_video`
/// with each video's JSON as soon as yt-dlp prints it; videos it can't read are skipped.
pub fn each_video_json(urls: &[String], mut on_video: impl FnMut(&str)) -> Result<(), String> {
    use std::io::BufRead;
    let mut args = vec!["--encoding", "utf-8", "--no-warnings", "--no-playlist", "--ignore-errors"];
    args.extend(["--extractor-args", SKIP_MANIFESTS, "-j", "--"]);
    args.extend(urls.iter().map(String::as_str));
    let mut child = command("yt-dlp", &args)
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("couldn't start yt-dlp: {e}"))?;
    end_with_app(&child);
    if let Some(out) = child.stdout.take() {
        for line in std::io::BufReader::new(out).lines() {
            let Ok(line) = line else { break };
            if !line.trim().is_empty() {
                on_video(&line);
            }
        }
    }
    let _ = child.wait();
    Ok(())
}

/// Runs yt-dlp without a console window and returns its stdout.
fn run(args: &[String]) -> Result<String, String> {
    run_until(args, &|| false)
}

fn run_until(args: &[String], cancelled: &dyn Fn() -> bool) -> Result<String, String> {
    // Piped output is otherwise in the Windows code page (cp1252 here): "–" arrived as byte 0x96 and CJK
    // titles as "?" [checked 15 Nov 2026].
    let args: Vec<&str> = ["--encoding", "utf-8"].into_iter().chain(args.iter().map(String::as_str)).collect();
    spawn_until("yt-dlp", &args, cancelled)
}

/// Runs yt-dlp without a console window, handing each line of its stdout to `on_line` as it comes (a
/// download's progress). Stops it with what it started once `cancelled` returns true. Err is the last line
/// of its stderr, or "yt-dlp was cancelled".
pub(crate) fn run_lines(args: &[String], cancelled: &dyn Fn() -> bool, on_line: &mut dyn FnMut(&str)) -> Result<(), String> {
    let args: Vec<&str> = ["--encoding", "utf-8"].into_iter().chain(args.iter().map(String::as_str)).collect();
    spawn_lines("yt-dlp", &args, cancelled, on_line)
}

fn spawn_lines(program: &str, args: &[&str], cancelled: &dyn Fn() -> bool, on_line: &mut dyn FnMut(&str)) -> Result<(), String> {
    use std::io::BufRead;
    let mut child = command(program, args).stderr(Stdio::piped()).spawn().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => format!("{program} isn't installed or isn't on PATH."),
        _ => format!("couldn't start {program}: {e}"),
    })?;
    // A download stops with the app, closed or crashed; the app marks it interrupted when it starts again.
    end_with_app(&child);
    let job = Job::of(&child);
    let err = read_all(child.stderr.take());
    // Lines come over a channel, so this thread can watch for a cancel while the program is quiet.
    let (tx, lines) = std::sync::mpsc::channel::<String>();
    let out = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let Some(out) = out else { return };
        for line in std::io::BufReader::new(out).split(b'\n') {
            let Ok(line) = line else { break };
            let text = String::from_utf8_lossy(&line);
            if tx.send(text.trim_end_matches('\r').to_string()).is_err() {
                break;
            }
        }
    });
    let status = loop {
        if cancelled() {
            if let Some(job) = &job {
                job.kill();
            }
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{program} was cancelled"));
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if let Ok(line) = lines.recv_timeout(POLL) {
                    on_line(&line);
                }
            }
            Err(e) => return Err(format!("couldn't wait for {program}: {e}")),
        }
    };
    // The last lines (the saved files) may still be in the pipe.
    let _ = reader.join();
    for line in lines.try_iter() {
        on_line(&line);
    }
    if !status.success() {
        let err = String::from_utf8_lossy(&err.join().unwrap_or_default()).into_owned();
        return Err(format!("{program} failed: {}", last_line(&err)));
    }
    Ok(())
}

/// Runs a program without a console window and returns its stdout, or the last line of its stderr.
fn spawn(program: &str, args: &[&str]) -> Result<String, String> {
    spawn_until(program, args, &|| false)
}

/// How often a running program is checked for having finished or being cancelled.
const POLL: Duration = Duration::from_millis(50);

/// `spawn` that kills the program as soon as `cancelled` returns true.
fn spawn_until(program: &str, args: &[&str], cancelled: &dyn Fn() -> bool) -> Result<String, String> {
    let mut child = command(program, args).stderr(Stdio::piped()).spawn().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => format!("{program} isn't installed or isn't on PATH."),
        _ => format!("couldn't start {program}: {e}"),
    })?;
    // yt-dlp's self-update leaves a process behind on purpose (see `Job::kill`).
    if !args.contains(&"-U") {
        end_with_app(&child);
    }
    // After `end_with_app`: a process already in a job joins another only as that job's child.
    let job = Job::of(&child);
    // Each pipe on its own thread, so a full pipe never stalls the program (-J prints about 1 MB).
    let out = read_all(child.stdout.take());
    let err = read_all(child.stderr.take());
    let status = loop {
        if cancelled() {
            // The readers end by themselves once the pipes close.
            if let Some(job) = &job {
                job.kill();
            }
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{program} was cancelled"));
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(POLL),
            Err(e) => return Err(format!("couldn't wait for {program}: {e}")),
        }
    };
    if !status.success() {
        let err = String::from_utf8_lossy(&err.join().unwrap_or_default()).into_owned();
        return Err(format!("{program} failed: {}", last_line(&err)));
    }
    Ok(String::from_utf8_lossy(&out.join().unwrap_or_default()).into_owned())
}

/// Puts a started program, and every process it starts, in a job that Windows ends together with the app
/// (closed, crashed or killed): yt-dlp runs looking up the videos on screen were still running after the
/// app was closed [seen 13 Dec 2026]. The job's handle is never closed; the OS closes it when the app ends,
/// and that kills them.
fn end_with_app(child: &std::process::Child) {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        // As an address, since a raw handle is not Sync. 0: no job could be set up.
        static JOB: OnceLock<usize> = OnceLock::new();
        let job = *JOB.get_or_init(|| {
            // SAFETY: creates and configures a new, unnamed job; every pointer passed lives for the call.
            unsafe {
                let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if job.is_null() {
                    return 0;
                }
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let size = std::mem::size_of_val(&info) as u32;
                if SetInformationJobObject(job, JobObjectExtendedLimitInformation, &info as *const _ as _, size) == 0 {
                    windows_sys::Win32::Foundation::CloseHandle(job);
                    return 0;
                }
                job as usize
            }
        });
        if job != 0 {
            // SAFETY: the job lives until the process ends; the child's handle is open while it is borrowed.
            unsafe {
                AssignProcessToJobObject(job as _, child.as_raw_handle() as _);
            }
        }
    }
    #[cfg(not(windows))]
    let _ = child;
}

/// A started program and every process it starts, for `kill`. winget's single-file yt-dlp.exe runs yt-dlp
/// in a child process, which kept running after `Child::kill` stopped the program [checked 8 Dec 2026].
/// On Windows this is a job object; elsewhere there is none and `Child::kill` stops the program alone.
#[cfg_attr(not(windows), allow(dead_code))]
struct Job(#[cfg(windows)] windows_sys::Win32::Foundation::HANDLE);

impl Job {
    /// None when the job could not be set up: cancelling then stops only the program itself.
    #[cfg(windows)]
    fn of(child: &std::process::Child) -> Option<Job> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::{AssignProcessToJobObject, CreateJobObjectW};
        // SAFETY: creates a new, unnamed job, closed by `drop`; the child's handle stays open while `child` is
        // borrowed. The single-file build starts its child only after unpacking (~3 s), long after this.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return None;
            }
            let job = Job(job);
            (AssignProcessToJobObject(job.0, child.as_raw_handle() as _) != 0).then_some(job)
        }
    }

    #[cfg(not(windows))]
    fn of(_child: &std::process::Child) -> Option<Job> {
        None
    }

    /// Kills the program and everything it started. Only on a cancel: a finished program may leave a
    /// process running on purpose (yt-dlp's self-update leaves one that deletes the old exe).
    fn kill(&self) {
        // SAFETY: the handle is open until `drop`.
        #[cfg(windows)]
        unsafe {
            windows_sys::Win32::System::JobObjects::TerminateJobObject(self.0, 1);
        }
    }
}

#[cfg(windows)]
impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: the handle came from CreateJobObjectW and is closed only here.
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

/// yt-dlp's executable name.
const EXE: &str = if cfg!(windows) { "yt-dlp.exe" } else { "yt-dlp" };

/// yt-dlp's executable: the app's own folder build (`install_own`), then PATH, then where winget puts it
/// (its Links folder, else the package folder). The app's PATH is the one it started with, so an install
/// made while it runs (Settings, the setup wizard) is found without a restart.
pub fn find_ytdlp() -> Option<PathBuf> {
    if let Some(own) = own_ytdlp() {
        return Some(own);
    }
    let on_path = std::env::var_os("PATH")
        .and_then(|p| std::env::split_paths(&p).map(|d| d.join(EXE)).find(|p| p.is_file()));
    if on_path.is_some() {
        return on_path;
    }
    let winget = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Microsoft").join("WinGet");
    let link = winget.join("Links").join(EXE);
    if link.is_file() {
        return Some(link);
    }
    std::fs::read_dir(winget.join("Packages"))
        .ok()?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("yt-dlp.yt-dlp"))
        .map(|e| e.path().join(EXE))
        .find(|p| p.is_file())
}

/// PATH for mpv, whose ytdl hook runs `yt-dlp` by name, so that it finds the yt-dlp the app uses: the
/// app's own folder goes first (another yt-dlp on PATH, such as winget's, starts seconds slower), any
/// other yt-dlp's folder is added at the end when it isn't on PATH. None when nothing needs changing.
pub fn path_with_ytdlp() -> Option<OsString> {
    let exe = find_ytdlp()?;
    let dir = exe.parent()?.to_path_buf();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    if own_ytdlp().as_ref() == Some(&exe) {
        if dirs.first() == Some(&dir) {
            return None;
        }
        return std::env::join_paths(std::iter::once(dir).chain(dirs)).ok();
    }
    if dirs.contains(&dir) {
        return None;
    }
    std::env::join_paths(dirs.into_iter().chain([dir])).ok()
}

// The app's own yt-dlp: GitHub's folder build (`yt-dlp_win.zip`). winget's single-file `yt-dlp.exe`
// unpacks itself into the temp folder on every run, which took 3.2-3.4 s before it did anything; the
// folder build starts in 0.7 s (4.5 s once, the first time Windows sees its files), and a video lookup
// (`-J`) took 2.6 s instead of ~5 s [measured 6 Dec 2026]. It can't update itself (`-U`), so the app
// downloads each new release (`install_own`).
//
// Layout: `<dir>\<release>\yt-dlp.exe` (with `_internal\`), and `<dir>\current` naming the release in use.
// A new release unpacks into its own folder and `current` switches to it with one rename, so a yt-dlp
// still running from the old folder is never pulled from under it. Old folders are deleted at a later
// check (`remove_old`), when nothing started before the switch is still running.

static OWN_DIR: OnceLock<PathBuf> = OnceLock::new();

/// The file in the own folder naming the release in use.
const CURRENT: &str = "current";

/// Where the app keeps its own yt-dlp. Call once at start-up, before yt-dlp is first used; without it
/// only a yt-dlp installed some other way is used.
pub fn set_own_dir(dir: PathBuf) {
    let _ = OWN_DIR.set(dir);
}

/// The release asset with yt-dlp's folder build for this system. Windows only, where the app is tested.
fn folder_asset() -> Option<&'static str> {
    if !cfg!(windows) {
        return None;
    }
    match std::env::consts::ARCH {
        "x86_64" => Some("yt-dlp_win.zip"),
        "aarch64" => Some("yt-dlp_win_arm64.zip"),
        "x86" => Some("yt-dlp_win_x86.zip"),
        _ => None,
    }
}

/// A release name that is safe as a folder name. yt-dlp's are dates such as `2026.12.06`.
fn valid_release(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 40
        && !name.starts_with('.')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

/// The release that GitHub's "latest release" link redirected to (`…/releases/tag/<release>`).
fn release_from_url(url: &str) -> Option<&str> {
    let name = url.split_once("/releases/tag/")?.1.split(['/', '?', '#']).next()?;
    valid_release(name).then_some(name)
}

fn current_release(dir: &Path) -> Option<String> {
    let name = std::fs::read_to_string(dir.join(CURRENT)).ok()?.trim().to_string();
    valid_release(&name).then_some(name)
}

/// The app's own yt-dlp, when it has one.
fn own_ytdlp() -> Option<PathBuf> {
    let dir = OWN_DIR.get()?;
    let exe = dir.join(current_release(dir)?).join(EXE);
    exe.is_file().then_some(exe)
}

/// Whether the app should download its own yt-dlp now: it has none yet, and there is one for this system.
pub fn own_missing() -> bool {
    OWN_DIR.get().is_some() && folder_asset().is_some() && own_ytdlp().is_none()
}

/// GitHub's link to yt-dlp's newest release; it redirects to the release's page.
#[cfg(feature = "http")]
const LATEST: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest";
/// The folder build's zip is about 23 MB.
#[cfg(feature = "http")]
const MAX_ZIP: u64 = 100 << 20;
/// Enough for the zip at about 40 KB/s.
#[cfg(feature = "http")]
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);
/// An install lock older than this was left by an app that crashed or was closed mid-download.
#[cfg(feature = "http")]
const STALE_LOCK: Duration = Duration::from_secs(900);

/// Gets the latest release of yt-dlp's folder build into the app's own folder, unless it is there already,
/// and switches to it once it starts. Blocking (a ~23 MB download); call it off the UI thread. Returns the
/// release in use.
#[cfg(feature = "http")]
pub fn install_own() -> Result<String, String> {
    let dir = OWN_DIR.get().ok_or("the app has no folder for yt-dlp")?;
    let asset = folder_asset().ok_or("yt-dlp has no folder build for this system")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("couldn't create {}: {e}", dir.display()))?;
    // Both editions of the app can start at once and share this folder: one installs, the other leaves it.
    let lock = dir.join("install.lock");
    let stale = std::fs::metadata(&lock).and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().unwrap_or_default() > STALE_LOCK);
    if stale {
        let _ = std::fs::remove_file(&lock);
    }
    std::fs::OpenOptions::new().write(true).create_new(true).open(&lock).map_err(|_| "another copy of the app is installing yt-dlp")?;
    let result = install_locked(dir, asset);
    let _ = std::fs::remove_file(&lock);
    result
}

#[cfg(feature = "http")]
fn install_locked(dir: &Path, asset: &str) -> Result<String, String> {
    remove_old(dir);
    let http = crate::http::HttpFetcher::with_timeout(DOWNLOAD_TIMEOUT);
    let page = http.final_url(LATEST).map_err(|e| format!("couldn't reach GitHub: {e}"))?;
    let release = release_from_url(&page).ok_or_else(|| format!("unexpected release link: {page}"))?.to_string();
    let folder = dir.join(&release);
    if current_release(dir).as_deref() == Some(release.as_str()) && folder.join(EXE).is_file() {
        return Ok(release);
    }
    let url = format!("https://github.com/yt-dlp/yt-dlp/releases/download/{release}/{asset}");
    let zip = http.get_bytes(&url, MAX_ZIP).map_err(|e| format!("couldn't download yt-dlp {release}: {e}"))?;
    // Not `current` yet, so a half-unpacked folder is never used; `remove_old` clears it next time.
    // The zip crate checks each file's checksum and refuses names that would leave the folder.
    zip::ZipArchive::new(std::io::Cursor::new(zip))
        .and_then(|mut z| z.extract(&folder))
        .map_err(|e| format!("couldn't unpack yt-dlp {release}: {e}"))?;
    // Windows' virus check reads every new file on the first start (4.5 s once [measured]): this pays it
    // instead of the first video. A copy that doesn't start is not switched to.
    let mut first = Command::new(folder.join(EXE));
    first.arg("--version").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    hide_window(&mut first);
    match first.status() {
        Ok(s) if s.success() => {}
        Ok(s) => return Err(format!("yt-dlp {release} doesn't start ({s})")),
        Err(e) => return Err(format!("yt-dlp {release} doesn't start: {e}")),
    }
    let tmp = dir.join(format!("{CURRENT}.tmp"));
    std::fs::write(&tmp, &release)
        .and_then(|()| std::fs::rename(&tmp, dir.join(CURRENT)))
        .map_err(|e| format!("couldn't switch to yt-dlp {release}: {e}"))?;
    Ok(release)
}

/// Deletes release folders other than the one in use. It runs before a switch, never after, so a folder
/// goes only at the check after the one that replaced it (the next start): by then nothing started from
/// it is still running. A folder that can't be deleted stays for next time.
#[cfg(feature = "http")]
fn remove_old(dir: &Path) {
    let keep = current_release(dir);
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if e.path().is_dir() && keep.as_deref() != Some(name.as_str()) {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// Starts `cmd` without a console window (Windows).
fn hide_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

/// `program` with `args`, its stdout piped, without a console window.
fn command(program: &str, args: &[&str]) -> Command {
    let exe: OsString = match program {
        "yt-dlp" => find_ytdlp().map_or_else(|| program.into(), PathBuf::into_os_string),
        _ => program.into(),
    };
    let mut cmd = Command::new(exe);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped());
    hide_window(&mut cmd);
    cmd
}

fn read_all<R: Read + Send + 'static>(pipe: Option<R>) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut p) = pipe {
            let _ = p.read_to_end(&mut buf);
        }
        buf
    })
}

fn last_line(text: &str) -> &str {
    text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("no details")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelling_stops_the_program_at_once() {
        let (program, args): (&str, &[&str]) = if cfg!(windows) { ("ping", &["-n", "30", "127.0.0.1"]) } else { ("sleep", &["30"]) };
        let start = std::time::Instant::now();
        let r = spawn_until(program, args, &|| start.elapsed() > Duration::from_millis(200));
        assert_eq!(r, Err(format!("{program} was cancelled")));
        assert!(start.elapsed() < Duration::from_secs(3));
        // Not cancelled: the output comes back as before.
        let (program, args): (&str, &[&str]) = if cfg!(windows) { ("cmd", &["/C", "echo hi"]) } else { ("echo", &["hi"]) };
        assert_eq!(spawn(program, args).map(|s| s.trim().to_string()), Ok("hi".into()));
    }

    #[test]
    fn lines_come_as_they_are_printed() {
        let mut got = Vec::new();
        let (program, args): (&str, &[&str]) =
            if cfg!(windows) { ("cmd", &["/C", "echo one& echo two"]) } else { ("sh", &["-c", "echo one; echo two"]) };
        assert_eq!(spawn_lines(program, args, &|| false, &mut |l| got.push(l.trim().to_string())), Ok(()));
        assert_eq!(got, ["one", "two"]);
        let start = std::time::Instant::now();
        let (program, args): (&str, &[&str]) = if cfg!(windows) { ("ping", &["-n", "30", "127.0.0.1"]) } else { ("sleep", &["30"]) };
        let r = spawn_lines(program, args, &|| start.elapsed() > Duration::from_millis(200), &mut |_| {});
        assert_eq!(r, Err(format!("{program} was cancelled")));
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[cfg(windows)]
    #[test]
    fn cancelling_stops_what_the_program_started() {
        // cmd runs ping as its child, which shares the stdout pipe: the pipe closes only once ping is gone too.
        let mut child = command("cmd", &["/C", "ping -n 30 127.0.0.1"]).spawn().unwrap();
        let job = Job::of(&child).expect("a job");
        let out = read_all(child.stdout.take());
        std::thread::sleep(Duration::from_millis(500));
        let start = std::time::Instant::now();
        job.kill();
        let _ = child.wait();
        let _ = out.join();
        assert!(start.elapsed() < Duration::from_secs(5), "ping outlived the kill");
    }

    #[test]
    fn parses_flat_results_with_pipes_in_titles() {
        let line = |fields: [&str; 7]| fields.join(&SEP.to_string());
        let out = [
            line(["Vl9xPl93HgE", "[N5] Japanese | My daily life |", "Kaneko", "UCRP", "4691", "180290", "NA"]),
            line(["abc", "Live now", "Somebody", "UCx", "NA", "NA", "is_live"]),
            line(["NA", "no id", "x", "y", "1", "2", "NA"]),
            "garbage".to_string(),
        ]
        .join("\n");
        let r = parse_search(&out);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].title, "[N5] Japanese | My daily life |");
        assert_eq!((r[0].duration_secs, r[0].views, r[0].live), (Some(4691), Some(180_290), false));
        assert_eq!((r[1].duration_secs, r[1].views, r[1].live), (None, None, true));
        assert_eq!(r[1].url(), "https://www.youtube.com/watch?v=abc");
    }

    #[test]
    fn uploads_become_feed_items() {
        let line = |fields: [&str; 6]| fields.join(&SEP.to_string());
        let out = [
            line(["0V-4lQYNugA", "Why can't you touch Stonehenge?", "Tom Scott", "1794268800", "1585", "NA"]),
            line(["prem1", "Premiere tomorrow", "Tom Scott", "NA", "NA", "is_upcoming"]),
        ]
        .join("
");
        let items = parse_uploads(&out, "UCBa659QWEk1AI4Tg--mrJ2A", 5);
        assert_eq!(items.len(), 1);
        let it = &items[0];
        assert_eq!((it.published_at, it.duration_secs, it.kind), (1_794_268_800, Some(1585), ItemKind::Upload));
        assert_eq!((it.channel_name.as_str(), it.fetched_at), ("Tom Scott", 5));
        assert_eq!(it.thumbnail_url.as_deref(), Some("https://i.ytimg.com/vi/0V-4lQYNugA/mqdefault.jpg"));
    }

    #[test]
    fn lookups_read_the_tab_or_the_video_channel() {
        let line = |fields: [&str; 4]| fields.join(&SEP.to_string());
        let id = "UCsXVk37bltHxD1rDPwtNM8Q";
        let tab = line([id, "Kurzgesagt – In a Nutshell", "NA", "NA"]);
        assert_eq!(parse_lookup(&tab), Some((id.into(), "Kurzgesagt – In a Nutshell".into())));
        let video = line(["NA", "NA", "UCuAXFkgsw1L7xaCfnd5JJOw", "Rick Astley"]);
        assert_eq!(parse_lookup(&video), Some(("UCuAXFkgsw1L7xaCfnd5JJOw".into(), "Rick Astley".into())));
        assert_eq!(parse_lookup(&line(["NA", "NA", "NA", "NA"])), None);
        assert_eq!(parse_lookup(""), None);
        assert_eq!(lookup_args("https://x").last().unwrap(), "https://x");
    }

    #[test]
    fn twitch_channels_without_a_login() {
        let line = |fields: &[&str]| fields.join(&SEP.to_string());
        let thumb = "https://static-cdn.jtvnw.net/cf_vods/d2nvs31859zcd8/466428cf322fec7a19c3_gamesdonequick_319908603351_1794678300//thumb/thumb0-320x180.jpg";
        let out = [
            line(&["v2928766902", "GDQx 2026 — Kickoff", "33229.0", "744", thumb]),
            line(&["v2", "Odd thumbnail", "NA", "NA", "NA"]),
            line(&["NA", "no id", "1", "2", "NA"]),
        ]
        .join("\n");
        let vods = parse_twitch_vods(&out);
        assert_eq!(vods.len(), 2);
        assert_eq!((vods[0].id.as_str(), vods[0].duration_secs, vods[0].views), ("2928766902", Some(33229), Some(744)));
        assert_eq!(vods[0].started_at, Some(1_794_678_300));
        assert_eq!(vods[0].url(), "https://www.twitch.tv/videos/2928766902");
        assert_eq!((vods[1].started_at, vods[1].thumbnail_url.as_str()), (None, ""));

        let live = line(&["lofigirl", "LofiGirl", "lofi hip hop radio", "1794727308", "https://x/live_user_lofigirl-0x0.jpg"]);
        let s = parse_twitch_live(&live, "LofiGirl").unwrap();
        assert_eq!((s.login.as_str(), s.name.as_str(), s.title.as_str()), ("lofigirl", "LofiGirl", "lofi hip hop radio"));
        assert_eq!((s.started_at, s.thumbnail_url.as_str()), (1_794_727_308, "https://x/live_user_lofigirl-320x180.jpg"));
        assert_eq!(s.url(), "https://www.twitch.tv/lofigirl");
        assert!(parse_twitch_live("", "x").is_none());
    }

    #[test]
    fn channel_pages_of_other_sites() {
        let line = |a: &str, b: &str| format!("{a}{SEP}{b}");
        // Seen 6 Dec 2026 for a Vimeo Staff Pick, a framatube.org video and an Odysee video.
        let vimeo = line("https://vimeo.com/channels/staffpicks", "https://vimeo.com/user223755871");
        assert_eq!(parse_channel_page(&vimeo, rss::Site::Vimeo).as_deref(), Some("https://vimeo.com/user223755871"));
        let pt = line("https://framatube.org/video-channels/interviews", "https://framatube.org/accounts/framasoft");
        assert_eq!(parse_channel_page(&pt, rss::Site::PeerTube).as_deref(), Some("https://framatube.org/video-channels/interviews"));
        let odysee = line("https://odysee.com/@Odysee:80d2590ad04e36fb1d077a9b9e3a8bba76defdf8", "NA");
        assert_eq!(parse_channel_page(&odysee, rss::Site::Odysee).as_deref(), Some("https://odysee.com/@Odysee:80d2590ad04e36fb1d077a9b9e3a8bba76defdf8"));
        assert_eq!(parse_channel_page(&line("NA", "NA"), rss::Site::Odysee), None);
        assert_eq!(channel_page_args("https://x").last().unwrap(), "https://x");
    }

    #[test]
    fn query_stays_one_argument() {
        let args = search_args("-rm rf; \"x\"", 24);
        assert_eq!(args.last().unwrap(), "ytsearch24:-rm rf; \"x\"");
    }

    #[test]
    fn reads_the_release_from_githubs_redirect() {
        assert_eq!(release_from_url("https://github.com/yt-dlp/yt-dlp/releases/tag/2026.12.06"), Some("2026.12.06"));
        assert_eq!(release_from_url("https://github.com/yt-dlp/yt-dlp/releases/tag/2026.12.06/?x=1"), Some("2026.12.06"));
        // Not redirected (GitHub changed), or a name that isn't a plain folder name.
        assert_eq!(release_from_url("https://github.com/yt-dlp/yt-dlp/releases/latest"), None);
        assert_eq!(release_from_url("https://github.com/yt-dlp/yt-dlp/releases/tag/..%5Cx"), None);
        assert_eq!(release_from_url("https://github.com/yt-dlp/yt-dlp/releases/tag/.."), None);
        assert_eq!(release_from_url("https://github.com/yt-dlp/yt-dlp/releases/tag/"), None);
        assert!(valid_release("2026.12.06") && valid_release("2026.12.06.232141") && !valid_release("a\\b") && !valid_release("a b"));
    }

    /// Live network test, downloads ~23 MB:
    /// `cargo test -p daily-wisp-core -- --ignored live_install_own --nocapture` (Windows).
    #[test]
    #[ignore]
    fn live_install_own() {
        let dir = std::env::temp_dir().join(format!("daily-wisp-ytdlp-test-{}", std::process::id()));
        set_own_dir(dir.clone());
        assert!(own_missing());
        let t = std::time::Instant::now();
        let release = install_own().unwrap();
        eprintln!("installed {release} in {:?}", t.elapsed());
        assert!(!own_missing());
        assert_eq!(find_ytdlp(), Some(dir.join(&release).join(EXE)));
        let path = path_with_ytdlp().expect("own folder first on mpv's PATH");
        assert_eq!(std::env::split_paths(&path).next(), Some(dir.join(&release)));
        // Already current: no second download.
        let t = std::time::Instant::now();
        assert_eq!(install_own().unwrap(), release);
        eprintln!("second check in {:?}", t.elapsed());
        for _ in 0..3 {
            let t = std::time::Instant::now();
            assert!(run(&["--version".into()]).unwrap().trim() == release);
            eprintln!("--version in {:?}", t.elapsed());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
