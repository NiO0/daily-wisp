//! The Settings page (ui/settings.slint) and the startup choices it controls.
//!
//! Low-memory mode picks Slint's software renderer instead of the GPU one (femtovg): measured 32 MB
//! instead of 156 MB working set, at the cost of flatter shadows. The renderer is fixed once the first
//! window exists, so the toggle saves the choice and asks for a restart.
//!
//! The Modules card turns modules on and off (core `schedule`) and edits the home widgets' schedules.
//! Off hides a module at once; one that was off at start-up was never loaded, and turning it on loads
//! it then (the feeds need a restart, since the player and import are wired to them at start-up).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use daily_wisp_core::data;
use daily_wisp_core::week::Week;
use daily_wisp_core::schedule::{self, Rule};
use daily_wisp_core::Store;
use daily_wisp_diary as diary;
use daily_wisp_groceries as groceries;
use slint::platform::WindowEvent;
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};
use time::Date;

use crate::{focus_view, AppSettings, DataSettings, WeekLayout, FocusTimer, Groceries, MainWindow, ModuleRow, Modules, Theme};

const RENDERER: &str = "renderer";
const SOFTWARE: &str = "software";
const THEME: &str = "theme";
const THEME_ENV: &str = "MF_THEME";
const UI_SCALE: &str = "ui_scale";
/// Interface sizes in percent, as the Appearance card lists them (AppSettings.ui-scales).
const UI_SCALES: [i32; 5] = [90, 100, 110, 125, 150];

/// Whether low-memory mode is saved as on.
pub fn low_memory(store: &Store) -> bool {
    store.setting(RENDERER).ok().flatten().as_deref() == Some(SOFTWARE)
}

/// Picks the renderer. Call before the first window is created. `SLINT_BACKEND` still wins when set,
/// for testing either renderer without touching the saved setting.
pub fn select_renderer(low_memory: bool) -> Result<(), slint::PlatformError> {
    if low_memory && std::env::var_os("SLINT_BACKEND").is_none() {
        slint::BackendSelector::new().backend_name("winit".into()).renderer_name("software".into()).select()?;
    }
    Ok(())
}

/// `started_low` is the mode this run started in, so the page can say when a restart is needed.
pub fn install(ui: &MainWindow, store: Rc<Store>, started_low: bool) {
    let g = ui.global::<AppSettings>();
    g.set_low_memory(started_low);
    install_theme(ui, store.clone());
    install_ui_scale(ui, store.clone());
    g.on_toggle_low_memory({
        let ui = ui.as_weak();
        move || {
            let Some(ui) = ui.upgrade() else { return };
            let g = ui.global::<AppSettings>();
            let on = !g.get_low_memory();
            if store.set_setting(RENDERER, if on { SOFTWARE } else { "gpu" }).is_ok() {
                g.set_low_memory(on);
                g.set_restart_needed(on != started_low);
            }
        }
    });
}

/// The Appearance card. The saved theme id (or `MF_THEME`, for screenshots) picks `Theme.index`; an
/// unknown id keeps the default.
fn install_theme(ui: &MainWindow, store: Rc<Store>) {
    let t = ui.global::<Theme>();
    let ids: Vec<String> = t.get_ids().iter().map(|s| s.to_string()).collect();
    let saved = std::env::var(THEME_ENV).ok().or_else(|| store.setting(THEME).ok().flatten());
    if let Some(i) = saved.and_then(|id| ids.iter().position(|x| *x == id)) {
        t.set_index(i as i32);
    }
    ui.global::<AppSettings>().on_set_theme({
        let ui = ui.as_weak();
        move |i| {
            let (Some(ui), Some(id)) = (ui.upgrade(), ids.get(i as usize)) else { return };
            if store.set_setting(THEME, id).is_ok() {
                ui.global::<Theme>().set_index(i);
            }
        }
    });
}

/// Interface size: the display's own scale factor (high-DPI screens, from the window system) times the
/// saved percent. The window system resets the factor when the window moves to another screen or the
/// display setting changes, so a light timer notices that and applies the percent again on top of the
/// new factor. A size whose minimum window would not fit the screen is skipped. `SLINT_SCALE_FACTOR`
/// (screenshots) turns the percent off.
fn install_ui_scale(ui: &MainWindow, store: Rc<Store>) {
    let saved = store.setting(UI_SCALE).ok().flatten().and_then(|s| s.parse().ok()).filter(|p| UI_SCALES.contains(p)).unwrap_or(100);
    let g = ui.global::<AppSettings>();
    g.set_ui_scale(saved);
    if std::env::var_os("SLINT_SCALE_FACTOR").is_some() {
        return;
    }
    struct Scale {
        percent: Cell<i32>,
        /// The display's factor, and the one last set on the window (0 before the window is shown).
        display: Cell<f32>,
        applied: Cell<f32>,
        timer: Timer,
    }
    let s = Rc::new(Scale { percent: Cell::new(saved), display: Cell::new(1.0), applied: Cell::new(0.0), timer: Timer::default() });
    let apply = {
        let ui = ui.as_weak();
        let s = Rc::downgrade(&s);
        move || {
            let (Some(ui), Some(s)) = (ui.upgrade(), s.upgrade()) else { return };
            let w = ui.window();
            let now = w.scale_factor();
            if now != s.applied.get() {
                s.display.set(now); // the window system set a new factor
            }
            let mut factor = s.display.get() * s.percent.get() as f32 / 100.0;
            if let Some((aw, ah)) = work_area(&ui) {
                let fit = (aw as f32 / 1000.0).min(ah as f32 / 700.0); // Tok.size-min-window-*
                factor = factor.min(fit.max(s.display.get()));
            }
            s.applied.set(factor);
            if factor != now {
                let physical = w.size();
                w.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: factor });
                w.dispatch_event(WindowEvent::Resized { size: physical.to_logical(factor) });
            }
        }
    };
    let apply = Rc::new(apply);
    s.timer.start(TimerMode::Repeated, std::time::Duration::from_millis(500), { let apply = apply.clone(); move || apply() });
    let set = {
        let ui = ui.as_weak();
        move |p: i32| {
            let Some(ui) = ui.upgrade() else { return };
            if store.set_setting(UI_SCALE, &p.to_string()).is_ok() {
                ui.global::<AppSettings>().set_ui_scale(p);
                s.percent.set(p);
                apply();
            }
        }
    };
    let set = Rc::new(set);
    g.on_set_ui_scale({ let set = set.clone(); move |p| set(p) });
    g.on_step_ui_scale({
        let ui = ui.as_weak();
        move |step| {
            let Some(ui) = ui.upgrade() else { return };
            let cur = UI_SCALES.iter().position(|p| *p == ui.global::<AppSettings>().get_ui_scale()).unwrap_or(1) as i32;
            let next = if step == 0 { 1 } else { (cur + step).clamp(0, UI_SCALES.len() as i32 - 1) };
            set(UI_SCALES[next as usize]);
        }
    });
}

/// The work area (screen minus taskbar) of the monitor the window is on, in physical pixels.
#[cfg(windows)]
fn work_area(ui: &MainWindow) -> Option<(i32, i32)> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
    let handle = ui.window().window_handle();
    let RawWindowHandle::Win32(h) = handle.window_handle().ok()?.as_raw() else { return None };
    // SAFETY: plain Win32 calls on the app's own window; `info` lives for the call.
    unsafe {
        let monitor = MonitorFromWindow(h.hwnd.get() as _, MONITOR_DEFAULTTONEAREST);
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        (GetMonitorInfoW(monitor, &mut info) != 0).then(|| (info.rcWork.right - info.rcWork.left, info.rcWork.bottom - info.rcWork.top))
    }
}

/// The monitor the window is on, less a share for the desktop's panels (winit doesn't know their size), in
/// physical pixels. None before the window exists, on another backend, or where the system doesn't say
/// (some Wayland compositors).
#[cfg(not(windows))]
fn work_area(ui: &MainWindow) -> Option<(i32, i32)> {
    use slint::winit_030::WinitWindowAccessor;
    let size = ui.window().with_winit_window(|w| w.current_monitor().map(|m| m.size()))??;
    let (w, h) = (i32::try_from(size.width).ok()?, i32::try_from(size.height).ok()?);
    // GNOME's top bar, KDE's panel or a dock: about a sixteenth of the height.
    Some((w, h - h / 16))
}

/// The Modules card, in its order (`ModuleRow.index`): id, name, what it adds.
pub const MODULES: [(&str, &str, &str); 8] = [
    ("youtube", "YouTube", "Feed page · home list on quiet days"),
    ("twitch", "Twitch", "Feed page · “Live now” list on quiet days"),
    ("workouts", "Workouts", "Page + home widget on the days in your plan"),
    ("groceries", "Groceries", "Page + home widget on grocery day"),
    ("focus", "Focus timer", "Home widget"),
    ("calendar", "Calendar", "Page + home month widget + reminders"),
    ("diary", "Diary", "Page: shelves for games, books, movies, TV shows"),
    ("music", "Music", "Page: YouTube Music songs and internet radio"),
];
const GROCERIES: usize = 3;
const FOCUS: usize = 4;
const DAY_NAMES: [&str; 7] = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];

/// Loads a module that was off at start-up, when it is turned on.
pub type Installer = Box<dyn Fn()>;

pub struct ModuleSwitches {
    store: Rc<Store>,
    ui: slint::Weak<MainWindow>,
    today: Date,
    /// Loaded this run (on at start-up, or loaded since by its installer).
    loaded: [bool; 8],
    installers: Vec<Option<Installer>>,
    editing: i32,
}

impl ModuleSwitches {
    fn on(&self, i: usize) -> bool {
        schedule::enabled(&self.store, MODULES[i].0)
    }

    fn publish(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let g = ui.global::<Modules>();
        let shown = |i: usize| self.on(i) && self.loaded[i];
        g.set_youtube(shown(0));
        g.set_twitch(shown(1));
        g.set_workouts(shown(2));
        g.set_groceries(shown(3));
        g.set_focus(shown(4));
        g.set_calendar(shown(5));
        g.set_diary(shown(6));
        g.set_music(shown(7));
        // The media edition shares the database with the full app, so it shows only its own switches.
        let media = g.get_media_only();
        let rows: Vec<ModuleRow> = MODULES
            .iter()
            .enumerate()
            .filter(|(i, _)| !media || matches!(*i, 0 | 1 | 7))
            .map(|(i, (_, name, sub))| {
                let on = self.on(i);
                let note = match (on, self.loaded[i]) {
                    (true, false) => "Restart the app to turn it on.",
                    (false, true) if i < 2 => "Hidden. It stops checking for new videos after a restart.",
                    _ => "",
                };
                // The media edition has no home page, so its feed rows leave out the home lists.
                let sub = match i {
                    0 if media => "Page: your channels and YouTube search",
                    1 if media => "Page: who’s live and past broadcasts",
                    _ => *sub,
                };
                ModuleRow {
                    index: i as i32,
                    name: (*name).into(),
                    sub: sub.into(),
                    on,
                    rule: self.rule_summary(i).into(),
                    note: note.into(),
                }
            })
            .collect();
        g.set_rows(ModelRc::new(VecModel::from(rows)));
        g.set_diary_shelves(ModelRc::new(VecModel::from(diary::shelves(&self.store).to_vec())));

        g.set_editing(self.editing);
        g.set_one_day(self.editing == GROCERIES as i32);
        let (kind, mask, n, dates) = match self.editing {
            e if e == GROCERIES as i32 => {
                let day = groceries::grocery_day(&self.store);
                (0, 1u8 << day, 0, Rule::Weekdays(1 << day).next_dates(self.today, 4))
            }
            e if e == FOCUS as i32 => {
                let rule = focus_view::rule(&self.store);
                let dates = rule.next_dates(self.today, 4);
                match rule {
                    Rule::Weekdays(mask) => (0, mask, 2, dates),
                    Rule::EveryNDays { n, .. } => (1, 0, n, dates),
                    Rule::Always => (2, 0, 2, dates),
                }
            }
            _ => return,
        };
        g.set_rule_kind(kind);
        g.set_rule_days(ModelRc::new(VecModel::from((0..7).map(|i| mask & (1 << i) != 0).collect::<Vec<_>>())));
        g.set_rule_n(n as i32);
        let next: Vec<String> = dates
            .iter()
            .map(|d| format!("{} {} {}", &d.weekday().to_string()[..3], d.day(), &d.month().to_string()[..3]))
            .collect();
        g.set_rule_preview(if next.is_empty() { "Never shows.".into() } else { format!("Next: {}", next.join(", ")).into() });
    }

    fn rule_summary(&self, i: usize) -> String {
        match i {
            GROCERIES => format!("Every {}", DAY_NAMES[groceries::grocery_day(&self.store) as usize]),
            FOCUS => focus_view::rule(&self.store).summary(Week::load(&self.store)),
            _ => String::new(),
        }
    }

    /// Turns module `i` on or off, as its switch does (the setup wizard's presets).
    pub fn set_on(&mut self, i: usize, on: bool) {
        if self.on(i) != on {
            self.toggle(i);
        }
    }

    fn toggle(&mut self, i: usize) {
        let on = !self.on(i);
        if schedule::set_enabled(&self.store, MODULES[i].0, on).is_err() {
            return;
        }
        if on && !self.loaded[i] {
            if let Some(install) = &self.installers[i] {
                install();
                self.loaded[i] = true;
            }
        }
        if !on && self.editing == i as i32 {
            self.editing = -1;
        }
        self.publish();
    }

    /// Shows or hides one of the Diary's shelves. False when nothing changed (it was the last one shown).
    /// The caller redraws the views (the Diary page) once this is no longer borrowed.
    fn toggle_shelf(&mut self, i: usize) -> bool {
        let Some(&kind) = diary::Kind::ALL.get(i) else { return false };
        let on = !diary::shelves(&self.store)[i];
        let changed = diary::set_shelf(&self.store, kind, on).unwrap_or(false);
        self.publish();
        changed
    }

    fn set_focus_rule(&self, rule: Rule) {
        if schedule::set_rule(&self.store, focus_view::MODULE_ID, rule).is_ok() {
            if let Some(ui) = self.ui.upgrade() {
                ui.global::<FocusTimer>().set_today(rule.active(self.today));
            }
        }
    }

    fn set_rule_kind(&mut self, kind: i32) {
        if self.editing != FOCUS as i32 {
            return;
        }
        self.set_focus_rule(match kind {
            1 => Rule::EveryNDays { n: 2, from: self.today },
            2 => Rule::Always,
            _ => Rule::Weekdays(Week::load(&self.store).workdays()),
        });
        self.publish();
    }

    fn toggle_day(&mut self, day: usize) {
        match self.editing {
            e if e == GROCERIES as i32 => {
                if self.loaded[GROCERIES] {
                    // Through the module's view, so its widget and page update too.
                    if let Some(ui) = self.ui.upgrade() {
                        ui.global::<Groceries>().invoke_set_day(day as i32);
                    }
                } else {
                    let _ = groceries::set_grocery_day(&self.store, day as u8);
                }
            }
            e if e == FOCUS as i32 => {
                if let Rule::Weekdays(mask) = focus_view::rule(&self.store) {
                    self.set_focus_rule(Rule::Weekdays(mask ^ (1 << day)));
                }
            }
            _ => return,
        }
        self.publish();
    }

    fn step_n(&mut self, delta: i32) {
        if self.editing != FOCUS as i32 {
            return;
        }
        if let Rule::EveryNDays { n, from } = focus_view::rule(&self.store) {
            let n = (n as i32 + delta).clamp(2, 14) as u32;
            self.set_focus_rule(Rule::EveryNDays { n, from });
            self.publish();
        }
    }
}

/// The Data card's modules (indexes into `MODULES`): the planner ones, whose tables are `<id>_*`. The
/// feeds' data goes with Remove channel and Log out; tasks are core.
const DELETABLE: [usize; 6] = [2, 3, 4, 5, 6, 7];
const DIARY: usize = 6;
const MUSIC: usize = 7;

/// The Data card's rows for this edition. The media edition shares the database with the full app but loads
/// none of the planner modules, so it offers only Music: the rest is not its data to delete.
fn deletable(media: bool) -> &'static [usize] {
    const MEDIA: [usize; 1] = [MUSIC];
    if media {
        &MEDIA
    } else {
        &DELETABLE
    }
}

/// What "Export everything" writes: (file name, table prefix).
const EXPORT: [(&str, &str); 8] = [
    ("tasks", "tasks"),
    ("feeds", "feed"),
    ("workouts", "workouts"),
    ("groceries", "groceries"),
    ("focus", "focus"),
    ("calendar", "calendar"),
    ("diary", "diary"),
    ("music", "music"),
];

/// The Data card: export everything to a zip, delete one module's data. Views reload through `today`.
pub fn install_data(ui: &MainWindow, store: Rc<Store>, today: &Rc<crate::day::Today>) {
    let g = ui.global::<DataSettings>();
    g.set_location(crate::data_dir().display().to_string().into());
    let rows = deletable(ui.global::<Modules>().get_media_only());
    let names: Vec<SharedString> = rows.iter().map(|&i| MODULES[i].1.into()).collect();
    g.set_modules(ModelRc::new(VecModel::from(names)));
    g.on_choose({
        let (ui, store) = (ui.as_weak(), store.clone());
        move |i| {
            let Some(ui) = ui.upgrade() else { return };
            let g = ui.global::<DataSettings>();
            let Some(&m) = usize::try_from(i).ok().and_then(|i| rows.get(i)) else { return };
            let rows = data::count(&store, MODULES[m].0).unwrap_or(0);
            g.set_chosen(i);
            g.set_confirming(false);
            g.set_status(SharedString::new());
            g.set_chosen_info(match rows {
                0 => "Nothing stored.".into(),
                1 => "1 row stored.".into(),
                n => format!("{n} rows stored.").into(),
            });
        }
    });
    g.on_delete({
        let (ui, store, today) = (ui.as_weak(), store.clone(), today.clone());
        move || {
            let Some(ui) = ui.upgrade() else { return };
            let g = ui.global::<DataSettings>();
            let Some(&m) = usize::try_from(g.get_chosen()).ok().and_then(|i| rows.get(i)) else { return };
            g.set_confirming(false);
            g.set_chosen(-1);
            match data::delete(&store, MODULES[m].0) {
                Ok(_) => {
                    if m == DIARY {
                        // Covers picked with "Browse…" are copies kept for the diary.
                        let _ = std::fs::remove_dir_all(crate::data_dir().join("covers"));
                    }
                    g.set_status(format!("{} data deleted.", MODULES[m].1).into());
                    today.redraw();
                }
                Err(e) => g.set_status(format!("Couldn’t delete. Try again. ({e})").into()),
            }
        }
    });
    g.on_export({
        let ui = ui.as_weak();
        move || {
            let name = format!("daily-wisp-{}.zip", crate::local_today());
            let ui = ui.clone();
            // The dialog blocks its thread until closed; the export runs back on the UI thread (the store is not Send).
            std::thread::spawn(move || {
                let Some(path) = rfd::FileDialog::new().set_title("Export everything").set_file_name(&name).add_filter("Zip", &["zip"]).save_file()
                else {
                    return;
                };
                let path = path.to_string_lossy().into_owned();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui.upgrade() {
                        ui.global::<DataSettings>().invoke_export_to(path.into());
                    }
                });
            });
        }
    });
    g.on_export_to({
        let ui = ui.as_weak();
        move |path| {
            if let Some(ui) = ui.upgrade() {
                export_to(&ui, &store, std::path::Path::new(path.as_str()));
            }
        }
    });
}

/// The week layout for every view (WeekLayout global, in column order).
fn publish_week(ui: &MainWindow, week: Week) {
    let g = ui.global::<WeekLayout>();
    let short = |d: time::Weekday| SharedString::from(&d.to_string()[..3]);
    g.set_style(Week::ALL.iter().position(|w| *w == week).unwrap_or(0) as i32);
    g.set_days(ModelRc::new(VecModel::from(week.days().map(|d| d.number_days_from_monday() as i32).collect::<Vec<_>>())));
    g.set_names(ModelRc::new(VecModel::from(week.days().map(short).collect::<Vec<_>>())));
    g.set_off(ModelRc::new(VecModel::from(week.days().map(|d| week.off(d)).collect::<Vec<_>>())));
}

/// The Week card: a change is saved, shown in every row of day chips at once, and the views redraw
/// through `today` (month grids, Workouts week, schedule summaries).
pub fn install_week(ui: &MainWindow, store: Rc<Store>, today: &Rc<crate::day::Today>) {
    publish_week(ui, Week::load(&store));
    let (weak, today) = (ui.as_weak(), today.clone());
    ui.global::<WeekLayout>().on_set_style(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        let (was, Some(&week)) = (Week::load(&store), usize::try_from(i).ok().and_then(|i| Week::ALL.get(i))) else { return };
        if week == was || week.save(&store).is_err() {
            return;
        }
        // A focus timer set to "Weekdays" keeps meaning the working days.
        if focus_view::rule(&store) == Rule::Weekdays(was.workdays()) {
            let _ = schedule::set_rule(&store, focus_view::MODULE_ID, Rule::Weekdays(week.workdays()));
        }
        publish_week(&ui, week);
        today.redraw();
    });
}

/// The Data card's row for module `id` in this edition, or -1.
pub fn data_row(id: &str, media: bool) -> i32 {
    deletable(media).iter().position(|&i| MODULES[i].0 == id).map_or(-1, |i| i as i32)
}

/// Writes the export and reports it on the card.
pub fn export_to(ui: &MainWindow, store: &Store, path: &std::path::Path) {
    let status = match data::export_zip(store, &EXPORT, path) {
        Ok(()) => format!("Saved {}.", path.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned())),
        Err(e) => format!("Couldn’t export. Try another folder. ({e})"),
    };
    ui.global::<DataSettings>().set_status(status.into());
}

/// `loaded` says which modules were loaded at start-up; `installers` (by index) load the others later.
pub fn install_modules(
    ui: &MainWindow,
    store: Rc<Store>,
    today: &Rc<crate::day::Today>,
    loaded: [bool; 8],
    installers: Vec<Option<Installer>>,
) -> Rc<RefCell<ModuleSwitches>> {
    let view = Rc::new(RefCell::new(ModuleSwitches { store, ui: ui.as_weak(), today: today.get(), loaded, installers, editing: -1 }));
    // The schedule editor's "Next: ..." dates count from today.
    let v = Rc::downgrade(&view);
    today.on_change(move |day| {
        if let Some(v) = v.upgrade() {
            let mut v = v.borrow_mut();
            v.today = day;
            v.publish();
        }
    });
    let g = ui.global::<Modules>();
    let with = |f: fn(&mut ModuleSwitches, i32)| {
        let v = Rc::downgrade(&view);
        move |i: i32| {
            if let Some(v) = v.upgrade() {
                f(&mut v.borrow_mut(), i);
            }
        }
    };
    g.on_toggle(with(|v, i| v.toggle(i as usize)));
    g.on_edit(with(|v, i| {
        v.editing = i;
        v.publish();
    }));
    g.on_set_rule_kind(with(ModuleSwitches::set_rule_kind));
    g.on_toggle_rule_day(with(|v, i| v.toggle_day(i as usize)));
    g.on_step_rule_n(with(ModuleSwitches::step_n));
    g.on_toggle_diary_shelf({
        let (v, today) = (Rc::downgrade(&view), today.clone());
        move |i| {
            let Some(v) = v.upgrade() else { return };
            let changed = v.borrow_mut().toggle_shelf(i as usize);
            if changed {
                today.redraw();
            }
        }
    });
    view.borrow().publish();
    view
}
