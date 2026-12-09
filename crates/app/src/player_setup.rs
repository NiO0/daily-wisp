//! Whether the video tools are installed, and installing them (ui/player_setup.slint), for Settings and
//! the setup wizard: mpv plays the videos, yt-dlp finds YouTube's streams.
//!
//! mpv is found by `find_mpv`: the path saved with "Locate…", then PATH, then the usual install folders.
//! yt-dlp by `find_ytdlp`: the app's own copy, then PATH, then winget's folders. "Install" sets up
//! whichever is missing: mpv with winget (`shinchiro.mpv`, installs to `Program Files\MPV Player`, which
//! `find_mpv` looks in; its installer asks Windows for permission), yt-dlp by downloading its folder build
//! into the app's own folder (`ytdlp::install_own`, no permission needed; winget's `yt-dlp.yt-dlp` if that
//! fails). Both are found without a restart. While one is missing, a light timer looks again every few
//! seconds, so an install made some other way shows up by itself.
//!
//! Outside Windows (Linux) there is no winget, and installing mpv needs root: Install downloads yt-dlp's
//! folder build first, then says which package manager command installs mpv (`mpv_command`).

use std::rc::Rc;
use std::time::Duration;

use daily_wisp_core::player::find_mpv;
use daily_wisp_core::ytdlp::find_ytdlp;
use daily_wisp_core::Store;
use slint::{ComponentHandle, Timer, TimerMode};

use crate::player_view::MPV_PATH_KEY;
use crate::{MainWindow, PlayerSetup};

const FOUND: i32 = 0;
const MISSING: i32 = 1;
const INSTALLING: i32 = 2;
const FAILED: i32 = 3;

/// (winget id, name), in install order.
const MPV: (&str, &str) = ("shinchiro.mpv", "mpv");
const YTDLP: (&str, &str) = ("yt-dlp.yt-dlp", "yt-dlp");
const RECHECK: Duration = Duration::from_secs(3);

/// The line under the title while something is missing.
#[cfg(windows)]
fn missing_text(mpv: bool, ytdlp: bool) -> String {
    match (mpv, ytdlp) {
        (false, false) => "Not installed. Videos play in mpv, a free player, and YouTube needs yt-dlp. Install sets up both.",
        (false, true) => "mpv isn’t installed. YouTube and Twitch videos play in mpv, a free player.",
        _ => "yt-dlp isn’t installed. YouTube videos and music need it to find their streams.",
    }
    .into()
}

/// The line under the title while something is missing. mpv comes from the system's package manager
/// (installing it needs root); Install downloads yt-dlp into the app's own folder.
#[cfg(not(windows))]
fn missing_text(mpv: bool, ytdlp: bool) -> String {
    match (mpv, ytdlp) {
        (false, false) => format!("Not installed. Videos play in mpv, a free player: install it with {}. Install downloads yt-dlp, which YouTube needs.", mpv_command()),
        (false, true) => format!("mpv isn’t installed. YouTube and Twitch videos play in mpv, a free player: install it with {}.", mpv_command()),
        _ => "yt-dlp isn’t installed. YouTube videos and music need it to find their streams.".into(),
    }
}

/// How to install mpv here, for the messages: the package manager's command, by the first one on PATH.
#[cfg(not(windows))]
fn mpv_command() -> &'static str {
    let on_path = |p: &str| std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(|d| d.join(p).is_file()));
    [
        ("apt", "sudo apt install mpv"),
        ("dnf", "sudo dnf install mpv (from RPM Fusion)"),
        ("pacman", "sudo pacman -S mpv"),
        ("zypper", "sudo zypper install mpv"),
        ("brew", "brew install mpv"),
    ]
    .into_iter()
    .find(|(tool, _)| on_path(tool))
    .map_or("your system’s package manager", |(_, command)| command)
}

/// Installs mpv with winget.
#[cfg(windows)]
fn install_mpv() -> Result<(), String> {
    run_winget(MPV)
}

/// mpv needs root to install here, so the error says how to do it.
#[cfg(not(windows))]
fn install_mpv() -> Result<(), String> {
    Err(format!("Install mpv with {}, then come back here: the app finds it by itself.", mpv_command()))
}

/// Looks for mpv and yt-dlp and shows the result. An install in progress, or its error, stays shown
/// while something is still missing.
fn check(ui: &MainWindow, store: &Store) -> bool {
    let g = ui.global::<PlayerSetup>();
    let configured = store.setting(MPV_PATH_KEY).ok().flatten();
    let mpv = find_mpv(configured.as_deref());
    let ytdlp = find_ytdlp();
    g.set_need_mpv(mpv.is_none());
    match (mpv, ytdlp.is_some()) {
        (Some(path), true) => {
            g.set_state(FOUND);
            g.set_path(path.display().to_string().into());
            true
        }
        (mpv, ytdlp) => {
            if matches!(g.get_state(), FOUND | MISSING) {
                g.set_state(MISSING);
                g.set_message(missing_text(mpv.is_some(), ytdlp).as_str().into());
            }
            false
        }
    }
}

/// Runs winget for one package and waits for it: Ok, or the reason it failed.
#[cfg(windows)]
fn run_winget((id, name): (&str, &str)) -> Result<(), String> {
    let mut cmd = std::process::Command::new("winget");
    cmd.args([
        "install",
        "--id",
        id,
        "--exact",
        "--silent",
        "--accept-package-agreements",
        "--accept-source-agreements",
        "--disable-interactivity",
    ]);
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = match cmd.output() {
        Ok(out) => out,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!("winget isn’t available on this PC. Install {name} yourself (mpv.io, github.com/yt-dlp/yt-dlp)."))
        }
        Err(e) => return Err(format!("Couldn’t start winget: {e}")),
    };
    if out.status.success() {
        return Ok(());
    }
    Err(format!("Installing {name} stopped (code {:#x}). {}", out.status.code().unwrap_or(-1) as u32, last_line(&out.stdout)))
}

/// yt-dlp's folder build from GitHub into the app's own folder: it starts seconds faster than winget's
/// single-file build. winget's when the download fails (Windows); elsewhere the error says what to do.
fn install_ytdlp() -> Result<(), String> {
    match daily_wisp_core::ytdlp::install_own() {
        Ok(_) => Ok(()),
        #[cfg(windows)]
        Err(e) => {
            eprintln!("Couldn't download yt-dlp, trying winget: {e}");
            run_winget(YTDLP)
        }
        #[cfg(not(windows))]
        Err(e) => Err(format!("Couldn’t download yt-dlp ({e}). Install it with “pipx install yt-dlp”, then come back here.")),
    }
}

/// The last line of winget's output that says something (it redraws progress bars with `\r`).
#[cfg(any(windows, test))]
fn last_line(out: &[u8]) -> String {
    String::from_utf8_lossy(out)
        .split(['\r', '\n'])
        .map(str::trim)
        .rfind(|l| l.chars().any(char::is_alphabetic))
        .unwrap_or_default()
        .to_string()
}

/// Wires the PlayerSetup global. Keep the returned timer alive for the app's lifetime.
pub fn install(ui: &MainWindow, store: Rc<Store>) -> Timer {
    check(ui, &store);
    let g = ui.global::<PlayerSetup>();
    g.on_install({
        let (weak, store) = (ui.as_weak(), store.clone());
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let g = ui.global::<PlayerSetup>();
            if g.get_state() == INSTALLING {
                return;
            }
            // Only what is missing, mpv first.
            let configured = store.setting(MPV_PATH_KEY).ok().flatten();
            let mut wanted = Vec::new();
            if find_mpv(configured.as_deref()).is_none() {
                wanted.push(MPV);
            }
            if find_ytdlp().is_none() {
                wanted.push(YTDLP);
            }
            #[cfg(windows)]
            let message = match (wanted.contains(&MPV), wanted.contains(&YTDLP)) {
                (true, true) => "Installing mpv with winget, then downloading yt-dlp… Windows may ask for permission.",
                (true, false) => "Installing mpv with winget… Windows may ask for permission.",
                _ => "Downloading yt-dlp…",
            };
            // Without winget, mpv can't be installed from here: yt-dlp goes first, then mpv's step says how.
            #[cfg(not(windows))]
            let message = {
                wanted.reverse();
                if wanted.contains(&YTDLP) { "Downloading yt-dlp…" } else { "mpv comes from your package manager…" }
            };
            g.set_state(INSTALLING);
            g.set_message(message.into());
            let weak = weak.clone();
            std::thread::spawn(move || {
                // Stops at the first failure: its reason is the one to show.
                let install = |tool: (&'static str, &'static str)| if tool == YTDLP { install_ytdlp() } else { install_mpv() };
                let (ok, message) = match wanted.into_iter().try_for_each(install) {
                    Ok(()) => (true, String::new()),
                    Err(e) => (false, e),
                };
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.global::<PlayerSetup>().invoke_install_done(ok, message.into());
                    }
                });
            });
        }
    });
    g.on_install_done({
        let (weak, store) = (ui.as_weak(), store.clone());
        move |ok, message| {
            let Some(ui) = weak.upgrade() else { return };
            let g = ui.global::<PlayerSetup>();
            g.set_state(MISSING);
            if !check(&ui, &store) {
                let text = if !ok {
                    message.to_string()
                } else if g.get_need_mpv() {
                    "winget finished, but mpv.exe wasn’t found. Use Locate… to point to it.".into()
                } else {
                    "yt-dlp was installed, but the app can’t find it. Restarting the app may help.".into()
                };
                g.set_state(FAILED);
                g.set_message(text.into());
            }
        }
    });
    g.on_locate({
        let weak = ui.as_weak();
        move || {
            let weak = weak.clone();
            // The dialog blocks its thread until closed; the choice is saved back on the UI thread.
            std::thread::spawn(move || {
                // The program has no extension outside Windows, so no filter there.
                #[cfg(windows)]
                let dialog = rfd::FileDialog::new().set_title("Find mpv.exe").add_filter("mpv", &["exe"]);
                #[cfg(not(windows))]
                let dialog = rfd::FileDialog::new().set_title("Find mpv");
                let Some(path) = dialog.pick_file() else {
                    return;
                };
                let path = path.to_string_lossy().into_owned();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.global::<PlayerSetup>().invoke_located(path.into());
                    }
                });
            });
        }
    });
    g.on_located({
        let (weak, store) = (ui.as_weak(), store.clone());
        move |path| {
            let Some(ui) = weak.upgrade() else { return };
            if store.set_setting(MPV_PATH_KEY, &path).is_ok() {
                check(&ui, &store);
            }
        }
    });
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, RECHECK, {
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            if !matches!(ui.global::<PlayerSetup>().get_state(), FOUND | INSTALLING) {
                check(&ui, &store);
            }
        }
    });
    timer
}

#[cfg(test)]
mod tests {
    #[test]
    fn last_line_skips_progress_bars() {
        let out = b"Found mpv [shinchiro.mpv]\r\n  \xe2\x96\x88\xe2\x96\x88  1.2 MB / 30 MB\r  \xe2\x96\x88\xe2\x96\x88\xe2\x96\x88\r\nInstaller failed with exit code: 2\r\n   \r\n";
        assert_eq!(super::last_line(out), "Installer failed with exit code: 2");
        assert_eq!(super::last_line(b""), "");
    }
}
