//! Task deck layout, cards already in deck order (work, lifestyle, entertainment; priority within each).
//! (Figma "Frame 7" / "Frame 8", nodes 68:56 and 68:57).
//!
//! Every task, plus the add card at the end, has a natural slot in one row of full-size cards.
//! Cards whose slot runs past the right edge of the deck do not get cut off: they wait in a small
//! stack pinned to the right edge, each layer smaller and darker. Scrolling pulls them out of the
//! stack one by one, growing back to full size in their normal slot. At the end of the scroll
//! every card is full size. Pure function of (count, width, scroll) so it can be tested.

pub const CARD_W: f32 = 222.0;
pub const GAP: f32 = 24.0;
const PITCH: f32 = CARD_W + GAP;
/// Scale of the front stack layer (Figma: 200 x 244 of 222 x 271); each layer behind is smaller.
const FRONT: f32 = 0.9;
const STEP: f32 = 0.86;
const MIN_SCALE: f32 = 0.5;
/// Right edges of stack layers step this far apart (Figma: 24); squeezed when there are many.
const PEEK: f32 = 24.0;
const MAX_STACK_W: f32 = 72.0;
/// How far past the edge a card is still "coming out" of the stack, blending size and color.
const BLEND: f32 = 120.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Slot {
    /// Left edge in deck (viewport) coordinates; cards scale from their bottom-left corner.
    pub x: f32,
    pub scale: f32,
    /// 0 = full card, 1 = front stack layer color, 2 = back layer color; fractional while blending.
    pub tint: f32,
    /// Stack rank, front to back (0 for full cards). Drives z order.
    pub depth: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    /// One per task, in priority order.
    pub cards: Vec<Slot>,
    pub add: Slot,
    /// Scroll range: 0 ..= max_scroll.
    pub max_scroll: f32,
}

pub fn max_scroll(n_tasks: usize, width: f32) -> f32 {
    let content = (n_tasks + 1) as f32 * PITCH - GAP;
    (content - width).max(0.0)
}

pub fn layout(n_tasks: usize, width: f32, scroll: f32) -> Layout {
    let max = max_scroll(n_tasks, width);
    let scroll = scroll.clamp(0.0, max);
    let items = n_tasks + 1; // tasks, then the add card

    // How far each item's natural slot runs past the right edge.
    let natural: Vec<f32> = (0..items).map(|i| i as f32 * PITCH - scroll).collect();
    let over: Vec<f32> = natural.iter().map(|x| x + CARD_W - width).collect();
    // Only tasks form the visible layers; the add card, when it is also waiting, tucks in behind
    // the back layer (or is the only layer once every task is out).
    let stacked: Vec<usize> = (0..items).filter(|&i| over[i] > 0.0).collect();
    let m = stacked.iter().filter(|&&i| i < n_tasks).count();
    let peek = if m > 1 { PEEK.min(MAX_STACK_W / (m - 1) as f32) } else { PEEK };

    let mut slots: Vec<Slot> = natural
        .iter()
        .map(|&x| Slot { x, scale: 1.0, tint: 0.0, depth: 0 })
        .collect();
    for (rank, &i) in stacked.iter().enumerate() {
        // Pinned layer: the back layer touches the right edge, front layers step left.
        let s = (FRONT * STEP.powi(rank as i32)).max(MIN_SCALE);
        let right = if rank < m { width - peek * (m - 1 - rank) as f32 } else { width };
        let tint = if rank == 0 { 1.0 } else { 2.0 };
        // The front layer blends from its stack pose to its natural slot over the last BLEND px.
        let t = if rank == 0 { (over[i] / BLEND).min(1.0) } else { 1.0 };
        let lerp = |a: f32, b: f32| a + (b - a) * t;
        let scale = lerp(1.0, s);
        let right = lerp(width, right);
        slots[i] = Slot { x: right - CARD_W * scale, scale, tint: lerp(0.0, tint), depth: rank + 1 };
    }
    let add = slots.pop().expect("add card slot");
    Layout { cards: slots, add, max_scroll: max }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: f32 = 765.0; // tasks panel inner width (805 - 2 x 20)

    fn right(s: &Slot) -> f32 {
        s.x + CARD_W * s.scale
    }

    #[test]
    fn frame_7_at_rest_three_full_cards_and_a_pinned_stack() {
        let l = layout(5, W, 0.0);
        for (i, s) in l.cards.iter().take(3).enumerate() {
            assert_eq!((s.x, s.scale, s.depth), (i as f32 * PITCH, 1.0, 0));
        }
        let stack: Vec<&Slot> = l.cards[3..].iter().chain([&l.add]).collect();
        assert!(stack.iter().all(|s| s.depth > 0));
        // Front layer 0.9 (Figma 200/222), each layer smaller, back layer on the right edge.
        assert!((stack[0].scale - 0.9).abs() < 1e-4);
        assert!(stack.windows(2).all(|w| w[1].scale < w[0].scale && right(w[1]) >= right(w[0])));
        // Figma: task layers' right edges at W - 24 and W; the add card hides behind the back one.
        assert!((right(stack[0]) - (W - 24.0)).abs() < 1e-3);
        assert!((right(stack[1]) - W).abs() < 1e-3 && (right(stack[2]) - W).abs() < 1e-3);
        // The stack peeks out from behind the third card.
        assert!(right(stack[0]) > right(&l.cards[2]));
    }

    #[test]
    fn frame_8_at_the_end_every_card_is_full_size_with_even_spacing() {
        let max = max_scroll(5, W);
        let l = layout(5, W, max);
        let all: Vec<&Slot> = l.cards.iter().chain([&l.add]).collect();
        assert!(all.iter().all(|s| s.scale == 1.0 && s.depth == 0 && s.tint == 0.0));
        assert!(all.windows(2).all(|w| (w[1].x - w[0].x - PITCH).abs() < 1e-3));
        assert!((right(&l.add) - W).abs() < 1e-3, "add card ends at the right edge");
    }

    #[test]
    fn scrolling_pulls_cards_out_continuously() {
        // No jumps in the front card's size or position as it leaves the stack.
        let mut prev = layout(5, W, 0.0).cards[3];
        let mut s = 0.0;
        while s <= max_scroll(5, W) {
            let cur = layout(5, W, s).cards[3];
            assert!((cur.scale - prev.scale).abs() < 0.02, "scale jump at scroll {s}");
            assert!((right(&cur) - right(&prev)).abs() < 8.0, "position jump at scroll {s}");
            prev = cur;
            s += 1.0;
        }
        assert_eq!(prev.scale, 1.0);
    }

    #[test]
    fn short_lists_need_no_scroll_or_stack() {
        assert_eq!(max_scroll(2, W), 0.0);
        let l = layout(2, W, 50.0);
        assert!(l.cards.iter().all(|s| s.depth == 0));
        assert_eq!(l.add.x, 2.0 * PITCH);
    }

    #[test]
    fn many_tasks_keep_the_stack_compact() {
        let l = layout(15, W, 0.0);
        let front = l.cards.iter().find(|s| s.depth == 1).unwrap();
        assert!(right(front) >= W - MAX_STACK_W - 1e-3);
        assert!(l.cards.iter().all(|s| s.scale >= MIN_SCALE));
    }
}
