//! The Windows media session (SystemMediaTransportControls): what plays in the app shows in Windows'
//! media flyout, on the lock screen, and on a phone through Phone Link or KDE Connect, whose play, pause,
//! next and previous buttons come back here. The video player and the music player each report their
//! state; the session shows the one that plays (or the one that changed last when neither plays).
//!
//! Everything runs on the UI thread except the button event, which Windows raises on a thread of its
//! own and which hops back through `slint::invoke_from_event_loop`.
//!
//! On Linux the same hub drives an MPRIS player instead (`imp` below): the desktop's media controls, the
//! media keys and KDE Connect.

use std::cell::RefCell;
use std::rc::Rc;

use crate::MainWindow;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Video = 0,
    Music = 1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Play,
    Pause,
    Next,
    Previous,
    Stop,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NowPlaying {
    pub title: String,
    /// The channel, artist or station.
    pub artist: String,
    /// An https image for the flyout and the phone; empty for none.
    pub thumb: String,
    pub playing: bool,
    /// Next and Previous do something (songs, not videos or stations).
    pub can_skip: bool,
}

type Handler = Rc<dyn Fn(Button)>;

#[derive(Default)]
struct Hub {
    session: Option<imp::Session>,
    slots: [Option<NowPlaying>; 2],
    handlers: [Option<Handler>; 2],
    active: Option<Source>,
    /// What the session shows now, so an unchanged title is not sent again.
    shown: Option<(Source, NowPlaying)>,
}

thread_local! {
    static HUB: RefCell<Hub> = RefCell::default();
}

/// Connects to Windows once the app window exists (call after the event loop starts).
pub fn install(ui: &MainWindow) {
    let Some(session) = imp::Session::new(ui, |b| {
        let _ = slint::invoke_from_event_loop(move || press(b));
    }) else {
        return;
    };
    HUB.with_borrow_mut(|h| {
        h.session = Some(session);
        h.shown = None;
        render(h);
    });
}

/// What a source does with the session's buttons.
pub fn on_button(source: Source, f: impl Fn(Button) + 'static) {
    HUB.with_borrow_mut(|h| h.handlers[source as usize] = Some(Rc::new(f)));
}

/// A source's state: `None` when it has nothing loaded.
pub fn update(source: Source, now: Option<NowPlaying>) {
    HUB.with_borrow_mut(|h| {
        let other = match source {
            Source::Video => Source::Music,
            Source::Music => Source::Video,
        };
        let playing = now.as_ref().is_some_and(|n| n.playing);
        let gone = now.is_none();
        h.slots[source as usize] = now;
        if playing || (h.active.is_none() && !gone) {
            h.active = Some(source);
        } else if gone && h.active == Some(source) {
            h.active = h.slots[other as usize].is_some().then_some(other);
        }
        render(h);
    });
}

fn render(h: &mut Hub) {
    let want = h.active.and_then(|s| h.slots[s as usize].clone().map(|n| (s, n)));
    if want == h.shown {
        return;
    }
    let Some(session) = &h.session else { return };
    let display_changed = match (&want, &h.shown) {
        (Some((s, n)), Some((was_s, was))) => s != was_s || n.title != was.title || n.artist != was.artist || n.thumb != was.thumb,
        _ => true,
    };
    session.show(want.as_ref().map(|(s, n)| (*s, n)), display_changed);
    h.shown = want;
}

/// A session button: the shown source handles it. Called outside the borrow, since handlers update.
fn press(b: Button) {
    let handler = HUB.with_borrow(|h| h.active.and_then(|s| h.handlers[s as usize].clone()));
    if let Some(f) = handler {
        f(b);
    }
}

/// The YouTube thumbnail of a watch link, for the session; empty for anything else.
pub fn youtube_thumb(url: &str) -> String {
    let id = url
        .split_once("v=")
        .map(|(_, rest)| rest)
        .or_else(|| url.split_once("youtu.be/").map(|(_, rest)| rest))
        .map(|rest| rest.split(['&', '?', '#']).next().unwrap_or(""))
        .unwrap_or("");
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return String::new();
    }
    format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg")
}

#[cfg(windows)]
mod imp {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use slint::ComponentHandle;
    use windows::core::{factory, Ref, HSTRING};
    use windows::Foundation::{TypedEventHandler, Uri};
    use windows::Media::{
        MediaPlaybackStatus, MediaPlaybackType, SystemMediaTransportControls, SystemMediaTransportControlsButton,
        SystemMediaTransportControlsButtonPressedEventArgs,
    };
    use windows::Storage::Streams::RandomAccessStreamReference;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::WinRT::ISystemMediaTransportControlsInterop;

    use super::{Button, NowPlaying, Source};
    use crate::MainWindow;

    pub struct Session {
        smtc: SystemMediaTransportControls,
    }

    impl Session {
        pub fn new(ui: &MainWindow, on: impl Fn(Button) + Send + 'static) -> Option<Self> {
            let handle = ui.window().window_handle();
            let RawWindowHandle::Win32(h) = handle.window_handle().ok()?.as_raw() else { return None };
            let hwnd = HWND(h.hwnd.get() as *mut core::ffi::c_void);
            match Self::open(hwnd, on) {
                Ok(s) => Some(s),
                Err(e) => {
                    eprintln!("media session: {e}");
                    None
                }
            }
        }

        fn open(hwnd: HWND, on: impl Fn(Button) + Send + 'static) -> windows::core::Result<Self> {
            let interop = factory::<SystemMediaTransportControls, ISystemMediaTransportControlsInterop>()?;
            // SAFETY: the app's own top-level window, alive for the app's lifetime.
            let smtc: SystemMediaTransportControls = unsafe { interop.GetForWindow(hwnd) }?;
            smtc.SetIsEnabled(false)?;
            smtc.SetIsPlayEnabled(true)?;
            smtc.SetIsPauseEnabled(true)?;
            smtc.SetIsStopEnabled(true)?;
            smtc.ButtonPressed(&TypedEventHandler::new(
                move |_: Ref<SystemMediaTransportControls>, args: Ref<SystemMediaTransportControlsButtonPressedEventArgs>| {
                    let b = match args.ok()?.Button()? {
                        SystemMediaTransportControlsButton::Play => Button::Play,
                        SystemMediaTransportControlsButton::Pause => Button::Pause,
                        SystemMediaTransportControlsButton::Next => Button::Next,
                        SystemMediaTransportControlsButton::Previous => Button::Previous,
                        SystemMediaTransportControlsButton::Stop => Button::Stop,
                        _ => return Ok(()),
                    };
                    on(b);
                    Ok(())
                },
            ))?;
            Ok(Session { smtc })
        }

        pub fn show(&self, now: Option<(Source, &NowPlaying)>, display_changed: bool) {
            if let Err(e) = self.try_show(now, display_changed) {
                eprintln!("media session: {e}");
            }
        }

        fn try_show(&self, now: Option<(Source, &NowPlaying)>, display_changed: bool) -> windows::core::Result<()> {
            let Some((source, n)) = now else {
                self.smtc.SetPlaybackStatus(MediaPlaybackStatus::Closed)?;
                self.smtc.DisplayUpdater()?.ClearAll()?;
                return self.smtc.SetIsEnabled(false);
            };
            self.smtc.SetIsEnabled(true)?;
            if display_changed {
                let d = self.smtc.DisplayUpdater()?;
                d.ClearAll()?;
                match source {
                    Source::Music => {
                        d.SetType(MediaPlaybackType::Music)?;
                        let m = d.MusicProperties()?;
                        m.SetTitle(&HSTRING::from(n.title.as_str()))?;
                        m.SetArtist(&HSTRING::from(n.artist.as_str()))?;
                    }
                    Source::Video => {
                        d.SetType(MediaPlaybackType::Video)?;
                        let v = d.VideoProperties()?;
                        v.SetTitle(&HSTRING::from(n.title.as_str()))?;
                        v.SetSubtitle(&HSTRING::from(n.artist.as_str()))?;
                    }
                }
                if n.thumb.starts_with("https://") {
                    if let Ok(uri) = Uri::CreateUri(&HSTRING::from(n.thumb.as_str())) {
                        d.SetThumbnail(&RandomAccessStreamReference::CreateFromUri(&uri)?)?;
                    }
                }
                d.Update()?;
            }
            self.smtc.SetIsNextEnabled(n.can_skip)?;
            self.smtc.SetIsPreviousEnabled(n.can_skip)?;
            self.smtc.SetPlaybackStatus(if n.playing { MediaPlaybackStatus::Playing } else { MediaPlaybackStatus::Paused })
        }
    }
}

/// Linux: MPRIS over the session bus, which GNOME's and KDE's media controls, the media keys and KDE Connect
/// read. The player lives on a thread of its own (mpris-server's player is not Send) with a small local
/// executor; `show` sends it what to show, and its buttons come back through `on`, like Windows' events.
#[cfg(target_os = "linux")]
mod imp {
    use std::rc::Rc;

    use mpris_server::{Metadata, PlaybackStatus, Player, TrackId};
    use slint::ComponentHandle;

    use super::{Button, NowPlaying, Source};
    use crate::{MainWindow, Modules};

    /// What to show, and whether the title, artist or picture changed (else only the state is sent).
    type Update = (Option<NowPlaying>, bool);

    pub struct Session {
        tx: async_channel::Sender<Update>,
    }

    impl Session {
        pub fn new(ui: &MainWindow, on: impl Fn(Button) + Send + 'static) -> Option<Self> {
            // The menu entry the desktop shows the app's name and icon from (crates/app/linux).
            let entry = if ui.global::<Modules>().get_media_only() { "daily-wisp-media" } else { "daily-wisp" };
            let (tx, rx) = async_channel::unbounded::<Update>();
            std::thread::Builder::new()
                .name("mpris".into())
                .spawn(move || futures_lite::future::block_on(serve(entry, Rc::new(on), rx)))
                .ok()?;
            Some(Session { tx })
        }

        pub fn show(&self, now: Option<(Source, &NowPlaying)>, display_changed: bool) {
            let _ = self.tx.try_send((now.map(|(_, n)| n.clone()), display_changed));
        }
    }

    async fn serve(entry: &'static str, on: Rc<dyn Fn(Button)>, rx: async_channel::Receiver<Update>) {
        // One name per process (the spec's `.instance<pid>`), so both editions can run at once.
        let name = format!("daily_wisp.instance{}", std::process::id());
        let player = match Player::builder(&name)
            .identity(if entry == "daily-wisp" { "Daily Wisp" } else { "Daily Wisp Media" })
            .desktop_entry(entry)
            .can_play(true)
            .can_pause(true)
            .can_control(true)
            .build()
            .await
        {
            Ok(player) => player,
            Err(e) => {
                eprintln!("media controls (MPRIS): {e}");
                return;
            }
        };
        let press = |b: Button| {
            let on = on.clone();
            move |_: &Player| on(b)
        };
        player.connect_play(press(Button::Play));
        player.connect_pause(press(Button::Pause));
        player.connect_stop(press(Button::Stop));
        player.connect_next(press(Button::Next));
        player.connect_previous(press(Button::Previous));
        player.connect_play_pause({
            let on = on.clone();
            move |p: &Player| on(if p.playback_status() == PlaybackStatus::Playing { Button::Pause } else { Button::Play })
        });
        let updates = async {
            let mut track = 0u64;
            while let Ok((now, display_changed)) = rx.recv().await {
                apply(&player, now, display_changed, &mut track).await;
            }
        };
        futures_lite::future::or(player.run(), updates).await;
    }

    async fn apply(player: &Player, now: Option<NowPlaying>, display_changed: bool, track: &mut u64) {
        let Some(now) = now else {
            let _ = player.set_playback_status(PlaybackStatus::Stopped).await;
            let _ = player.set_metadata(Metadata::new()).await;
            let _ = player.set_can_go_next(false).await;
            let _ = player.set_can_go_previous(false).await;
            return;
        };
        if display_changed {
            *track += 1;
            let mut m = Metadata::builder().title(now.title.clone()).artist([now.artist.clone()]);
            if let Ok(id) = TrackId::try_from(format!("/org/dailywisp/track/{track}")) {
                m = m.trackid(id);
            }
            if !now.thumb.is_empty() {
                m = m.art_url(now.thumb.clone());
            }
            let _ = player.set_metadata(m.build()).await;
        }
        let status = if now.playing { PlaybackStatus::Playing } else { PlaybackStatus::Paused };
        let _ = player.set_playback_status(status).await;
        let _ = player.set_can_go_next(now.can_skip).await;
        let _ = player.set_can_go_previous(now.can_skip).await;
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod imp {
    use super::{Button, NowPlaying, Source};
    use crate::MainWindow;

    pub struct Session;

    impl Session {
        pub fn new(_ui: &MainWindow, _on: impl Fn(Button) + Send + 'static) -> Option<Self> {
            None
        }
        pub fn show(&self, _now: Option<(Source, &NowPlaying)>, _display_changed: bool) {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn youtube_thumbnails() {
        assert_eq!(youtube_thumb("https://www.youtube.com/watch?v=aqz-KE-bpKQ&t=3"), "https://i.ytimg.com/vi/aqz-KE-bpKQ/hqdefault.jpg");
        assert_eq!(youtube_thumb("https://youtu.be/aqz-KE-bpKQ"), "https://i.ytimg.com/vi/aqz-KE-bpKQ/hqdefault.jpg");
        assert_eq!(youtube_thumb("https://www.twitch.tv/shroud"), "");
    }

    #[test]
    fn the_playing_source_is_shown_and_the_other_takes_over_when_it_closes() {
        let n = |playing| Some(NowPlaying { title: "x".into(), playing, ..Default::default() });
        update(Source::Music, n(true));
        assert_eq!(HUB.with_borrow(|h| h.active), Some(Source::Music));
        // A video starts (music pauses itself): the video is shown.
        update(Source::Music, n(false));
        update(Source::Video, n(true));
        assert_eq!(HUB.with_borrow(|h| h.active), Some(Source::Video));
        // The video closes: back to the paused song.
        update(Source::Video, None);
        assert_eq!(HUB.with_borrow(|h| h.active), Some(Source::Music));
        update(Source::Music, None);
        assert_eq!(HUB.with_borrow(|h| h.active), None);
    }
}
