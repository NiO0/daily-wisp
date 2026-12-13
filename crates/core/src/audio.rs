//! A second, windowless mpv for music: audio only, its own process, so a song keeps playing while the
//! video player opens, closes or restarts (handover 21, Music module).
//!
//! Same IPC as `player` (two connections, one thread each): the command thread resolves YouTube links
//! itself (`Resolver`, audio-only streams, no googlevideo throttling) and runs commands in order; the
//! event thread turns mpv's property changes into `AudioEvent`s. Only the newest `play` counts
//! (`Tickets`), so skipping fast through a queue never plays a song that was skipped.
//!
//! Cost: mpv idles at a few MB with no window and no video decoding. Position updates reach the app
//! once per whole second, not once per audio frame.

use std::io::{self, BufRead, BufReader};
use std::path::Path;

use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc};

use serde_json::{json, Value};

use crate::player::{self, Quality, Resolver, Tickets};

#[derive(Debug, Clone, PartialEq)]
pub enum AudioEvent {
    /// The file asked for last started (also after a seek, once audio flows again).
    Playing,
    /// Whole seconds into the file.
    Position(u32),
    /// The file's length in seconds; None for a live stream (radio).
    Duration(Option<f64>),
    Paused(bool),
    /// Waiting for the network (radio stalls, slow start).
    Buffering(bool),
    /// What a radio station says is on now (ICY title), empty when it says nothing.
    StreamTitle(String),
    /// The file played to its end: time for the next one.
    Ended,
    /// The file could not be played, with mpv's reason.
    Failed(String),
    /// mpv is gone (crashed or killed).
    Exited,
}

/// mpv's command line for audio: idle, no window, no video track, no user config (a user's mpv.conf
/// could open windows or change keys), yt-dlp for links the app could not resolve.
pub fn audio_args(ipc: &str, volume: u32) -> Vec<String> {
    vec![
        "--no-terminal".into(),
        "--config=no".into(),
        format!("--input-ipc-server={ipc}"),
        "--idle=yes".into(),
        // `end-file` with reason `eof` at the end of each song, which moves the queue on.
        "--keep-open=no".into(),
        "--force-window=no".into(),
        "--video=no".into(),
        "--audio-display=no".into(),
        "--ytdl-format=bestaudio/best".into(),
        player::ytdl_hook_arg(&[player::GOOGLEVIDEO]),
        // Songs are small; a radio stream only needs a little read-ahead.
        "--demuxer-max-bytes=32MiB".into(),
        "--demuxer-max-back-bytes=16MiB".into(),
        format!("--volume={}", volume.min(100)),
        // Its name in the Windows volume mixer.
        "--audio-client-name=Daily Wisp music".into(),
    ]
    .into_iter()
    .chain(player::include_arg())
    .collect()
}

/// Properties the event thread watches, by observe id.
const WATCH: [(u64, &str); 6] = [
    (1, "pause"),
    (2, "playback-time"),
    (3, "duration"),
    (4, "paused-for-cache"),
    (5, "metadata/by-key/icy-title"),
    (6, "seeking"),
];

/// Turns one mpv message into an event. `last_sec` keeps the last whole second sent, so position
/// updates are passed on once per second.
fn event(v: &Value, last_sec: &mut Option<u32>, last_len: &mut Option<u32>) -> Option<AudioEvent> {
    match v["event"].as_str()? {
        "playback-restart" => Some(AudioEvent::Playing),
        "end-file" => match v["reason"].as_str() {
            Some("eof") => Some(AudioEvent::Ended),
            Some("error") => Some(AudioEvent::Failed(v["file_error"].as_str().unwrap_or("unknown error").to_string())),
            _ => None,
        },
        "property-change" => {
            let data = &v["data"];
            match v["name"].as_str()? {
                "pause" => data.as_bool().map(AudioEvent::Paused),
                "paused-for-cache" => data.as_bool().map(AudioEvent::Buffering),
                // A live stream's duration grows as it buffers: passed on once per whole second too.
                "duration" => {
                    let d = data.as_f64().filter(|d| *d > 0.0);
                    let whole = d.map(|d| d as u32);
                    (whole != *last_len || d.is_none()).then(|| {
                        *last_len = whole;
                        AudioEvent::Duration(d)
                    })
                }
                "metadata/by-key/icy-title" => Some(AudioEvent::StreamTitle(unescape(data.as_str().unwrap_or("").trim()))),
                "playback-time" => {
                    let sec = data.as_f64()?.max(0.0) as u32;
                    (*last_sec != Some(sec)).then(|| {
                        *last_sec = Some(sec);
                        AudioEvent::Position(sec)
                    })
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// Stations often send their ICY titles HTML-escaped (`&#8212;`, `&amp;`).
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let end = rest.find(';').filter(|&e| e <= 10);
        let ch = end.and_then(|e| match &rest[1..e] {
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "lt" => Some('<'),
            "gt" => Some('>'),
            n => {
                let n = n.strip_prefix('#')?;
                let code = match n.strip_prefix(['x', 'X']) {
                    Some(h) => u32::from_str_radix(h, 16).ok()?,
                    None => n.parse().ok()?,
                };
                char::from_u32(code)
            }
        });
        match (ch, end) {
            (Some(c), Some(e)) => {
                out.push(c);
                rest = &rest[e + 1..];
            }
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

enum Cmd {
    Run(Vec<Value>),
    Load { ticket: u64, url: String, title: String },
}

/// A running audio mpv. Dropping it kills the process.
pub struct Audio {
    engine: player::Engine,
    #[cfg(unix)]
    ipc: String,
    cmds: mpsc::Sender<Cmd>,
    tickets: Arc<Tickets>,
}

impl Audio {
    /// Starts mpv idle. `on_event` runs on a background thread for as long as mpv lives, and gets
    /// `Exited` last.
    pub fn start(mpv: &Path, volume: u32, mut on_event: impl FnMut(AudioEvent) + Send + 'static) -> io::Result<Audio> {
        let ipc = player::ipc_path();
        // mpv.exe, or the app's own libmpv (started on the event thread, like the video player's).
        let (engine, pending) = player::Engine::launch(mpv, audio_args(&ipc, volume))?;
        // As in `player::Mpv`: no command before the event thread listens.
        let (ready, events_ready) = mpsc::channel::<()>();
        let tickets = Arc::new(Tickets::default());
        let (path, t) = (ipc.clone(), tickets.clone());
        std::thread::Builder::new().name("audio-events".into()).spawn(move || {
            if let Some(pending) = pending {
                if let Err(e) = pending.start() {
                    on_event(AudioEvent::Failed(format!("Couldn’t start mpv: {e}")));
                    on_event(AudioEvent::Exited);
                    return;
                }
            }
            if let Err(e) = Self::read_events(&path, &t, &mut on_event, ready) {
                on_event(AudioEvent::Failed(format!("Lost contact with mpv: {e}")));
            }
            on_event(AudioEvent::Exited);
        })?;
        let (cmds, rx) = mpsc::channel();
        let (path, t) = (ipc.clone(), tickets.clone());
        std::thread::Builder::new().name("audio-commands".into()).spawn(move || {
            let _ = Self::run_commands(&path, &t, rx, events_ready);
        })?;
        Ok(Audio {
            engine,
            #[cfg(unix)]
            ipc,
            cmds,
            tickets,
        })
    }

    fn run_commands(ipc: &str, tickets: &Tickets, rx: mpsc::Receiver<Cmd>, events_ready: player::EventsReady) -> io::Result<()> {
        if events_ready.recv().is_err() {
            return Ok(());
        }
        let mut conn = player::connect_waiting(ipc)?;
        let mut reader = BufReader::new(conn.try_clone()?);
        player::send(&mut conn, json!({ "command": ["disable_event", "all"] }))?;
        let mut resolver = Resolver::default();
        for cmd in rx {
            match cmd {
                Cmd::Run(list) => {
                    for c in list {
                        player::request(&mut conn, &mut reader, c)?;
                    }
                }
                Cmd::Load { ticket, url, title } => {
                    let stale = || !tickets.wanted(ticket);
                    if stale() {
                        continue;
                    }
                    let mut p = resolver.playable(&url, Quality::Audio, &stale);
                    if stale() {
                        continue;
                    }
                    if !crate::youtube_play::is_video(&url) {
                        // Radio: ride out short drops instead of ending the stream.
                        p.options.push(player::opt("stream-lavf-o", "reconnect=1,reconnect_streamed=1,reconnect_delay_max=5"));
                    }
                    if !title.is_empty() {
                        p.options.retain(|o| !o.starts_with("force-media-title="));
                        p.options.push(player::opt("force-media-title", &title));
                    }
                    tickets.sent.store(ticket, Ordering::SeqCst);
                    for c in [json!(["set_property", "pause", false]), json!(["loadfile", p.file, "replace", -1, p.options.join(",")])] {
                        player::request(&mut conn, &mut reader, c)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn read_events(
        ipc: &str,
        tickets: &Tickets,
        on_event: &mut impl FnMut(AudioEvent),
        ready: mpsc::Sender<()>,
    ) -> io::Result<()> {
        let mut conn = player::connect_waiting(ipc)?;
        for (id, name) in WATCH {
            player::send(&mut conn, json!({ "command": ["observe_property", id, name] }))?;
        }
        let _ = ready.send(());
        let (mut last_sec, mut last_len) = (None, None);
        let mut file = 0;
        for line in BufReader::new(conn).lines() {
            let Ok(v) = serde_json::from_str::<Value>(&line?) else { continue };
            if v["event"] == "start-file" {
                file = tickets.sent.load(Ordering::SeqCst);
                (last_sec, last_len) = (None, None);
            }
            match event(&v, &mut last_sec, &mut last_len) {
                // A song the app moved on from (skipped while it loaded, or stopped).
                Some(AudioEvent::Playing | AudioEvent::Ended | AudioEvent::Failed(_)) if !tickets.wanted(file) => {}
                Some(e) => on_event(e),
                None => {}
            }
        }
        Ok(())
    }

    fn run(&self, commands: Vec<Value>) {
        let _ = self.cmds.send(Cmd::Run(commands));
    }

    /// Plays `url` (a YouTube link or a radio stream) from the start, replacing what plays. `title` is
    /// what mpv calls it (the volume mixer, logs).
    pub fn play(&self, url: &str, title: &str) {
        let ticket = self.tickets.next();
        let _ = self.cmds.send(Cmd::Load { ticket, url: url.into(), title: title.into() });
    }

    pub fn set_paused(&self, paused: bool) {
        self.run(vec![json!(["set_property", "pause", paused])]);
    }

    /// Seconds from the start of the song.
    pub fn seek(&self, secs: f64) {
        self.run(vec![json!(["seek", secs.max(0.0), "absolute"])]);
    }

    /// 0-100.
    pub fn set_volume(&self, volume: u32) {
        self.run(vec![json!(["set_property", "volume", volume.min(100)])]);
    }

    /// Stops and idles. Drops any song still resolving.
    pub fn stop(&self) {
        self.tickets.next();
        self.run(vec![json!(["stop"])]);
    }

    #[cfg(windows)]
    pub fn process_handle(&self) -> Option<std::os::windows::io::RawHandle> {
        self.engine.process_handle()
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        self.engine.end();
        #[cfg(unix)]
        let _ = std::fs::remove_file(&self.ipc);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(s: &str, last: &mut Option<u32>) -> Option<AudioEvent> {
        event(&serde_json::from_str(s).unwrap(), last, &mut None)
    }

    #[test]
    fn icy_titles_unescaped() {
        assert_eq!(unescape("Crying Blue Steel &#8212; MIDNIGHT &amp; LUCILLE"), "Crying Blue Steel \u{2014} MIDNIGHT & LUCILLE");
        assert_eq!(unescape("R&B &#x27;n&#39; Soul & more"), "R&B 'n' Soul & more");
    }

    #[test]
    fn args_have_no_window_or_video() {
        let a = audio_args(r"\\.\pipe\x", 140);
        assert!(a.contains(&"--video=no".to_string()));
        assert!(a.contains(&"--force-window=no".to_string()));
        assert!(a.contains(&"--volume=100".to_string()));
        assert!(!a.iter().any(|x| x.starts_with("--wid")));
    }

    #[test]
    fn position_once_per_second() {
        let mut last = None;
        let t = |x: f64| format!(r#"{{"event":"property-change","name":"playback-time","data":{x}}}"#);
        assert_eq!(ev(&t(0.2), &mut last), Some(AudioEvent::Position(0)));
        assert_eq!(ev(&t(0.7), &mut last), None);
        assert_eq!(ev(&t(1.01), &mut last), Some(AudioEvent::Position(1)));
        assert_eq!(ev(r#"{"event":"property-change","name":"playback-time"}"#, &mut last), None);
    }

    #[test]
    fn ends_pauses_and_stream_titles() {
        let mut last = None;
        assert_eq!(ev(r#"{"event":"end-file","reason":"eof"}"#, &mut last), Some(AudioEvent::Ended));
        assert_eq!(ev(r#"{"event":"end-file","reason":"stop"}"#, &mut last), None);
        assert_eq!(
            ev(r#"{"event":"end-file","reason":"error","file_error":"no audio"}"#, &mut last),
            Some(AudioEvent::Failed("no audio".into()))
        );
        assert_eq!(ev(r#"{"event":"property-change","name":"pause","data":true}"#, &mut last), Some(AudioEvent::Paused(true)));
        assert_eq!(ev(r#"{"event":"property-change","name":"duration"}"#, &mut last), Some(AudioEvent::Duration(None)));
        assert_eq!(
            ev(r#"{"event":"property-change","name":"metadata/by-key/icy-title","data":" Nujabes - Aruarian Dance "}"#, &mut last),
            Some(AudioEvent::StreamTitle("Nujabes - Aruarian Dance".into()))
        );
    }
}
