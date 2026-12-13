//! The native child window mpv draws into (`--wid`, handover 9.1). It sits on top of whatever Slint draws
//! in its rectangle, so the UI keeps menus and dialogs away from it. Slint reports where the video goes in
//! logical pixels; this converts to physical ones.
//!
//! Fullscreen detaches it into its own borderless window over the monitor instead of making the app
//! window fullscreen: a GPU-drawn window that fills the screen can be shown by Windows without composition
//! ("independent flip"), and then the video, drawn by another process, is not shown at all (sound, black
//! picture). Desktop screenshots still showed the video, so this only showed on the real screen.
//!
//! Windows only for now. Elsewhere `new` returns None and mpv opens its own window.

#[cfg(not(windows))]
use crate::MainWindow;

#[cfg(windows)]
pub use win::{on_minimized, VideoSurface};

/// Elsewhere the app is never told; mpv then keeps decoding video while minimized.
#[cfg(not(windows))]
pub fn on_minimized(_f: impl Fn(bool) + 'static) {}

#[cfg(not(windows))]
pub struct VideoSurface;

#[cfg(not(windows))]
impl VideoSurface {
    pub fn new(_ui: &MainWindow) -> Option<Self> {
        None
    }
    pub fn id(&self) -> i64 {
        0
    }
    pub fn enable_input(&self) {}
    pub fn focus_video(&self) {}
    pub fn set_fullscreen(&self, _on: bool) {}
    pub fn place(&self, _rect: Option<(f32, f32, f32, f32)>, _scale: f32) {}
}

#[cfg(windows)]
mod win {
    use std::cell::Cell;
    use std::sync::atomic::{AtomicIsize, Ordering};

    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use slint::ComponentHandle;
    use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, GetStockObject, MonitorFromWindow, BLACK_BRUSH, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, SetFocus};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallWindowProcW, CreateWindowExW, DefWindowProcW, DestroyWindow, EnumChildWindows, GetWindow,
        GetWindowLongPtrW, RegisterClassW, GWLP_WNDPROC, GW_CHILD, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_RBUTTONDOWN,
        WM_XBUTTONDOWN, WNDPROC,
        SetForegroundWindow, SetParent, SetWindowLongPtrW, SetWindowPos, ShowWindow, GWLP_HWNDPARENT, GWL_STYLE,
        HWND_TOP, SIZE_MINIMIZED, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNA, WM_SIZE,
        WNDCLASSW, WS_CHILD,
        WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_POPUP, WS_VISIBLE,
    };

    use crate::MainWindow;

    const CHILD_STYLE: u32 = WS_CHILD | WS_CLIPSIBLINGS | WS_CLIPCHILDREN;

    pub struct VideoSurface {
        hwnd: HWND,
        /// The app window: the parent while embedded, the owner while fullscreen.
        parent: HWND,
        fullscreen: Cell<bool>,
    }

    /// The app window's own window procedure, which `app_proc` hands every message on to. 0 until installed.
    static APP_PROC: AtomicIsize = AtomicIsize::new(0);

    thread_local! {
        /// The app window was minimized at its last WM_SIZE.
        static MINIMIZED: Cell<bool> = const { Cell::new(false) };
        static ON_MINIMIZED: std::cell::RefCell<Option<Box<dyn Fn(bool)>>> = const { std::cell::RefCell::new(None) };
    }

    /// Calls `f` (on the UI thread) when the app window is minimized (true) or shown again (false). Heard
    /// once a VideoSurface exists, which installs the hook.
    pub fn on_minimized(f: impl Fn(bool) + 'static) {
        ON_MINIMIZED.with(|cb| *cb.borrow_mut() = Some(Box::new(f)));
    }

    /// Sits in front of the app window's procedure. mpv's window, as our child, keeps the keyboard focus
    /// after the user clicks back into the app (Windows moves focus on a click only when the window
    /// procedure asks for it, and winit does not), so the search field and every other input got no keys
    /// until the app was deactivated and activated again. A press anywhere on the app (mpv's window gets
    /// its own presses) takes the keyboard back.
    unsafe extern "system" fn app_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN) && GetFocus() != hwnd {
            SetFocus(hwnd);
        }
        if msg == WM_SIZE {
            let minimized = wparam as u32 == SIZE_MINIMIZED;
            if MINIMIZED.with(|m| m.replace(minimized)) != minimized {
                // After this message, so the listener never runs inside whatever moved the window.
                slint::Timer::single_shot(std::time::Duration::ZERO, move || {
                    ON_MINIMIZED.with(|f| {
                        if let Some(f) = &*f.borrow() {
                            f(minimized);
                        }
                    })
                });
            }
        }
        // SAFETY: APP_PROC holds the procedure GetWindowLongPtrW returned for this window, set before this
        // procedure was installed.
        let next = std::mem::transmute::<isize, WNDPROC>(APP_PROC.load(Ordering::Relaxed));
        CallWindowProcW(next, hwnd, msg, wparam, lparam)
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    impl VideoSurface {
        /// Needs the app window to exist, so call it once the event loop runs (e.g. on the first play).
        pub fn new(ui: &MainWindow) -> Option<Self> {
            let handle = ui.window().window_handle();
            let RawWindowHandle::Win32(h) = handle.window_handle().ok()?.as_raw() else { return None };
            let parent = h.hwnd.get() as HWND;
            let class = wide("DailyWispVideo");
            // SAFETY: plain Win32 calls on the app's own window; every pointer passed lives for the call.
            unsafe {
                // The parent must not paint over its child, whichever renderer Slint uses.
                let style = GetWindowLongPtrW(parent, GWL_STYLE);
                SetWindowLongPtrW(parent, GWL_STYLE, style | WS_CLIPCHILDREN as isize);
                if APP_PROC.load(Ordering::Relaxed) == 0 {
                    APP_PROC.store(GetWindowLongPtrW(parent, GWLP_WNDPROC), Ordering::Relaxed);
                    SetWindowLongPtrW(parent, GWLP_WNDPROC, app_proc as *const () as isize);
                }
                let instance = GetModuleHandleW(std::ptr::null());
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(DefWindowProcW),
                    hInstance: instance,
                    // Black, not white, for the moment before mpv's first frame.
                    hbrBackground: GetStockObject(BLACK_BRUSH),
                    lpszClassName: class.as_ptr(),
                    ..std::mem::zeroed()
                };
                // Fails harmlessly when the class is already registered.
                RegisterClassW(&wc);
                let hwnd = CreateWindowExW(
                    0,
                    class.as_ptr(),
                    std::ptr::null(),
                    CHILD_STYLE,
                    0,
                    0,
                    1,
                    1,
                    parent,
                    std::ptr::null_mut(),
                    instance,
                    std::ptr::null(),
                );
                (!hwnd.is_null()).then_some(VideoSurface { hwnd, parent, fullscreen: Cell::new(false) })
            }
        }

        pub fn id(&self) -> i64 {
            self.hwnd as i64
        }

        /// mpv disables the window it creates inside ours when embedded (`--wid`), so Windows hands its mouse
        /// input to us and mpv's on-screen controls never appear. Re-enabling it gives mpv the mouse.
        /// Call once mpv has a frame (its window exists by then).
        pub fn enable_input(&self) {
            unsafe extern "system" fn enable(child: HWND, _: LPARAM) -> BOOL {
                EnableWindow(child, 1);
                1
            }
            // SAFETY: enumerates our own child window's children; the callback only enables them.
            unsafe {
                EnumChildWindows(self.hwnd, Some(enable), 0);
            }
        }

        /// Detaches the window into a borderless one over the app's monitor, or puts it back into the app.
        /// mpv's own window inside follows its size. After leaving, call `place` to put it back in its slot.
        pub fn set_fullscreen(&self, on: bool) {
            if self.fullscreen.replace(on) == on {
                return;
            }
            // SAFETY: restyles and reparents our own window; every pointer passed lives for the call.
            unsafe {
                if on {
                    let mut info: MONITORINFO = std::mem::zeroed();
                    info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
                    GetMonitorInfoW(MonitorFromWindow(self.parent, MONITOR_DEFAULTTONEAREST), &mut info);
                    let r = info.rcMonitor;
                    // The style changes before the parent: a window with WS_CHILD cannot become top-level.
                    SetWindowLongPtrW(self.hwnd, GWL_STYLE, (WS_POPUP | WS_CLIPCHILDREN | WS_VISIBLE) as isize);
                    SetParent(self.hwnd, std::ptr::null_mut());
                    // Owned by the app: no taskbar button of its own, and it stays above the app window.
                    SetWindowLongPtrW(self.hwnd, GWLP_HWNDPARENT, self.parent as isize);
                    SetWindowPos(
                        self.hwnd,
                        HWND_TOP,
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_FRAMECHANGED | SWP_SHOWWINDOW,
                    );
                    SetForegroundWindow(self.hwnd);
                } else {
                    SetWindowLongPtrW(self.hwnd, GWLP_HWNDPARENT, 0);
                    SetParent(self.hwnd, self.parent);
                    SetWindowLongPtrW(self.hwnd, GWL_STYLE, (CHILD_STYLE | WS_VISIBLE) as isize);
                    SetWindowPos(self.hwnd, HWND_TOP, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOACTIVATE);
                    SetForegroundWindow(self.parent);
                }
            }
            // Reparenting moves the keyboard focus away from mpv; give it back so Esc, space and the other
            // mpv keys keep working.
            self.focus_video();
        }

        /// Gives mpv's window the keyboard, so space, the arrows and the other mpv keys work without a click.
        /// mpv's window shares our input queue as our child.
        pub fn focus_video(&self) {
            // SAFETY: our own window and its child; does nothing before mpv has created its window.
            unsafe {
                let mpv = GetWindow(self.hwnd, GW_CHILD);
                if !mpv.is_null() {
                    SetFocus(mpv);
                }
            }
        }

        /// Shows the window over `rect` (logical x, y, width, height), or hides it for None. While fullscreen
        /// it only shows or hides, since it covers the monitor instead of a slot.
        pub fn place(&self, rect: Option<(f32, f32, f32, f32)>, scale: f32) {
            // SAFETY: `hwnd` is our own window, alive until drop.
            unsafe {
                match rect {
                    Some(_) if self.fullscreen.get() => {
                        ShowWindow(self.hwnd, SW_SHOWNA);
                    }
                    Some((x, y, w, h)) if w >= 1.0 && h >= 1.0 => {
                        let px = |v: f32| (v * scale).round() as i32;
                        SetWindowPos(self.hwnd, HWND_TOP, px(x), px(y), px(x + w) - px(x), px(y + h) - px(y), SWP_NOACTIVATE);
                        ShowWindow(self.hwnd, SW_SHOWNA);
                    }
                    _ => {
                        ShowWindow(self.hwnd, SW_HIDE);
                    }
                }
            }
        }
    }

    impl Drop for VideoSurface {
        fn drop(&mut self) {
            // SAFETY: as above; the window is not used after this.
            unsafe {
                DestroyWindow(self.hwnd);
            }
        }
    }
}
