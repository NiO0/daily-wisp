//! mpv inside the app's own process, through libmpv (`libmpv-2.dll`, shipped next to the exe), in place of
//! a child mpv.exe: for both the video player (`player::Mpv`) and the music player (`audio::Audio`).
//!
//! The core gets the same options mpv.exe got on its command line, and its JSON IPC server is turned on,
//! so the players' event and command threads talk to it over the same named pipe as to mpv.exe. The only
//! differences are how mpv starts and how it ends.
//!
//! The DLL is loaded at run time, so a build without it still runs and falls back to mpv.exe (the "lite"
//! releases):
//! - an exe whose name ends in `-lite` always uses mpv.exe;
//! - `DAILY_WISP_MPV=process` always uses mpv.exe;
//! - `DAILY_WISP_LIBMPV=<path to libmpv-2.dll>` picks a DLL;
//! - otherwise `libmpv-2.dll` next to the app's exe is used when it is there.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

/// The DLL to use, or None for mpv.exe.
pub fn find() -> Option<PathBuf> {
    if std::env::var("DAILY_WISP_MPV").is_ok_and(|v| v.eq_ignore_ascii_case("process")) {
        return None;
    }
    // A lite build plays with mpv.exe even when a full build's DLL sits in the same folder.
    let exe = std::env::current_exe().ok()?;
    if exe.file_stem().is_some_and(|s| s.to_string_lossy().to_lowercase().ends_with("-lite")) {
        return None;
    }
    if let Some(p) = std::env::var_os("DAILY_WISP_LIBMPV").map(PathBuf::from) {
        return p.is_file().then_some(p);
    }
    let p = exe.parent()?.join("libmpv-2.dll");
    p.is_file().then_some(p)
}

type Handle = *mut c_void;

/// The few libmpv functions used. Loaded once; the DLL is never unloaded.
struct Lib {
    create: unsafe extern "C" fn() -> Handle,
    set_option_string: unsafe extern "C" fn(Handle, *const c_char, *const c_char) -> c_int,
    initialize: unsafe extern "C" fn(Handle) -> c_int,
    command_string: unsafe extern "C" fn(Handle, *const c_char) -> c_int,
    wait_event: unsafe extern "C" fn(Handle, f64) -> *const MpvEventHeader,
    wakeup: unsafe extern "C" fn(Handle),
    terminate_destroy: unsafe extern "C" fn(Handle),
    error_string: unsafe extern "C" fn(c_int) -> *const c_char,
}

/// The start of `mpv_event`: only the id is read.
#[repr(C)]
struct MpvEventHeader {
    event_id: c_int,
}
const MPV_EVENT_SHUTDOWN: c_int = 1;

#[cfg(windows)]
fn load(path: &Path) -> io::Result<Lib> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: a null-terminated path; the module stays loaded for the life of the process.
    let module = unsafe { LoadLibraryW(wide.as_ptr()) };
    if module.is_null() {
        return Err(io::Error::last_os_error());
    }
    macro_rules! sym {
        ($name:literal) => {{
            // SAFETY: a null-terminated name; the signature is the one in libmpv's client.h.
            let f = unsafe { GetProcAddress(module, concat!($name, "\0").as_ptr()) }
                .ok_or_else(|| io::Error::other(concat!("libmpv has no ", $name)))?;
            // SAFETY: as above.
            unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, _>(f) }
        }};
    }
    Ok(Lib {
        create: sym!("mpv_create"),
        set_option_string: sym!("mpv_set_option_string"),
        initialize: sym!("mpv_initialize"),
        command_string: sym!("mpv_command_string"),
        wait_event: sym!("mpv_wait_event"),
        wakeup: sym!("mpv_wakeup"),
        terminate_destroy: sym!("mpv_terminate_destroy"),
        error_string: sym!("mpv_error_string"),
    })
}

#[cfg(not(windows))]
fn load(_path: &Path) -> io::Result<Lib> {
    Err(io::Error::other("libmpv is only tried on Windows"))
}

fn lib(path: &Path) -> io::Result<&'static Lib> {
    static LIB: OnceLock<Result<Lib, String>> = OnceLock::new();
    LIB.get_or_init(|| load(path).map_err(|e| format!("{}: {e}", path.display())))
        .as_ref()
        .map_err(|e| io::Error::other(e.clone()))
}

/// The core handle, moved between threads only to be woken and destroyed.
struct Raw(Handle);
// SAFETY: libmpv's client API is thread-safe for these calls (client.h, "Thread safety").
unsafe impl Send for Raw {}
unsafe impl Sync for Raw {}

/// A running mpv core. Dropping it ends playback and frees it.
pub struct Embedded {
    lib: &'static Lib,
    handle: Arc<Raw>,
    stop: Arc<AtomicBool>,
    events: Option<std::thread::JoinHandle<()>>,
}

/// mpv.exe's `--name=value`, `--name` and `--no-name` as libmpv's (name, value).
fn split_arg(arg: &str) -> Option<(String, String)> {
    let a = arg.strip_prefix("--")?;
    Some(match a.split_once('=') {
        Some((k, v)) => (k.into(), v.into()),
        None => match a.strip_prefix("no-") {
            Some(k) => (k.into(), "no".into()),
            None => (a.into(), "yes".into()),
        },
    })
}

fn check(lib: &Lib, what: &str, code: c_int) -> io::Result<()> {
    if code >= 0 {
        return Ok(());
    }
    // SAFETY: libmpv returns a static string for every error code.
    let text = unsafe { CStr::from_ptr((lib.error_string)(code)) }.to_string_lossy();
    Err(io::Error::other(format!("libmpv {what}: {text}")))
}

fn cstr(s: &str) -> io::Result<CString> {
    CString::new(s).map_err(|_| io::Error::other("an mpv option holds a NUL"))
}

impl Embedded {
    /// Starts a core with mpv.exe's command line (`player::mpv_args`). A URL after `--` is loaded once
    /// the core is up.
    pub fn start(dll: &Path, args: &[String]) -> io::Result<Embedded> {
        let (dll, args) = (dll.to_path_buf(), args.to_vec());
        on_mpv_thread(move || Self::start_here(&dll, &args))?
    }

    fn start_here(dll: &Path, args: &[String]) -> io::Result<Embedded> {
        let lib = lib(dll)?;
        // SAFETY: no arguments; a null return means out of memory.
        let h = unsafe { (lib.create)() };
        if h.is_null() {
            return Err(io::Error::other("mpv_create failed"));
        }
        let destroy_on_err = |e: io::Error| {
            // SAFETY: the handle is live and used nowhere else yet.
            unsafe { (lib.terminate_destroy)(h) };
            e
        };
        // libmpv's defaults differ from mpv.exe's: no config files, no on-screen controls, no key bindings,
        // no keys from the video window. Set before the command line, so the app's options still win.
        let mut opts: Vec<(String, String)> = [
            ("config", "yes"),
            ("osc", "yes"),
            ("input-default-bindings", "yes"),
            ("input-vo-keyboard", "yes"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .into();
        // For bug reports: `DAILY_WISP_MPV_LOG=<file>` writes mpv's log there (each core appends a new run).
        if let Some(log) = std::env::var_os("DAILY_WISP_MPV_LOG") {
            opts.push(("log-file".into(), log.to_string_lossy().into_owned()));
        }
        let mut url = None;
        let mut rest = args.iter();
        for a in rest.by_ref() {
            if a == "--" {
                url = rest.next().cloned();
                break;
            }
            opts.extend(split_arg(a));
        }
        for (k, v) in &opts {
            let (ck, cv) = (cstr(k).map_err(destroy_on_err)?, cstr(v).map_err(destroy_on_err)?);
            // SAFETY: a live handle and two null-terminated strings that outlive the call.
            let code = unsafe { (lib.set_option_string)(h, ck.as_ptr(), cv.as_ptr()) };
            check(lib, &format!("option {k}={v}"), code).map_err(destroy_on_err)?;
        }
        // SAFETY: a live handle, initialized once.
        check(lib, "initialize", unsafe { (lib.initialize)(h) }).map_err(destroy_on_err)?;
        let handle = Arc::new(Raw(h));
        let stop = Arc::new(AtomicBool::new(false));
        // This handle's own event queue: drained so it never fills (the app reads events over IPC), and left
        // when mpv quits (its `quit` command) or `drop` says so.
        let events = {
            let (handle, stop) = (handle.clone(), stop.clone());
            std::thread::Builder::new().name("libmpv-events".into()).spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    // SAFETY: the handle lives until `drop` has joined this thread.
                    let e = unsafe { (lib.wait_event)(handle.0, -1.0) };
                    // SAFETY: mpv_wait_event never returns null.
                    if unsafe { (*e).event_id } == MPV_EVENT_SHUTDOWN {
                        break;
                    }
                }
            })?
        };
        let me = Embedded { lib, handle, stop, events: Some(events) };
        if let Some(url) = url {
            me.command(&format!("loadfile {}", quote(&url)))?;
        }
        Ok(me)
    }

    /// Runs an mpv input.conf-style command.
    pub fn command(&self, cmd: &str) -> io::Result<()> {
        let c = cstr(cmd)?;
        // SAFETY: a live handle and a null-terminated string that outlives the call.
        check(self.lib, "command", unsafe { (self.lib.command_string)(self.handle.0, c.as_ptr()) })
    }
}

/// A command argument in mpv's quoting, for any text.
fn quote(s: &str) -> String {
    format!("%{}%{s}", s.len())
}

/// Work for the one thread that starts and ends every core.
type Job = Box<dyn FnOnce() + Send>;

/// Runs `f` on the process's mpv thread and waits for it. Every core is started and ended there: once the
/// thread that started a core had exited, starting the next core crashed (an access violation inside
/// libmpv, 13 Dec 2026, shinchiro build 20261210), and the app starts one per visit to a feed page.
fn on_mpv_thread<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> io::Result<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    post(Box::new(move || {
        let _ = tx.send(f());
    }))?;
    rx.recv().map_err(|_| io::Error::other("the mpv thread is gone"))
}

/// Queues `job` on the mpv thread without waiting.
fn post(job: Job) -> io::Result<()> {
    static THREAD: OnceLock<Option<std::sync::mpsc::Sender<Job>>> = OnceLock::new();
    let sender = THREAD.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        let spawned = std::thread::Builder::new().name("libmpv".into()).spawn(move || {
            for job in rx {
                job();
            }
        });
        spawned.ok().map(|_| tx)
    });
    sender
        .as_ref()
        .ok_or_else(|| io::Error::other("couldn't start the mpv thread"))?
        .send(job)
        .map_err(|_| io::Error::other("the mpv thread is gone"))
}

impl Drop for Embedded {
    /// Returns at once; the core ends on the mpv thread (~100 ms). The IPC server closes with it, so
    /// `player::Mpv`'s threads see mpv as gone.
    fn drop(&mut self) {
        let (lib, handle, stop, events) = (self.lib, self.handle.clone(), self.stop.clone(), self.events.take());
        let end = move || {
            stop.store(true, Ordering::SeqCst);
            // SAFETY: the handle is live; mpv_wakeup only interrupts mpv_wait_event.
            unsafe { (lib.wakeup)(handle.0) };
            if let Some(t) = events {
                let _ = t.join();
            }
            // SAFETY: the event thread is gone, so nothing else uses the handle.
            unsafe { (lib.terminate_destroy)(handle.0) };
        };
        if let Err(e) = post(Box::new(end)) {
            eprintln!("an embedded mpv was left running: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_line_options_become_libmpv_options() {
        assert_eq!(split_arg("--volume=40"), Some(("volume".into(), "40".into())));
        assert_eq!(split_arg("--no-terminal"), Some(("terminal".into(), "no".into())));
        assert_eq!(split_arg("--force-window"), Some(("force-window".into(), "yes".into())));
        // Values keep their own `=`.
        assert_eq!(split_arg("--script-opts=a=b,c=d"), Some(("script-opts".into(), "a=b,c=d".into())));
        assert_eq!(split_arg("plain"), None);
    }
}
