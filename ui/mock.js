// Fixtures (shapes follow handover section 8) + small render helpers for the mockups.
// "Today" in every mockup is Saturday 2026-11-14.
window.FX = {
  today: '2026-11-14',
  youtube: [
    { channel: 'Kurzgesagt – In a Nutshell', title: 'What Happens If You Fall Into a Black Hole?', when: '2 hours ago', duration: '12:32', thumb: true },
    { channel: 'Japanese Ammo with Misa', title: 'Every Japanese Particle Explained in One Video (は, が, を, に, で, へ, と, も, の, や, から, まで, より) — the complete beginner-to-intermediate guide', when: '3 hours ago', duration: '1:04:18', thumb: true },
    { channel: 'Easy French', title: 'Que pensent les Parisiens du métro ? | Easy French 214', when: '5 hours ago', duration: '18:05', thumb: false },
    { channel: 'Jeff Nippard', title: 'The Smartest Way To Do Push-Ups (Progression Plan)', when: 'Yesterday', duration: '14:47', thumb: true, watched: 0.4 },
    { channel: 'Ragnarok Throwback', title: 'Prontera Night Market Ambience (3 hours)', when: 'Yesterday', duration: '3:00:00', thumb: true },
    { channel: 'Tom Scott Plus', title: 'Lateral: Why do buses come in threes?', when: '2 days ago', duration: '41:12', thumb: true, watched: 1 },
    { channel: 'Pasta Grannies', title: 'Lucia makes Cavatelli with Broccoli Rabe', when: '2 days ago', duration: '7:58', thumb: true },
    { channel: 'A Channel With A Really Quite Long Name Indeed', title: 'Short', when: '3 days ago', duration: '0:58', thumb: true },
    { channel: 'Hydraulic Press Channel', title: 'Crushing a Diamond with a 150-ton Press', when: '4 days ago', duration: '9:11', thumb: false, failed: true }
  ],
  twitch: [
    { channel: 'Shroud', title: 'chill ranked grind, then maybe that new survival game', when: 'for 2h 14m', viewers: '18.4k', live: true },
    { channel: 'japanesewithkaname', title: '日本語で雑談 — slow Japanese chat for learners | !anki !discord', when: 'for 47m', viewers: '1.2k', live: true },
    { channel: 'MinecraftBuilds_Kaz', title: 'Building a whole medieval city block by block — day 41', when: 'for 5h 02m', viewers: '864', live: true },
    { channel: 'kiwo', title: 'cozy sunday art stream', when: 'for 12m', viewers: '73', live: true },
    { channel: 'Shroud', title: 'Ranked grind + viewer games', when: '2 hours ago', duration: '6:41:10' },
    { channel: 'MinecraftBuilds_Kaz', title: 'Day 40: The cathedral roof (finally)', when: 'Yesterday', duration: '4:12:55' },
    { channel: 'gamesdonequick', title: 'Awesome Games Done Quick — Highlights', when: '3 days ago', duration: '2:03:44', watched: 0.7 },
    { channel: 'kiwo', title: 'Drawing your OCs (submissions open)', when: '4 days ago', duration: '3:20:01' }
  ],
  tasks: [
    { title: 'Finish Q4 slide deck', category: 'work', priority: 1, body: 'Merge the metrics from Lina, add the hiring plan slide, send to Omar before Monday standup.', due: 'Due Mon 16 Nov' },
    { title: 'Book dentist appointment', category: 'lifestyle', priority: 2, body: 'Call the clinic on Al Olaya St. Ask for a Saturday morning slot if possible.', due: 'Today' },
    { title: 'Finish Elden Ring DLC boss', category: 'entertainment', priority: 3, body: 'Messmer, phase 2. Try the bleed build with the frost pot.', due: 'This week' },
    { title: 'Reply to landlord', category: 'lifestyle', priority: 2, body: 'About the AC service visit.', due: 'Today' },
    { title: 'Review PR #482', category: 'work', priority: 1, body: 'Feed cache eviction.', due: 'Today' }
  ],
  workout: [
    { name: 'Push-ups', level: 'Diamond', target: '3 × 6–10', sets: [8, 8, null], unit: '' },
    { name: 'Pull-ups', level: 'Negatives', target: '3 × 5–8', sets: [6, 5, 5], unit: '', done: true },
    { name: 'Goblet squat', level: '', target: '3 × 8–12', sets: [null, null, null], unit: '16 kg' }
  ],
  groceries: [
    { name: 'Eggs', qty: '12' }, { name: 'Greek yogurt', qty: '2' }, { name: 'Spinach', checked: true },
    { name: 'Chicken thighs', qty: '1 kg' }, { name: 'Rice', checked: true }, { name: 'Lemons', qty: '4' }, { name: 'Oat milk' }
  ],
  // Calendar meaning (decision, see interaction notes): blue = deadline, star = occasion,
  // green dot = workout done, red dot = planned workout missed.
  month: { year: 2026, month: 10, today: 14, deadlines: [5, 12, 16, 19], star: [26], green: [2, 4, 9, 11], red: [6] }
};

window.MK = {
  esc: s => String(s).replace(/[&<>"]/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c])),

  // Monday-first month grid generated from real dates.
  calendar({ year, month, today, deadlines = [], star = [], green = [], red = [], selected } = FX.month, opts = {}) {
    const first = new Date(year, month, 1);
    const days = new Date(year, month + 1, 0).getDate();
    const lead = (first.getDay() + 6) % 7;
    const name = first.toLocaleString('en-GB', { month: 'long' });
    let cells = ['Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat', 'Sun'].map(d => `<div class="wd">${d}</div>`).join('');
    for (let i = 0; i < lead; i++) cells += '<div class="day blank"></div>';
    for (let d = 1; d <= days; d++) {
      const c = ['day'];
      if (d === today) c.push('today');
      if (deadlines.includes(d)) c.push('hl');
      if (green.includes(d)) c.push('dg');
      if (red.includes(d)) c.push('dr');
      if (d === selected) c.push('selected');
      const s = star.includes(d);
      if (s) c.push('star');
      cells += `<div class="${c.join(' ')}"><span>${s ? `<b>${d}</b>` : d}</span></div>`;
    }
    return `<div class="cal ${opts.cls || ''}" style="${opts.style || ''}">
      <div class="cal-head">${icon('calendar')}<span class="m">${name} ${year}</span>
        <div class="nav2"><button aria-label="Previous month">${icon('chevronLeft')}</button><button aria-label="Next month">${icon('chevronRight')}</button></div></div>
      <div class="cal-grid">${cells}</div></div>`;
  },

  feedCard(v, { platform = 'yt', state = '' } = {}) {
    const e = MK.esc;
    const badge = v.live
      ? `<span class="badge">Live <span class="dot"></span>${v.viewers ? ` <span>${v.viewers}</span>` : ''}</span>`
      : v.duration ? `<span class="badge">${v.duration}</span>` : '';
    const thumb = v.failed
      ? `<div class="thumb failed">${icon('warning')}${badge}</div>`
      : `<div class="thumb">${v.thumb === false ? '' : ''}${badge}${v.watched ? `<div class="progress" style="--prog:var(--accent-${platform === 'tw' ? 'twitch' : 'youtube'})"><i style="width:${v.watched * 100}%"></i></div>` : ''}
          <div class="card-actions"><button aria-label="Mark watched">${icon('check')}</button><button aria-label="Hide">${icon('hide')}</button></div></div>`;
    const cls = ['feed-card', platform, state, v.watched === 1 ? 'watched' : ''].join(' ');
    return `<article class="${cls}">${thumb}
      <div><div class="meta"><span class="ch">${e(v.channel)}</span><span class="when">${e(v.when)}</span></div></div>
      <div class="vtitle">${e(v.title)}</div></article>`;
  },

  skeletonCard() {
    return `<article class="feed-card skeleton"><div class="thumb"></div>
      <div class="meta"><span class="skel line" style="width:110px"></span><span class="skel line" style="width:64px"></span></div>
      <div class="skel line" style="width:220px;height:14px;margin-top:-4px"></div></article>`;
  },

  task(t, { done = false } = {}) {
    const e = MK.esc;
    return `<div class="task ${t.category}${done ? ' done' : ''}"><div class="task-head"><div class="task-title">${e(t.title)}</div>
      <span class="task-check" role="checkbox" aria-checked="${done}">${icon('check')}</span></div>
      <div class="task-body">${e(t.body)}</div><div class="task-due">${e(t.due)}${t.priority ? MK.prio(t.priority) : ''}</div></div>`;
  },

  // 1 = high, 2 = medium, 3 = low
  prio(p) {
    const name = ['', 'High', 'Medium', 'Low'][p];
    return `<span class="task-prio" data-p="${p}" title="${name} priority" aria-label="${name} priority"><i></i><i></i><i></i></span>`;
  },

  companion(assets = '../assets', bubble) {
    return `<div class="companion" aria-hidden="true">
      ${bubble ? `<div class="bubble-text">${bubble}</div>` : `<img class="bubble" src="${assets}/companion-bubble.png" alt="">`}
      <img class="shadow" src="${assets}/companion-shadow.png" alt="">
      <img class="body" src="${assets}/companion-body.png" alt="">
      <img class="head" src="${assets}/companion-head.png" alt=""></div>`;
  }
};

// Fill any element that asks for generated content: <div data-mk="calendar"></div>
document.querySelectorAll('[data-mk]').forEach(el => {
  const kind = el.dataset.mk;
  const arg = el.dataset.arg ? JSON.parse(el.dataset.arg) : undefined;
  if (kind === 'calendar') el.outerHTML = MK.calendar({ ...FX.month, ...(arg || {}) }, { cls: el.className, style: el.getAttribute('style') || '' });
  if (kind === 'companion') el.outerHTML = MK.companion(el.dataset.assets, el.dataset.bubble);
});
