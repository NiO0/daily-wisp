// Spring motion for the mockups: press/release squish, hover lift, toggles and checkboxes that pop,
// plus a tiny API (window.Spring) the pages use for layout moves.
// One requestAnimationFrame loop that only runs while something is still moving: idle = zero frames (handover: CPU budget).
// Load after shell.js and mock.js.
(function () {
  const reduce = matchMedia('(prefers-reduced-motion: reduce)').matches;

  // k = stiffness, c = damping (mass 1). Lower damping = more overshoot.
  const PRESETS = {
    press:  { k: 900, c: 60 },   // squish in: fast, critically damped, no overshoot
    bouncy: { k: 520, c: 15 },   // release / pop: visible overshoot
    hover:  { k: 420, c: 22 },
    layout: { k: 300, c: 25 },   // cards sliding into new slots
    shake:  { k: 1100, c: 14 }
  };
  const DEFAULTS = { x: 0, y: 0, hy: 0, s: 1, ps: 1, r: 0, o: 1 };
  const FINE = { s: 1, ps: 1, o: 1 }; // unitless keys settle at a tighter tolerance
  const bodies = new Set();
  let raf = 0, last = 0;

  const body = el => el._spring || (el._spring = { el, x: {}, v: {}, t: {}, p: {}, onRest: null });
  const val = (b, k) => (k in b.x ? b.x[k] : DEFAULTS[k]);

  function render(b) {
    const x = val(b, 'x'), y = val(b, 'y') + val(b, 'hy'), s = val(b, 's') * val(b, 'ps'), r = val(b, 'r');
    // Clear the transform at rest so the element does not keep its own stacking context (sidebar tooltips).
    b.el.style.transform = (x || y || r || s !== 1)
      ? `translate(${x.toFixed(2)}px, ${y.toFixed(2)}px) scale(${s.toFixed(4)}) rotate(${r.toFixed(2)}deg)` : '';
    if ('o' in b.x) b.el.style.opacity = Math.min(1, Math.max(0, b.x.o)).toFixed(3);
    if ('w' in b.x) b.el.style.width = b.x.w.toFixed(2) + 'px';
  }

  function step(now) {
    const dt = Math.min(0.05, (now - last) / 1000 || 1 / 60);
    last = now;
    const n = Math.ceil(dt / 0.004), h = dt / n;
    for (const b of bodies) {
      let moving = false;
      for (const k in b.t) {
        const { k: K, c: C } = b.p[k];
        for (let i = 0; i < n; i++) { b.v[k] += (-K * (b.x[k] - b.t[k]) - C * b.v[k]) * h; b.x[k] += b.v[k] * h; }
        const tol = FINE[k] ? 0.0005 : 0.05;
        if (Math.abs(b.x[k] - b.t[k]) < tol && Math.abs(b.v[k]) < tol * 10) { b.x[k] = b.t[k]; b.v[k] = 0; }
        else moving = true;
      }
      render(b);
      if (!moving) { bodies.delete(b); const cb = b.onRest; b.onRest = null; cb && cb(); }
    }
    raf = bodies.size ? requestAnimationFrame(step) : 0;
  }
  const wake = () => { if (!raf) { last = performance.now(); raf = requestAnimationFrame(step); } };

  const Spring = {
    // Animate keys (x, y, hy, s, ps, r, o, w) toward targets. Interruptible: velocity carries over.
    to(el, targets, preset = 'layout', onRest) {
      const b = body(el), p = typeof preset === 'string' ? PRESETS[preset] : preset;
      for (const k in targets) {
        if (!(k in b.x)) { b.x[k] = k === 'w' ? el.getBoundingClientRect().width : DEFAULTS[k]; b.v[k] = 0; }
        b.t[k] = targets[k]; b.p[k] = p;
        if (reduce) { b.x[k] = b.t[k]; b.v[k] = 0; }
      }
      b.onRest = onRest || null;
      if (reduce) { render(b); bodies.delete(b); onRest && onRest(); return; }
      bodies.add(b); wake();
    },
    // Jump without animating (start positions).
    set(el, values) {
      const b = body(el);
      for (const k in values) { b.x[k] = b.t[k] = values[k]; b.v[k] = 0; b.p[k] = b.p[k] || PRESETS.layout; }
      render(b);
    },
    // Add velocity to a key (shake, bump) and let it settle back to its current target.
    kick(el, key, velocity, preset = 'bouncy') {
      if (reduce) return;
      const b = body(el);
      if (!(key in b.x)) { b.x[key] = b.t[key] = DEFAULTS[key]; b.v[key] = 0; }
      b.v[key] += velocity; b.p[key] = PRESETS[preset];
      bodies.add(b); wake();
    },
    // Squash to `from` and spring back to 1 with overshoot.
    pop(el, from = 0.7) { if (!reduce) { Spring.set(el, { s: from }); Spring.to(el, { s: 1 }, 'bouncy'); } },
    get: (el, k) => val(body(el), k)
  };
  window.Spring = Spring;

  // Same spring as a CSS easing, for things that are cheaper as plain transitions (toggle knob).
  (function cssSpring({ k, c } = { k: 380, c: 17 }) {
    let x = 0, v = 0, t = 0;
    const h = 1 / 600, pts = [];
    while (t < 2 && (t < 0.05 || Math.abs(1 - x) > 0.001 || Math.abs(v) > 0.01)) {
      if (Math.round(t / h) % 10 === 0) pts.push(x);
      v += (-k * (x - 1) - c * v) * h; x += v * h; t += h;
    }
    pts.push(1);
    const root = document.documentElement.style;
    root.setProperty('--ease-spring', `linear(${pts.map(p => +p.toFixed(4)).join(', ')})`);
    root.setProperty('--dur-spring', reduce ? '0ms' : Math.round(t * 1000) + 'ms');
  })();

  // ---------- Press: squish on pointerdown, bounce back on release ----------
  const PRESS = 'button, .chip, .checkbox, .toggle, .task-check, .pill-row, .set, .task, .add-card:not(.open), .day:not(.blank), .channel-row, .list-row, .feed-card, .seg button';
  let pressed = null;
  document.addEventListener('pointerdown', e => {
    if (e.button !== 0 || e.target.closest('input, textarea, select, .add-card.open .task-form')) return;
    const el = e.target.closest(PRESS);
    if (!el || el.matches('[disabled], .disabled')) return;
    const r = el.getBoundingClientRect();
    // Small things squish more than big cards, so every press reads as roughly the same few pixels.
    Spring.to(el, { ps: Math.max(0.88, 1 - 10 / Math.max(r.width, r.height)) }, 'press');
    pressed = el;
  });
  const release = () => { if (pressed) { Spring.to(pressed, { ps: 1 }, 'bouncy'); pressed = null; } };
  document.addEventListener('pointerup', release);
  document.addEventListener('pointercancel', release);
  document.addEventListener('pointerout', e => { if (pressed && !pressed.contains(e.relatedTarget)) release(); });

  // ---------- Hover: cards lift a little; data-lift overrides the distance ----------
  const HOVER = '.task, .feed-card, .add-card:not(.open), .step, .nav-btn, .settings-btn';
  let hovered = null;
  const lift = el => el.matches('.nav-btn, .settings-btn') ? { ps: 1.08 } : { hy: +(el.dataset.lift || -4) };
  const unlift = el => el.matches('.nav-btn, .settings-btn') ? { ps: 1 } : { hy: 0 };
  document.addEventListener('pointerover', e => {
    const el = e.target.closest(HOVER);
    if (el === hovered) return;
    if (hovered && hovered !== pressed) Spring.to(hovered, unlift(hovered), 'hover');
    hovered = el;
    if (el && el !== pressed) Spring.to(el, lift(el), 'hover');
  });
  document.addEventListener('pointerout', e => {
    if (hovered && !e.relatedTarget) { Spring.to(hovered, unlift(hovered), 'hover'); hovered = null; }
  });

  // ---------- Click behaviours that make the static sheets feel alive ----------
  document.addEventListener('click', e => {
    const t = e.target;
    let el;
    if ((el = t.closest('.task-check'))) {
      const task = el.closest('.task'), done = !task.classList.contains('done');
      task.classList.toggle('done', done);
      el.setAttribute('aria-checked', done);
      Spring.pop(el, done ? 0.55 : 0.8);
      Spring.kick(task, 'r', done ? 40 : -20);
      task.dispatchEvent(new CustomEvent('taskdone', { bubbles: true, detail: { done } }));
    } else if ((el = t.closest('.pill-row'))) {
      const on = el.classList.toggle('done');
      const cb = el.querySelector('.checkbox');
      if (cb) { cb.classList.toggle('on', on); Spring.pop(cb, 0.5); }
    } else if ((el = t.closest('.checkbox'))) {
      el.classList.toggle('on');
      Spring.pop(el, 0.5);
    } else if ((el = t.closest('.toggle')) && !el.classList.contains('disabled')) {
      el.classList.toggle('on');
      Spring.kick(el, 'r', el.classList.contains('on') ? 30 : -30);
    } else if ((el = t.closest('.seg button'))) {
      el.parentElement.querySelectorAll('button').forEach(b => b.classList.toggle('on', b === el));
      Spring.pop(el, 0.85);
    } else if ((el = t.closest('.cal-grid .day:not(.blank)'))) {
      el.closest('.cal-grid').querySelectorAll('.day.selected').forEach(d => d.classList.remove('selected'));
      el.classList.add('selected');
      Spring.pop(el.querySelector('span'), 0.6);
    }
  });
})();
