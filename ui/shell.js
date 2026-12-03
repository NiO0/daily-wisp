// Mockup shell: icon sprite + sidebar + title bar, generated per .frame from data attributes.
// <div class="frame" data-page="youtube" data-title="YouTube Feed" data-modules="home,youtube,twitch,workouts"
//      data-player="youtube" data-theme="ro-light">  ...  </div>
// Only the mockups use this file. A real toolkit build gets the same structure from the enabled-module list.
(function () {
  // 24px grid, 1.75 stroke, round caps/joins, optional 20% duotone fill (matches the Figma dumbbell).
  const ICONS = {
    // Figma originals (re-centered from the 42px nav button; glyph center was 21,19.74)
    home: ['9 7.74 24 24', '<path fill="currentColor" d="M12.53 18.2a.77.77 0 0 1-.77-.77v-6.16c0-.43.34-.77.77-.77h6.16c.43 0 .77.34.77.77v6.16c0 .43-.34.77-.77.77zm10.78 0a.77.77 0 0 1-.77-.77v-6.16c0-.43.34-.77.77-.77h6.16c.43 0 .77.34.77.77v6.16c0 .43-.34.77-.77.77zM12.53 28.98a.77.77 0 0 1-.77-.77v-6.16c0-.43.34-.77.77-.77h6.16c.43 0 .77.34.77.77v6.16c0 .43-.34.77-.77.77zm10.78 0a.77.77 0 0 1-.77-.77v-6.16c0-.43.34-.77.77-.77h6.16c.43 0 .77.34.77.77v6.16c0 .43-.34.77-.77.77z"/>'],
    youtube: ['9 7.74 24 24', '<path fill="currentColor" d="M30.18 15.36a2.45 2.45 0 0 0-1.68-1.61c-1.5-.4-7.5-.4-7.5-.4-2.5-.03-5.01.1-7.5.38a2.5 2.5 0 0 0-1.69 1.63c-.27 1.44-.4 2.91-.39 4.38-.01 1.47.12 2.94.39 4.39.11.38.32.73.62 1.01.3.28.66.49 1.07.59 1.52.4 7.5.4 7.5.4 2.5.03 5.01-.1 7.5-.38a2.45 2.45 0 0 0 1.68-1.61c.27-1.44.41-2.91.4-4.38.02-1.48-.11-2.96-.4-4.4zM19.09 22.47v-5.46l5 2.73z"/>'],
    twitch: ['9 7.74 24 24', '<path fill="currentColor" fill-rule="evenodd" d="M13.18 10.64 11.9 13.76v12.77h4.55v2.31h2.56l2.42-2.31h3.7l4.97-4.75V10.64zm15.21 10.32-2.84 2.72H21l-2.42 2.31v-2.31h-3.84V12.27h13.65zm-2.84-5.57v4.75h-1.71v-4.75zm-4.55 0v4.75h-1.71v-4.75z"/>'],
    workouts: ['9 7.74 24 24', '<g stroke="currentColor" stroke-width="1.74" stroke-linecap="round" stroke-linejoin="round" fill="none"><path fill="currentColor" fill-opacity=".2" d="M12.89 13.95v11.58h3.48V13.95zM25.63 13.95v11.58h3.48V13.95z"/><path d="M16.37 19.74h9.26M10 17.42v4.64M32 17.42v4.64"/></g>'],
    gear: ['15 15 30 30', '<path fill="currentColor" d="M30 36a6 6 0 1 0 0-12 6 6 0 0 0 0 12m0-9c1.63 0 3 1.37 3 3s-1.37 3-3 3-3-1.37-3-3 1.37-3 3-3"/><path fill="currentColor" d="m16.4 36.2 1.48 2.6c.79 1.37 2.69 1.89 4.06 1.1l.79-.46a12 12 0 0 0 2.82 1.67V42c0 1.65 1.33 3 2.97 3h2.97c1.64 0 2.97-1.35 2.97-3v-.9a12 12 0 0 0 2.82-1.66l.79.46c1.37.79 3.27.28 4.06-1.1l1.48-2.6a3 3 0 0 0-1.09-4.1l-.75-.43a12 12 0 0 0 0-3.34l.75-.44a3 3 0 0 0 1.09-4.1l-1.48-2.59c-.79-1.38-2.69-1.9-4.06-1.1l-.79.46a12 12 0 0 0-2.82-1.67V18c0-1.65-1.33-3-2.97-3h-2.97c-1.64 0-2.97 1.35-2.97 3v.9a12 12 0 0 0-2.82 1.66l-.79-.46c-1.37-.8-3.27-.28-4.06 1.1L16.4 23.8a3 3 0 0 0 1.08 4.1l.75.43a12 12 0 0 0 0 3.34l-.75.43a3 3 0 0 0-1.08 4.1m4.94-4.13a9 9 0 0 1 0-4.14 1.5 1.5 0 0 0-.7-1.66l-1.67-.97 1.48-2.6 1.7 1a1.5 1.5 0 0 0 1.77-.22 9 9 0 0 1 3.54-2.1 1.5 1.5 0 0 0 1.05-1.43V18h2.97v1.95c0 .66.42 1.24 1.05 1.43a9 9 0 0 1 3.54 2.1c.48.46 1.2.55 1.77.21l1.7-.99 1.48 2.6-1.67.97a1.5 1.5 0 0 0-.7 1.66 9 9 0 0 1 0 4.14 1.5 1.5 0 0 0 .7 1.66l1.67.97-1.48 2.6-1.7-1a1.5 1.5 0 0 0-1.77.22 9 9 0 0 1-3.54 2.1 1.5 1.5 0 0 0-1.05 1.43V42h-2.97v-1.95a1.5 1.5 0 0 0-1.05-1.43 9 9 0 0 1-3.54-2.1 1.5 1.5 0 0 0-1.77-.21l-1.7.99-1.48-2.6 1.67-.97c.56-.32.85-.99.7-1.66"/>'],
    back: ['0 0 24 24', '<g stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" fill="none"><path d="M8 5 3 10l5 5"/><path d="M3 10h8a10 10 0 0 1 10 10v1"/></g>'],

    // New icons, same idiom
    calendar: ['0 0 24 24', '<g stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" fill="none"><rect x="3.5" y="5" width="17" height="15.5" rx="2"/><path d="M8 3v4M16 3v4M3.5 10h17"/><path d="M8 14h.01M12 14h.01M16 14h.01M8 17h.01M12 17h.01"/></g>'],
    diary: ['0 0 24 24', '<g stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" fill="none"><path fill="currentColor" fill-opacity=".2" d="M5 4.5A1.5 1.5 0 0 1 6.5 3H19v15H6.5A1.5 1.5 0 0 0 5 19.5z"/><path d="M5 19.5A1.5 1.5 0 0 0 6.5 21H19v-3M9 7h6"/></g>'],
    controller: ['0 0 24 24', '<g stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" fill="none"><path fill="currentColor" fill-opacity=".2" d="M7 7h10a4 4 0 0 1 4 4l.5 5.5a2.3 2.3 0 0 1-4.1 1.6L15.5 16h-7l-1.9 2.1a2.3 2.3 0 0 1-4.1-1.6L3 11a4 4 0 0 1 4-4z"/><path d="M7.5 10.5v3M6 12h3M15.5 11h.01M17.5 13h.01"/></g>'],
    groceries: ['0 0 24 24', '<g stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" fill="none"><path fill="currentColor" fill-opacity=".2" d="M5 8h14l-1.2 11a1.7 1.7 0 0 1-1.7 1.5H7.9A1.7 1.7 0 0 1 6.2 19z"/><path d="M9 10V7a3 3 0 0 1 6 0v3"/></g>'],
    sliders: ['0 0 24 24', '<g stroke="currentColor" stroke-width="1.75" stroke-linecap="round" fill="none"><path d="M4 7h10M18 7h2M4 17h4M12 17h8"/><circle cx="16" cy="7" r="2"/><circle cx="10" cy="17" r="2"/></g>'],
    import: ['0 0 24 24', '<g stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" fill="none"><path d="M12 3v11M7.5 9.5 12 14l4.5-4.5"/><path d="M4 15v3.5A1.5 1.5 0 0 0 5.5 20h13a1.5 1.5 0 0 0 1.5-1.5V15"/></g>'],
    check: ['0 0 24 24', '<path d="m5 12.5 4.5 4.5L19 7.5" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" fill="none"/>'],
    warning: ['0 0 24 24', '<g stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" fill="none"><path fill="currentColor" fill-opacity=".2" d="M10.3 4.2 2.9 17.5A2 2 0 0 0 4.6 20.5h14.8a2 2 0 0 0 1.7-3L13.7 4.2a2 2 0 0 0-3.4 0z"/><path d="M12 9.5v4M12 17h.01"/></g>'],
    error: ['0 0 24 24', '<g stroke="currentColor" stroke-width="1.75" stroke-linecap="round" fill="none"><circle cx="12" cy="12" r="8.5" fill="currentColor" fill-opacity=".2"/><path d="M12 7.5v5M12 16h.01"/></g>'],
    info: ['0 0 24 24', '<g stroke="currentColor" stroke-width="1.75" stroke-linecap="round" fill="none"><circle cx="12" cy="12" r="8.5" fill="currentColor" fill-opacity=".2"/><path d="M12 11v5M12 8h.01"/></g>'],
    offline: ['0 0 24 24', '<g stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" fill="none"><path d="M3 3l18 18M8.5 16a5 5 0 0 1 7 0M5 12.5a10 10 0 0 1 4-2.2M19 12.5a10 10 0 0 0-3-1.9M2 9a14 14 0 0 1 4.5-2.7M22 9A14 14 0 0 0 11 5.1M12 19.5h.01"/></g>'],
    chevronLeft: ['0 0 24 24', '<path d="M14.5 6 8.5 12l6 6" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" fill="none"/>'],
    chevronRight: ['0 0 24 24', '<path d="m9.5 6 6 6-6 6" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" fill="none"/>'],
    chevronDown: ['0 0 24 24', '<path d="m6 9.5 6 6 6-6" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" fill="none"/>'],
    search: ['0 0 24 24', '<g stroke="currentColor" stroke-width="2" stroke-linecap="round" fill="none"><circle cx="10.5" cy="10.5" r="7.5"/><path d="m16 16 5 5"/></g>'],
    plus: ['0 0 24 24', '<path d="M12 5v14M5 12h14" stroke="currentColor" stroke-width="2" stroke-linecap="round" fill="none"/>'],
    minus: ['0 0 24 24', '<path d="M5 12h14" stroke="currentColor" stroke-width="2" stroke-linecap="round" fill="none"/>'],
    close: ['0 0 24 24', '<path d="M6 6l12 12M18 6 6 18" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" fill="none"/>'],
    refresh: ['0 0 24 24', '<g stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" fill="none"><path d="M20 11.5A8 8 0 1 1 17.7 6"/><path d="M20 4v4.5h-4.5"/></g>'],
    hide: ['0 0 24 24', '<g stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" fill="none"><path d="M3 3l18 18M10.6 6.1A9.6 9.6 0 0 1 12 6c5 0 8.5 4.5 9.5 6a17 17 0 0 1-2.4 3M6.6 6.6C4.4 8 3 10 2.5 12c1 1.5 4.5 6 9.5 6 1.7 0 3.2-.5 4.4-1.2M9.9 9.9a3 3 0 0 0 4.2 4.2"/></g>'],
    more: ['0 0 24 24', '<g fill="currentColor"><circle cx="6" cy="12" r="1.6"/><circle cx="12" cy="12" r="1.6"/><circle cx="18" cy="12" r="1.6"/></g>'],
    hourglass: ['0 0 24 24', '<g stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" fill="none"><path d="M6 3h12M6 21h12M7 3v3.5L12 12l5-5.5V3M7 21v-3.5L12 12l5 5.5V21"/></g>'],
    star: ['0 0 24 24', '<path fill="currentColor" d="M12 2.8l2.6 5.9 6.4.6-4.8 4.3 1.4 6.3L12 16.6l-5.6 3.3 1.4-6.3L3 9.3l6.4-.6z"/>'],
    starOutline: ['0 0 24 24', '<path fill="none" stroke="currentColor" stroke-width="1.6" stroke-linejoin="round" d="M12 3.6l2.3 5.3 5.8.5-4.4 3.9 1.3 5.7L12 16l-5 3 1.3-5.7-4.4-3.9 5.8-.5z"/>'],
    trash: ['0 0 24 24', '<g stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" fill="none"><path d="M4 7h16M10 11v6M14 11v6M5.5 7l1 12a1.5 1.5 0 0 0 1.5 1.4h8a1.5 1.5 0 0 0 1.5-1.4l1-12M9 7V4.5h6V7"/></g>'],
    export: ['0 0 24 24', '<g stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" fill="none"><path d="M12 15V4M7.5 8.5 12 4l4.5 4.5"/><path d="M4 15v3.5A1.5 1.5 0 0 0 5.5 20h13a1.5 1.5 0 0 0 1.5-1.5V15"/></g>'],
    link: ['0 0 24 24', '<g stroke="currentColor" stroke-width="1.75" stroke-linecap="round" fill="none"><path d="M10 14a4.5 4.5 0 0 0 6.4 0l3-3a4.5 4.5 0 0 0-6.4-6.4l-1 1"/><path d="M14 10a4.5 4.5 0 0 0-6.4 0l-3 3a4.5 4.5 0 0 0 6.4 6.4l1-1"/></g>'],
    timer: ['0 0 24 24', '<g stroke="currentColor" stroke-width="1.75" stroke-linecap="round" fill="none"><circle cx="12" cy="13" r="8"/><path d="M12 9v4l2.5 2M9.5 2.5h5"/></g>'],
    restart: ['0 0 24 24', '<g stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" fill="none"><path d="M4 12a8 8 0 1 0 2.3-5.7"/><path d="M4 3.5V8h4.5"/></g>'],
    skip: ['0 0 24 24', '<g fill="currentColor"><path d="M4 6.5v11l7.5-5.5zM12 6.5v11l7.5-5.5z"/><rect x="19" y="6.5" width="1.6" height="11" rx=".8"/></g>'],
    play: ['0 0 24 24', '<path fill="currentColor" d="M8 5.5v13l10.5-6.5z"/>'],
    user: ['0 0 24 24', '<g stroke="currentColor" stroke-width="1.75" stroke-linecap="round" fill="none"><circle cx="12" cy="8.5" r="4"/><path d="M4.5 20a7.5 7.5 0 0 1 15 0"/></g>'],
    grip: ['0 0 24 24', '<g fill="currentColor"><circle cx="9" cy="6" r="1.4"/><circle cx="15" cy="6" r="1.4"/><circle cx="9" cy="12" r="1.4"/><circle cx="15" cy="12" r="1.4"/><circle cx="9" cy="18" r="1.4"/><circle cx="15" cy="18" r="1.4"/></g>'],
    pr: ['0 0 24 24', '<g stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" fill="none"><path fill="currentColor" fill-opacity=".2" d="M7 4h10v5a5 5 0 0 1-10 0z"/><path d="M7 6H4.5v1.5A3 3 0 0 0 7.5 10.5M17 6h2.5v1.5a3 3 0 0 1-3 3M12 14v3.5M8.5 20.5h7"/></g>'],
    fullscreen: ['0 0 32 32', '<g stroke="currentColor" stroke-width="1.5" stroke-linecap="round" fill="none"><path d="M3 9V5a2 2 0 0 1 2-2h4M23 3h4a2 2 0 0 1 2 2v4M29 23v4a2 2 0 0 1-2 2h-4M9 29H5a2 2 0 0 1-2-2v-4"/></g>']
  };

  // Module registry: order = sidebar order. Each entry is optional; the sidebar is generated from what is enabled.
  const MODULES = {
    home:      { icon: 'home',       label: 'Daily Feed',  accent: 'var(--accent-home)' },
    youtube:   { icon: 'youtube',    label: 'YouTube',     accent: 'var(--accent-youtube)' },
    twitch:    { icon: 'twitch',     label: 'Twitch',      accent: 'var(--accent-twitch)' },
    workouts:  { icon: 'workouts',   label: 'Workouts',    accent: 'var(--accent-workouts)' },
    calendar:  { icon: 'calendar',   label: 'Calendar',    accent: 'var(--accent-calendar)' },
    diary:     { icon: 'diary',      label: 'Diary',       accent: 'var(--accent-diary)' },
    groceries: { icon: 'groceries',  label: 'Groceries',   accent: 'var(--accent-groceries)' }
  };

  const sprite = document.createElement('div');
  sprite.style.display = 'none';
  sprite.innerHTML = '<svg xmlns="http://www.w3.org/2000/svg">' +
    Object.entries(ICONS).map(([id, [vb, body]]) => `<symbol id="i-${id}" viewBox="${vb}">${body}</symbol>`).join('') + '</svg>';
  document.body.prepend(sprite);

  const icon = (id, cls = '') => `<svg class="ic ${cls}" aria-hidden="true"><use href="#i-${id}"/></svg>`;
  window.icon = icon;

  // Replace <i data-icon="x"></i> placeholders anywhere in the page.
  document.querySelectorAll('i[data-icon]').forEach(el => { el.outerHTML = icon(el.dataset.icon, el.className); });

  document.querySelectorAll('.frame').forEach(frame => {
    const page = frame.dataset.page || 'home';
    const mods = (frame.dataset.modules || 'home,youtube,twitch,workouts').split(',').filter(m => MODULES[m]);
    const player = frame.dataset.player; // "youtube" | "twitch" -> dark title bar over the mpv surface

    const nav = mods.map(m => {
      const mod = MODULES[m];
      const active = m === page;
      return `<button class="nav-btn${active ? ' active' : ''}" style="--acc:${mod.accent}" aria-label="${mod.label}" ${active ? 'aria-current="page"' : ''}>
        ${icon(mod.icon)}<span class="tip">${mod.label}</span></button>`;
    }).join('');

    const sidebar = document.createElement('aside');
    sidebar.className = 'sidebar';
    sidebar.innerHTML = `
      <div class="avatar"><img src="${frame.dataset.assets || '../assets'}/avatar.png" alt=""></div>
      <nav class="nav">${nav}</nav>
      <button class="settings-btn${page === 'settings' ? ' active' : ''}" aria-label="Settings">${icon('gear')}<span class="tip">Settings</span></button>`;
    frame.prepend(sidebar);

    const main = frame.querySelector('.main');
    if (main && !frame.hasAttribute('data-no-titlebar')) {
      const bar = document.createElement('header');
      bar.className = 'titlebar' + (player ? ' on-dark' : '');
      const title = frame.dataset.title || '';
      bar.innerHTML = player
        ? `<button class="back-btn">${icon('back')}<span>Back</span></button>
           <h1 class="page-title" style="color:var(--accent-${player}-onDark)">${title}</h1>`
        : `<h1 class="page-title">${title}</h1>${frame.dataset.titleExtra || ''}`;
      bar.insertAdjacentHTML('beforeend',
        `<div class="win"><span class="w min" aria-label="Minimize"></span><span class="w max" aria-label="Maximize"></span><span class="w close" aria-label="Close"></span></div>`);
      main.prepend(bar);
    }
  });
})();
