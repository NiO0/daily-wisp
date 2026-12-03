//! Drives the home page's task deck. Rust owns the scroll position; every scroll step or list change
//! re-runs the layout (src/deck.rs) and each card springs (src/spring.rs) to its new position, size
//! and stack tint. Springs are stepped once per rendered frame by Slint's frame clock, which only runs
//! while something is moving. (A 16 ms timer does not work here: Windows timers tick in ~15.6 ms
//! steps, so it often fired every 31 ms and halved the frame rate.)
//!
//! Cards never rotate or fade: rotated text redraws with a ragged outline, and opacity below 1 sends
//! the card through an offscreen layer that changes its text antialiasing (both read as flashing).
//! Cards enter and leave by sliding below the deck's clip edge instead.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use minimal_feed_core::Store;
use minimal_feed_tasks::{self as tasks, Category, NewTask, Task};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::day::Today;
use crate::deck::{self, Slot};
use crate::spring::{Spring, BOUNCY, HOVER, LAYOUT, PRESS, SHAKE};
use crate::{AddCardData, CardData, CardMotion, MainWindow};

/// Pause between ticking a task and it dropping away, so the check gets its moment.
const LEAVE_DELAY: Duration = Duration::from_millis(520);
/// Card squish on press: about 10 px on a 271 px card.
const CARD_PRESS: f32 = 0.963;
/// Far enough down to be fully below the deck's clip edge (card height 271).
const DROP: f32 = 300.0;
/// Deck width before the first layout pass (tasks panel inner width).
const DESIGN_WIDTH: f32 = 765.0;

/// Position, size and tint of one card, all springs.
struct Pose {
    x: Spring,
    y: Spring,
    hover_y: Spring,
    scale: Spring,
    press: Spring,
    tint: Spring,
    z: f32,
    depth: usize,
    hovered: bool,
}

impl Pose {
    fn new() -> Self {
        Pose {
            x: Spring::px(0.0),
            y: Spring::px(0.0),
            hover_y: Spring::px(0.0),
            scale: Spring::unit(1.0),
            press: Spring::unit(1.0),
            tint: Spring::unit(0.0),
            z: 200.0,
            depth: 0,
            hovered: false,
        }
    }

    fn springs(&mut self) -> [&mut Spring; 6] {
        [&mut self.x, &mut self.y, &mut self.hover_y, &mut self.scale, &mut self.press, &mut self.tint]
    }

    fn lift(&self) -> f32 {
        if self.depth > 0 { -14.0 } else { -4.0 }
    }

    fn place(&mut self, slot: Slot, snap: bool) {
        self.depth = slot.depth;
        self.z = if slot.depth > 0 { 100.0 - slot.depth as f32 } else { 200.0 };
        if snap {
            self.x.set(slot.x);
            self.scale.set(slot.scale);
            self.tint.set(slot.tint);
        } else {
            self.x.to(slot.x, LAYOUT);
            self.scale.to(slot.scale, LAYOUT);
            self.tint.to(slot.tint, LAYOUT);
        }
        if self.hovered {
            let lift = self.lift();
            self.hover_y.to(lift, HOVER);
        }
    }

    fn motion(&self) -> CardMotion {
        CardMotion {
            x: self.x.pos,
            y: self.y.pos + self.hover_y.pos,
            scale: self.scale.pos * self.press.pos,
            tint: self.tint.pos.clamp(0.0, 2.0),
            z: self.z,
        }
    }
}

struct Card {
    task: Task,
    pose: Pose,
    enter_at: Option<Instant>,
    leave_at: Option<Instant>,
    leaving: bool,
    /// Content changed since the last sync.
    dirty: bool,
}

impl Card {
    fn new(task: Task) -> Self {
        Card { task, pose: Pose::new(), enter_at: None, leave_at: None, leaving: false, dirty: true }
    }

    /// What the card shows. Rebuilt only when `dirty`, never per frame (text layout is the costly part).
    fn content(&self, today: &str) -> CardData {
        let t = &self.task;
        CardData {
            id: t.id as i32,
            title: t.title.as_str().into(),
            body: t.body.as_str().into(),
            due: due_label(t.due_date.as_deref(), today).into(),
            category: Category::ALL.iter().position(|c| *c == t.category).unwrap_or(0) as i32,
            priority: t.priority as i32,
            done: t.done_at.is_some(),
        }
    }
}

/// `YYYY-MM-DD` -> "Today", "Due Mon 16 Nov" or "Overdue · Tue 10 Nov".
fn due_label(due: Option<&str>, today: &str) -> String {
    let Some(d) = due else { return String::new() };
    if d == today {
        return "Today".into();
    }
    let pretty = parse_date(d)
        .map(|date| format!("{:.3} {} {:.3}", date.weekday().to_string(), date.day(), date.month().to_string()))
        .unwrap_or_else(|| d.to_string());
    if d < today { format!("Overdue · {pretty}") } else { format!("Due {pretty}") }
}

fn parse_date(s: &str) -> Option<time::Date> {
    let mut it = s.splitn(3, '-').map(str::parse::<i32>);
    let (y, m, d) = (it.next()?.ok()?, it.next()?.ok()?, it.next()?.ok()?);
    time::Date::from_calendar_date(y, time::Month::try_from(m as u8).ok()?, d as u8).ok()
}

pub struct DeckView {
    store: Rc<Store>,
    ui: slint::Weak<MainWindow>,
    today: String,
    /// Deck order, see `Task::deck_order` (same as the model rows).
    cards: Vec<Card>,
    add: Pose,
    add_open: bool,
    /// Scroll position in px; the layout clamps it.
    scroll: f32,
    max_scroll: f32,
    count_scale: Spring,
    /// Rows match `cards` one to one in both models.
    content: Rc<VecModel<CardData>>,
    motion: Rc<VecModel<CardMotion>>,
    /// The frame clock is running (MainWindow.animating).
    running: bool,
    last_tick: Instant,
}

pub fn install(ui: &MainWindow, store: Rc<Store>, today: &Rc<Today>) -> Result<Rc<RefCell<DeckView>>, minimal_feed_core::Error> {
    let open = tasks::list_open(&store)?;
    let content = Rc::new(VecModel::<CardData>::default());
    let motion = Rc::new(VecModel::<CardMotion>::default());
    ui.set_cards(ModelRc::from(content.clone()));
    ui.set_card_motion(ModelRc::from(motion.clone()));

    let view = Rc::new(RefCell::new(DeckView {
        store,
        ui: ui.as_weak(),
        today: today.get().to_string(),
        cards: open.into_iter().map(Card::new).collect(),
        add: Pose::new(),
        add_open: false,
        scroll: 0.0,
        max_scroll: 0.0,
        count_scale: Spring::unit(1.0),
        content,
        motion,
        running: false,
        last_tick: Instant::now(),
    }));

    {
        let mut v = view.borrow_mut();
        let rows: Vec<CardData> = v.cards.iter().map(|c| c.content(&v.today)).collect();
        v.content.set_vec(rows);
        let rows: Vec<CardMotion> = v.cards.iter().map(|c| c.pose.motion()).collect();
        v.motion.set_vec(rows);
        v.relayout(true);
        // Deal the cards in from below the clip edge, one after another.
        let now = Instant::now();
        for (i, c) in v.cards.iter_mut().enumerate() {
            c.pose.y.set(DROP);
            c.enter_at = Some(now + Duration::from_millis(60 + 55 * i as u64));
        }
        v.add.y.set(DROP);
        v.add.y.to(0.0, BOUNCY);
        v.sync();
        v.wake();
    }

    let on = |f: fn(&mut DeckView)| {
        let w = Rc::downgrade(&view);
        move || {
            if let Some(v) = w.upgrade() {
                f(&mut v.borrow_mut());
            }
        }
    };
    let w = Rc::downgrade(&view);
    ui.on_toggle_task(move |id| { if let Some(v) = w.upgrade() { v.borrow_mut().toggle(id as i64); } });
    let w = Rc::downgrade(&view);
    ui.on_card_hover(move |id, h| { if let Some(v) = w.upgrade() { v.borrow_mut().hover(id as i64, h); } });
    let w = Rc::downgrade(&view);
    ui.on_card_press(move |id, p| { if let Some(v) = w.upgrade() { v.borrow_mut().press(id as i64, p); } });
    let w = Rc::downgrade(&view);
    ui.on_add_hover(move |h| { if let Some(v) = w.upgrade() { v.borrow_mut().add_hover(h); } });
    let w = Rc::downgrade(&view);
    ui.on_add_press(move |p| { if let Some(v) = w.upgrade() { v.borrow_mut().add_press(p); } });
    let w = Rc::downgrade(&view);
    ui.on_deck_drag(move |f| { if let Some(v) = w.upgrade() { v.borrow_mut().scroll_to_fraction(f) } });
    ui.on_add_open(on(DeckView::open));
    ui.on_add_commit(on(DeckView::commit));
    ui.on_add_discard(on(DeckView::discard));
    ui.on_add_category_picked(on(DeckView::category_picked));
    ui.on_deck_resized(on(|v| v.relayout(false)));
    ui.on_animation_frame(on(DeckView::frame));
    let w = Rc::downgrade(&view);
    today.on_change(move |day| {
        if let Some(v) = w.upgrade() {
            v.borrow_mut().new_day(day);
        }
    });
    Ok(view)
}

impl DeckView {
    fn ui(&self) -> Option<MainWindow> {
        self.ui.upgrade()
    }

    fn width(&self) -> f32 {
        let w = self.ui().map(|u| u.get_deck_viewport_width()).unwrap_or(0.0);
        if w > 0.0 { w } else { DESIGN_WIDTH }
    }

    fn open_count(&self) -> usize {
        self.cards.iter().filter(|c| !c.leaving && c.task.done_at.is_none()).count()
    }

    fn relayout(&mut self, snap: bool) {
        let live: Vec<usize> = (0..self.cards.len()).filter(|&i| !self.cards[i].leaving).collect();
        let width = self.width();
        self.max_scroll = deck::max_scroll(live.len(), width);
        self.scroll = self.scroll.clamp(0.0, self.max_scroll);
        let l = deck::layout(live.len(), width, self.scroll);
        for (slot, &i) in l.cards.iter().zip(&live) {
            self.cards[i].pose.place(*slot, snap);
        }
        self.add.place(l.add, snap);
        if let Some(ui) = self.ui() {
            ui.set_task_count(self.open_count() as i32);
            ui.set_deck_scroll_fraction(if self.max_scroll > 0.0 { self.scroll / self.max_scroll } else { 0.0 });
            let content = width + self.max_scroll;
            ui.set_deck_view_fraction(if content > 0.0 { (width / content).min(1.0) } else { 1.0 });
        }
        self.wake();
    }

    fn scroll_to_fraction(&mut self, f: f32) {
        self.scroll = f.clamp(0.0, 1.0) * self.max_scroll;
        self.relayout(false);
    }

    fn bump_count(&mut self) {
        self.count_scale.set(1.35);
        self.count_scale.to(1.0, BOUNCY);
        self.wake();
    }

    fn card(&mut self, id: i64) -> Option<&mut Card> {
        self.cards.iter_mut().find(|c| c.task.id == id)
    }

    fn toggle(&mut self, id: i64) {
        let now = Instant::now();
        let unix = unix_now();
        let Some(c) = self.card(id) else { return };
        if c.leaving {
            return;
        }
        let done = c.task.done_at.is_none();
        c.task.done_at = done.then_some(unix);
        c.dirty = true;
        c.pose.press.set(if done { 0.95 } else { 0.97 });
        c.pose.press.to(1.0, BOUNCY);
        c.leave_at = done.then_some(now + LEAVE_DELAY);
        if let Err(e) = tasks::set_done(&self.store, id, done, unix) {
            eprintln!("tasks: could not save: {e}");
        }
        if let Some(ui) = self.ui() {
            ui.set_task_count(self.open_count() as i32);
        }
        self.bump_count();
    }

    fn hover(&mut self, id: i64, on: bool) {
        if let Some(c) = self.card(id) {
            c.pose.hovered = on;
            let lift = if on { c.pose.lift() } else { 0.0 };
            c.pose.hover_y.to(lift, HOVER);
        }
        self.wake();
    }

    fn press(&mut self, id: i64, down: bool) {
        if let Some(c) = self.card(id) {
            if down { c.pose.press.to(CARD_PRESS, PRESS) } else { c.pose.press.to(1.0, BOUNCY) }
        }
        self.wake();
    }

    fn add_hover(&mut self, on: bool) {
        self.add.hovered = on && !self.add_open;
        let lift = if self.add.hovered { self.add.lift() } else { 0.0 };
        self.add.hover_y.to(lift, HOVER);
        self.wake();
    }

    fn add_press(&mut self, down: bool) {
        if down { self.add.press.to(CARD_PRESS, PRESS) } else { self.add.press.to(1.0, BOUNCY) }
        self.wake();
    }

    fn open(&mut self) {
        if self.add_open {
            return;
        }
        if let Some(ui) = self.ui() {
            ui.set_new_priority(2);
            ui.set_new_category(0);
        }
        self.add_open = true;
        self.add.hovered = false;
        self.add.press.set(1.0);
        self.add.hover_y.to(0.0, HOVER);
        self.add.scale.set(self.add.scale.pos * 0.92);
        // Bring the add card all the way out of the stack.
        self.scroll = f32::MAX;
        self.relayout(false);
        self.sync();
        if let Some(ui) = self.ui() {
            ui.invoke_focus_new_task();
        }
    }

    fn close(&mut self) {
        if let Some(ui) = self.ui() {
            ui.set_new_title(SharedString::new());
            ui.set_new_body(SharedString::new());
        }
        self.add_open = false;
        self.relayout(false);
    }

    /// Esc: the draft closes at once and the card springs straight back to the + card.
    fn discard(&mut self) {
        if !self.add_open {
            return;
        }
        self.close();
        self.add.scale.set(0.94);
        self.sync();
    }

    /// Empty name or failed save: a quick sideways shake (no rotation, see the module note).
    fn shake(&mut self) {
        self.add.x.kick(600.0, SHAKE);
        self.wake();
    }

    fn commit(&mut self) {
        let Some(ui) = self.ui() else { return };
        if !self.add_open {
            return;
        }
        let title = ui.get_new_title().trim().to_string();
        if title.is_empty() {
            self.shake();
            return;
        }
        let new = NewTask {
            title,
            body: ui.get_new_body().trim().to_string(),
            category: Category::ALL[ui.get_new_category().clamp(0, 2) as usize],
            priority: ui.get_new_priority().clamp(1, 3) as u8,
            due_date: Some(self.today.clone()),
        };
        let task = match tasks::add(&self.store, &new, unix_now()) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("tasks: could not save: {e}");
                self.shake();
                return;
            }
        };

        // Insert in deck order; the new card starts where the form was and springs into its slot.
        let at = self
            .cards
            .iter()
            .position(|c| c.task.deck_order() > task.deck_order())
            .unwrap_or(self.cards.len());
        let mut card = Card::new(task);
        card.pose.x.set(self.add.x.pos);
        card.pose.scale.set(0.9);
        card.pose.z = 250.0;
        self.content.insert(at, card.content(&self.today));
        self.motion.insert(at, card.pose.motion());
        self.cards.insert(at, card);

        self.close();
        self.add.scale.set(0.4);
        self.add.scale.to(1.0, BOUNCY);
        self.bump_count();
    }

    fn category_picked(&mut self) {
        self.add.scale.set(0.97);
        self.add.scale.to(1.0, BOUNCY);
        self.wake();
    }

    fn wake(&mut self) {
        if self.running {
            return;
        }
        self.running = true;
        self.last_tick = Instant::now();
        if let Some(ui) = self.ui() {
            ui.set_animating(true);
        }
    }

    /// Called once per rendered frame while `animating` is on.
    pub fn frame(&mut self) {
        if self.running {
            self.tick();
        }
    }

    fn tick(&mut self) {
        let now = Instant::now();
        let dt = (now - self.last_tick).as_secs_f32().min(0.05);
        self.last_tick = now;
        let mut busy = false;
        let mut relayout = false;

        for c in &mut self.cards {
            if c.enter_at.is_some_and(|t| now >= t) {
                c.enter_at = None;
                c.pose.y.to(0.0, BOUNCY);
            }
            if c.leave_at.is_some_and(|t| now >= t) {
                c.leave_at = None;
                c.leaving = true;
                c.pose.z = 400.0;
                c.pose.y.to(DROP, LAYOUT);
                relayout = true;
            }
            busy |= c.enter_at.is_some() || c.leave_at.is_some();
        }
        if relayout {
            self.relayout(false);
            self.bump_count();
        }

        for c in &mut self.cards {
            for s in c.pose.springs() {
                busy |= s.step(dt);
            }
        }
        for s in self.add.springs() {
            busy |= s.step(dt);
        }
        busy |= self.count_scale.step(dt);

        // Cards that dropped out of sight leave the model (no need to wait for the spring to settle).
        let mut i = 0;
        while i < self.cards.len() {
            if self.cards[i].leaving && self.cards[i].pose.y.pos >= DROP - 20.0 {
                self.cards.remove(i);
                self.content.remove(i);
                self.motion.remove(i);
            } else {
                i += 1;
            }
        }

        self.sync();
        if !busy {
            self.running = false;
            if let Some(ui) = self.ui() {
                ui.set_animating(false);
            }
        }
    }

    /// Due labels ("Today", "Overdue") count from the new date.
    fn new_day(&mut self, day: time::Date) {
        self.today = day.to_string();
        for c in &mut self.cards {
            c.dirty = true;
        }
        self.sync();
    }

    fn sync(&mut self) {
        for (i, c) in self.cards.iter_mut().enumerate() {
            if c.dirty {
                c.dirty = false;
                let d = c.content(&self.today);
                if self.content.row_data(i).as_ref() != Some(&d) {
                    self.content.set_row_data(i, d);
                }
            }
            let m = c.pose.motion();
            if self.motion.row_data(i).as_ref() != Some(&m) {
                self.motion.set_row_data(i, m);
            }
        }
        if let Some(ui) = self.ui() {
            let m = self.add.motion();
            ui.set_add_card(AddCardData { x: m.x, y: m.y, scale: m.scale, z: m.z, open: self.add_open });
            ui.set_count_scale(self.count_scale.pos);
        }
    }
}

pub fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::due_label;

    #[test]
    fn due_labels() {
        assert_eq!(due_label(None, "2026-11-14"), "");
        assert_eq!(due_label(Some("2026-11-14"), "2026-11-14"), "Today");
        assert_eq!(due_label(Some("2026-11-16"), "2026-11-14"), "Due Mon 16 Nov");
        assert_eq!(due_label(Some("2026-11-10"), "2026-11-14"), "Overdue · Tue 10 Nov");
    }
}
