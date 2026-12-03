//! First-run setup (ui/onboarding.slint, mockup ui/screens/onboarding.html). A database with nothing in
//! it opens the wizard; one made before the wizard existed is marked as set up without showing it.
//! Step 1 chooses the modules through the Settings module switches; steps 2-3 show the YouTube and Twitch
//! pages' own import and login panels (same globals, same Rust behind them); step 4 shows the first sync.

use std::cell::RefCell;
use std::rc::Rc;

use minimal_feed_core::{data, Store};
use slint::ComponentHandle;

use crate::settings_view::ModuleSwitches;
use crate::{MainWindow, Onboarding, TwFeed};

const DONE: &str = "onboarding.done";

/// The presets (onboarding.html A), by `settings_view::MODULES` index: feed reader, feed + planner,
/// everything.
const PRESETS: [[bool; 8]; 3] = [
    [true, true, false, false, false, false, false, false],
    [true, true, true, true, true, true, false, false],
    [true; 8],
];

/// Whether to open the wizard: it was never finished or skipped, and nothing is stored yet. Call it
/// before anything writes to the database.
pub fn first_run(store: &Store) -> bool {
    if store.setting(DONE).ok().flatten().is_some() {
        return false;
    }
    if data::is_empty(store).unwrap_or(false) {
        return true;
    }
    let _ = store.set_setting(DONE, "1");
    false
}

pub fn install(ui: &MainWindow, store: Rc<Store>, modules: Rc<RefCell<ModuleSwitches>>, open: bool) {
    let g = ui.global::<Onboarding>();
    g.set_open(open);
    g.set_step(0);
    g.on_pick_preset(move |p| {
        let Some(preset) = usize::try_from(p).ok().and_then(|p| PRESETS.get(p)) else { return };
        let mut m = modules.borrow_mut();
        for (i, on) in preset.iter().enumerate() {
            m.set_on(i, *on);
        }
    });
    // Navigation between the steps lives in the Slint global (`Onboarding.go`); Skip setup and the last
    // step's button end here.
    g.on_finish({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let _ = store.set_setting(DONE, "1");
            ui.global::<Onboarding>().set_open(false);
            ui.set_page(0);
        }
    });
    // `--onboarding-step N` (1-3) opens a later step, for screenshots.
    let args: Vec<String> = std::env::args().collect();
    if let Some(n) = args.iter().position(|a| a == "--onboarding-step").and_then(|i| args.get(i + 1)) {
        if let Ok(n) = n.parse::<i32>() {
            g.set_step(n.clamp(0, 3));
            if n == 2 {
                // After the Twitch view is installed (later in main).
                let weak = ui.as_weak();
                slint::Timer::single_shot(std::time::Duration::ZERO, move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.global::<TwFeed>().invoke_shown();
                    }
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_database_opens_the_wizard_once() {
        let mut store = Store::open_in_memory().unwrap();
        minimal_feed_tasks::enable(&mut store).unwrap();
        minimal_feed_workouts::enable(&mut store).unwrap();
        minimal_feed_groceries::enable(&mut store).unwrap();
        minimal_feed_focus::enable(&mut store).unwrap();
        minimal_feed_calendar::enable(&mut store).unwrap();
        minimal_feed_diary::enable(&mut store).unwrap();
        minimal_feed_music::enable(&mut store).unwrap();
        // The modules' migrations store no rows.
        assert!(first_run(&store));
        store.set_setting(DONE, "1").unwrap();
        assert!(!first_run(&store));
    }

    #[test]
    fn a_database_from_before_the_wizard_skips_it() {
        let store = Store::open_in_memory().unwrap();
        store.set_setting("theme", "warm-dark").unwrap();
        assert!(!first_run(&store));
        assert_eq!(store.setting(DONE).unwrap().as_deref(), Some("1"));
    }
}
