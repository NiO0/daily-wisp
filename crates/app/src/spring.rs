//! Damped springs, the same model and presets as the mockups' `ui/juice.js`, so the app feels the same.
//! Interruptible: retargeting keeps the current velocity.

#[derive(Debug, Clone, Copy)]
pub struct Preset {
    /// Stiffness.
    pub k: f32,
    /// Damping (mass 1). Lower = more overshoot.
    pub c: f32,
}

/// Squish in: fast, critically damped (c = 2·√k), so no overshoot.
pub const PRESS: Preset = Preset { k: 900.0, c: 60.0 };
/// Release / pop: visible overshoot.
pub const BOUNCY: Preset = Preset { k: 520.0, c: 15.0 };
pub const HOVER: Preset = Preset { k: 420.0, c: 22.0 };
/// Cards sliding into new slots.
pub const LAYOUT: Preset = Preset { k: 300.0, c: 25.0 };
pub const SHAKE: Preset = Preset { k: 1100.0, c: 14.0 };

/// Integration step; small enough to stay stable at the stiffest preset.
const STEP: f32 = 0.004;

#[derive(Debug, Clone, Copy)]
pub struct Spring {
    pub pos: f32,
    pub vel: f32,
    pub target: f32,
    preset: Preset,
    /// Settle tolerance: ~0.05 for pixels, finer for unitless values like scale and opacity.
    tol: f32,
}

impl Spring {
    pub fn px(v: f32) -> Self {
        Spring { pos: v, vel: 0.0, target: v, preset: LAYOUT, tol: 0.05 }
    }

    pub fn unit(v: f32) -> Self {
        Spring { tol: 0.0005, ..Spring::px(v) }
    }

    pub fn to(&mut self, target: f32, preset: Preset) {
        self.target = target;
        self.preset = preset;
    }

    /// Jump without animating.
    pub fn set(&mut self, v: f32) {
        self.pos = v;
        self.target = v;
        self.vel = 0.0;
    }

    /// Add velocity and let it settle back to the current target (shake, wobble).
    pub fn kick(&mut self, velocity: f32, preset: Preset) {
        self.vel += velocity;
        self.preset = preset;
    }

    pub fn is_moving(&self) -> bool {
        (self.pos - self.target).abs() >= self.tol || self.vel.abs() >= self.tol * 10.0
    }

    /// Advances by `dt` seconds. Returns true while still moving.
    pub fn step(&mut self, dt: f32) -> bool {
        if !self.is_moving() {
            self.pos = self.target;
            self.vel = 0.0;
            return false;
        }
        let n = (dt / STEP).ceil().max(1.0);
        let h = dt / n;
        let Preset { k, c } = self.preset;
        for _ in 0..n as u32 {
            self.vel += (-k * (self.pos - self.target) - c * self.vel) * h;
            self.pos += self.vel * h;
        }
        if self.is_moving() {
            true
        } else {
            self.pos = self.target;
            self.vel = 0.0;
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(s: &mut Spring) -> (f32, usize) {
        let mut peak = s.pos;
        let mut frames = 0;
        while s.step(1.0 / 60.0) {
            peak = peak.max(s.pos);
            frames += 1;
            assert!(frames < 600, "spring never settled");
        }
        (peak, frames)
    }

    #[test]
    fn settles_exactly_on_target() {
        let mut s = Spring::px(0.0);
        s.to(100.0, LAYOUT);
        run(&mut s);
        assert_eq!(s.pos, 100.0);
        assert!(!s.is_moving());
    }

    #[test]
    fn bouncy_overshoots_press_does_not() {
        let mut b = Spring::unit(0.9);
        b.to(1.0, BOUNCY);
        assert!(run(&mut b).0 > 1.01);
        let mut p = Spring::unit(1.0);
        p.to(1.1, PRESS);
        assert!(run(&mut p).0 <= 1.1 + 1e-3);
    }

    #[test]
    fn kick_returns_to_rest() {
        let mut s = Spring::px(0.0);
        s.kick(140.0, SHAKE);
        assert!(s.step(1.0 / 60.0));
        run(&mut s);
        assert_eq!(s.pos, 0.0);
    }

    #[test]
    fn idle_spring_reports_not_moving() {
        assert!(!Spring::px(3.0).step(1.0 / 60.0));
    }
}
