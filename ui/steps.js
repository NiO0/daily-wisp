// Import / login step rows, shared by the feed pages' first run and the setup wizard.
// Usage: <div data-steps="youtube" data-states="done,current"></div>   (states per step: "" | done | current)
//        <div data-steps="twitch" data-code="WDJB-MJHT"></div>
(function () {
  const STEPS = {
    youtube: () => [
      { body: `<h3>Open Google Takeout</h3><p>Sign in with the Google account you use on YouTube.</p>
        <div class="act"><a class="link">${icon('link')}Open Takeout</a><div class="url">takeout.google.com</div></div>` },
      { body: `<h3>Pick subscriptions only</h3><p>Under <b>YouTube and YouTube Music</b>, press <b>All YouTube data included</b>, then <b>Deselect all</b>, tick <b>subscriptions</b>, OK.</p>` },
      { body: `<h3>Create the export</h3><p>Press <b>Next step</b>, keep <b>.zip</b>, then <b>Create export</b>. It usually takes a few minutes.</p>` },
      { body: `<h3>Download the ZIP</h3><p>Use the link in Google’s email (or the Takeout page). <b>No need to unzip it.</b></p>` },
      { cls: 'drop', body: `<div class="tray">${icon('import')}</div><h3>Import it here</h3><p>Drag the file anywhere into this window, or</p>
        <div class="act" style="width:100%"><button class="btn" style="--btn-bg:var(--accent-youtube);--btn-fg:var(--text-onAccent)">Open file…</button></div>` }
    ],
    twitch: (code = 'WDJB-MJHT') => [
      { body: `<h3>Open Twitch activate</h3><p>Opens in your browser. Log in to Twitch if it asks.</p>
        <div class="act"><a class="link">${icon('link')}Open twitch.tv/activate</a></div>` },
      { body: `<h3>Enter this code</h3><div class="code">${code}</div>
        <div class="act code-acts"><button class="btn ghost small">Copy</button><button class="btn ghost small">New code</button></div>` },
      { body: `<h3>Press Authorize</h3><p>Twitch shows what the app may read: <b>the channels you follow</b>. Nothing else.</p>` },
      { body: `<h3>Come back here</h3><p>This page notices the approval by itself and loads your follows.</p>
        <div class="act"><div class="wait"><div class="bar"><i></i></div>Waiting · 24:13</div></div>` }
    ]
  };
  const arrow = `<span class="arrow">${icon('chevronRight')}</span>`;
  const step = (n, s, state = '') => `<div class="step ${state} ${s.cls || ''}"><span class="num">${state === 'done' ? icon('check') : n}</span>${s.body}</div>`;
  MK.stepRow = (platform, states = [], code) => STEPS[platform](code).map((s, i) => step(i + 1, s, states[i])).join(arrow);

  document.querySelectorAll('[data-steps]').forEach(el => {
    el.classList.add('steps-row');
    el.innerHTML = MK.stepRow(el.dataset.steps, (el.dataset.states || '').split(','), el.dataset.code);
  });
})();
