# Handover: Lightweight Rust Creator-Feed App

Paste this whole document into the new chat as the project brief. The UI will be supplied separately by the user. This brief covers everything behind it: the core logic, data sources, player integration and resource strategy.

Items are marked **[verified]** (checked against sources during research in Nov 2026), **[from knowledge]** (reasonable but not re-checked) or **[estimate]** (needs measuring). Treat anything not marked verified as something to confirm before relying on it.

**Revision 14 Nov 2026 (c):** the screens that were missing are now drawn in the Figma style (same tokens, cards, pills and sidebar). They cover **Workouts, Calendar, Diary, Groceries and first run / import / login** (22, 24). The Figma file itself was re-checked and is unchanged (same five frames). New **(proposed default)** behaviours from these screens are listed in 22.1.

**Revision 14 Nov 2026 (b):** synced with the current Figma file ("Minimal Feed", read via API), which is newer than the PNG mockups. Changes: Figma inventory and design deltas (2.1), a new **Focus Timer** module (15, 18.6), real theme tokens instead of placeholders (20), resolved UI behaviors for the player (9.1), a calendar legend (15), and a pointer to the existing token file and HTML mockups (22). Items marked **(proposed default)** came from the UI work and are not yet confirmed by the user.

**Earlier revision (14 Nov 2026):** consolidated everything discussed so far. Added: the planner modules and dynamic home page (15), pixel-character logic (16), module resource rules (17), **the module system for scaling up and down (18)**, workout tracking and progressive overload (19), themes (20), future modules such as Spotify / now playing (21), UI gaps and feedback (22), and audience notes (23). Also: the "no custom player UI" decision (2 and 9) and a Twitch auth correction (4.2).

**Design principle for the whole app: modular and easy to scale up or back later.** Every feature beyond the core is an optional module that can be switched on or off without touching the others. Read section 18 first.

---

## 1. Goal and hard requirements

A native desktop app (Windows and Linux) that:

- keeps a list of followed channels/creators from several platforms,
- shows an up-to-date, chronological feed of their latest uploads and live status,
- opens/plays videos in an **embedded mpv** player with a quality selector,
- has a **local search** and a separate **remote "find channels"** search.

**Top priority: as little CPU and RAM as possible while staying fast and not dropping features.** Every design choice should be judged against idle RAM, idle CPU and playback overhead.

Platforms: **YouTube and Twitch are mandatory.** Others are optional and come later via the same adapter interface (anything with RSS/Atom is cheap to add).

## 2. Decisions the user has made

- Language: **Rust**, native app (no Electron, no webview-based shell if avoidable).
- Tools: **yt-dlp** and the **Twitch Helix API**.
- Layout: **two tabs (YouTube, Twitch) plus a search tab.**
- Player: **mpv, embedded**, used for both platforms.
- The user is providing the **UI**. Do not design or choose the UI toolkit unless the user asks; expose a clean UI-agnostic core API instead (section 11) and adapt to whatever UI they supply.
- UI mockups exist: Daily Feed home (task cards, month calendar, workouts, pixel character), YouTube feed grid, Twitch feed grid, and a player-over-grid view. They are **visual drafts only**.
- **No custom player UI.** The play button, fullscreen icon and overlay in the mockups are placeholders for whatever mpv draws itself. Use mpv's built-in on-screen controller; do not build seek bars, volume or fullscreen controls.

### 2.1 Current design source (Figma)

The design of record is the Figma file **"Minimal Feed"** (`figma.com/design/2O7FXiESElZ9ITxVSAGIbH`), Page 1, five 1440 x 1024 frames: `Daily Feed / Dashboard`, `YouTube / Feed`, `Twitch / Feed`, `YouTube / Watch`, `Twitch / Watch`. Page 2 holds third-party inspiration shots only (not part of the design). The Figma is **newer than the PNG mockups**; where they differ, Figma wins:

- **Home** adds three widget cards under the tasks card: *Today's Workouts*, *To Buy List* (groceries) and a **Focus Timer** (dial, "Work 25:00", split 30/5 min, streak, reset / start / skip). The focus timer is a new module (15, 18.6).
- **YouTube feed** is 3 columns plus a right-hand **"Channels Filter" panel** (avatar + name rows; the selected row filters the grid). The core needs `list_channels(platform)` with per-channel unseen counts.
- **Feed cards** show the **duration on the thumbnail** (top-right) and a **relative time** ("2 hours ago") in the meta line instead of the duration.
- **Twitch feed** shows a **"Live ●" badge** on live cards.
- Font in Figma: **Segoe UI** (400/600; 350 for channel names). On Linux fall back to the system UI font.
- Small Figma inconsistencies to ignore: the sidebar is 83 px in the YouTube Watch frame (use 86), stray hourglass icons on two dimmed watch cards, grocery rows named "Workout / Item".

### One point to confirm with the user

The user said "yt-dlp and Helix to pull the feed." Research found that **YouTube's per-channel RSS feed is much cheaper than yt-dlp for the feed itself** (see 4.1). Suggested split: RSS for feed polling, yt-dlp for playback URL resolution, search and optional history backfill. Ask the user if they are fine with this before locking it in.

## 3. Architecture (UI-agnostic core)

One library crate with these parts, plus a thin binary that wires in the UI:

1. **Source adapters**: one per platform. Each does: resolve a creator, fetch latest items, normalize into one `Item` schema. YouTube and generic RSS share a feed parser; Twitch uses Helix.
2. **Scheduler**: single small async runtime, conditional requests, staggered/adaptive polling (section 8).
3. **Store**: SQLite with an **FTS5** full-text index over title, channel and description.
4. **Thumbnail cache**: disk cache plus a small in-memory LRU of decoded images.
5. **Player controller**: wraps mpv (external process first, libmpv embedding second).
6. **Importers**: YouTube Takeout ZIP/CSV/OPML, Twitch OAuth follow sync.
7. **Auth**: Twitch token storage in the OS keychain.
8. **Modules** (YouTube, Twitch, search, workouts, groceries, calendar, diary, tasks, and future ones): optional units plugged into the core through a small registry, all sharing the same SQLite file but never each other's tables. See section 18 for the module system and sections 15-17 for the planner modules.

Normalized `Item` (suggested): platform, external_id, channel_id, channel_name, title, published_at, kind (upload / live / vod / short), url, thumbnail_url, duration (if known), seen/watched flag, fetched_at.

## 4. Data sources

### 4.1 YouTube

- Every channel has a public Atom/RSS feed: `https://www.youtube.com/feeds/videos.xml?channel_id=UC...` **[verified]**. No API key, no quota.
- It returns the **15 most recent uploads** **[verified]**, metadata only (title, description, publish time, video URL, and thumbnail via media fields) **[verified]**.
- The RSS link is no longer shown in YouTube's interface, so the app must construct the URL from the channel ID **[verified]**. @handles must be resolved to the `UC...` ID by the app.
- Playlist feeds use `?playlist_id=`. A channel's uploads **without Shorts** can be had by using the playlist ID formed by replacing the leading `UC` with `UULF`; Shorts only uses `UUSH` **[verified]**.
- **Caching [verified 14 Nov 2026, live headers]:** the feed is served with `Cache-Control: public, max-age=900` and **no ETag or Last-Modified**. Conditional GET therefore saves nothing for YouTube, and polling faster than 15 minutes only re-downloads YouTube's cache. With gzip a check costs about 9 KB. The poller enforces a 15-minute floor for YouTube.
- Reliability: occasional transient 404s have been reported **[verified]**. Retry with backoff; never treat a single failure as "channel removed."
- WebSub push is **not practical** for a desktop app (needs a public callback) **[from knowledge]**. Poll.

### 4.2 Twitch

- **No official RSS feed** was found. Third-party scrapers exist but some depend on residential proxies and are fragile **[verified]**. Use the official **Helix API**.
- Public data (live status, videos/VODs, channel and category search) needs only an **app access token** (client-credentials flow, free app registration) **[from knowledge]**.
- Per-user follow data needs a **user access token with the `user:read:follows` scope** **[verified]**:
  - `GET channels/followed` returns the channels a user follows.
  - `GET streams/followed` returns the live streams among followed channels, paginated, max 100 per page **[verified]**.
- The old open "Get User Follows" endpoint was removed in 2023 **[verified]**.
- `Get Streams` accepts multiple user IDs per request (up to 100), so one call can check live status for a large follow list **[from knowledge]**.
- VODs: Helix Get Videos per broadcaster **[verified, via an existing tool that uses it]**. Note: VODs can become subscriber-only right after a stream ends **[verified]**; do not try to bypass.
- Rust crates exist for Helix and OAuth (`twitch_api`, `twitch_oauth2`) **[verified they exist]**; check maintenance status and binary-size cost before adopting, or consider a few raw HTTP calls instead to keep the footprint small.
- Desktop auth flow: localhost redirect or device-code flow; store the token in the OS keychain. Device-code suitability **[unverified]**.
- **Correction on app tokens:** the client-credentials flow needs a client secret, which must not be shipped in a distributed binary. For **personal use**, the user can register their own Twitch app and keep their own credentials locally. For a **public release**, use a public client with the Device Code Grant (no secret in the binary), which requires the user to authorize the app with Twitch. This comes from a second handover draft the user shared and was not independently re-checked; Twitch's own pages reportedly conflict on refresh-token behavior, so prototype it.

### 4.3 Other platforms (later)

Anything exposing RSS/Atom (Bluesky, Mastodon, Reddit, Substack, podcasts) can use the generic feed adapter **[from knowledge]**. Platforms without a stable API (e.g. Kick) are risky and should be separate, optional adapters.

## 5. Importing the user's follows

### YouTube (no OAuth needed)

- Users export subscriptions from **Google Takeout** (YouTube and YouTube Music, subscriptions only) **[verified]**. The file is `subscriptions.csv`, nested inside the archive, and contains channel ID and title **[verified]**.
- Export steps and filenames vary with Google language settings **[verified]**; older archives were OPML instead of CSV **[verified]**.
- Importer requirements:
  - Accept the **ZIP directly** (no manual extraction).
  - **Search the ZIP for any file with "subscriptions" in its name** rather than a hardcoded path.
  - Detect and parse **CSV, OPML and JSON** (also NewPipe/Invidious exports).
  - Treat re-import as a **merge** ("12 new, 3 removed") with user confirmation, not a wipe.
  - Support drag-and-drop and show short in-app export instructions.
- Optional later: YouTube Data API with OAuth for automatic sync. It needs a Google Cloud project and possibly app verification **[unverified]**, so it is deliberately not v1. An existing Rust tool (`youtube-to-opml`) shows the API route works **[verified]**.
- Avoid anything touching the user's browser cookies or session.

### Twitch

OAuth with `user:read:follows`, then page through `channels/followed`. Re-syncable at any time.

### Source of truth

Decide early (suggestion: **import once, then the app owns the list**; Twitch can be re-synced on demand). Subscriptions otherwise drift **[verified, user reports]**.

## 6. Thumbnails

- **YouTube:** use the feed's thumbnail field, or the predictable URL `https://i.ytimg.com/vi/VIDEO_ID/mqdefault.jpg` (320x180, usually right for lists) **[from knowledge]**.
- **Twitch:** Helix returns `thumbnail_url` with `{width}` / `{height}` placeholders to fill in **[verified pattern]**. Live-stream previews refresh every few minutes, so re-fetch them periodically instead of caching forever; URL format **[unverified]**.
- **Generic RSS:** `media:thumbnail` or image enclosure; fall back to the page's `og:image` only as an optional, extra-request path.
- **Keep it light:** lazy-load only visible items, disk cache keyed by platform+ID, decode to display size, small LRU of decoded textures, 2-4 concurrent downloads max. Decoded images are the biggest RAM item in the feed view.

## 7. Search

Two separate features:

1. **Local search**: FTS5 over stored items. Instant, no network. Limitation: YouTube RSS only gives the last 15 uploads per channel, so history only exists from when the channel was added. Keep items long-term (small) and optionally backfill history once via yt-dlp (YouTube) or Helix Get Videos (Twitch).
2. **Remote "find channels/content"**: explicit, on-demand, results can be added to follows in one click.
   - Twitch: Helix channel and category search, plus top live streams per category. Likely works with an app token **[unverified]**.
   - YouTube: (a) Data API search with a user-supplied key (quota is tight; ~100 units per search out of ~10,000/day by default **[from knowledge, unverified]**), (b) **yt-dlp `ytsearch`** (no key, slower, may break), (c) Invidious/Piped instances (unreliable, don't depend on them).

## 8. Refresh and polling strategy

- **Conditional GET** (ETag / If-Modified-Since) so unchanged feeds cost almost nothing. It is implemented, but YouTube does not send validators (4.1), so for YouTube the savings come from adaptive intervals and gzip. It will matter for generic RSS sources.
- **Stagger and jitter** requests; one shared HTTP/2 client with connection reuse; small concurrency cap.
- **Adaptive intervals**: poll recently active creators more often, dormant ones rarely.
- **Slow down or pause when the window is hidden/minimized.**
- Twitch live status: batch IDs (up to 100 per call) or use `streams/followed`.
- Per-channel failure isolation with timeouts and backoff, so one bad feed never blocks others.
- Idle = no spinning threads; sleep until the next due fetch.

## 9. Player (mpv)

- **No custom player UI (decision).** mpv draws its own controls (seek, volume, fullscreen, track menus). Cheapest options, in order: external mpv window; embedded via `--wid` (Windows/X11); embedded via libmpv render API using mpv's own controller (needs mouse/keyboard forwarding; whether libmpv's default controller and key bindings must be re-enabled is **[unverified]**, check in the prototype). Fully custom controls are explicitly out of scope.
- **Quality selector = one dropdown outside the video area**, in the normal UI, that sets the yt-dlp format and reloads the stream. Optional alternative: a fixed quality preference in settings for the first version.

- **Phase 1:** launch mpv as an **external process** on click, pass the chosen quality, control via mpv's **IPC socket** if needed. Lowest idle RAM, crash-isolated from the app.
- **Phase 2: embedded.** Two routes:
  - `--wid` (render into a native window handle): simple, but works on Windows/X11 and is poor or unsupported on Wayland **[from knowledge]**.
  - **libmpv render API** (app owns a GL/Vulkan surface, mpv draws into it): works everywhere, more integration work, depends on the UI toolkit the user supplies. Rust bindings exist (`libmpv2` or similar) **[from knowledge; check maintenance]**.
- **Quality selector:** set mpv's yt-dlp format string (`ytdl-format` property), e.g. best video up to a chosen height plus best audio, then reload. Optionally query real formats via yt-dlp and populate the dropdown. For Twitch live, **streamlink** is the usual quality-variant resolver; yt-dlp also supports Twitch.
- **yt-dlp maintenance** is the most fragile dependency: it breaks when YouTube changes. Bundle the standalone binary and add an update mechanism.
- **Codec preference matters for CPU.** Hardware decoding keeps CPU near zero; software decoding 1080p can be heavy. YouTube often serves AV1, and older AMD laptop chips like the Ryzen 5 5500U (the developer's reference laptop) likely lack AV1 hardware decode **[from knowledge; verify]**. Prefer H.264 or VP9 formats in the `ytdl-format` string and enable mpv `hwdec`. Test both codecs.
- **Cap mpv's cache** (demuxer cache default can be on the order of 150 MB **[from knowledge]**). This is the easiest RAM saving.
- yt-dlp spawn on each play causes a brief CPU/RAM spike; consider briefly caching resolved URLs.

### 9.1 Player behavior in the UI (proposed defaults)

- **Layout:** a UI-owned dark title strip (Back, page title, window controls, about 58 px) sits above the mpv surface. The **quality dropdown lives in a "now playing" row under the video**, on the light page, with title and channel.
- **Nothing overlaps the mpv surface.** A native child window (`--wid`) covers anything the UI draws in that area, so menus, tooltips, toasts and dialogs must open away from it (for example the quality menu opens downward over the grid). Dialogs shown while playing do not dim the video.
- **Loading** ("Getting the stream…": found video, resolved formats, starting mpv) and **error** ("Couldn't play this video" with Retry, try a lower quality, open in browser, copy details) are UI-drawn in the video area **before** mpv is shown or after it stops. Static text, no looping spinner.
- **Back** stops playback, frees mpv, and returns to the full grid at the same scroll position.
- **Leaving the player page** keeps playback in a **docked mini player** (mpv surface resized to about 352 x 198, bottom-right, with a small UI bar: return, stop). The companion slot is hidden while it is docked. A setting turns this off, in which case leaving stops playback.
- The core needs `PlayerState` to include `resolving` and a human-readable error reason from yt-dlp/mpv.

## 10. Resource expectations and measurement plan

All of this is **[estimate]**; the point is to measure, not trust.

| Scenario | App (estimate) | Browser (estimate) |
|---|---|---|
| Idle, feed visible | 40-100 MB RAM, ~0% CPU | 300 MB-1 GB+ for a couple of YouTube/Twitch tabs |
| Playing 1080p, hw decode | 150-300 MB, low single-digit CPU | similar GPU decode, plus page overhead |
| Playing 1080p, sw decode | heavy CPU | heavy CPU |

Reference data point **[verified]**: on Android, one report measured Chrome at ~340 MB and Firefox at ~460 MB (PSS) while playing a YouTube video. Mobile, so only indicative.

**Prototype first**: a bare window playing one URL via libmpv with a capped cache. Measure idle RAM, playback RAM and CPU for H.264 vs AV1, and compare with the same video in a browser. Then benchmark a blank window in the user's chosen UI toolkit, since some GPU-backed toolkits idle at noticeably higher RAM.

## 11. Suggested core API for the UI to call

So the UI can be built independently, expose something like:

**Commands (UI to core)**
- `import_subscriptions(path)` (ZIP/CSV/OPML/JSON) and `preview_import_diff()`
- `twitch_login()` / `twitch_sync_follows()`
- `add_channel(platform, id_or_url)` / `remove_channel(...)`
- `get_feed(platform, page_cursor, filters)` returns chronological items (filters: all / live / unwatched / one channel / hide Shorts)
- `list_channels(platform)` with unseen count and last-upload date (for the Channels Filter panel)
- `search_local(query)` / `search_remote(platform, query)`
- `play(item, quality)` / `set_quality(q)` / player controls (pause, seek, volume, stop)
- `refresh_now(platform?)`
- `get_thumbnail(item)` (async, cached)
- `mark_seen(item)`

**Events (core to UI)**
- `FeedUpdated(platform, new_item_count)`
- `LiveStatusChanged(channel)`
- `ImportProgress / ImportDone(diff)`
- `AuthStateChanged(twitch)`
- `PlayerState(resolving | playing | docked | stopped, position, quality, error_reason)`
- `Error(source, message)`

Keep the core free of UI types so it works with any toolkit or a separate-process UI.

## 12. Risks

- **yt-dlp breakage** (YouTube changes): bundle and auto-update.
- **YouTube feed flakiness:** retries, backoff.
- **Twitch API changes / token handling:** refresh tokens, keychain storage.
- **Wayland embedding** for mpv: may force the render-API route.
- **Dependency size:** heavy crates (HTTP/TLS, image decoding, Helix client) add binary size and RAM; keep features minimal.
- **Terms of service:** polling feeds and resolving streams via third-party tools may conflict with platform terms; keep request rates polite and review terms before distributing publicly.

## 13. Suggested build order

1. Measurement prototype (libmpv, capped cache, codec test).
2. SQLite schema + FTS5 + `Item` model.
3. YouTube adapter (RSS) with conditional GET and channel-ID resolution.
4. Takeout/OPML importer with merge.
5. Twitch app-token adapter (live status, videos), then user login and follow sync.
6. Scheduler (adaptive, jittered, visibility-aware).
7. Thumbnail cache.
8. Player controller (external mpv first, quality selector).
9. Local search, then remote search.
10. Embedded mpv via libmpv render API, adapted to the supplied UI.
11. Measure against the browser baseline; tune.
12. Planner modules (home page rules, workouts, groceries, calendar, diary, settings toggles) built on the same core, after the feed works (sections 15-17). Introduce the module registry (section 18) as soon as there are two modules; YouTube and Twitch can be the first two.
13. Workout tracking and progression rules (section 19).
14. Theme engine with a simple light theme first, then others; companion support last (section 20).
15. Optional later: now-playing module (section 21).

## 14. Open questions for the user

1. Confirm: RSS for YouTube feed polling, yt-dlp only for playback/search/backfill?
2. Roughly how many followed channels per platform (dozens vs thousands)? This sets polling and cache sizing.
3. Which UI toolkit is the supplied UI built on? This determines the mpv embedding route.
4. Should videos track watched/unwatched state?
5. Any additional platforms beyond YouTube and Twitch for v1?
6. Distribution: personal use only, or public release (affects Google/Twitch app registration and terms review)?
7. If a day is both a workout day and a grocery day, does the home page show both modules or one first?
8. Should the diary show cover images (reuses the thumbnail cache, adds some RAM)?
9. Exact times for the character's twice-a-day re-evaluation, and the task/workout thresholds for "alert" vs "relaxed" (section 16).
10. Workout progression: apply increases **automatically**, or **propose and confirm with one tap**? (Section 19; the suggested default is propose-and-confirm with an undo, with automatic as a setting.)
11. Which half leads for first-run defaults: feed reader only, or feed reader plus planner modules enabled? (Affects what is on by default in section 18's catalog.)
12. Should user-installed themes be supported in the first version, or only built-in ones? (Section 20.)
13. Is Spotify / now-playing wanted in v1 or only kept as a future option? (Section 21; the suggested answer is future option.)
14. The layout decision says "two tabs plus a search tab", but the Figma has no search tab: search is a pill on each feed page, plus a separate "find channels" view. Which is right? (Proposed default: follow Figma.)
15. Focus timer: is the default split 25/5 or 30/5 (Figma shows both), and should focus sessions count toward the companion's load score?
16. Confirm the proposed player behaviors in 9.1 (Back stops playback; leaving the page docks a mini player) and the calendar legend in 15.


---

## 15. Planner modules and home page (added)

Scope note: this is a personal dashboard built around the feed reader. Keep it **isolated from the feed core** (own module, own tables, same SQLite file) so a planner bug cannot break feed polling. Build it after the feed and player work.

### Home page: modular and dynamic by day

Each home module has a **schedule rule** and is shown only when active for today. Rule types: set of weekdays, specific dates, or every N days. Evaluate rules when the app opens and at midnight rollover.

- **Workout module:** shown on workout days. Displays today's workout: exercises with sets, reps and weights, and lets the user log or edit them.
- **Grocery module:** shown on grocery day. Displays the grocery list with check-off.
- **Focus timer module (new, from Figma):** a work/break timer (default split 30 min / 5 min; Figma also shows 25:00), with a daily streak, and reset / start / skip. Cost rule: the ring and digits redraw **once per second only while running** and only while visible; when stopped it is static. Use one scheduler timer, not a private loop. Store sessions in `focus_sessions(started_at, kind[work|break], planned_min, completed)`. It can count as a `LoadContributor` (optional).
- **Composition (proposed default):** widgets share the row under the tasks card: 1 widget = full width, 2 = halves, 3 = thirds, 4+ = wrap to a second row and the page scrolls. With no optional widgets, the tasks card grows and shows all tasks with no stack. Workout day plus grocery day shows both.
- **Fallback when neither is active:** two name-only lists, one for YouTube and one for Twitch, each with the 5-6 most recent uploads or currently live channels. No thumbnails on this view. Clicking an entry opens it in the player.
- The mockup's home also shows task cards (work, lifestyle, entertainment) with checkboxes, a month calendar with marked days, and a workouts panel; treat these as modules under the same rules.
- Home page behavior when two modules are active on one day is an open question (section 14).

### Other pages

- **Calendar page:** the user sets up days and adds **deadlines or occasions** (with optional recurrence). Reminders use a single timer set for the next due event, not polling. Generate the grid from real dates (the mockup's calendar had errors: "Tus"/"wed" labels and a day 31 in a 30-day month; November 2026 starts on a Sunday, so with Monday-first weeks it needs six rows).
- **Calendar legend (proposed default):** blue date = deadline; star = occasion; green dot = workout done; red dot = planned workout missed; grey box = today. The dots come from the Workouts module through a core event or extension point, not a cross-module query.
- **Reading and gaming diary:** current game and current book; previous games and books with ratings and optional dates/notes. Cover images optional (section 14).
- **Settings page:** every module and page can be toggled on or off. A disabled module is **not instantiated and not queried**.

### Suggested tables (same SQLite database)

- `module_settings(module_id, enabled, schedule_rule)`
- `workout_sessions` / `workout_sets(exercise, set_no, reps, weight)`
- `grocery_items(name, checked, list_date)`
- `tasks(title, category, due_date, done_at)`
- `calendar_events(date, kind[deadline|occasion], title, recurrence)`
- `diary_entries(kind[game|book], title, status[current|finished], rating, started_at, finished_at, notes)`

Use UTC timestamps for instants, and the user's local date for "what day is today" logic.

---

## 16. Pixel character logic (added)

**Update:** the character is **not part of the default UI**. It is an optional *companion* that themes can supply (section 20), e.g. the "Ragnarok Online light" theme. The state-selection logic below stays in the core; the theme only supplies sprite art, frame map, frame rate and bubble. A theme with no companion shows none and costs nothing.

A pixel character appears on the home page. Its pose reflects how loaded the day is.

- **States:** *sitting* (relaxed, completely static) and *standing/alert* (animated at **6 fps**). Busy day (many tasks and workouts) means more alert; a light day means relaxed.
- **When the state is chosen:** immediately **after a task is added**. If no task is added, it is re-evaluated **twice a day**. Assumed times: at app start (first open of the day) and at midnight rollover; confirm with the user (section 14).
- **Load score:** a simple weighted count of today's tasks plus scheduled workouts (optionally deadlines due today). Compare against configurable thresholds to pick the state. No ML. Exact weights and thresholds are for the user to decide.
- **Rendering rules (CPU):**
  - Sitting means **no frames are drawn at all** and no animation timer runs.
  - Standing at 6 fps is roughly 0.1-2% of one core **[estimate]**; lowest if the toolkit redraws only the sprite's rectangle, highest with a software renderer redrawing the whole window.
  - Pause the animation when the window is minimized, unfocused, or the home page is not visible.
  - Decode the sprite sheet once and keep it small.

---

## 17. Resource rules for the planner modules (added)

All figures are **[estimate]**; measure with a prototype.

| Part | RAM | Idle CPU |
|---|---|---|
| UI toolkit baseline, empty window | 20-100 MB (largest unknown) | ~0% if redraw is event-driven |
| Each text module (workout, grocery, calendar, diary) | ~0.5-3 MB | ~0% |
| Home "recent links" lists (names only) | under 1 MB | ~0% |
| Feed pages with thumbnails | +16-32 MB decoded-image budget | ~0% when not scrolling |
| SQLite + scheduler | a few MB | ~0% between polls |
| Video playing (mpv) | +150-300 MB | low with hw decode, heavy with sw decode |

Rules to keep it low:

- Do not load disabled modules; load a module only when it is on screen and query only today's data.
- Redraw only on input or data change (idle means no frames).
- Two timers only: midnight rollover and the next calendar reminder. No polling loops for planner features.
- No per-module threads; one SQLite connection owner; small page cache; paged queries.

For context **[estimate]**: the app's home page with no video is roughly 40-120 MB, versus roughly 1.2-3 GB for one browser tab per online service (YouTube, Twitch, tasks, calendar, workouts, groceries, diary) plus browser overhead. The browser also cannot provide the day-dependent dashboard or the character.


---

## 18. Module system: modular, easy to scale up or back (added)

**Goal:** adding a feature means adding a module; removing one means switching it off (or compiling it out). No module should need changes in another. Keep the interfaces small, and resist over-abstracting before there are two or three real modules; refine the trait after the first two are working.

### 18.1 Core (always on, cannot be disabled)

Storage (SQLite plus migrations), settings, scheduler/timers, event bus, module registry, theme engine, HTTP client, keychain access, the home-page shell and sidebar, and the shared **player service** (mpv).

### 18.2 What a module is

A unit that implements one small interface and declares what it contributes. Suggested shape (names illustrative):

- `id`, `name`, `version`, `default_enabled`
- `requires`: other modules or core capabilities it needs (keep this list tiny or empty)
- `migrations`: its own schema versions
- `on_enable` / `on_disable`
- **Extension points it may provide:**
  - `HomeWidget`: shown on the home page when its schedule rule is active for today
  - `Page`: a full page, with a sidebar entry
  - `SettingsSection`: its own settings
  - `LoadContributor`: contributes to the day's "load score" used by the companion character (tasks, workouts, deadlines implement this)
  - `SearchProvider`: contributes to local search (e.g. the diary)
  - `Reminder source`: tells the scheduler when it next needs to wake (calendar, workouts)

### 18.3 Rules that keep it modular

1. **Disabled means absent.** A disabled module is not instantiated, runs no queries, owns no timers, and loads no assets. Its data stays in the database (offer an explicit "delete this module's data" action).
2. **Data isolation.** Each module owns its tables, prefixed with its id (for example `workouts_*`). No SQL across module tables. Cross-module needs go through core events or the extension-point traits (for example the character reads load from every `LoadContributor`, without knowing which modules exist).
3. **No module-to-module imports.** Dependencies go through the core, never directly.
4. **Per-module migrations.** Each module versions its own schema so modules can be added later without touching others' tables.
5. **No private threads or polling loops.** All timing goes through the scheduler; work happens on demand or on a due timer.
6. **Idle-cost contract.** Each module must document and test its idle cost (RAM at rest, zero CPU when not visible or due). Add an automated check per module.
7. **UI-agnostic.** Modules expose data and commands only; the user-supplied UI renders them (section 11).

### 18.4 Scaling down

- **Runtime:** toggle modules in settings; the sidebar and home page are generated from enabled modules.
- **Compile time:** one Cargo feature per module, so a lean build can drop modules from the binary (a "feed only" or "planner only" build).
- **Profiles:** for example `lite` (YouTube, Twitch, player), `standard` (adds planner modules), `full` (adds optional extras).

### 18.5 Scaling up

Add a new module: create its folder or crate, implement the interface, register it, add migrations. Nothing else changes. Statically linked modules are the recommendation; dynamic plugin loading (dylibs or WASM) is not worth the complexity or RAM unless third-party modules become a goal (Rust has no stable ABI for dynamic libraries, and WASM adds a runtime).

### 18.6 Module catalog (suggested)

| Module | Kind | Default | Notes |
|---|---|---|---|
| YouTube | source + page | on | RSS feed polling, import, thumbnails (sections 4-6) |
| Twitch | source + page | on | Helix API, live status, follow sync |
| Search | page | on | local FTS5 plus explicit remote "find channels" |
| Player | core service | on | mpv, no custom UI |
| Home | core shell | on | renders active modules by day rules |
| Tasks | home widget + page | optional | task cards, load contributor |
| Workouts | home widget + page | optional | tracking and progression (section 19) |
| Groceries | home widget | optional | shown on grocery day |
| Focus timer | home widget | optional | in Figma; redraws 1/s only while running and visible |
| Calendar | page + reminders | optional | deadlines and occasions |
| Diary | page | optional | reading and gaming |
| Themes | core | on | section 20 |
| Companion | theme feature | off | supplied by a theme, optional |
| Now playing / Spotify | module | off, future | section 21 |

Which modules are on by default is an open question (section 14).

---

## 19. Workout tracking and progressive overload (added)

Part of the Workouts module. Resource cost is negligible: text records and a small amount of logic.

### 19.1 Tracking

- Log every set: exercise, set number, reps, weight (optional; blank for bodyweight), variation or level, tempo/pause notes, date. Quick entry matters: a reps stepper that defaults to the target, so a set can be logged in one tap.
- Progress views: best set per exercise over time, total weekly reps or volume, personal-record flags, consistency/streak. For bodyweight movements, max reps and level reached matter more than weight. Simple lines or sparklines are enough.
- Storage is tiny (years of logs are a few MB in SQLite, indexed on exercise and date).

### 19.2 Progression rules (stored as data, per exercise)

The user's current plan uses **double progression and adds difficulty (tempo, pauses, harder variations) instead of weight**, with minimal equipment (a single 10 kg dumbbell, pull-up bar, rings, jump rope; four training days a week). The engine must therefore treat "increase" as one of several step types, not only added weight:

1. **Reps:** raise the target within a rep range (for example 3 sets of 6-10).
2. **Sets:** add a set.
3. **Difficulty step:** when every set reaches the top of the range, move to the next variation, slower tempo or added pause, then reset reps to the bottom of the range.
4. **Weight:** optional, for exercises where it applies.

A rule contains: step type and size, rep range, evaluation window (every 1 or 2 weeks, or N sessions), a success test (for example "all target sets and reps hit in the required sessions"), and failure policy. Evaluate when a session is saved or at the weekly rollover using the existing midnight timer; no polling.

**Failure policy:** hit the targets, then progress; miss, then hold the same target; miss twice, then ease back or repeat the previous level.

### 19.3 Design points

- **Automatic or confirmed:** auto-applied increases cannot know about illness, a bad week or an injury. Suggested default: the app **proposes** the increase and the user applies it with one tap, with a per-exercise "hold" and an undo; fully automatic is a setting (open question 10).
- **Versioned targets:** store each target with an effective date and log every change with its reason (`progression_events`), so old sessions are judged against the target that applied then.
- **Optional planned lighter week** every few weeks, as a toggleable rule.
- Because the rules are data, any exercise added later works without code changes.

---

## 20. Themes (added)

Themes make the look configurable and move the character out of the core.

- **Planned themes:** Ragnarok Online light (the current mockup), stellar night, simple OLED dark, simple light.
- **A theme is data, not code:** a folder with one config file plus assets, read by the app. Version the format (`format_version`) so old themes keep working.
- **Contents:** color tokens (background, surface, sidebar, text, muted text, accent, platform accents), shape and style (corner radius, border width, shadows on/off), fonts, an optional **companion** (sprite sheet, frame map for the `sitting` and `standing` states, fps, speech bubble) and an optional background (image or animation).
- **Companion switch is separate from the theme** in settings: a theme can be used without its animated sprite.
- **Live switching** is preferred (colors are tokens); fonts and sprite sheets must be swapped carefully.

The full token set already exists: **`ui/tokens.json`** in the project folder. It has about 98 color tokens and 80 size, font and radius tokens, plus four themes (`ro-light`, `simple-light`, `oled-dark`, `stellar-night`). It also has a contrast-check list; `node ui/build-tokens.js` validates every theme, and all checks pass at 4.5:1 for text and 3:1 for icons. The theme loader can read the same structure (or a TOML conversion of it). The values below are excerpts of the real `ro-light` values from Figma, with contrast fixes applied:

```toml
format_version = 1
id = "ro-light"
name = "Ragnarok Online Light"

[colors]
background = "#FFFCFA"   # bg.page
surface    = "#FFFFFF"   # bg.card
sidebar    = "#EDE5DA"   # bg.sidebar
text       = "#202020"   # text.section / body
text_muted = "#6E6C6B"   # text.tertiary (was #807E7D, 3.95:1)
accent     = "#C2661E"   # accent.home (was #D8782E, below 3:1 as an icon)
youtube    = "#D72C2C"
twitch     = "#7927B7"
twitch_on_dark = "#B57EE6"  # Figma purple is 2.4:1 on the player background

[style]
corner_radius_card  = 8
corner_radius_thumb = 12
corner_radius_task  = 14
shadows = true           # Figma: 0 4px 12px at 10% black; low-power themes set false

[companion]
enabled = true
sprite_sheet = "companion/sheet.png"
frame_size = [64, 64]
fps = 6
[companion.states.sitting]
frames = [0]
[companion.states.standing]
frames = [1, 2, 3, 4]
```

### Resource and quality rules for themes

- **Animated backgrounds are the main risk** (for example a twinkling starfield redraws constantly). Prefer static images, or a very low fps that pauses when unfocused.
- Load only the active theme's assets. Large-charset fonts (CJK) can be several MB.
- Shadows, blurs and gradients can be slow in software renderers: let themes switch them off, and default the low-power themes to off.
- "OLED dark" saves power only on OLED panels; do not promise battery gains.
- **Contrast validator:** warn when a theme's text colors fall below a contrast threshold. The Figma draft had low-contrast labels. They are fixed in `ui/tokens.json` with minimal color shifts: weekday header, search placeholder, durations, work and entertainment task text, calendar blue, and platform colors on the dark player. The one documented exception is dimmed cards in the player view, held at 3:1 or higher.
- **Art rights:** if the Ragnarok Online sprite is the publisher's artwork, do not bundle it in a public release. Ship original themes and let users install their own packs; not legal advice, check before release.

---

## 21. Future modules: Spotify / now playing (added)

Fits the module system as an optional, off-by-default module. Findings (from Nov 2026 sources, reported by developers and press; re-check before building):

- Spotify's Web API **Developer Mode now requires the developer account to have Premium and limits an app to five authorized users**; Extended access reportedly requires about 250,000 monthly active users. "Bring your own key" setups are effectively not viable beyond personal use.
- Quotas are tight and loosely documented: developers report `429 QUOTA_EXCEEDED`, quotas calculated per developer account since a July 2026 update, and trouble from polling playback state every few seconds. Search results are capped at 10 items. Free-tier listeners are refused on some playback-control calls.
- The Web API is a **remote control and metadata API**; the Web Playback SDK plays audio inside a browser (a webview would work against the lightweight goal); mobile SDKs control the Spotify app. mpv cannot play Spotify audio. Unofficial direct-playback tools exist but conflict with Spotify's terms and are not recommended.

**Consequences:** personal use is workable (own Premium, own registered app, one user); a public release cannot realistically include it.

**Lighter option, no API (from knowledge, verify crates):** a "Now playing" module using OS media controls (MPRIS on Linux, System Media Transport Controls on Windows) to show and control whatever is playing, Spotify included, with no account, no quota and event-driven updates.

**If the Web API is used:** off by default, token in the OS keychain, no polling (refresh on demand or slowly while the module is on screen), small cost (a few MB, near-zero CPU, plus cached album art if shown). For v1, only keep the module interface generic enough that this can be added later.

---

## 22. UI gaps and feedback on the mockups (added)

The user supplies the UI. The mockups cover the home page, YouTube grid, Twitch grid and the player-over-grid view.

**Existing UI work (14 Nov 2026), in `ui/` in the project folder:** toolkit-neutral HTML/CSS mockups built only from tokens, for **Home** (7 variants: busy day, workout only, grocery + timer, name-only fallback, all modules off, first run, 1000 x 700), **Feeds** (YouTube with Channels Filter, Twitch with Live now row, loading skeleton, empty, error/offline banners, find channels, quiet channel), **Player** (playing, resolving, error, quality menu, docked mini player) and **Settings** (modules with schedule-rule editor, feeds, accounts, player paths, theme picker, companion, workouts, data). Screenshots are in `ui/shots/`. Added in revision (c): **Workouts** (`screens/workouts.html`: session in progress, progression proposed, exercise detail, rest day / no plan), **Calendar** (`calendar.html`: month grid, add deadline/occasion dialog, agenda + reminder card, empty), **Diary** (`diary.html`: covers on, finish dialog, covers off, first use), **Groceries** (`groceries.html`: by aisle with suggestions, shopping mode, empty + undo) and **First run / import / login** (`onboarding.html`: module presets, Takeout drop zone, re-import merge preview, import error, Twitch device code, first sync). Every screen now has a mockup. Known issue: in the Settings theme picker, the theme names under the two dark previews are unreadable. Treat all of this as reference only; the user may redo the screens in Figma.

Points to pass along:

- **Missing screens:** none left as of revision (c); all exist as HTML mockups in `ui/screens/`. They have not been moved into Figma yet.
- **Settings must hold:** module toggles and schedule rules, YouTube import, Twitch login, polling interval, cache size, default quality, theme and companion switches, character thresholds.
- **Home is a layout system, not a fixed layout:** it must handle one, two or more active modules and the fallback view (two name-only YouTube and Twitch lists, with live indicators). Show a visible task count so the character's reaction makes sense. Define how the month widget relates to the calendar page.
- **Sidebar is generated from enabled modules;** add tooltips and think about overflow; the avatar's purpose is undefined.
- **Player view:** mpv draws its own controls. The UI owns the Back button, the quality dropdown and the grid. Decide what Back does (stop, close or leave) and what playback does when switching tabs.
- **Feeds:** Twitch needs live badges and a "live now" row; both need filter chips (all, live, unwatched), refresh and last-updated indicators, and a mark-watched/hide action. Search must be clearly "filter my feed", with a separate "find new channels" action.
- **Legibility:** several low-contrast labels (see section 20). Calendar labels and dates in the mockup are wrong ("Tus", "wed", a 31st in a 30-day month); generate from real dates.
- **Custom title-bar buttons** are extra work, especially on Linux.

### 22.1 Behaviours introduced by the revision (c) screens (proposed defaults)

- **Workouts:** tapping the outlined set pill logs the target reps; long-press or the stepper changes them. After a session that reaches the top of the range, a green card proposes the next step: **Apply from next session** or **Hold this level**. An applied change shows an Undo toast. The exercise detail lists every target change with its reason (`progression_events`), and levels form an editable ladder (for example Knee → Standard → Close-grip → Diamond → Diamond with a 3 s pause).
- **Calendar:** month cells show up to 2 entries, then "+N more". The right column holds the selected day plus "Coming up" (30 days). The add dialog asks: Deadline or Occasion, title, date, optional time, repeats, reminders (several allowed) and a note. While the app is open, a reminder shows as an in-app card (Snooze 1 h / Open / Dismiss); when it is closed, as a system notification. Due tasks appear in cells through the same extension point as the workout dots.
- **Diary:** two "Now" cards (playing, reading) with progress (hours or pages), a "Finished" list (rating, dates, note), year stats, and an "Up next" queue. With covers off, each entry gets a coloured initials tile and no images are downloaded. This is the proposed answer to open question 8 (covers off by default).
- **Groceries:** items are grouped by aisle. Typing suggests past items. **Staples** come back on their own interval (weekly, every 2 weeks, monthly). **Shopping mode** shows one large-target column, and checked items sink to the bottom. "Done shopping" archives the trip. Past trips are kept 8 weeks to power suggestions. New table: `grocery_staples(name, interval_days, enabled)`. `grocery_items` gains `aisle` and `note`.
- **First run:** 4 skippable steps (Modules → YouTube → Twitch → Sync), with no sidebar until the modules are chosen. The module step offers three presets (**Feed reader / Feed + planner / Everything**). "Feed + planner" is pre-selected as the proposed answer to open question 11. Each module shows its rough RAM cost.
- **Import:** a drop zone with 4-step Takeout instructions. A ZIP that has no subscriptions file gives a specific error (file count, what to tick in Takeout). Re-import opens a **merge preview** (new / no longer subscribed / unchanged), with per-row checkboxes and "never remove channels I added by hand". Nothing is applied until the user confirms.
- **Feed pages on first boot** (`screens/feeds-first-run.html`): when the YouTube or Twitch page has no channels, the page is empty except for a centred heading and a **horizontal row of step cards with arrows between them**.
  - **YouTube (5 steps):** Open Google Takeout (link to `takeout.google.com`) → keep only *subscriptions* under YouTube and YouTube Music → Create export (.zip) → download the ZIP from Google's email (no unzipping) → **Import it here**. The last card is the drop target and has an **Open file…** button. While a file is dragged in, the whole page becomes a drop zone. A wrong file marks the step that needs redoing. A successful import shows the channel count, the video-fetch progress and **Undo import**.
  - **Twitch (4 steps, no file because Twitch has no export):** Open `twitch.tv/activate` → enter the code shown in the card (Copy / New code) → press Authorize → come back here, and the page notices the approval by itself. Then it shows "Connected · N follows, M live". "Add channels by name" covers users who don't want to log in.
  - The setup wizard's YouTube and Twitch steps (`onboarding.html` B, D, E) use the same step rows. The step text lives once in `ui/steps.js` and the styles in `ui/base.css`, so the two places cannot drift apart.
- **Twitch login:** device code shown large, plus a button that opens `twitch.tv/activate`, a static expiry countdown and "New code". The only scope is `user:read:follows`, and the token is stored in the OS credential store.
- **First sync** runs in the background with per-platform progress and a "needs a look" row for 404s or deleted channels. "Go to Daily Feed" works right away.

---

## 23. Audience and positioning (added)

- **Feed reader half appeals to:** people who follow many creators and dislike algorithmic feeds, Linux and low-spec users, YouTube and Twitch viewers who want one place, privacy-minded users.
- **Dashboard half appeals to:** people who like cozy or gamified productivity and a single local app instead of several subscriptions.
- **Weak points:** two halves attract different people (the module toggles help); technical friction from yt-dlp and mpv; existing apps already cover each half separately (competitors not researched); platform changes can break features; character art rights for any public release.
- **Best fit today:** a personal tool built around the owner's routine, which is also the safest legally and technically.

---

## 24. Progress log

### 14 Nov 2026: build order steps 2-3 started

- **Workspace:** `Cargo.toml` (workspace, size-optimized release profile) and `crates/core` (`minimal-feed-core`). Dependencies: `rusqlite` (bundled SQLite, FTS5), `quick-xml`, `time`, `thiserror`. No HTTP or async runtime yet.
- **Model** (`model.rs`): `Item`, `Channel`, `ChannelSummary`, `FeedFilter`, keyset `FeedCursor` / `FeedPage`.
- **Store** (`store.rs`): per-module migrations in `schema_versions` (section 18.3), `feed_*` tables, FTS5 index kept in sync by triggers, `feed_poll_state` ready for conditional GET. API: `upsert_channel`, `remove_channel`, `list_channels` (unseen count, last upload), `upsert_items` (returns new count, keeps seen flag), `get_feed` (channel / unseen / live / hide-Shorts filters), `search_local` (prefix match, input escaped), `mark_seen`, `get_item`.
- **YouTube adapter** (`youtube.rs`): `feed_url` (with `UULF` no-Shorts variant), `parse_feed`, thumbnail fallback. Checked against a live feed. **Found [verified]:** the feed-level `<yt:channelId>` drops the `UC` prefix; entry-level IDs keep it, so the parser uses those.
- **Checks:** `cargo test` (10 tests) and `cargo clippy --all-targets` pass. `cargo run --example parse_feed -- feed.xml` parses a saved feed.

**Assumed (open question 1):** RSS for feed polling, with yt-dlp only for playback, search and backfill.

**Blocked:** step 1 (measurement prototype) needs mpv, which isn't installed. yt-dlp and streamlink are installed.

**Next:** HTTP fetch with conditional GET and backoff (section 8), then the Takeout/OPML importer (step 4).

### 14 Nov 2026: remaining screens designed

- Re-read the Figma file "Minimal Feed": still the same five frames, so no design deltas.
- Added five mockup sheets in `ui/screens/` (workouts, calendar, diary, groceries, onboarding) with 20 states in total. They are built only from `ui/base.css`, `ui/tokens.css` and the shared `shell.js` / `mock.js`. Screenshots are in `ui/shots/<page>.png`, sliced into `<page>-N.png`.
- No token changes; `node ui/build-tokens.js` still passes every contrast check.
- New proposed behaviours and two small schema additions (grocery staples, aisle/note) are listed in 22.1.
- **For the importer (step 4):** the onboarding screens fix its UI contract: `preview_import_diff()` must return new / removed / unchanged lists plus a "manually added" flag per channel. The "no subscriptions file" error needs the ZIP's file count.

**Next (unchanged):** HTTP fetch with conditional GET and backoff, then the importer.

### 14 Nov 2026: shared import steps + HTTP fetch and polling

- **UI:** the step rows for the YouTube import and Twitch login now live once in `ui/steps.js` (text) and `ui/base.css` (styles). The feed pages' first run (`feeds-first-run.html`) and the setup wizard (`onboarding.html` B, D, E) both render from them.
- **`poll.rs`:** one polling pass per channel. It builds a conditional request from stored state; 200 parses and stores, 304 does nothing. Network errors, bad statuses and unreadable bodies become `PollOutcome::Failed`, never `Err`, so one bad feed never blocks the others. The channel is never removed on 404. `Err` is reserved for the database.
- **Intervals:** adaptive by the channel's last upload: under 2 days = base (15 min), under 14 days ×4, under 60 days ×12, older ×48. Each consecutive failure doubles the wait. Everything is capped at 24 h, `Retry-After` (seconds) is honoured, and deterministic ±10% jitter (hash of channel id and time, so no `rand` dependency) spreads the requests out. YouTube also has the 15-minute floor (4.1).
- **Store:** feed migration 2 adds `next_due` with an index. New methods: `poll_state`, `save_poll_state`, `due_channels` (most overdue first), `next_due` (so the scheduler can sleep until the earliest due time) and `last_upload`.
- **`http.rs`** (cargo feature `http`, on by default): a blocking `ureq` 3.5 agent shared across requests (connection reuse), 20 s total timeout, a 2 MB body cap, gzip, rustls. The core still builds with `--no-default-features`, leaving only the `Fetcher` trait. **Deviation from section 8:** this is HTTP/1.1 keep-alive, not HTTP/2. With one host and ~9 KB requests this is assumed fine; revisit if the scheduler needs heavy concurrency.
- **Not decided here:** threads and async. `poll_due_youtube` polls sequentially. The scheduler (build step 6) adds the small concurrent pool, staggering and visibility-aware pausing. A blocking client keeps that choice open: a small worker pool, or `spawn_blocking` if an async runtime is picked.
- **Checks:** `cargo test` (17 tests, 7 new with a fake fetcher: adaptive intervals, jitter range, 200→304 with validators, backoff growth and reset, a bad body not storing its ETag, Retry-After, only due channels polled, the 15-minute floor). `cargo clippy --all-targets` is clean, and `--no-default-features` builds.
- **Live check:** `cargo run --example poll -- feed.db UC... UC...` against Kurzgesagt, Tom Scott and a fake ID. It stored 15 + 15 items. The fake ID got HTTP 404 and backed off from 30 to 65 min while staying followed. A second run printed "nothing due"; `--now` re-polled with 0 new items. The release build of the example is 2.4 MB (bundled SQLite + rustls + ureq + parser).

- **Testing aids:** `ui/index.html` links every mockup sheet with a thumbnail. `cargo run --example show_feed -- feed.db [words]` prints the followed channels (with failed-check counts), the newest videos, or a local search. A gap found while testing is fixed: a successful poll now copies the channel's real name from the feed (`Store::rename_channel`, which only touches followed channels). Before, channels added by ID kept the ID as their name.

**Next:** Takeout/OPML importer (build step 4): ZIP search for "subscriptions", CSV/OPML/JSON parsing, and `preview_import_diff()` as specified in 22.1.

### 15 Nov 2026: YouTube feed page in the app

- **UI** (`crates/app/ui/feed.slint`): the Figma "YouTube / Feed" page in Slint: search pill (local FTS search), chips (All / Unwatched with count / Hide Shorts), "Updated N min ago", a Refresh button, the card grid and the Channels Filter panel (avatar initial, "N new"). The grid is a `ListView` of card rows, so only visible rows exist. Cards stretch slightly, and a new column appears at 270 px per card. The panel hides below 900 px of page width. Long titles are cut to two lines. Hovering a card shows a check that toggles watched; watched cards dim.
- **Driver** (`crates/app/src/feed_view.rs`): pages of 60 via the keyset cursor, loading more about a screen before the end. Toggling watched or loading more only replaces the affected rows, so the scroll position stays. Search results get the chip/channel filters applied in Rust (the FTS index is not filtered).
- **Checking channels:** runs on a background thread with its own `Store` on the same file (WAL; the store now sets a 5 s busy timeout). It checks on start, when a 5-minute timer finds channels due, and on Refresh. Refresh also re-checks channels last checked more than 15 min ago that are not backing off. It reports progress every 10 channels ("Checking 214 channels… 38 done") and reloads the grid. New core method: `Store::last_checked(platform)`.
- **Stand-ins:** clicking a card marks it watched and opens it in the default browser until the mpv player exists (step 8). Thumbnails are grey placeholders (step 7). Durations show only when known; YouTube RSS never gives them. No "Find channels" button yet.
- **Known glitch:** a CJK title cut on its second line shows small dots near the commas (seen on the demo "は, が, を…" title). It is not a third line showing through, because a clip box is in place. Not investigated further.
- **Flags:** `--demo` now also seeds six YouTube channels and ten videos. `--page youtube|twitch|workouts|settings` opens on that page.
- **Checks:** `cargo test --workspace` (36 tests, 3 new: relative times, durations, `last_checked`) passes. Clippy shows only an old lint in `build.rs`. Live run against a fresh database with 4 real channels: checked in the background, 60 videos with real channel names, "Updated just now".

**Next:** thumbnail cache (step 7) so the grid shows real images, then the Takeout/OPML importer (step 4); the empty state already points to it.

### 15 Nov 2026 (later): YouTube search via yt-dlp, thumbnails

- **Search changed (user decision):** the search pill searches **YouTube itself** with yt-dlp `ytsearch`, not the stored feed. Enter runs it; results (24 videos, with channel, views and duration) take over the grid, with "‹ Back to feed" and "24 videos on YouTube for “…”". Clearing the text also returns to the feed. Results are not stored and have no watched state; clicking one opens it in the browser for now. New core module `ytdlp.rs` (`--flat-playlist --print`, fields split on U+001F because titles contain `|`; flat results have no upload date, hence views). A search takes about 5 s. Local FTS search still exists in the core but has no UI.
- **Thumbnails (build step 7):** core `thumbs.rs` caches `mqdefault.jpg` (320x180, ~10 KB) on disk under `MinimalFeed/thumbs`, ids validated so they cannot escape the folder. App `thumb_view.rs`: cards call the pure `YtFeed.thumb(id, version)` callback, so only visible cards load (one screen = 9 downloads). Two sleeping download threads, newest request first. Up to 48 decoded images kept. Slint decodes the JPEGs itself, so there is no new dependency.
- **Measured (release, 11.5 MB exe):** about 170-185 MB working set on both home and YouTube pages, idle CPU 0. The home page alone is just as high, so the cost is the renderer/window baseline, not the feed or thumbnails. This is above the 40-100 MB estimate (section 10); trying the software renderer is the next thing to measure.
- **Shorts (corrected):** an earlier note here said Hide Shorts does not work for RSS. That was wrong: channel RSS links Shorts as `/shorts/ID`, and the parser already stores them as Shorts (32 of 60 live items) [verified]. The Shorts-looking thumbnails were real Shorts shown because Hide Shorts was off. A yt-dlp Shorts-tab lookup was tried and removed as unneeded. Also found: the `UULF`/`UUSH` playlist feeds return 404 [checked 15 Nov 2026].
- **YouTube RSS outage:** later on 15 Nov every channel feed returned 404 (plain curl too) for at least 20 min. Section 4.1 already expects transient 404s; the poller backs off and keeps the channels. If it lasts, yt-dlp could serve as a fallback feed source.
- **Checks:** 40 tests pass (core 21, app 14, tasks 5). Live: feed and "pasta grannies" search both show thumbnails.

- **Renderer measured (release, YouTube page, idle 8 s):** default `winit-femtovg` (GPU) 156 MB working set / 254 MB private. `SLINT_BACKEND=winit-software` 32 MB / 67 MB. Idle CPU 0 for both. The software renderer draws the feed page the same, but the home deck's back stack layer comes out flat (third layer missing, right corner square). Animation CPU with software rendering is not measured yet (needs interaction). Not switched; waiting on the user's choice.

- **15 Nov 2026: Settings page + low-memory mode (user chose "setting").** Core: `settings` key/value table (own migration module), `Store::setting` / `set_setting`. App: `ui/settings.slint` (Performance card, Toggle, SettingRow) on page 9, `src/settings_view.rs`. A saved `renderer = software` selects winit + the software renderer through `slint::BackendSelector` before the window is created (`SLINT_BACKEND` still overrides). Default stays GPU. Verified: 29 MB working set with the setting on. Clicking the toggle is untested (synthetic clicks do not reach the window); the stored value was set with node:sqlite for the test.
- **15 Nov 2026: Takeout importer, core half (step 4).** `crates/core/src/import.rs`: `read_subscriptions(path)` takes a ZIP (detected by its `PK` header) or a loose file. Inside a ZIP it tries names containing "subscriptions" first, then every CSV/OPML/XML/JSON entry, because Takeout's file names and CSV headers are translated (e.g. `abonnements.csv`). The format is recognised from content: CSV with any headers (the id column is the bare `UC…` id, the title is the last other column), OPML (`xmlUrl`/`htmlUrl`), NewPipe JSON (objects with url + name) and Invidious JSON (bare id list, no names). Files are capped at 16 MB. Errors: `NoSubscriptions { files }` (for the "archive has N files" message), `NoChannels`, `Unreadable`. Store: migration 3 adds `feed_channels.source` (`manual` default, `import`); `preview_import_diff(platform, &channels)` returns new / removed / unchanged, each followed channel with a `manual` flag; `apply_import(platform, add, remove, now)` applies the confirmed rows in one transaction (nameless channels show their id until the first poll renames them). New deps: `zip` 2 (read-only deflate, no zopfli), `flate2`, `serde_json`. Tested with synthetic files only: no real Takeout export was on this PC.

- **15 Nov 2026: import UI.** `ui/import.slint` (global `YtImport`; `YouTubeFirstRun` with the 5 step cards, error banner and flagged step; `ImportDialog` "Review import" with tags, a virtualized list of new / removed rows with checkboxes, "Never remove channels I added by hand", and "Add N, remove M") and `src/import_view.rs`. The YouTube page shows the first-run steps while no channel is followed (the feed widgets are not built then). Settings has a Feeds card with **Import…** for re-imports. `rfd` 0.15 gives the system file dialog; picking and reading run on a thread. Confirm calls `Store::apply_import` (now `&self`, using `unchecked_transaction`) and then `feed_view::after_import`, which reloads and fetches the new channels. `--import <file>` opens the review directly (testing, and later "Open with"). `examples/import_check.rs` prints what a file yields. Verified by screenshot: first-run page, the review for a Takeout-style ZIP (2 new, 1 removed, 1 hand-added kept), the "no subscriptions" error with step 2 flagged. **Not verified:** clicking (the toggles, Confirm, Open file…) because synthetic clicks don't reach the window; the confirm path is covered by the core merge test only. Drag-and-drop is not built (the step text says "Pick the ZIP you downloaded"). Exe now 12.0 MB.

- **15 Nov 2026: real import (179 channels) exposed flaky YouTube RSS.** After the user's import only 2 channels loaded: 177 feed requests failed (404/500), and the app said "Nothing new". Probing showed about 1 in 6 RSS requests succeeding for channels that exist, later fewer. Fixes: `PollConfig.attempts` / `retry_pause` (in-check retries for 404, 5xx, transport errors; not 429; app uses 2 × 800 ms); **yt-dlp fallback** `ytdlp::channel_uploads` (Videos tab, `--flat-playlist`, `youtubetab:approximate_date`, ~1.6 s, dates rounded to midnight UTC, durations included) wired through `poll::poll_youtube_or`, where a working fallback counts as success (no backoff); `upsert_items` keeps RSS descriptions and lets a precise RSS date replace a rounded one; the app checks with 4 workers (own connections) and drops stale progress reports; Refresh now includes failed channels; `Store::unloaded_channels` drives "Couldn't load … yet" and "· N channels not loaded yet". Measured on a copy of the user's database: before, 13 / 179 loaded after 150 s; after, 172 / 179 (2,420 videos). 7 still fail (not investigated: possibly channels without a Videos tab or deleted ones). Seen in the channel list: emoji-only names render blank and names with leading symbols sort first.

**Next:** the user's 7 unloaded channels, emoji in channel names; then the user clicking through Import once. After that: the mpv player (build step 5), or "Add a channel by link".

### 15 Nov 2026: embedded mpv player (build steps 8 + 10, Windows)

- **Core `player.rs`:** spawns mpv (found via setting `mpv_path`, then PATH, then `Program Files\MPV Player`, `Program Files\mpv`, `LOCALAPPDATA\Programs\mpv`, scoop). mpv resolves streams with its own yt-dlp hook (`try_ytdl_first`). Args: `--idle --keep-open --hwdec=auto-safe`, 64 MiB forward / 16 MiB back demuxer cache, `--ytdl-format` per quality (Best, 1080p, 720p, 480p, 360p, Audio only; AV1 skipped while another codec exists, every selector ends in a plain fallback). JSON IPC over a named pipe: one connection only reads events (first frame, failure with the last yt-dlp error lines, fullscreen, exit); each command opens its own short connection, because a synchronous Windows pipe handle blocks when one thread reads while another writes. Quality change reloads in place and keeps the position (not for live). `examples/play.rs` plays a URL and prints events.
- **App:** `video_surface.rs` creates a Win32 child window (black class brush, parent gets `WS_CLIPCHILDREN`) and passes its handle as `--wid`. `ui/player.slint` + `src/player_view.rs` follow handover 9.1: dark strip with Back, the video, a now-playing row with the quality menu (opens downward), static "Getting the stream…" and "Couldn't play this video" panels (Retry, Try lower quality, Open in browser, Copy details), and a docked mini player (352x198) on other pages. Each place that can hold the video is a `VideoSlot` that reports its window position; only one exists at a time. The native window is shown only after mpv's first frame. mpv's fullscreen (button, double-click, `f`) makes the app window fullscreen with the video covering it; Esc returns. Back, the mini player's close and `q` in mpv kill mpv. The menu's quality is saved as the default (`player_quality`); "Try 720p" after an error is per video. Feed cards and YouTube search results now open in the player (a 1.5 px blue→red outline marks the playing card); the search pill, chips and channels panel hide while the player is open.
- **Verified (screenshots, debug build):** playing embedded, loading and error panels (fake video id → "This video is unavailable" from yt-dlp), mini player on Home. (The fullscreen check here was wrong, see the fix below.) Killing the app also ends mpv (it exits with its parent window). mpv used about 100 MB working set on a 240p video. First frame after about 5 s for YouTube.
- **Not verified:** clicking (synthetic clicks don't reach the window), so the quality menu, Back, Retry and the mini player's buttons were not pressed; the quality reload itself was checked with `examples/play.rs --switch`. Not built: an mpv path field in Settings (the key exists), macOS/Linux embedding (mpv opens its own window there).
- **New flags:** `--play <url>` opens the player on the YouTube page; with `--page home` it opens docked.
- **Checks:** 56 tests (4 new in `player.rs`), clippy clean apart from the old `build.rs` lint.

**Next:** Twitch (the user chose to decide the auth route after trying the player: Helix with their own public Client ID and device-code login, or no login with Twitch's unofficial web API).

### 15 Nov 2026: fix, mpv's controls never appeared

- **Found [verified]:** with `--wid` on Windows, mpv creates its window inside ours **disabled** (`WS_DISABLED`). Windows sends a disabled window's mouse input to its parent, so mpv saw no mouse (`mouse-pos` stayed 0,0) and its on-screen controller never showed. The controller itself was there: forcing it visible over IPC drew it. `--input-vo-keyboard=yes` does not change this.
- **Fix:** `VideoSurface::enable_input` re-enables mpv's window (`EnableWindow` on our child's children) on every first-frame event. Verified: mpv then reports the cursor (`hover: true`) and the controls fade in on hover.
- **mpv ends with the app, crash included:** `src/job.rs` puts each mpv in a Windows job object with kill-on-close (only mpv, not the app, so browsers opened from the app survive). Verified by force-killing the app while playing (mpv gone) and while loading (mpv and its yt-dlp both gone). Before this, a force-killed app could leave mpv running.

### 15 Nov 2026: fix, fullscreen was black on the real screen

- **Found:** making the app window fullscreen showed only black (sound kept playing). A GPU-drawn window that fills the monitor can be shown by Windows without composition ("independent flip"), which drops the video drawn by mpv's process in our child window. Desktop screenshots (GDI `CopyFromScreen`) still go through the compositor, so they showed the video. **Screenshots cannot verify fullscreen; only the real screen can.** Fullscreen from a maximized window was broken a second way: the overlay slot hid the video and the second click of the double-click opened the card under it.
- **Fix:** the app window never goes fullscreen. `VideoSurface::set_fullscreen` detaches the video window into a borderless popup over the monitor (owned by the app window), the way standalone mpv does fullscreen, and reattaches it on exit. Keyboard focus goes back to mpv's window after each switch, so Esc works. The Slint fullscreen overlay and `Player.fullscreen` are gone.
- **Verified (window tree, not pixels):** from a normal and a maximized window, double-click puts the detached video window over the whole monitor while the app window keeps its size; Esc puts it back in its slot with the same video playing. The real-screen picture still needs the user's check.

### 15 Nov 2026: faster start (warm mpv + hover preload), loading spinner

- **Measured why a video took ~4 s:** yt-dlp start 0.5 s + page/API extraction 1.8 s, then mpv opening the separate video and audio streams and buffering 1.5-2 s (3.8 s at 1080p, 4.4 s at Best on a 4K video). yt-dlp also warns that no JavaScript runtime is enabled (Node is installed but yt-dlp only enables deno by default); no formats were missing yet. Not changed: `--js-runtimes node` is a candidate.
- **Warm mpv (user's choice):** on the YouTube and Twitch pages one mpv waits idle; leaving them kills it unless a video plays in the mini player. Back now stops playback (`stop`) instead of killing mpv while on a feed page. Core: `Mpv::start` takes an optional URL; commands go through one ordered queue on a `mpv-commands` thread (`load`, `resume`, `stop`, `set_quality(url, q)`), replacing the per-command threads, so a preload and a click can never run out of order.
- **Hover preload (user's choice):** resting the pointer on a card for 350 ms loads that video paused and hidden, with `cache-secs` 5 (measured: 5.0 s, 4.7 MB at 1080p, instead of filling the 64 MB cache); clicking it unpauses and restores the full cache. A failed preload stays quiet and the click tries again (seen with a members-only video: the click then showed YouTube's reason).
- **Measured end to end** (release build, copy of the user's database via `APPDATA`, real mouse input): idle mpv on the YouTube tab; rest 7 s on a card → preloaded, paused, 5.0 s buffered; click → video visible after 5 ms; a card clicked without resting → 1.6-3.7 s; Back then Home → mpv gone.
- **Known:** a grid reload (background channel check) under a pointer that does not move drops the hover until the pointer moves. Test scripts must bring the app to the front first (Alt + `SetForegroundWindow`), or the pointer lands on another window.
- **Loading spinner (user's request, replaces the "static, no spinner" default in 9.1):** a rotating ring above "Getting the stream…" (also small in the mini player). It animates only while the panel exists.

### 15 Nov 2026: Twitch page (build step 5)

- **Auth route (user's choice):** official Helix API with the user's own **Public** app registration and the Device Code Grant. No secret anywhere. **Verified against Twitch's docs (15 Nov 2026):** `POST id.twitch.tv/oauth2/device` (`client_id`, `scopes`) returns `device_code`, `user_code`, `verification_uri` (activate link with the code filled in), `expires_in` 1800, `interval` 5; polling `oauth2/token` with `grant_type=urn:ietf:params:oauth:grant-type:device_code` answers 400 `authorization_pending` until approved. Access tokens last ~4 h. A public client's refresh tokens need no secret, **expire after 30 days and are single use**. Not documented: messages for denied or expired codes, so any other message is treated as failed.
- **Core `twitch.rs`:** pure JSON parsing (device code, token replies, `channels/followed`, `streams/followed`, `videos?type=archive`, `3h8m33s` durations, `{width}`/`%{width}` thumbnails at 320x180), `sync_follows` (mirrors the follow list; hand-added channels are never removed), `poll_vods` (same poll state, adaptive interval and backoff as YouTube), and the blocking `Helix` client (feature `http`). `http.rs` gained `get_text` (headers) and `post_form`. `thumbs.rs` gained `fetch_url(url, max_age)`, files keyed by a stable FNV hash of the URL.
- **App:** `src/twitch_view.rs`, `ui/twitch.slint`, `src/secret.rs`. Client ID in setting `twitch_client_id`; tokens in **Windows Credential Manager** (`MinimalFeed/twitch`; other OSes fall back to the settings table for now). One sync pass at a time (start, every 2 min, Refresh): refreshes the token 5 min before expiry and saves the new pair at once, retries a 401 once after a refresh, re-reads follows every 6 h (Refresh: now), fetches live streams (kept in memory, shown before the VOD checks finish), then checks due channels' last 10 VODs. A refused refresh logs out with "Your Twitch login expired. Connect again."; network errors keep the login.
- **Page (mockup feeds.html B):** chips All / Live N / Unwatched N, "Live status … · VODs …", Refresh, "Live now" row with "Live ● 18.4k" badges and "Live · 2h 14m", then "Recent broadcasts". Live previews re-download at most every 4 min. Live cards don't preload on hover (a paused live stream falls behind). First run without channels: three steps to register an app and paste the Client ID, then the four device-code steps from `ui/steps.js` with Copy, New code and a live "Waiting · 24:13". An unknown Client ID returns to the paste step with the old value kept. With channels but no login, a banner over the cached feed shows Connect and the code inline. Settings: Twitch account row (Connect / Log out) and a Client ID field.
- **Shared UI:** `FeedCard` is now exported and driven by properties/callbacks (both pages use it); thumbnails moved to a `Thumbs` global; `StepCard`, `Arrow`, `GhostButton` exported with an accent colour.
- **Verified:** screenshots of the demo Twitch page (`--demo --page twitch`, sample live streams and VODs), the register steps, Settings, and the YouTube page after the refactor. A real request to Twitch with a made-up Client ID got "invalid client" and the page returned to the paste step. 63 tests pass (7 new); clippy only shows the old `build.rs` lint. Release exe 12.7 MB (was 12.0).
- **Not verified:** a real login, follow sync, live list and VOD playback. They need the user's Client ID. Clicks are still not scriptable, so Copy, New code, Save and Log out were not pressed. First sync with many follows checks channels one after another (~0.2 s each). "Find channels", add-by-name and the Twitch search pill are not built.

**Next:** the user registers a Twitch app, pastes the Client ID and logs in; then check follow sync, live playback through mpv/yt-dlp, and VOD playback.

### 15 Nov 2026: Twitch "Find channels"

- **Verified (Twitch API reference, 15 Nov 2026):** `GET helix/search/channels` (`query`, `first` ≤ 100, `live_only`) works with a user token; each result has `id`, `broadcaster_login`, `display_name`, `game_name`, `is_live`, `title`, `started_at`, and `thumbnail_url`, which is the **profile picture**, not a stream frame. `GET helix/streams` takes up to 100 repeated `user_id` parameters. **No Helix endpoint follows a channel for the user**, so "Add" puts the channel in the app's own list (`source = manual`), and the follow sync never removes it.
- **Core:** `ChannelResult`, `parse_channel_search`, `encode_query`, `Helix::search_channels`, `Helix::streams_for(ids)`. `Store::channel_sources(platform)` returns (id, added by hand). The sync pass now gets live status for **every** Twitch channel in the app by id (one request per 100) instead of `streams/followed`, so channels added here get live badges too.
- **UI (mockup feeds.html F):** "+ Find channels" in the Twitch toolbar (only when connected) opens a separate view titled "Find Twitch channels": "‹ Back to feed", a search pill (Enter searches, 20 results), "N channels on Twitch · results come from Twitch, not your feed", and rows with the profile picture (red ring while live), name, "Live · game · title", and **Add** / **Remove** (only for channels added here) / "✓ Followed on Twitch" (the follow sync owns those). Adding runs a sync pass at once, so the channel's broadcasts and live status show up within seconds. `SearchPill` gained a `placeholder` and is exported.
- **Testing aid:** `--find <words>` opens the view and searches; with `--demo` it shows sample results.
- **Verified:** screenshots of `--demo --find minecraft` and of the toolbar button. 65 tests pass; clippy clean apart from the old `build.rs` lint.
- **Not verified:** a real search, real profile pictures and Add → sync, which all need the user's login. A 401 during search asks the user to retry instead of refreshing the token there, because only the sync pass refreshes (single-use refresh tokens).

### 15 Nov 2026: Twitch search pill (live streams)

- **User's choice:** like the YouTube pill, the Twitch pill searches **Twitch itself**, not the stored feed. Helix has no video or stream search (only channels and categories), so `Helix::search_live` calls `search/channels?live_only=true` (24) and then `streams?user_id=…` for thumbnails, viewers and start times, most viewers first. That is two requests, about 0.5 s **[estimate, not measured]**.
- **UI:** the pill ("Search live on Twitch", only shown when connected) sits above the chips; Enter searches. The results take over the grid as live cards ("Live ● 1.2k", "Live · 47m") with "‹ Back to feed" and "N live streams on Twitch for “…”" in place of the chips. Clearing the text also goes back. Cards play in the player like live follows (no hover preload). The 2-minute sync leaves the results alone.
- **Testing aid:** `--search <words>`. With `--demo` it filters the sample live streams, and every word must match the name, title or game.
- **Verified:** screenshots of `--demo --search chat` (1 result) and `--demo --search zelda` (empty state). 66 tests pass; clippy clean apart from the old `build.rs` lint.
- **Not verified:** a real search against Twitch (needs the user's login). Which fields Twitch's channel search matches is also unchecked, so the empty state only says that only live channels are searched.

### 15 Nov 2026: YouTube "Add channel" (by link or @handle)

- **User's choice:** YouTube first, because channels could only come from a Takeout import. (On Twitch, Find channels already covers adding.)
- **Core:** `youtube::parse_channel_ref` reads `/channel/UC…` links and bare `UC…` ids (no lookup), `@handle` (with or without the link, any tab), bare handles, `/c/` and `/user/` links, and video links (`watch?v=`, `youtu.be/`, `/shorts/`, `/live/`). Text with spaces is refused, because YouTube has no exact lookup by display name. `ytdlp::resolve_channel` reads the first entry of the channel's **Videos tab** with `--flat-playlist --playlist-items 1`. **Measured:** about 1.6-1.8 s (the bare channel page took 5.8 s), and about 2.4 s for a video link. A 404 fails at once ("YouTube has no channel at that address."). Any other failure retries the channel's main page, for channels with no Videos tab. `examples/resolve.rs` prints what a link resolves to.
- **Fix found while testing [verified]:** on Windows, piped yt-dlp output was in the ANSI code page: "–" arrived as byte 0x96, and CJK text as "?". `ytdlp::run` now passes `--encoding utf-8`. This also fixes names and titles in YouTube search results and in the uploads fallback.
- **UI:** `ui/add_channel.slint` (global `YtAdd`, `AddChannelBar`). "+ Add channel" in the YouTube toolbar opens a bar under it: a field ("Channel link, @handle, or a link to one of its videos"), Add ("Looking up…" while busy), Close, and a status line ("Added …", "… is already in your list", or the error). The first-run page shows the same field under the Takeout steps ("Or add channels one at a time"; `YouTubeFirstRun` now takes children). A new channel is saved as `manual`, so re-imports never remove it unasked. The filter selects it and its videos are fetched at once. `TextField` and `OutlineButton` moved to `common.slint`.
- **Testing aid:** `--add <link>`.
- **Verified:** live, on a fresh database (`APPDATA` in the scratchpad): `--add @kurzgesagt` → "Added Kurzgesagt – In a Nutshell." (UTF-8 dash intact), 15 videos with thumbnails, channel selected in the filter. Resolver also checked live with a video link (Rick Astley), `@Vsauce`, a bare `UC…` id, a missing handle and "Tom Scott" (refused). 68 tests pass; clippy clean apart from the old `build.rs` lint.
- **Not built:** removing a channel from the app (the mockup's "Remove channel" on an empty channel), and a search for channels by name (the mockup's YouTube "Find channels").

### 15 Nov 2026: YouTube "Remove channel"

- **Core:** `Store::get_feed` now lists only videos of channels still in `feed_channels` (an `EXISTS` check). Before, videos of a removed channel stayed in "All", and this also applied to channels dropped by a re-import or by the Twitch follow sync. Their rows stay in the database, so local search still finds them. Re-adding the channel brings its videos back. Store tests now follow their channels first. New test: `removed_channels_leave_the_feed_but_stay_searchable`.
- **UI:** in the Channels Filter, the **selected** channel row shows a small "Remove" button. It only appears on the selected row, so it never pops up under a passing pointer. Clicking it asks in place: the subtitle becomes "Remove?", with a red **Remove** and **Cancel**. Clicking any row cancels the question. After removing, the filter goes back to "All channels". `YtFeed.removing` (the id being asked about) and `YtFeed.remove-channel(id)` drive it; Rust is in `FeedView::remove_channel`.
- **Testing aid:** `--remove <channel id>` selects the channel and asks; add `--yes` to remove it.
- **Verified:** screenshots of `--demo --remove UCsX…` (the question on Kurzgesagt's row) and with `--yes`: 5 channels left, Kurzgesagt's videos gone from All, unwatched count 10 → 8. 69 tests pass; clippy clean apart from the old `build.rs` lint.
- **Not built:** an undo after removing, and removing a channel when the window is narrower than 900 px, where the Channels Filter panel is hidden.

### 15 Nov 2026: Follow button in the player

- **User's request:** a button to follow the creator of the open video when their channel is not in the list yet, in the now-playing row with the title and the quality menu.
- **How:** `PlayRequest` now carries `channel_id`. It is filled for feed items, YouTube search results (yt-dlp gives `channel_id`), and Twitch VODs, live follows and live search results (`user_id`). `PlayerView::play` sets `Player.follow-state`: 0 is hidden (id unknown, or the channel is already in the list for that page's platform), 1 is **+ Follow** (an `OutlineButton`), and 2 is "✓ Following", shown after a click until the next video. `main::install_follow` handles `Player.follow` and sends it to `feed_view::follow` or `twitch_view::follow`. Both save the channel as `manual`, reload, and fetch at once (YouTube check / Twitch sync). On Twitch it adds the channel to the app's list, as Find channels does, because Helix cannot follow on Twitch.
- **Testing aid:** `--play <url> --channel <id>` gives the video a YouTube channel; `--follow` presses Follow.
- **Verified (screenshots, demo):** Kurzgesagt removed, then its video played: + Follow shows. With `--follow`: "✓ Following", and Kurzgesagt's videos are back in the grid under the player. With Kurzgesagt still followed: no button. 69 tests pass; clippy clean apart from the old `build.rs` lint.
- **Not verified:** Follow from a real YouTube search result or a Twitch stream. Both use the same code path, but I have only tested it through the flags. Not in the mini player (no room).

### 15 Nov 2026: Player refinements (focus, seek-back buffer, mini player on Back)

- **Keyboard focus [verified]:** when a video starts in the big player, mpv's window gets the keyboard (`VideoSurface::focus_video`, the `SetFocus` that fullscreen already used), so space, the arrows and `f` work without clicking the video first. It also happens when the mini player is opened back up (`Player.expanded`). It does not happen in the mini player, where you are using another page. Checked over mpv's IPC after a simulated space press: `pause` went false → true in the big player and stayed false in the mini player. (Not compared against the old build.)
- **Seek-back buffer [measured]:** mpv now keeps its cache on disk (`--cache-on-disk`, `--demuxer-cache-dir=%TEMP%\MinimalFeed-mpv`, `--demuxer-seekable-cache=yes`) with a 1 GB back buffer (`BACK_MB`). Before, it was 16 MB in memory. `MpvOptions` gained `cache_dir` and `back_mb`. Measured on a 12-minute 1080p video at 6× speed:
  - Before: everything earlier than about 1–2 min behind the playhead was dropped (seekable 156-526 s at 217 s), and seeking there downloaded it again. mpv peaked at 242 MB private memory.
  - Now: the whole video stays seekable (0-735 s) and mpv peaks at 161 MB.
  - The cache folder was empty after each run (mpv removes its file).
  Disk use per video is bounded at about 1.1 GB (forward + back).
- **Mini player on Back:** Back no longer stops the video. It sets `Player.mini`, and the video continues in the mini player on the same page. `player-here` and `player-docked` in app.slint now include `mini`. The video stops only when the mini player's ✕ is pressed or another video starts; `play()` and `close()` clear `mini`. The mini player's ↩ opens it again. Back on a failed video still closes it. Hover preloads stay off while the mini player plays, because a preload would replace its video.
- **Testing aid:** `--mini` (with `--play`) presses Back once the video starts. Screenshot verified: the feed is back at full width, and the video keeps playing in the bottom-right corner.
- **Build note:** rustc crashed once (`STATUS_STACK_BUFFER_OVERRUN`) while generating code. `cargo check` passed; deleting `target/debug/incremental/minimal_feed-*` fixed it.
- 69 tests pass (the mpv args test now covers the disk cache); clippy clean apart from the old `build.rs` lint.

### 15 Nov 2026: Usable without an account (search first, setup on request)

- **User's request:** search and play on both platforms without linking an account or importing a subscription list. A prompt leads to the existing steps.
- **User's choice for Twitch:** watch a channel by name, plus a bundled Client ID. The unofficial GQL search was declined because it is against Twitch's developer terms.
- **YouTube:** with no channels followed, the page opens at the search pill (yt-dlp search needs no account). Under the pill, a `SetupPrompt` says "Add your YouTube subscriptions to get a feed…" with an **Add subscriptions** button. The button sets `YtFeed.steps` and shows the Takeout steps plus the one-channel field, with "‹ Back to search". The chips, Add channel and the Channels Filter stay hidden until a channel exists, and the grid takes the full width. Once a channel exists the steps close by themselves (`changed channel-count`). Empty state: "Search YouTube above · Videos play right here, no account needed."
- **Twitch, no login:** with nothing followed and no login, the pill reads "Watch a Twitch channel: name or link". `twitch::parse_login` accepts a name, `@name` or any channel link. `ytdlp::twitch_channel` then runs two yt-dlp calls at once: the live stream (`twitch_live_args`) and the latest 24 past broadcasts from the Videos page (`twitch_vods_args`). Both need no account, about 2 s **[measured]**. Results reuse the search-mode grid: "Live now" and "Past broadcasts" sections, with a label like "gamesdonequick · offline · 24 past broadcasts". Card ids for these broadcasts are `CHANNEL_VOD_ID - i`.
  - **Gaps:** yt-dlp gives no viewer count, no game and no user id here. The live badge shows "Live ●" without a count, and there is no Follow button.
  - **Dates:** the flat listing has no date. `vod_start` reads it from the thumbnail path (`…_{start}//thumb/`) **[inferred: matched the broadcasts checked]**, and falls back to the view count.
  - The stream title comes from yt-dlp's `description`; its `title` is "Name (live) date".
  - Errors: "Twitch has no channel named …"; text that is not a name gets the hint.
- **Twitch prompt:** "Log in to Twitch to search live channels, see who's live, and keep a feed…" with **Log in**. The button sets `TwFeed.steps`; when a Client ID is known it also starts the device-code login, so the code steps show at once. Otherwise it shows the registration steps. "‹ Back" returns, and a finished login closes the steps (`changed account`). The `LoginBanner` stays for a logged-out user who has a cached feed.
- **Bundled Client ID:** `BUNDLED_CLIENT_ID` in twitch_view.rs is empty for now. Once the app is registered (Public client, no secret, so it may ship in the binary), put the ID there; users then only see the Log in code steps. A Client ID pasted in Settings still takes precedence.
- **Shared UI:** `BackLink` (common.slint), `SetupPrompt` (import.slint). The live badge hides an empty viewer count.
- **Testing aid:** `--steps` opens both steps pages.
- **Verified (screenshots, fresh database):** YouTube without channels (prompt and empty state) and its steps with Back. Twitch without login (prompt), its registration steps with Back, `--search lofigirl` (live, real preview, "Live · 9h 57m"), and `--search https://www.twitch.tv/gamesdonequick` (offline, 24 broadcasts with dates and durations). The demo pages are unchanged. yt-dlp resolves stream URLs for a VOD and a live channel without login; playback itself in the app was not run for these. 71 tests pass; clippy clean apart from the old `build.rs` lint.

### 15 Nov 2026: Workouts page, step 1 (plan + logging)

- **User's requirement:** every exercise has a **set count, a rep count (range), a tempo, and one difficulty setting**: a weight, an angle, a harder variation, one arm/leg at a time, or something else.
- **New module crate `crates/workouts`** (`minimal-feed-workouts`, own `workouts_` tables and migration, like `tasks`): `workouts_exercises` (name, sets, rep_min, rep_max, tempo, difficulty_kind, difficulty, position, removed_at) and `workouts_sets` (exercise, local day, set_no, reps, logged_at, plus a **copy of the tempo and difficulty at logging time**, so editing an exercise never rewrites history; handover 19.3). `DifficultyKind`: none / weight / angle / variation / one_side / other, with free text. `difficulty_label` adds the unit to a bare number ("10" → "10 kg", "30" → "30°"); an empty one-side reads "One side". `ExerciseInput::validate` trims, clamps sets 1-10 and reps 1-200, swaps a reversed range, and refuses a missing name or a missing value for weight/angle/variation/other. API: `list_exercises`, `get_exercise` (also removed ones), `add_exercise`, `update_exercise`, `remove_exercise` (soft: logs stay), `sets_on(day)`, `last_time` (reps of the previous session), `log_set` (extra sets past the plan allowed), `unlog_last_set`.
- **UI** (`ui/workouts.slint`, `src/workouts_view.rs`, page 3, mockup A/D): "Today's Session" card with "N of M done"; each row shows name (✓ when done), difficulty tag, "3 × 6–10 · tempo 3-1-1", set pills (filled = logged, outlined = next, quiet = later) and "Last time: 10, 9, 9". The selected row (click a row; defaults to the first unfinished) has "Set N", a reps stepper and **Log set**, plus **Edit**. Tapping the outlined pill logs the stepper's reps in one tap; tapping the last filled pill undoes it. The stepper suggests the same set from last time, else the set just logged, else the bottom of the range. The add/edit form (inline) has Name, Sets, Reps min-max, Tempo, and Difficulty chips with a value field whose hint fits the kind; Remove asks first. Empty state: "No plan yet · Add your first exercise".
- **Assumed:** every exercise in the plan is in today's session (no training days yet). The day is fixed at app start, so a session past midnight logs to the day it began.
- **Testing aid:** `--exercise new` (or an id) opens the form. `--demo` seeds six exercises, one per difficulty kind, a session three days ago, and today partly logged.
- **Verified (screenshots):** demo session (pull-ups done, push-ups 2/3 with the stepper on set 3 suggesting 9), the edit form for push-ups (Variation "Diamond"), and the add form on a fresh database. 78 tests pass (7 new); clippy clean apart from the old `build.rs` lint.
- **Not verified:** clicking (synthetic clicks still don't reach the window), so Log set, undo, Save and Remove were not pressed; the core paths behind them are unit-tested.

**Next for Workouts:** training days (which exercises on which weekdays, "Rest day" state), the progression rules of 19.2 (propose a step: reps → sets → difficulty → weight), "This Week" and the progress card, then the home widget.

### 15 Nov 2026: Workouts step 2 (training days, rest day, This Week)

- **Training days are per exercise** (decision made here: simpler than named "Upper / Lower" templates and covers the same plans). Workouts migration 2 adds `workouts_exercises.days`, one bit per weekday (bit 0 Monday); exercises from step 1 keep every day. `ExerciseInput.days` must have at least one day (`InputError::NoDays`).
- **Core:** `session(day, weekday, also)` = exercises planned for that weekday, plus any with a set logged that day (so an off-day session stays visible), plus optionally another weekday's plan ("train anyway"); removed exercises never show. `trained_days(from, to)` lists days with sets. `on_day`, `Days`, `EVERY_DAY`.
- **UI:**
  - Form: a **Days** row (Mon…Sun chips). A new exercise starts on the day on screen, so it shows up at once.
  - **Rest day** (mockup D): "Today" heading, "Rest day", "Next session: Wednesday 18 Nov, 3 exercises. Want to train anyway?" and **Start a session today**, which pulls that day's exercises into today (kept in memory; once a set is logged they stay via the session rule).
  - **This Week** card (right column from 1150 px, above the session when narrower): Monday-first cells with weekday, date, "3 ex" / "Rest", a green dot for a day with sets, a red dot for a planned day that passed without any (handover 15 legend), today outlined, "N of M sessions" (trained days / planned days). Clicking a day shows **that day's plan** ("Monday 9 Nov", "‹ Today") with Edit on each row and no logging.
- **Testing aids:** `--day YYYY-MM-DD` makes the Workouts page treat that date as today; `--week-day N` (0 Monday) opens that day's plan. `--demo` now seeds an upper / lower split relative to today's weekday (upper today and +3 days, lower +1 and +4) with the last two sessions logged.
- **Verified (screenshots):** demo session with the week card (Mon red, Wed/Thu/today green, "3 of 4 sessions"), rest day via `--day 2026-11-17`, Monday's plan via `--week-day 0`, and editing Goblet squat from it (Days Mon + Thu). 80 tests pass (2 new); clippy clean apart from the old `build.rs` lint.
- **Not verified:** clicks (Start a session today, day cells, day chips), and the stacked layout below 1150 px (the screenshot script fixes the window at 1440 px).

**Next for Workouts:** progression proposals (19.2: reps → sets → difficulty step → weight, propose with one tap, hold, undo, `progression_events`), then the progress card, then the home widget.

### 15 Nov 2026: Workouts step 3 (progression proposals, 19.2 / 19.3)

- **Rule per exercise, stored as data** (migration 3: `step_kind`, `step_sessions`, `weight_step`, `levels`): when every planned set reaches the top of the rep range for N sessions in a row (1-4, default 2), propose one step: **Add reps** (range moves up 2, 6–10 → 8–12), **Add a set** (cap 10), **Next level** (first entry of the exercise's list of next levels, which is then dropped; a "None" difficulty becomes a variation), or **Add weight** (numeric weight + step, default 2.5 kg; validation requires difficulty Weight with a number). A new exercise's step follows its difficulty kind (weight → add weight; variation, angle, one side → next level; else add reps).
- **Judging (`progression::propose`):** only sessions after the last change count (applied, eased, edited, held), so old sessions are judged against the target that applied then (19.3 versioned targets, done as an event log rather than per-target rows). Today's session counts once all its planned sets are in. **Failure policy:** one miss holds; two sessions in a row short of sets or below the bottom of the range, right after an applied step, propose going back to the target before it. Misses with no step before them just hold. At the top with nowhere to go (no level left, non-numeric weight, caps) gives a "Stuck" banner with Edit.
- **Event log** `workouts_events` (kind applied / eased / held / edited, reason, full target before and after, `undone_at`). Editing sets, reps or difficulty in the form records an "edited" event (name, tempo, days or a new level list alone do not). **Undo** reverts the latest applied or eased change while no set has been logged since; the step is then proposed again. "Last time" now ignores sessions from before the last change, since they were at another level.
- **UI:** proposal banners at the top of today's session (mockup B): green "Ring rows: all sets at 12 for 2 sessions. Ready for the next step?", "Feet elevated, 3 × 8–12 → **Feet on rings, 3 × 8–12**", **Apply** / **Hold this level**, and the rule text; amber "… missed the target twice. Go back one step?" with **Go back** / **Keep trying**. After Apply, a dark bar "✓ Ring rows set to Feet on rings, 3 × 8–12 · Undo" until the next action. Form: a **Progress** row (Add reps / Add a set / Next level / Add weight), "after N sessions…", and the next-levels field (`;`-separated) or the kg step.
- **Default kept:** proposals are never applied automatically (open question 10); a planned lighter week is not built.
- **Testing aid:** `--apply <exercise id>` presses Apply. The demo now has a rule on every exercise; ring rows (2 sessions at 12) and goblet squats (1 needed) show proposals.
- **Build note:** while the user had the debug app open, `cargo build` failed to replace `target\debug\minimal-feed.exe` (Cargo removes it before compiling). Screenshots used `cargo build --release` instead. A separate `CARGO_TARGET_DIR` in the scratchpad failed on a too-long PDB path (LNK1318). Release screenshots need `SLINT_SCALE_FACTOR=1`, or the capture shows only the top-left at 2×.
- **Verified (screenshots, release):** both proposals with their rule text, the edit form's Progress section (Next level, "Diamond, 3 s pause; Archer"), and `--apply 3`: ring rows moved to "Feet on rings", its banner and stale "Last time" gone, the undo bar shown. 92 tests pass (11 new, in `progression.rs` and `lib.rs`); clippy clean apart from the old `build.rs` lint.
- **Not verified:** clicking Hold, Undo, Go back, or the Progress chips (clicks still can't be scripted); the core paths are unit-tested.

**Next for Workouts:** the progress card (best set over time, weekly reps, records, and the change history from `workouts_events`), then the home widget.

### 15 Nov 2026: Workouts step 4 (Progress card, 19.1)

- **Core `stats.rs`:** `session_bests(exercise, from)` gives the best set (most reps in one set) per session with its difficulty, and flags a **record** when it beats every earlier session **at the same difficulty**, using the copy each set keeps. The first session at a level is not a record, and records are judged on the whole history even when the range is shorter. `reps_between(from, to)` sums reps.
- **UI** (`ProgressCard`, under This Week in the right column, or under the session when narrower; mockup A): a "8 weeks / Year" toggle; tiles **Streak** (weeks in a row with a session, where a week still in progress without one does not break it), **Reps this week** and **New records** (this week); one row per exercise with sessions in the range: name, a "PR" mark for a record this week, "Diamond · best set", a sparkline, the best set at the latest level, and "+N this week" when this week beats the earlier weeks at that level. The sparkline is a Slint `Path` from Rust (`spark_path`, 100 × 30 box) and starts a new line when the level changes, since reps at different levels do not compare. **Clicking a row** opens its change history (last 6 events from `workouts_events`): date, "Standard, 3 × 6–10 → Diamond, 3 × 6–10", the reason, and Applied / Went back / Held / Edited / Undone.
- **Demo:** six weeks of history with reps climbing slowly; push-ups moved from standard to diamond three weeks ago (a hand edit), so their sparkline breaks.
- **Testing aid:** `--history <exercise id>` opens that row.
- **Verified (screenshots, release):** the card with streak 7 wk, 416 reps this week, six sparklines (push-ups broken at the level change), and `--apply 3 --history 2` (the push-ups history row with the undo bar for ring rows). 95 tests pass (4 new: two in `stats.rs`, the streak and sparkline helpers in `workouts_view.rs`); clippy clean apart from the old `build.rs` lint.
- **Behaviour to know:** right after a step, the row still shows the last level trained until a session is logged at the new one.
- **Not verified:** clicking the range toggle or the rows (clicks can't be scripted), the Year range with real data, and the narrow layout.

**Next for Workouts:** the home page's Today's Workouts widget (handover 15), which the user agreed comes next together with the other home day modules.

### 15 Nov 2026: Home day module 1, Today's Workout widget

- **Rule:** shown on the home page only while **today has a session**: exercises planned for today's weekday, "Start a session today", or sets already logged today. On a rest day the home page is unchanged. It sits under the tasks card at full width (handover 15 composition: one widget = full width; the grocery and focus-timer widgets will share the row later).
- **UI** (`WorkoutsWidget` and `WidgetTile` in `ui/workouts.slint`, so the module owns its widget; mockup `home.html` B): "Today's Workout · 1 of 3 done", **Open Workouts** (opens the page on today), and one tile per exercise (3 per row above 640 px, else 2; rows wrap) with name ✓, difficulty, target and the set pills. Tapping the outlined pill logs the next set at the **suggested reps** (same set last time, else the set just logged, else the bottom of the range); tapping the last filled pill undoes it. The mockup's long-press to change the number is not built; changing reps stays on the page's stepper.
- **Data:** the `Workouts` global gained `today` (always today's session, even while the page shows another week day) and `ExerciseData.next` (the suggested reps). Both come from the same refresh as the page, so logging on either updates both.
- **Verified (screenshots, release):** `--demo` home with the widget (pull-ups done, push-ups 2 of 3, ring rows not started) and `--demo --day 2026-11-17` (rest day, no widget). 95 tests pass; clippy clean apart from the old `build.rs` lint.
- **Not verified:** clicking the widget's pills and Open Workouts (clicks can't be scripted); the home page with many exercises at a small window height (the home column does not scroll yet).

**Next (the user's agreed order):** the other home day modules (groceries, focus timer, and the fallback name-only feed lists when no module is active), then Calendar (with the workout dots from this module), then Settings module toggles.

### 16 Nov 2026: Groceries module, step 1 (list, grocery day, home widget)

- **New module crate `crates/groceries`** (`minimal-feed-groceries`, own `groceries_items` table): name, qty (free text), aisle, note, added / checked / cleared times. `parse_entry` splits what was typed: "eggs 12" → Eggs / 12, "rice 2 kg" → Rice / 2 kg, "olive oil 1L" → Olive oil / 1L; the quantity is a tail of at most two words starting with a digit ("7up" stays a name), and the name gets a capital. `add` files the item under the chosen aisle, else **the aisle it had last time**, else "Other"; typing an item that is already on the list (unchecked) updates its quantity instead of adding a duplicate. `clear_checked` **hides** checked items (`cleared_at`) and returns their ids for `restore` (Undo); the history stays for the suggestions and past trips of step 2. Aisles in shop order: Produce, Bakery, Dairy & eggs, Meat & fish, Pantry, Frozen, Drinks, Household, Other. **Grocery day** is one weekday in the core settings table (`groceries.day`, default Saturday as in the mockup).
- **UI** (`ui/groceries.slint`, `src/groceries_view.rs`, page 4, new sidebar basket icon from the mockup's `shell.js`; mockup groceries.html A/C): "To Buy · 8 left" with a "Grocery day · today" / "Next grocery day · Sat 21 Nov" pill; the add field with an aisle menu ("Auto aisle" or one aisle, a `PopupWindow`); aisle groups with counts in two balanced columns; round checks; a × on hover removes an unchecked item; "Checked N" with **Clear checked** and an Undo bar; grocery-day chips. Checked items are struck through (drawn line, since Slint has no text decoration).
- **Home:** the **To Buy List** widget shows on grocery day (open items first, then checked, 7 rows then "+N more", **Open list**). The day widgets now share one row (handover 15: one = full width, two = halves). In half width the workout widget drops to one column (the mockup's busy-day layout), so names are not cut.
- **Testing aids:** `--page groceries`; `--demo --grocery-day` makes today grocery day. The demo list is the mockup's (cherry tomatoes "for the salad", eggs 12, chicken thighs 1 kg…, spinach and rice checked).
- **Verified (screenshots, release):** the page (two columns, checked section, day chips, "Next grocery day · Sat 21 Nov"), and the home page with both widgets side by side. 102 tests pass (7 new: 6 in the crate, the column split in the view); clippy clean apart from the old `build.rs` lint.
- **Disk:** the build hit a **full C: drive** (0 GB; LNK1318 and "not enough space" errors). With the user's OK, `target\debug\incremental` (4.6 GB) was deleted, leaving about 4 GB. `target\debug` was 8.6 GB and `target\release` 1.6 GB. Building with `CARGO_INCREMENTAL=0` keeps the cache from growing back.
- **Not verified:** clicks (checks, ×, aisle menu, Clear checked, Undo, day chips, Open list).

**Next for Groceries (step 2):** staples that come back on their own interval, suggestions from past items while typing, shopping mode, and past trips (handover 22.1).

### 16 Nov 2026: Groceries step 2 (staples, suggestions, shopping mode, past trips)

- **Core** (groceries migration 2): `groceries_staples` (name unique, qty, aisle, interval days, enabled, last bought). Checking an item off counts as buying the staple of that name. `refill_staples(day, now)` puts **due** staples back on the list (enabled; never bought, or the interval has passed with one day of slack; not already on the list unchecked) **once per grocery day** (setting `groceries.refilled_on`), so removing one by hand keeps it off until the next grocery day. `due_staples(at)` answers "which will come back". `suggest(text)` matches the start of the name or of any word in it (LIKE input escaped), counts how often each name was on the list in the last 8 weeks, most bought first, and leaves out what is on the list unchecked. `trips()` groups cleared items by their clearing time (one trip per "Clear checked" / "Done shopping"); `trim_history(now)` deletes cleared items older than 8 weeks (run at startup). `interval_label`: "every week", "every 2 weeks", "every month".
- **Page** (mockup groceries.html A/B/C): **Staples** card (right column from 1150 px, under the list otherwise): toggle, interval label that cycles week → 2 weeks → month on click, × on hover, "+" opens a field ("eggs 12", Enter). **Past trips** card: "Sat 7 Nov · 6 items", "Kept for 8 weeks to power suggestions, then trimmed." **Suggestions** under the add field while typing ("Oats · bought 1× · Pantry"); picking one adds it to its usual aisle and keeps a typed quantity. The empty list says which staples come back and when ("3 staples will come back on Saturday: eggs, greek yogurt and lemons."). **Start shopping** opens **shopping mode**: "2 of 10 in the basket", a progress bar, open items by aisle in one column with 40 px rows, then "In the basket"; **Done shopping** clears the basket into a trip (with Undo) and returns to the list. `TextField` gained an `edited` callback; the Settings `Toggle` is now exported.
- **On grocery day** the refill runs when the page refreshes (app start included), before the home widget reads the list.
- **Testing aids:** `--shopping`, `--type <text>` (suggestions). The demo has three weekly past trips and five staples (two off).
- **Screenshot fix:** `appshot.ps1` now calls `SetProcessDPIAware()`. Before, on this high-DPI screen it captured only the top-left of the window, so earlier release screenshots were cropped (missing window buttons, sidebar icons and calendar) and a correctly centred card looked misplaced. With `SLINT_SCALE_FACTOR=1` the window is now captured whole at 1440 px.
- **Verified (screenshots, release):** the page with staples and trips, suggestions for "oa" (Oats only: oat milk is already on the list), shopping mode, and the home page with the calendar and both widgets. 107 tests pass (5 new); clippy clean apart from the old `build.rs` lint.
- **Not verified:** clicks (staple toggles and intervals, picking a suggestion, Done shopping), and the refill on a real grocery day over time (unit-tested with fixed times).

**Next (user's agreed order):** the focus timer widget and the fallback name-only feed lists on the home page, then Calendar (with workout dots), then Settings module toggles.

### 16 Nov 2026: Focus timer module (home widget)

- **New module crate `crates/focus`** (`focus_sessions(kind, planned_min, started_at, day, ended_at, completed)`, handover 15). `Timer` is pure state with wall-clock maths: `start` / `pause` / `tick` / `skip` / `reset` / `set_split` return events (`Started`, `Finished`, `Abandoned`) that the view records as session rows. A finished **work** phase starts the **break** at the moment work ended (a late tick does not drift); a finished break stops at a fresh work phase. Skip and reset end a begun phase as not completed. A new split applies to the current phase only before it begins. Clock rounds up ("00:01", never an early "00:00"). Split in settings `focus.work_min` / `focus.break_min`, default **30 / 5** (handover 15; Figma's dial shows 25:00, so 25 is one click away: the split values cycle 25 → 30 → 45 → 50 and 5 → 10 → 15). **Streak:** days in a row with a finished work session; a day still without one counts from yesterday.
- **Cost rule (handover 15, 17):** `focus_view.rs` runs a 1-second ticker **only while running and while the home page is visible** (`FocusTimer.shown`, called from `MainWindow`'s `changed page`), plus one single-shot timer for the phase end, so a phase still ends and is recorded on another page. Stopped: no timers at all.
- **UI** (`ui/focus.slint`, mockup home.html A/C, Figma 55:2045): 184 px dial with the remaining time as an arc (`Path` + `ArcTo` from the remaining fraction, round caps; a full circle while unstarted), "Work" / "Break", the clock, "Split 30 min 5 min" (each clickable), "Streak : 3", reset / **Start**·**Pause** / skip.
- **Rule (assumed, not in the handover):** shown on **weekdays**, so weekends are left for the fallback feed lists; the Settings module toggles will make it editable.
- **Home composition:** three day widgets share the row in thirds. Their minimum widths overflowed the 805 px column, so with three widgets the workout and grocery headers go **compact** (no "1 of 3 done", buttons read "Open"), and the timer card's side padding and split / streak text are smaller (6 px, 18 px). Verified: the row now ends exactly at the tasks card's edge.
- **Testing aid:** `--focus-start`. The demo has three earlier days of finished sessions (streak 3).
- **Verified (screenshots, release):** idle timer next to the workout widget; `--demo --grocery-day --focus-start` with all three widgets and the clock at 29:53 after 6 s with Pause shown. 114 tests pass (7 new: 6 in the crate, the streak in the view); clippy clean apart from the old `build.rs` lint.
- **Not verified:** clicks (reset, skip, split values), a full phase running out in the app (unit-tested with fixed times), and the ticker stopping on another page (by code only). The home page still does not scroll, so tall widgets can be cut at the window's bottom on small windows. Free disk is down to about 1.9 GB.

**Next:** the fallback name-only feed lists on the home page (when no day module is active), then Calendar, then Settings module toggles.

### 16 Nov 2026: home fallback feed lists

- **What:** with no day module active today (no workout, not grocery day, no focus timer), the home row shows two name-only cards (mockup home.html D, handover 15): **Latest uploads** (the 6 newest YouTube videos: title and channel) and **Live now** (up to 6 live Twitch channels: live dot, name, title, viewers; the count pill is the live count). No thumbnails. `ui/home_feeds.slint`.
- **Data:** `feed_view.rs` sets `YtFeed.latest` in `publish_header` from `get_feed` with the default filter, so the page's chip, channel filter and search do not change it. `twitch_view.rs` sets `TwFeed.live-now` from the live list it already holds, with the live row's card ids.
- **Click:** switches to the feed page and plays the entry in the player there. YouTube uses a new `YtFeed.open-latest(id)` (a store id even while the page shows search results) and marks the video watched; Twitch reuses `TwFeed.open`. Each card's **Open** goes to its page.
- **Empty states:** "No videos yet. Add channels on the YouTube page."; "Nobody you follow is live right now." or, without a Twitch login, "Connect Twitch on the Twitch page to see who is live."
- **Verified (screenshot, release):** `--demo --day 2026-11-22` (a Sunday with no module) shows both cards next to the tasks card's width. 114 tests pass; clippy clean apart from the old `build.rs` lint.
- **Not verified:** clicking an entry (clicks can't be scripted), the empty states (by code only).

**Next:** Calendar (with workout dots), then Settings module toggles.

### 16 Nov 2026: Calendar module, step 1 (month page, marks extension point)

- **Extension point (handover 18.2/18.3):** core `marks.rs`: `MarkSource::marks(store, from, to, today) -> Vec<DayMark>` with `MarkKind` {WorkoutDone, WorkoutMissed, WorkoutPlanned, Task{work}}; core re-exports `time` and adds `parse_day`. `workouts::marks::Marks` (green = sets logged; red = a planned day in the past with nothing logged, never before the first set ever logged; planned from today on; "planned" uses today's plan since plan history is not kept) and `tasks::marks::Marks` (open tasks on their due date). `main.rs` hands both to the calendar view, so the calendar never queries their tables.
- **Crate `crates/calendar`** (`minimal-feed-calendar`): `calendar_events(kind deadline|occasion, title, date, time, repeats never|weekly|monthly|yearly, note, removed_at)`. Repeats expand per range (`dates_between`); a monthly 31st falls on the last day of shorter months, a yearly 29 Feb on 28 Feb. Add / update / soft remove / restore, `occurrences`, `upcoming` (30 days), time parsing ("9:30" → "09:30"). 6 tests.
- **Page 5** (`ui/calendar.slint`, `src/calendar.rs`, sidebar entry, mockup calendar.html A/B/D): six-week Monday-first grid filling the card, cells with up to 2 entries then "+N more", blue deadline dates, workout dots, out-of-month days dimmed, legend, Today, prev / next. Right column: the selected day (events, tasks, workout done / planned / missed) and "Coming up". Click a day selects it; double-click or + / Add opens the dialog (Deadline or Occasion, title, date with ‹ › day steps, optional time, repeats, note); clicking an event opens it for editing, with Delete and an 8 s Undo bar.
- **Home month widget:** the same marks, smaller (blue date, a star for occasions, a dot under the date). **Clicking a day opens the Calendar page on it** (proposed answer to "how the month widget relates to the calendar page"). Both grids rebuild when Home or Calendar is shown, never on a timer.
- **Testing aids:** `--page calendar`, `--select YYYY-MM-DD`, `--cal-add`. The demo adds six deadlines and occasions around today.
- **Verified (screenshots, release):** the page on 16 Nov with entries, dots and Coming up; the home widget's marks; the add dialog on Thu 26 Nov. 124 tests pass (10 new); clippy clean apart from the old `build.rs` lint. The dialog's kind buttons were made taller after the screenshot (their second line was cut); that change is compiled and tested but not re-screenshotted.
- **Not verified:** clicks (select, double-click, save, edit, delete, undo). No red dot in the demo (its history has no missed day; covered by a unit test). Below 900 px the right column is hidden. The date only steps a day at a time in the dialog; pick the day in the grid first for far dates.
- **Not built yet (step 2):** reminders (one timer for the next due reminder, in-app card with Snooze / Open / Dismiss, a system notification when closed), the Agenda view, and the midnight rollover of "today".

**Next:** Calendar step 2 (reminders, Agenda), then Settings module toggles.

### 16 Nov 2026: Calendar module, step 2 (reminders, Agenda, midnight)

- **Reminders** (`crates/calendar/src/reminders.rs`, migration v2): `calendar_reminders(event_id, offset_min)` with the choices at the time / 1 hour / 1 day / 1 week before (new events default to 1 day before); `calendar_alerts(event_id, date, offset_min, dismissed_at, snooze_until)` per occurrence. All-day events "start" at 09:00 for their reminders (assumed). `due(now)` and `next_fire(now)` look at occurrences from today to 8 days ahead; times are local wall-clock, stored as local minutes. 3 tests.
- **Cost rule (handover 17):** the view owns exactly two timers: one single-shot for the next reminder (re-armed after every change, snooze or dismiss) and one for midnight, which moves "today", refreshes and re-arms both. No polling.
- **In-app card** (`ReminderCard`, over every page, bottom right, above the mini player when docked): "Today 11:00: Expense report", "Deadline · Mon 16 Nov 2026", "N more waiting", **Snooze 1 h** / **Open** (Calendar page on that day; counts as seen) / **Dismiss**.
- **Dialog:** "Remind me" chips (several allowed).
- **Agenda view:** Month | Agenda switch in the card header; the next 60 days grouped by day (today always shown), chips All / Deadlines / Occasions / Workouts (tasks only under All).
- **Header fix:** the switch made the month header too wide at 1440 px and pushed the right column off-screen; the legend now shows only when the month card is wider than 1080 px.
- **Testing aids:** `--agenda`, `--clock HH:MM` (the calendar's time of day). The demo's "Expense report" (today 11:00, 1 hour before) is due from 10:00.
- **Verified (screenshots, release):** Agenda with the reminder card (`--clock 10:15`), the dialog with the reminder chips, the month view with the card bottom right. 127 tests pass; clippy clean apart from the old `build.rs` lint.
- **Not built:** a system notification while the app is **closed** (handover 22). Nothing of the app runs then; it needs a separate scheduler entry (e.g. a Windows scheduled task or a small resident helper), which is a decision for the user. Also, only the calendar moves to the new day at midnight; Home's tasks, workout, groceries and focus widgets still use the start-up date until restart.
- **Not verified:** clicks (snooze, open, dismiss, chips, the switch), a reminder actually firing from the timer in a running app (unit-tested with fixed times).

**Next:** Settings module toggles.

### 16 Nov 2026: Settings, module switches and schedule rules

- **Core `schedule.rs`:** `enabled` / `set_enabled` (`module.<id>.enabled`, on unless turned off) and `Rule` {Always, Weekdays(mask), EveryNDays{n, from}} with `active`, `next_dates`, `summary`, stored as `module.<id>.rule`. "Specific dates" from section 15 is not offered yet. 2 tests.
- **Modules card** (top of Settings, mockup settings.html A): YouTube, Twitch, Workouts, Groceries, Focus timer, Calendar, each with icon, toggle and what it adds. Off hides the sidebar button, the page (it shows "This module is off") and the home widget at once; the home fallback shows only the lists whose module is on; the calendar stops asking the mark source of a module that is off.
- **Disabled means absent (18.3):** `main.rs` loads only modules that are on. Turning a planner module (workouts, groceries, focus, calendar) on later loads it then, through an installer. YouTube and Twitch need a restart to turn on, since the player, follow button and import are wired to them at start-up; turned off, they hide at once and stop checking after a restart (the row says so).
- **Schedule editor:** Focus timer: On weekdays (day chips) / Every N days (2-14, counted from the day it was set) / Always, with "Next: ..." preview; default weekdays (the earlier assumption). Groceries: the grocery day (same setting as the Groceries page, through its view so the widget updates). Workouts has no separate rule: its widget follows the days in the plan.
- **Testing aids:** `--off youtube,focus` (before start-up), `--edit-schedule N` (3 groceries, 4 focus).
- **Verified (screenshots, release):** Settings with the focus editor open; `--off twitch,focus,calendar` home with only YouTube, Workouts and Groceries in the sidebar and no timer or month widget. 129 tests pass; clippy clean apart from the old `build.rs` lint.
- **Not verified:** clicks (toggles, chips, steppers), loading a module later from its installer (by code only).
- **Known gaps:** the midnight rollover still only moves the calendar; a module turned off at runtime keeps its timers until restart (calendar reminders are hidden, not stopped); no "Delete a module's data" yet (mockup Data section).

**Next:** the agreed order is complete. Candidates: midnight rollover for every home widget, the Data section (export, delete a module's data), the Diary module.

### 16 Nov 2026: app screens in Figma (for design review)

- **Where:** Figma file "Minimal Feed" (`2O7FXiESElZ9ITxVSAGIbH`), new page **"App screens · 16 Nov 2026"** (the original Page 1 is untouched).
- **Foundations:** variable collections "Minimal Feed / Color" (88 colors from `ui/tokens.json`, modes **Light** = ro-light and **Dark** = oled-dark) and "Minimal Feed / Size" (spacing, radii); text styles "Minimal Feed/…" in Segoe UI; effect styles Card shadow and Popover shadow.
- **Components** (frame "Components" above the screens): icons (from `crates/app/ui/icons`), Nav button, Sidebar, Button (Accent / Ghost / Outline), Chip, Toggle, Count pill, Set pill, Task card, Workout tile, Grocery row, Calendar day, Proposal banner, Exercise row, Calendar entry, Agenda item.
- **Screens (1440 × 1024, editable layers, demo data):** Home · busy day, Home · quiet day (fallback lists), Workouts, Groceries, Calendar · month, Calendar · agenda + reminder, Calendar · add dialog, Settings · modules. The YouTube / Twitch feed and watch screens were not redrawn; the originals on Page 1 still match the app.
- **Not exact:** the dialog screen keeps the month view's selection on the 16th; the month legend is hidden as in the app at 1440 px (the layer is there).
- **Added (same day): the planned, not-yet-built screens**, on a second row headed "Planned · not built yet" (y ≈ 3500 and 4624): Diary · now and finished, Diary · finished dialog, Onboarding · 1 choose modules, Settings · accounts and player, Settings · theme, companion, workouts, data, and a **"Plan · what is left"** frame (Done / Next / Open decisions). New icon components: diary, controller, import, error, minus, more, trash, export, grip. Built from `ui/screens/diary.html`, `onboarding.html` A and `settings.html` B/C. The Diary screens have their own Diary nav button placed on the frame (the shared Sidebar component has no Diary entry yet).

**Next (pick tomorrow, also in the Figma plan frame):** midnight rollover for every home widget; Settings · Data (export, delete a module's data); the Diary module; the onboarding wizard; the remaining Settings sections; Home states (all modules off, first run, 1000 × 700); porting Figma edits back. Open decisions: notifications while the app is closed (scheduled task or helper), focus timer default schedule, "specific dates" rule, software renderer as default, diary covers default.

### 17 Nov 2026: design revisions (web) and player skin (uosc)

- **Design revisions:** three web directions for Home, Calendar, Workouts and Settings in `ui/revisions/` (v1-notebook, v2-quest, v3-tactile; `index.html` to compare, `BRIEF.md` holds the unslop audit and the rules). Home and Calendar of each are captured as editable frames on the Figma page **"Revisions · 17 Nov 2026"** (98:2). The user will mix them into a final design; nothing is ported to Slint yet.
- **Player skin:** `crates/app/mpv/` is mpv's config folder for the embedded player: [ModernZ](https://github.com/Samillion/ModernZ) v0.3.3 (controls, LGPL-2.1, icon font in `fonts/`) and thumbfast at `0f711de` (seek-bar thumbnails, MPL-2.0), with `mpv.conf` (osc off), `input.conf` (click to pause) and `script-opts/` (no window top bar or window buttons, since they would act on the embedded mpv; no playlist, download, screenshot, on-top, info, loop or zoom buttons; no idle logo, since mpv idles hidden while preloading). First built with uosc 5.13.0 the same day, then switched to ModernZ at the user's request.
- **Wiring:** `MpvOptions.config_dir`; `mpv_args` adds `--config-dir` and `--script-opts-append=thumbfast-mpv_path=<mpv>` (thumbfast starts a second mpv and cannot count on PATH). `player_view::skin_dir()` uses the `mpv` folder next to the exe, else the source tree's (marker `scripts/modernz.lua`); without it mpv plays with its own controls as before. A user's own `%APPDATA%mpv` config no longer applies inside the app.
- **Platform tint:** before each load `set_skin_colors` sets ModernZ's seek-bar, handle, hover, nibble, osc and thumbnail-box colors through `Mpv::set_script_opt` (IPC `change-list script-opts append`; ModernZ re-reads its options live): YouTube accent.youtube.onDark (handle accent.youtube) over a red-tinted near-black, Twitch accent.twitch.onDark (handle accent.twitch) over a purple-tinted one.
- **Blank thumbnails (fixed):** upstream thumbfast reuses the playing stream for its helper mpv, for YouTube the full-quality video (1080p60 VP9): 2-2.7 s per thumbnail in software, so ModernZ showed an empty box. Patched (marked "Minimal Feed patch" in `scripts/thumbfast.lua`): the helper asks yt-dlp for the smallest stream (0.3 s per thumbnail, measured with an IPC seek benchmark), and starts when a video plays (pause off / playback-restart) instead of on the first hover (~7 s to start), but not for paused preloads. Verified in the app on a 10-min video: real frames at three seek-bar points after 1 s of hover each. A jump to a far point can show the previous frame for a moment.
- **Shipping:** copy `crates/app/mpv` next to `minimal-feed.exe` as `mpv\` (0.3 MB).
- **Verified:** the core player tests pass (args test extended) and the app compiles; a standalone mpv with this folder loads ModernZ and thumbfast and, after the same runtime option change the app sends, draws the red YouTube tint. The uosc version was also seen in the app with `--demo --play` (timeline and thumbfast preview).
- **Verified in the app (release, `--demo --play` a YouTube video):** ModernZ in the YouTube red tint (seek bar, handle), click on the video pauses and the controls stay up while paused, thumbfast preview with the chapter name over the seek bar, no mpv left running after the app closed.
- **Not verified:** the buttons through the app (fullscreen, subtitles, audio, volume), Twitch with the purple tint (needs a live channel or a VOD link).

**Next:** the user picks parts of the three revisions; then port the final design and the skin colors to it.

### 17 Nov 2026: yt-dlp update check; Node as JS runtime rejected

- **yt-dlp here is a pip install** (Python 3.14 via the `py` launcher; `python` on PATH is the Store stub), so `yt-dlp -U` refuses. Updated it by hand 2026.08.19 → 2026.10.26 with `yt-dlp[default]`, which adds **yt-dlp-ejs** (the challenge solver scripts).
- **Update check:** `ytdlp::update()` runs `yt-dlp -U`; on the pip error it runs `py -m pip install -U yt-dlp[default]` (only if that Python imports yt_dlp). The app calls it on a thread at most once a day (setting `ytdlp_checked_at`, saved before the run so failures don't repeat), only when a feed module is on and not in `--demo`. Verified: core tests pass, the app builds, both commands exit 0 here. Not verified: a real outdated → pip update through the app.
- **`--js-runtimes node` rejected [measured]:** with the solver installed it works without warnings, but resolving takes ~1.5 s longer (2.5 → 3.9 s, 3 runs) and downloads were slower (4K VP9: 1.9 MiB/s vs 5.7–8.8 MiB/s without). Without a runtime no formats were missing. Revisit only if formats go missing or streams get throttled.
- aria2c and other download-speed tips don't apply: mpv streams, yt-dlp only resolves URLs.

**Themes in Settings (18 Nov 2026).** New `warm-dark` theme in ui/tokens.json (inherits oled-dark). build.rs now emits `Theme.index`, `Theme.ids/names/all` (default first, then by name) and `c: all[index]`; Settings has an Appearance card of preview tiles (`ThemeTile`); `settings_view::install_theme` saves the id under setting `theme`. `MF_THEME=<id>` overrides it for screenshots. 16 more contrast checks added; dark themes pass (toggle.off raised in oled-dark, stellar-night). Open: ro-light/simple-light fail 5 of the new checks (onAccent on workouts/groceries, calendar.highlight on infoBg, dot.green, toggle.off), left for the user to decide.

**YouTube channel avatars + OLED sidebar (18 Nov 2026).** Avatar URL comes from the channel page's `og:image` (`Cookie: SOCS=CAI`, size rewritten to `=s88`), fetched once per channel by one background thread (`feed_view::start_avatars`: at start, after import, follow and Add channel; never in demo) and stored in `feed_channels.avatar_url` (core migration 4). Rows load it through `Thumbs`, initial letter as fallback. OLED theme: sidebar `#121212`, nav buttons `#222222` so the side panel separates from the black page.

### Responsive layout and interface size (18 Nov 2026)
- Home follows Figma "Home · busy day" (1440) and "… 1920p": tasks column up to 859 px; the calendar is now a card (`CalendarCard`, shell.slint) with a footer counting down to the next occasion (`Cal.countdown`), shown from ~1300 px of window. From ~1680 px the focus timer moves beside the tasks and the companion (`Companion`, static, themes with `has_companion`) stands under the calendar if it fits.
- Settings: two columns from ~1300 px (Modules left; Appearance, Feeds, Performance right), one column below. Theme tiles wrap.
- High DPI: the display's scale factor comes from the window system (per-monitor). Interface size (90–150 %) multiplies it: Appearance card or Ctrl + / Ctrl - / Ctrl 0, saved as `ui_scale`. Capped so the minimum window fits the screen's work area. Off when `SLINT_SCALE_FACTOR` is set (screenshots).
- Not ported: the new Figma focus dial (numbered ring, Focus/Break switch, "Turn the dial to set minutes").

### Focus dial (18 Nov 2026)
- Ported the Figma kitchen-timer dial (`ui/focus.slint`): drag the dial (or scroll on it) to set 1–60 min, with a pop on each minute and on each number it passes; it springs back when you let go, and sweeps smoothly while the timer runs. Focus / Break switch with a sliding thumb; shortcuts 20/30/45 and 5/10/15 (`focus::WORK_CHOICES`, `BREAK_CHOICES`); raised reset / skip keys; Start / Pause / Resume.
- Fixes to the Figma dial: the wedge shows the time set (or what's left) instead of four fixed quarters; colors come from the theme, with the wedge translucent so ticks stay readable in dark themes and Break in the calendar blue; the switch, dial and shortcuts lock once a phase has begun; the hint shows the end time while running.
- Core: `Timer::begun`, `ends_at`, `set_phase`; phase label "Focus".
- `.cargo/config.toml` sets `RUST_MIN_STACK` (32 MB): rustc overflowed its stack on the generated code.

### YouTube playback speed (18 Nov 2026, measuring not finished)
- Cause found: googlevideo throttles a request for a big or open-ended byte range to ~55 KiB/s (the same file in 2 MB ranges: 1-7 MiB/s; general bandwidth 6 MiB/s). mpv's ffmpeg reads one open-ended range, so start-up, seeking back (Replay) on long videos and seek-bar thumbnails crawled. ffmpeg's `request_size` fixes the throttling but its seeks fail with HTTP 400 after googlevideo's redirect, unless given the final URL.
- Fix: `core::youtube_play` runs `yt-dlp -J` once, picks video (same rules as `ytdl_format`), audio (Opus first: faster seeks) and a small H.264 thumbnail stream, follows each redirect (`HttpFetcher::final_url`), and the player loads the final URLs with `request_size=4MiB`, the title and the audio as per-file options. Falls back to mpv's yt-dlp hook on any error, and for live streams.
- thumbfast uses the app's thumbnail stream (patch in thumbfast.lua); its own yt-dlp fallback no longer picks the 2.3 Mbit/s 144p HLS format.
- Measured on an unstable connection: thumbnails 0.3-0.9 s per seek (was 4-8 s); direct first frame 0.9-3 s once resolved, yt-dlp itself ~3.5 s. Far seeks varied 0.8-12 s run to run. Re-measure on a stable connection, including the preload path (one run took 11.5 s to first frame).
- Example: `cargo run --release -p minimal-feed-core --example yt_streams -- <url> [quality]`.
- Not handled yet: stream URLs expire after ~6 h, so replaying a very long video later needs a reload (Retry does that).



## Saving tokens

* Read only what the task needs: search first (grep/glob), then read the matching lines, not whole files.
* Don't re-read a file you just wrote or edited; trust the tool result.
* Keep long command output out of the context: filter it (grep, head, tail) and print summaries, not dumps.
* Big outputs (Figma metadata, logs, JSON) go to a file; extract the parts you need with a script.
* Batch independent tool calls in one message. Don't repeat checks that already passed.
* Edit files with the edit tool rather than inline shell scripts; quoting bugs cost a retry.
* Save findings that a later session will need to the progress log or memory, so they aren't re-derived.

## Sub-agents, models and effort

Pick the cheapest model that can finish the task reliably, and decide on your own; don't ask the user
which model to use.

* **Opus 5.5 (`opus`): the lead.** Reads the request, decides how to split it, and writes the plan.
  Does the hard parts itself: unclear bugs and root-cause hunts, architecture and design decisions,
  tricky concurrency or performance work, anything where a wrong step is costly, and reviewing what
  the sub-agents return. Uses high effort only for these.
* **Sonnet 5.5 (`sonnet`): medium tasks it can finish reliably.** A clear, bounded change across a
  few files that follows an existing pattern; porting a design to UI code once the layout is decided;
  writing tests for known behavior; a focused investigation with a concrete question. Medium effort.
* **Haiku 5.5 (`haiku`): easy tasks not worth a bigger model.** Finding files or symbols, listing or
  summarising content, mechanical edits (renames, copying a value, updating a doc line), running a
  command and reporting the result. Low effort.

When to use sub-agents:

* Do it yourself when the task is small, or needs the context already in this conversation; a
  sub-agent starts cold and must re-read everything.
* Use sub-agents when the work splits into independent parts (they can run in parallel), or when a
  broad search would flood the main context with file contents you don't need to keep.
* Give each sub-agent a self-contained brief: the goal, the files and lines involved, the decisions
  already made, the project's conventions, how to check the result, and what to report back (short).
* Don't chain sub-agents through each other, and don't spawn one for a single file read or command.
* Check a sub-agent's result before building on it: read its diff or run the tests. A failed or
  unsure result goes back to Opus, not to a smaller model.
* If a task turns out harder than expected, move it up a model rather than retrying the same one.

### Diary module and momentum scrolling (18 Nov 2026)
- **Diary** (crate `crates/diary`, `ui/diary.slint`, `src/diary_view.rs`, page 6, module switch "diary"): one card holds two shelves, games above books. The current game and book stand at the left, turned partly away (spine plus a foreshortened cover). Past ones (finished, or paused because another one started) stand spine out, most recent first. Games are PC cases shaped like console game cases (blue shell, top band with a monitor + "PC" logo); books have cloth spines (color, thickness and height from the title or page count) and a hard cover over a page block.
- Shelves scroll by drag or Shift + wheel with momentum; hovering a spine pops up its name and date. Clicking a cover or spine opens it: it turns to face out, and the one diary card under the shelves shows its data (status, hours or page with +/-, rating stars, note, Finished it / Play again / Edit / Close), its chapters, and the selected chapter's journal entries (dated, add and delete with a second click to confirm). One game or book is open at a time, across both shelves.
- Tables `diary_entries`, `diary_chapters`, `diary_notes`. One current entry per kind; adding or resuming another pauses it. Covers: an https link (cached via `Thumbs`) or a local file ("Browse…" copies it to `%APPDATA%/MinimalFeed/covers`). "Find on Steam / Open Library" (pressed by the user only) fills the cover from Steam's `library_600x900.jpg`, or for books Open Library's cover, author and page count.
- Demo shelf with real cover links and journal entries. Test flag: `--diary-open game|book`.
- **Scrolling**: `ui/scroll.slint` (`Glide`, `Scroller`, `HScroller`) replaces every ScrollView / ListView (settings, groceries, workouts, calendar agenda, YouTube and Twitch grids and lists, import list). No scroll bars; mouse drag (after 8 px, so clicks still work) and the wheel both glide with friction. Feed grids keep only the rows near the view filled (fixed-height placeholders), so thumbnails still load lazily. The home task deck lost its scroll bar and scrolls by drag or wheel with momentum (Glide drives `deck-drag` fractions).
- Not tested by hand: the drag and wheel feel (clicks cannot be scripted). Tune `Glide.friction` (5.5/s) and the wheel factor (1.6) if it feels too slippery or too short.
- **Automatic covers** (18 Nov 2026, user's request): in the add / edit dialog, a 700 ms pause in typing the title looks it up on Steam (games) or Open Library (books). The first hit becomes the cover, and fills author and pages, while those fields are empty or still hold what an earlier lookup put there. A cover the user typed, browsed or picked is never replaced. The button reads "Other covers (N)" and opens a strip of every hit. Click one to use it; hover one to see its name. Tiles still loading, or without art, show the name. Core `diary::parse_covers` (all hits; Steam soundtracks dropped, they have no portrait art; Steam DLC still shows as a name tile). Note: the title is now sent to those sites without a button press (this was manual before). Test flag `--diary-add game|book "<title>"`. Also fixed: the book dialog's field column was narrow because of the fixed-width Pages field.
- **Thumbnail flashing fix** (18 Nov 2026): the Scroller windows build about three screens of cards and avatars, more than `KEEP` (48) in `src/thumb_view.rs`, so every finished download evicted an image still on screen, that card reloaded it, and the YouTube and Twitch grids flashed without end. The loader now counts rounds (one per `version` bump, started by the next request) and never evicts an id asked for in the current round; it trims back to `KEEP` once cards scroll away. Test `thumb_view::tests::more_cards_than_keep_stay_loaded`.

### Fix: wrong video played, slow start (18 Nov 2026)
- Cause: since `youtube_play`, each load runs `yt-dlp -J` (~3.5 s) on mpv's command thread, one after another. Every card the pointer rested on 350 ms queued a preload, including cards gliding under a still pointer while the grid scrolled. A click waited behind all of them, the older videos loaded first, and their first-frame or error events were taken for the clicked video.
- Fix (`core::player`): `Tickets`. Each `load`, `set_quality` and `stop` takes the next ticket. A load that is stale when its turn comes is skipped. A stale running yt-dlp is killed (`ytdlp::spawn_until`, checked every 50 ms). The event thread drops Playing/Failed from a file the app no longer wants (the file's ticket is recorded at `start-file`). `Scroller.moving` stops preloads from hovers while a feed grid drags or glides.
- Checked: killing `yt-dlp.exe` (Python install-manager launcher) leaves no child process. Test `ytdlp::tests::cancelling_stops_the_program_at_once`. Not tested by hand.

### Midnight rollover for every widget (18 Nov 2026)
- **One clock:** `src/day.rs` `Today` owns the app's only midnight timer (handover 17); the calendar's own midnight timer is gone. Views read the date at start and subscribe with `on_change`: task deck (due labels: "Today" becomes "Overdue"), Workouts, Groceries (widget on grocery day, staple refill), Focus timer (widget by schedule rule, streak), Diary (date labels), Settings (schedule "Next: ..." dates), Calendar (today, selection, both months if they showed the old one, reminders). `--day` keeps its shift across midnights. A computer asleep at midnight rolls on the first event after waking (the timer is overdue).
- **Workouts during a session:** the day moves on unless a set was logged in the last 2 hours (`SESSION_GAP`); then sets keep logging to the session's day and it retries 2 h after the last set. A focus phase that has begun keeps its widget until the next day.
- **Test flag:** `--next-day-in N` moves "today" on by one day after N seconds (it also moves the calendar's clock along).
- **Verified (release, `--demo --grocery-day --page home --next-day-in 4`, screenshots):** calendar highlight 18 → 19 and countdown 12 → 11 days; due labels "Overdue · Wed 18 Nov"; groceries widget gone; focus streak recounted; the workout widget kept the in-progress session (demo sets were minutes old). 29 app tests pass (2 new in `day::tests`); clippy shows only the 2 old warnings.
- **Not verified:** the workouts retry after 2 h; a real midnight and sleep/wake; the reminder card's "Today" label after the calendar clock fix (tests only, no new screenshot).

### Week layout setting: Western / Middle Eastern (19 Nov 2026, user's request)
- Settings has a **Calendar** card (only while the Calendar module is on): Week, Western (Monday to Sunday, Saturday and Sunday off; the old layout) or Middle Eastern (Saturday to Friday, Friday off). Saved as setting `calendar.week` (`western` / `middle-east`); `calendar::Week` holds the first day, column and days off.
- Both month grids (home card and Calendar page) start on the week's first day; days off have their header in the calendar accent, semi-bold. Western's Saturday and Sunday headers now get that mark too.
- Cal global: `week-style`, `week-names`, `week-off`, `set-week-style`. Test flag `--week-middle-east`.
- Verified (release screenshots): home card and page grid for November 2026 start on Sat 31 Oct / Sun 1 Nov in the second column, with Fri highlighted; Settings card shows the choice. 30 app tests pass (`week_layouts`, Middle East grid starts).
- Not changed: the Workouts "This Week" strip, the day chips in schedule editors, and the focus timer's default "weekdays" (Mon to Fri) still use the Western week. Clicks not tested by hand.

### Settings · Data: export everything, delete a module's data (19 Nov 2026)
- **Core `data.rs`** (generic over the table rule 18.3.2, `<id>_*`; full-text indexes and their shadow tables skipped): `tables`, `count`, `to_json` (`{"table": [{column: value}]}`, blobs as hex), `export_zip` (one `<name>.json` per part + `settings.json` without `secret_*` keys), `delete` (one transaction, `defer_foreign_keys`). New `Error::File`. 4 tests.
- **Data card** (Settings, right column, mockup settings.html C): location line; "Export everything" opens a save dialog (`minimal-feed-<date>.zip`; dialog on a thread, the export back on the UI thread through `DataSettings.export-to`); files tasks, feeds, workouts, groceries, focus, calendar, diary, settings. "Delete a module's data": chips for Workouts, Groceries, Focus timer, Calendar, Diary, then "N rows stored." and Delete… → red "Delete all X data? This cannot be undone." with Cancel / Delete. Diary also removes the `covers` folder. Feeds (Remove channel / Log out cover them) and tasks (core) are not offered. Settings (schedules, theme, week) are kept.
- **Reload after delete:** `day::Today::redraw` calls every day listener with the same date, so the views reload through the midnight path.
- **Test flags:** `--data-delete <module id>` (confirmation shown), `--yes` deletes; `--export <file.zip>`.
- **Verified (release, demo):** confirmation and "Workouts data deleted." screenshots; export zip has the 7 module files with the demo's row counts (e.g. workouts_sets 209) and settings.json. 152 workspace tests pass; clippy only the 2 old warnings.
- **Not verified:** the save dialog and clicks by hand; the home widgets after a delete (same code path as midnight, no screenshot); an export of a real database.

### Every week view follows the week setting (19 Nov 2026, user's request)
- **Core `week.rs`:** `Week` (Western / MiddleEast) moved out of the calendar: `load`, `save` (key still `calendar.week`), `first`, `column`, `off`, `days`, `off_mask`, `workdays`. `Rule::summary(week)`: "Weekdays" means the week's working days (Mon to Fri, or Sat to Thu), days listed in the week's order. 2 + 4 new assertions.
- **Slint `WeekLayout` global** (common.slint): `style`, `days` (Monday-based indexes in column order), `names`, `off`, `set-style`. Every day-chip row uses `for d[c] in WeekLayout.days` (Workouts form days, grocery day, Settings schedule editor); both month grids read it. Day bit masks stay Monday-based, so saved data is unchanged.
- **Settings:** the Calendar card became an always-shown **Week** card ("Week starts on", Western / Middle Eastern). `settings_view::install_week` saves, republishes the layout, and redraws every view through `Today::redraw`. A focus rule set to "Weekdays" is moved to the new working days; with no saved rule the focus widget defaults to the week's working days.
- **Workouts:** "This Week" strip and weekly streak start on the week's first day (`week_start`, `streak_weeks(.., layout)`); `WeekDay.weekday` carries the Monday-based index for clicks. Workouts redraw on the same date now refreshes at once (it used to go through the midnight hold-back, so a redraw during a session did nothing; this also fixes reload after a data delete during a session).
- **Verified (release screenshots, `--week-middle-east`):** Workouts strip Sat 14 to Fri 20 with 3 of 4 sessions, reps this week 269, streak 7 wk (Western still Mon 16 to Sun 22, streak 7 wk); Settings focus editor chips Sat..Fri with Fri off for Weekdays, "Next" skipping Fri 20; grocery day chips Sat first with Sat selected. 154 workspace tests pass; clippy only the 2 old warnings.
- **Not verified:** clicking the Week chips by hand (the flag calls the same callback).

### Onboarding wizard, step 1: choose modules (19 Nov 2026)
- **When it opens:** `onboarding_view::first_run` runs right after the modules' migrations, before anything is stored: no `onboarding.done` setting and core `data::is_empty` (no rows in any table but `schema_versions`; full-text shadow tables skipped) opens it. A database from before the wizard gets `onboarding.done` without seeing it. Skip setup and Continue both set it. `--onboarding` forces it (also with `--demo`).
- **UI** (`ui/onboarding.slint`, mockup onboarding.html A): full window over the sidebar; step row Modules · YouTube · Twitch · Sync; card with "What should this app do for you?", three equal preset tiles (Feed reader = YouTube + Twitch; Feed + planner = all but the diary; Everything), two columns of module tiles with switches, "Tasks are always on". The preset tile highlights when the switches match it. Switches and presets go through `ModuleSwitches` (`Modules.toggle`, new `set_on`), so they act exactly like Settings (off hides at once, planner modules load when turned on). Short windows (< 760 px) tighten the spacing; the page scrolls (Scroller) if still too short. The mockup's memory estimate line is left out (no measured figure per module).
- **Continue** (for now): marks it done and opens the YouTube page's own setup steps (`YtFeed.steps`), else Twitch's, else Home. **Next:** wizard steps 2-4 in the wizard itself (YouTube import with the drop zone and merge preview, Twitch device-code login, first sync progress), reusing the import and login code behind the pages' steps.
- **Verified (screenshots, `--demo --onboarding`):** light 1440 × 1000 with all on (Everything) and with `--off diary` (Feed + planner highlighted, diary switch off); OLED dark; 1000 × 700 with the buttons visible. 157 workspace tests pass (`data::tests::a_new_database_is_empty`, `onboarding_view` 2: the modules' migrations store no rows, an older database skips it); clippy only the 2 old warnings. Screenshots taken with the debug build (the user had the release build open).
- **Not verified:** clicks (presets, switches, Skip, Continue) by hand; a real first start with a new `%APPDATA%\MinimalFeed`.

### Onboarding wizard, steps 2-4: YouTube import, Twitch login, first sync (19 Nov 2026)
- **Steps in use:** `Onboarding.path` (Slint) is computed from the module switches: YouTube and Twitch steps only when their module is on, Sync when either is; feed modules both off leaves only step 1 (its button then reads "Done"). The step row shows only those steps, numbered in order, with a check on finished ones. Navigation is `Onboarding.go(±1)` in the global; Rust only handles `finish` (Skip setup, Go to Daily Feed): sets `onboarding.done`, closes, opens page 0. The old hand-off to the feed pages' steps is gone.
- **YouTube / Twitch steps:** reuse `YouTubeFirstRun` (plus `AddChannelBar`, like the feed page) and `TwitchFirstRun` (now exported), so import, the merge dialog (drawn over the wizard) and the device-code login run the same Rust as the pages. Entering the Twitch step calls `TwFeed.shown()` (asks for a code). Footer under each panel: note, Back, Skip until done (channels > 0 / signed in), then Continue. Signed in already: a "Twitch is connected" card under the panel.
- **Sync step** (mockup F): a row per feed with a progress bar and "done / total" from new `YtFeed` / `TwFeed` `sync-done` / `sync-total` (set in each view's header publish), "Done" or "Skipped" after. The mockup's "3 channels need a look" row is left out (no per-channel error list yet).
- **Step cards now shrink:** `StepCard` height grows with its text (min 257 px), titles wrap; below 1240 px `YouTubeFirstRun` / `TwitchFirstRun` drop the arrows and share the width. Helps the feed pages too. Wizard side margin 24 px below 1240 px.
- **Flag:** `--onboarding-step N` (1-3) opens a later step.
- **Verified (screenshots, release build, `--demo --onboarding --onboarding-step N`):** YouTube, Twitch (signed in), Sync at 1440 × 1000; YouTube at 1000 × 700 (cards fit, footer scrolls); Sync in warm-dark. 157 workspace tests pass; clippy only the 2 old warnings.
- **Not verified:** clicks by hand; the Twitch step while logged out (code steps) inside the wizard; live progress bars during a real first sync; drag-and-drop of the ZIP (the mockup's drop overlay; Slint has no file drop, "Open file…" only).

### thumbfast removed, YouTube chapters added (19 Nov 2026, user's request)
- **thumbfast gone:** `scripts/thumbfast.lua`, `script-opts/thumbfast.conf` and its license deleted; `mpv_args` no longer passes `thumbfast-mpv_path`; `youtube_play::pick` returns (main, audio) only (no small thumbnail stream, no extra redirect to follow); the `user-data/minimal-feed/thumb-url` property and ModernZ's `thumbnail_box_color` are gone. The seek bar has no hover previews now (one mpv per player instead of two). The notes above about thumbfast (sections on the player skin and the throttling fix) are history.
- **Chapters:** when the app resolves a YouTube video itself, mpv's yt-dlp hook (which added chapters) is skipped, so chapters were missing. Now `trim` keeps yt-dlp's `chapters` in the cache, `Streams` carries `id` + `chapters`, and `player::youtube_playable` writes them as an FFmpeg metadata file (`youtube_play::ffmetadata`, escapes `= ; # \`) to `%TEMP%\minimal-feed-chapters\<id>.ffmeta` and passes `chapters-file=` in loadfile's per-file options. ModernZ shows them as seek-bar nibbles, the chapter title, and the chapter skip buttons. Videos that fall back to the hook get chapters from the hook as before.
- **Verified:** core tests pass (new `reads_chapters_and_writes_ffmetadata`), app crate builds (release check); mpv 0.41 reads an ffmetadata `--chapters-file` (escaped `=` shown right); `examples/yt_streams` lists the chapters of BpPEoZW5IiY; `examples/play --preload` on it, queried over IPC: `chapter-list/count` 100 with the right titles and times.
- **Not verified:** the seek bar in the app (screenshot or by hand). Possible follow-up: YouTube storyboard sprite sheets (in yt-dlp's `-J`, format `sb0`-`sb3`) as cheap seek-bar previews, and Twitch VOD chapters (game changes, GQL).

### mpv check + install, Diary shelves for movies and TV shows, sharp spine titles (19 Nov 2026, user's request)
- **mpv check** (`ui/player_setup.slint`, `src/player_setup.rs`): `PlayerSetup` global, states found / missing / installing / failed. `PlayerSetupRow` at the top of Settings · Feeds; `PlayerSetupCard` on the wizard's YouTube and Twitch steps. Found shows the path. Missing offers **Install** (`winget install --id shinchiro.mpv --exact --silent --accept-*-agreements --disable-interactivity`, no console window, on a thread; the package installs to `Program Files\MPV Player`, which `find_mpv` already searches, so no restart; its installer asks for UAC) and **Locate…** (file dialog, saved as `mpv_path`, `player_view::MPV_PATH_KEY` now `pub(crate)`). While missing, a 3 s timer looks again, so an install done some other way shows up by itself. Failure text = winget's code plus its last line of output (`last_line`, tested); no winget: points to mpv.io + Locate…. Player error text now points to Settings. Flag `--mpv-missing` (screenshots; buttons do nothing then).
- **Diary kinds:** `Kind::Movie` (2) and `Kind::Show` (3), `Kind::ALL/key/from_key`. Covers: movies from English Wikipedia film articles (`hastemplate:"Infobox_film"`, page images with `pilicense=any`, sorted by `index`, director parsed from the description), shows from TVmaze (medium poster, network or web channel as "by"). iTunes answered nothing from the user's region. Shows count episodes (`total`, "Episode 13 of 19", +1); movies have no progress row.
- **Shelf switches:** `diary::shelves` / `set_shelf` (setting `diary.shelves`, default games + books, the last one can't be switched off). Settings: chips under the Diary row while it is on (`DiaryShelfChips`, `SmallChip.check`); wizard: same chips under the module grid. Toggling redraws views through `Today::redraw` after the module switches' borrow ends (they listen to it too). Flag `--diary-shelves game,movie,show`; `--diary-open` / `--diary-add` take movie / show.
- **Diary page:** `Diary.shelves: [ShelfData]` replaces the per-kind game/book properties; the view keeps one `VecModel` and updates rows in place when the same shelves show (keeps each shelf's scroll). Per-kind text in a `Kinds` global; `ItemFace` / `ItemSpine` pick GameCase / BookFace / new **MovieCase** (black disc keep case) / new **ShowBox** (box set with a "TV" strip) and their spines. Stats line counts every shown kind. Fixed: the empty-shelf placeholder ("What are you watching?") shrank to its text and sat low (`Squishy` has no size of its own).
- **Spine titles:** the user found them hard to read (bold, smeared). Cause: Slint's GPU renderer resamples turned text; snapping to whole pixels alone did not fix it. Now `src/spine_text.rs` rasterizes each title with `ab_glyph` (already in the tree) from `C:\Windows\Fonts` (Segoe UI regular, Georgia regular for books) at the window scale, turned clockwise, cached; `DiaryEntry.spine-art` is drawn 1:1 (`image-rendering: pixelated`, whole physical pixels). No font file: Slint's turned text as before. Cover text weights lightened too. Scrollers now place content on whole physical pixels.
- **Verified:** 162 workspace tests pass (new: diary `movie_and_show_covers`, `shelves_setting`; app `titles_are_turned_and_cut_to_fit`, `last_line_skips_progress_bars`); clippy only the 2 old warnings. Screenshots (release, `--demo`): Settings with chips and the mpv row in both states, wizard Modules step with chips, YouTube step with the mpv card, Diary with all four shelves, movie add dialog with live Wikipedia hits (director filled), an open show with its poster and episode progress, zoomed spines sharp.
- **Known limit:** Wikimedia answers HTTP 429 to non-browser clients for posters it hasn't cached (same files every time, also one at a time), so some movie hits show their name instead of a poster, and the made-up cover is used if the first hit is one of them. Not worked around (the user decides: e.g. TMDB with their own free key).
- **Not verified:** a real winget install (mpv is already installed here, and running it changes the machine); clicks on the chips and buttons by hand; spine titles after an Interface-size change (they are redrawn on the next diary update).

### Music module: YouTube Music + internet radio (19 Nov 2026, user's request)
- **Why not Spotify:** the user dropped it, since it would need the Spotify app open (SMTC) or Premium + a developer app (Web API, see 21). Chosen: YouTube Music (songs, endless song mixes) + internet radio (radio-browser.info). Both play inside the app, with no account.
- **Data** (crate `crates/music`, tables `music_liked`, `music_stations`, `music_recent` (newest 50)): pure request builders and parsers. YouTube Music uses its unofficial web API (`youtubei/v1/search` with the songs filter, about 1.3 s, with artist, album, length and art; and `youtubei/v1/next` with `RDAMVM<id>` for a 50-song mix). yt-dlp's `music.youtube.com/search` flat output only has titles, so it was rejected. Stations come from radio-browser (`all.api.radio-browser.info`: search by name or tag, top clicks, and a click count on play as the API asks). `MOODS` are 8 tag chips. `seed_demo` fills liked songs, stations and recent for `--demo`.
- **Player** (core `audio.rs`, `Audio`): a second mpv with no window, `--video=no --config=no --keep-open=no`, its own IPC threads, and `Tickets` (only the newest play counts). YouTube links resolve through `player::Resolver` at `Quality::Audio`, with no throttling. Radio gets `reconnect` options. Events: Playing, Position (once per whole second), Duration (once per second; stations ignore it), Paused, Buffering, StreamTitle (ICY, HTML-unescaped), Ended (eof, which moves the queue on), Failed, Exited. Tied to the app's job object (`job::tie_audio_to_app`). Example `audio_play` (manual check): a song starts in about 4 s cold, and the ICY title arrives about 1 s after a stream starts. Some IPC helpers in `player.rs` are now `pub(crate)`.
- **App** (`ui/music.slint`, `src/music_view.rs`, page 7, module "music", sidebar note icon, `accent.music` in every theme plus its contrast check):
  - Search pill plus a Songs | Radio switch. Songs home shows Recently played tiles and Liked songs; Radio home shows Mood chips and Saved stations, and the first visit with nothing saved shows Popular stations. Search results replace the home lists.
  - Wide windows (page at least 860 px) have a now-playing card on the right: large cover, title and artist (or the station's on-air line), heart, seek line (stations show "Live"), previous / play / next, volume with mute, and Up next with "Song mix". Narrow windows show a compact strip on top.
  - Other pages show `MusicPill` (bottom right, above the video mini player).
  - Queue rules: a search result or recent song plays and is followed by its mix; a liked song is followed by the rest of the liked list; Next with an empty queue fetches a mix; Previous restarts after 3 s, else goes back one. The next 2 songs and the top 3 results are prefetched (`youtube_play::Prefetcher`). A failed song is skipped after 1.5 s, at most 3 in a row.
  - Music pauses when a video starts and stops when the module is switched off. Volume is saved (`music.volume`). Settings, Data can export and delete the music tables.
- Flags: `--page music`, `--music-tab radio`, `--music-search "<words>"`, `--music-mood N`, `--music-play <video id>`.
- **Verified:** 178 workspace tests pass (new: core audio 4, music 11, app 1). Clippy shows only the old warnings. Screenshots (debug, `--demo`): Songs home, a song really playing with the mix in Up next, the Radio tab with moods and Lo-fi results, the home pill, and narrow oled-dark with search results.
- **Not verified:** clicks by hand (seek drag, volume drag, hearts, tabs); a whole song ending into the next; Windows media keys (mpv has no SMTC, so they do nothing yet). Most station favicons are http or .ico and show the radio tile instead.
- Ideas, not built: albums and artist pages (`youtubei/v1/browse`), SoundCloud via yt-dlp, media keys / SMTC.

### Fix: dragging the video, keyboard stuck in mpv (19 Nov 2026, user's report)
- Click-drag on the YouTube/Twitch picture moved mpv's own window inside the slot (black showed behind). mpv now starts with `--no-window-dragging` (core `player::mpv_args`, test updated).
- Once mpv's child window had the keyboard (big player), clicks back on the app (search field, mini player mode) did not take it back: winit never calls SetFocus on a click, so only deactivating the app returned the keys. `src/video_surface.rs` now puts `app_proc` in front of the app window's procedure (GWLP_WNDPROC, installed once in `VideoSurface::new`): any mouse press on the app window calls SetFocus on it first. Presses on the video still go to mpv's window. Not hand-tested yet.

### Player strip + mini player bar on top (19 Nov 2026, user's request)
- The now-playing row under the video is gone. Title, channel, Follow (on-dark outline button) and the quality selector now sit in the dark strip above the video, where the page title ("YouTube Feed" / "Twitch Feed") used to be. Back is an icon only. The pane is `size-title-bar + video-h`, so the video got the 72 px back. `PlayerPane.page-title` removed; the "Quality" label dropped (the button shows the quality).
- The quality menu can't open downward any more (mpv's native window would hide it), so it opens sideways inside the strip as one row of chips (`QualityChip`) over the title, anchored to the button's right edge.
- Mini player: the bar (title, maximize, close) is above the video now; the back icon is replaced by the new `icons/maximize.svg` (same action, opens the video page again).
- **Verified:** debug build, screenshots of the big player (loading + playing), the mini player on Home, and the open quality menu. **Not verified:** clicking a quality or Follow by hand; the Twitch strip.
- Follow-up (same day): 20 px gap between the video and the cards under it (`padding-top` on the page column while the player shows); no chevron in the quality button (label centred). Clicking the title in the strip copies the video's link (new `Player.url`, set in `PlayerView::play`; hidden TextInput copy like the Twitch code card) and shows "Link copied" for 1.5 s. **Verified:** screenshots, and the clipboard held the URL after a scripted click. Disk was full; deleted `target/debug/incremental` (14 GB, with the user's OK).

### Diary: Figma edits ported (19 Nov 2026, user's request)
Figma frame "Diary · shelves and open journal" (137:2028) differs from the app: no shared shelves card and no shelf head rows (name, count, Add button); the shelves are a 4-high column of cubbies on the right; the open item shows its cover at full size (216 px wide) at the top left with its details beside it, bottom-aligned; the journal card (chapters + notes, 11 px padding) sits under them.
- `ui/diary.slint` only: `Shelf` lost its head row (a small outlined "+" tile at the end of the spines replaces the Add button, since the Figma shelves have no Add button); new `Opened` component (cover + `Details`); `Journal` now holds only chapters and notes (11 px padding); `DiaryPage` is two columns when wide (open item + journal left, 340 px shelf column right), and stacks (shelves, open item, journal) when narrow. No Rust changes.
- Verified: `cargo build -p minimal-feed` ok; screenshots with `--page diary --demo` closed and with Hollow Knight opened match the Figma structure.
- Not verified: movies/TV shelves (off in the demo), narrow-width stacking (no gap between the shelves and the open item there), `cargo test` (no Rust change). Shelf items are unscaled (the Figma frame shows them about 0.69x), so four spines show per shelf and the rest scroll.

### Calendar: "Next 14 days" + national holidays (19 Nov 2026, user's request)
- **Next 14 days** replaces the home calendar card's one-line occasion footer: deadlines, occasions and holidays due within 14 days, soonest first, at most 4 lines (colored bar, title, "Deadline · Thu 26 Nov", days left in large type or "Today"). Clicking one opens the Calendar page on that day. `Cal.countdowns` / `CountdownRow` (shell.slint); `countdowns()` in `src/calendar.rs`. A multi-day holiday (Eid) counts down once.
- **Holidays:** calendar crate `holidays.rs` with its own table (migration 3, `calendar_holidays`). The source is Google Calendar's public holiday iCalendar feeds (no key). Google's ids aren't ISO codes (`en.sa` is South Africa), so `COUNTRIES` lists 34 countries whose ids were checked by hand. Only "Public holiday" entries are kept; a feed that labels none (Saudi Arabia labels everything "Observance") keeps all. The app downloads on start, when the country changes, and on day change once the last fetch is 30 days old (`needs_fetch`). It's a worker thread plus `Holidays.fetched`, like the diary covers.
- **Where they show:** green chips (`status-success`, CalEntry kind 6) in the page grid, selected day and Agenda (All and Occasions filters); green rows in Coming up (`UpcomingRow.holiday`, not clickable); a green date on the home month (`DayCell.holiday`, deadline blue wins).
- **Country:** there was no location setting before. Added `CountryPicker` (ui/holidays.slint, a 3-column popup grid) to onboarding step 1 (while Calendar is on) and Settings › Week ("National holidays" + status line). The first guess comes from the Windows region (`GetUserDefaultGeoName`, only while nobody has chosen). The user's Windows region is US, but the user chose **Egypt**, which is now set on their real DB (24 public holidays in 2026). Flag `--country <ISO>` ("" for none).
- **Verified:** 14 calendar tests (ICS folding/spans/escapes, public-holiday filter, fetch due, country switch) + 35 app tests; screenshots of home + Calendar page with `--demo --country US` (Thanksgiving in Next 14 days) and Settings with the real Egypt download. **Not verified:** clicking the picker by hand (popup position near the window edge), the onboarding row, a failed download's status line.

### Home: timer last in the row under the tasks (19 Nov 2026, user's request)
- The user doesn't want the focus timer alone across the row. The row now goes: workout, grocery list, or (on a day with neither) the name-only feed lists (`feeds-row`). Those keep their room first. The timer joins only as a fixed 240 px tile at the end, and only while the others still get 340 px each (feeds 460 px): `main-w`, `others`, `others-min`, `focus-row` in app.slint. Beside the tasks (extra-wide) it is unchanged. If it doesn't fit, the timer is left off the home page (there is no Focus page).
- **Verified (screenshots, `--demo`):** 1440 workout + timer; 1440 `--off workouts` feeds + timer; `--grocery-day` workout + groceries filling the column; 1000 workout + timer tile; 900 `--off workouts` feeds only, no timer.

### Timer sounds + Windows media session (19 Nov 2026, user's request)
- **Sounds:** `src/chime.rs` synthesizes two bell chimes as in-memory WAVs (no assets) and plays them with winmm `PlaySoundW(SND_MEMORY|SND_ASYNC)`, so the music mpv is untouched. Focus phase start = rising E5→B5; break start = softer falling G5→C5. They play on the focus crate's `Event::Started`, which only fires from full length: a resume after a pause is silent, and a break that starts on its own after a focus phase does chime. There's no workout rest timer in the app, so "rest" was taken to be the focus timer's Break (stated to the user). No on/off setting yet.
- **Media session:** `src/media_session.rs` (windows 0.62, already in the tree via Slint; features Foundation, Media, Storage_Streams, Win32_System_WinRT). `ISystemMediaTransportControlsInterop::GetForWindow` on the app window, installed 200 ms after the event loop starts. Video (`player_view::publish_session`, title/channel/YouTube thumbnail, play/pause/stop) and music (`music_view::publish_session`, song or station + on-air title, art, next/previous for songs) report into a thread-local hub. It shows the source that plays, else the one that changed last; when the video closes the paused song comes back. Buttons arrive on a WinRT thread and hop back with `invoke_from_event_loop`. Phone Link / KDE Connect read exactly these sessions.
- core `player`: `MpvEvent::Paused` (observe `pause`), `Mpv::set_paused`. Preload pauses are ignored unless the player is open. mpv 0.38+ registers its own session, which showed twice; it's turned off with `--include=%TEMP%\minimal-feed-mpv.conf` (`media-controls=no`, `player::quiet_session_arg`, both mpvs). A config file because an unknown option on the command line stops older mpv, while one in an included file is skipped (tested with mpv 0.41). Setting it over IPC after start does not remove the session.
- **Verified:** tests (app 38, core 70); release `--demo --play`: Windows' session list (scratchpad `smtc.ps1`, GlobalSystemMediaTransportControlsSessionManager) shows minimal-feed.exe Playing, and TryPause/TryPlay from Windows paused and resumed the video; after the mpv include, only minimal-feed.exe is listed, and the session goes away when the app quits. `--music-play`: song listed with Next enabled, and pause from Windows works. **Not verified:** the sound by ear, a real phone.

### One-file exe: static C runtime + yt-dlp install (19 Nov 2026, user's request)
- The user asked what else must ship with the exe. UI images and fonts are compiled in (checked by running a lone copy from an empty folder). Runtime needs were `vcruntime140.dll`, mpv (the app already installs it) and yt-dlp (it didn't).
- `.cargo/config.toml`: `rustflags = ["-C", "target-feature=+crt-static"]` for x86_64-pc-windows-msvc, so the C runtime is inside the exe. This applies to debug too, so the next debug build recompiles everything. `target/release` was cleaned first, with the user's OK (C: had 4.2 GB free).
- core `ytdlp::find_ytdlp` (PATH, then `%LOCALAPPDATA%\Microsoft\WinGet\Links`, then `WinGet\Packages\yt-dlp.yt-dlp_*`), used by `command("yt-dlp")`. `path_with_ytdlp()` adds its folder to both mpvs' PATH (ytdl hook), so an install made while the app runs works without a restart.
- `player_setup.rs`: the row is now "Video player (mpv and yt-dlp)"; it's found only when both are. Install runs winget for whichever is missing (`shinchiro.mpv`, then `yt-dlp.yt-dlp`) and stops at the first failure. Locate… shows only while mpv itself is missing (`PlayerSetup.need-mpv`). The missing text says which is missing.
- **Verified:** release exe has no vcruntime140 reference (0, was 1). A lone copy run from an empty folder shows the setup row "Installed" (both found) and, with `--mpv-missing --clock 08:00`, the missing text plus Locate…/Install. Tests: app 38, core 70. **Not verified:** running winget for yt-dlp on a PC without it; the exe on a PC without the VC++ redistributable. After these builds C: was at 1.4 GB free; `target/debug` still holds the pre-crt-static artifacts.

### Home calendar = tasks height; diary shelf top aligned (19 Nov 2026, user's request)
- `CalendarCard` is a fixed 399 px, like the tasks card. `MonthCalendar` gained `head-gap` / `names-h` / `row-h`, set to 18 / 30 / 45 px on the home card; the defaults (42 / 45 / 48) stay for any other use. "Next 14 days" moved to its own `CountdownCard` under it at the row gap, so it lines up with the row under the tasks. The companion now goes under the countdowns (`side-bottom`).
- Diary: `Shelf.head-room` is now an input; the first shelf in the wide layout uses 12 px instead of 46, so its cubby top lines up with the open item's cover. Its hover name popup may rise into the page padding (`max(min(0, head-room - 34px), …)`).
- **Verified:** release screenshots at 1440 (`--demo --country US --clock 08:00`): calendar 113–510 next to tasks 113–510, countdowns card at 540 with the workout row; diary cover and first cubby both at y 111.

### YouTube setup: browser extensions, drop zone, paste (19 Nov 2026, user's request)
- `YouTubeFirstRun` (ui/import.slint, used by the feed page and the wizard's step 2) has two tabs, `YtImport.method`: 0 "Browser extension · 1 min" (2 step cards + a wide `DropCard`), 1 "Google Takeout · 5 min" (4 cards + a narrow `DropCard`, buttons stacked). Flag `--import-method takeout`.
- Links in src/import_view.rs: `FIREFOX_EXTENSION_URL` is empty until the user's own Firefox exporter (separate project) is published, so the link reads "coming soon"; it should save Takeout's CSV `Channel Id,Channel Url,Channel Title`. `CHROME_EXTENSION_URL` = "Youtube Subs & Playlist Saver" (third party, small user base, column format unverified); swap if a better one turns up.
- Drop: slint feature `unstable-winit-030` (slint pinned `~1.18`); `install_drop` uses `on_winit_window_event` (HoveredFile / DroppedFile). A zip/csv/opml/xml/json/txt file dropped anywhere in the window opens "Review import"; other files are ignored. `YtImport.drag-over` lights the drop card.
- "Paste list": hidden TextInput `paste()` -> `YtImport.import-text` -> core `import::parse_text`. Core CSV now takes tab-separated rows and ids inside links; JSON also reads `channelUrl`/`link`/`href`/`channelTitle`. `@handle`-only links are left out (no offline id). Error step 5 flags the drop card.
- Not tried by hand yet: a real drag from Explorer, Paste with a real extension's copy.

### Video cache: whole video read ahead above 5 GB free (20 Nov 2026, user's request)
- core `player::CacheSize::for_free_space`: more than `KEEP_FREE` (5 GiB) free on the cache drive gives a disk cache of min(free - 5 GiB, 4 GiB), half ahead and half behind; otherwise `SMALL` (in memory, 64 MiB ahead / 16 MiB behind). `Mpv::set_cache` sets `cache-on-disk`, `demuxer-max-bytes`, `demuxer-max-back-bytes` over IPC (string sizes like "2048MiB" work on mpv 0.41).
- src/player_view.rs `cache_size()` (GetDiskFreeSpaceExW on `%TEMP%\MinimalFeed-mpv`, windows-sys feature Win32_Storage_FileSystem) runs before every load, preload and resume. The old CACHE_MB/BACK_MB constants are gone.
- Measured with scratchpad cachetest.ps1 (session dbe4f704…): a 1080p video after 75 s of playback, the small cache stopped at 64 MiB (141 s cached), the big one reached 219 s and kept going; jumps inside the cached part played again in 0.2-0.8 s. With cache-on-disk, `demuxer-cache-state` fw-bytes counts only memory, so use cache-end to judge.
- Same day, with the user's OK, deleted 8 stale `target\debug\incremental\minimal_feed-*` folders (16 GB).

### Diary: larger face-out items, new game case, flight to the open area (20 Nov 2026, user's request)
- `Kinds.face-w/face-h` (ui/diary.slint): face-out items are larger than spines (game 188x276, book 183x276, movie 190x268, show 202x270); `item-h` is now only the spine height. Shelf column 340 -> 380 px; the open cover on the left 216 -> 250 px wide.
- Game case: graphite plastic (`Art.case`), no blue band, no PC logo (`PcLogo` removed; icons/pc.svg unused). Its insert is 2:3, the shape of Steam's library_600x900 art. Game spines show the insert in the game's tone with `ink` text (src/diary_view.rs renders game spine titles in tone ink, run 188).
- Flight: global `Fly` + `FlyingItem` over `DiaryPage`. Clicking a face or spine calls `Fly.out(entry, rect)`; Close, the outline or a taken spine call `Fly.home(entry)`. The open cover reports its window rect (`changed absolute-position`); the shelf's placeholder (face outline when the open one is the current one, or the taken spine outline) reports `home`. The flight takes 480 ms, cubic ease-out, timed with `animation-tick()`; a `Timer` ends it. Spine ends crossfade into the spine. An open item no longer stands face out on the shelf: an outline stays there, and opening from a spine leaves the current one standing.
- Checked with scratchpad flytest.ps1 (session dbe4f704…): frames during flight out and back, from the face and from a spine. Not tried in the narrow layout or with the page scrolled mid-flight.
- Follow-up same day (user's request): shelves back to their earlier size (`face-h` = spine heights 216/226/212/214, column 340 px, dialog preview 0.8); the game case keeps 2:3 at 148x216. Only the open cover on the left stays larger (250 px wide). The flight now tilts up to 9 deg into its direction and grows up to 12% mid-flight (`arc` = sin(180deg * ease)), flat at both ends.

### 20 Nov 2026: Workouts rep slider + set pills (user's request)

- **Logging a set** on the Workouts page: the selected row now has one line `Set N · RepSlider · Submit` (replaces the stepper + Log set; Edit moved into the row header). Submit logs `pending-reps` and fills the next set pill.
- **`RepSlider`** (`ui/workouts.slint`): drag the knob, click the track (springs there with `Feel.release`), or turn the wheel (±1). A tick per rep (every fifth only past 40), the exercise's rep range as a band with taller edge ticks, fill up to the knob; the knob presses in while held, its number bumps on every rep (detent, like the focus dial) and rings in the workouts accent inside the range. Range 1 .. max(rep_max + max(5, rep_max/2), suggested + 3). `ExerciseData` gained `rep-min` / `rep-max`.
- **Set pills** restyled like the app's chips (30 px, full radius, card background, border-subtle): logged = filled accent, next = accent outline showing the live slider value, later = quiet "Set N". The newest set fills from the left and its number pops (`Workouts.just-logged`, Slint-only, cleared by a 30 ms timer in the pill so the bindings spring); the ✓ springs in when the last set finishes the exercise; hovering the last filled pill shows "Undo". The home widget uses the same pills at 44 px.
- **Verified (screenshots, release, light + warm-dark):** the selected push-ups row with the slider at 9 inside 6–10, and the home widget. **Not verified:** drag, wheel, Submit and the fill/pop animations (clicks can't be scripted).

### 20 Nov 2026: UX copy pass (user's request)

- Four Sonnet reviewers (feeds/player, planner, diary/music, shell/settings) against one brief: sentence case (card titles stay Title Case by design), typographic ’, errors as "Couldn’t X. <next step>. (detail)", specific verbs on destructive buttons. Most copy was already in style; fixes were straight apostrophes, error messages with a next step (music, diary, settings export/delete), and **Twitch account wording unified to Connect / Connected as / Disconnect** (Settings, onboarding, Twitch page; "Log in" stays only where it means signing in on twitch.tv). Test-asserted strings untouched. All tests pass (188, 1 ignored).

### 20 Nov 2026: Diary inline add form (user's request)

- When **nothing is current on any shelf and nothing is open**, the open area (left column; under the shelves when narrow) shows the add form for the first shelf's kind (games first): "What are you playing?", "Nothing in progress. Add one and it opens here, ready for its first chapter.", no Cancel, no keyboard grab. Saving opens the new item, which replaces the form.
- `EditDialog`'s body is now `EditForm` (`inline` flag); the dialog wraps it. Rust: `Diary.inline`, `View::idle_kind`, `offer_inline()` (called after every `publish` and on Cancel); `open_dialog` clears `inline`, so shelf Add / Edit buttons still use the dialog.
- Flag: `--demo --diary-empty` (no diary seed). **Verified (screenshots):** wide light, narrow warm-dark, seeded diary (no form). **Not verified:** typing/saving in the inline form, opening a finished item while it shows. Narrow layout: the form has the widget gap above and below (the open item there is still flush under the plank).

### 20 Nov 2026: Sidebar from Figma + Diary swap flight + shelf add button (user's requests)

- **Sidebar** (Figma component "Sidebar" 78:4, updated by the user): no avatar; page buttons from the top, settings at the bottom, both 33 px from the edge. Settings button made slightly smaller at the user's request: `size.settingsButton` 60 → 52 px, gear 30 → 26 px (Figma still says 60 / 30). `Sidebar.avatar` removed (app.slint no longer passes `ui/assets/avatar.png`).
- **Swap flight:** opening another item while one is open now flies the old one home at the same time (`Fly.ret-*`: a second flight snapshotted in `Fly.out` from the open cover to the outline it left, `Fly.home-*`). `FlyingItem` now takes its path as properties; `Fly.flying-home(e)` hides an item's shelf place during either flight; the page timer ends both.
- **Shelf add button:** the outlined end tile and the empty face-slot prompt ("What are you playing?") are gone on every shelf; a borderless 32 px + sits in each cubby's top-right corner (spines leave 44 px for it). With nothing current, the face slot closes and the spines start at the left.
- **Verified (screenshots, release):** sidebar layout; both shelves with the +; swap Elden Ring → Kitchen via a real mouse click (scratchpad `swaptest.ps1`): both in flight at 150 ms, landed at 900 ms. **Not verified:** same-shelf swaps, the narrow layout's shelves.

### 3-4 Dec 2026: renamed to Daily Wisp, GitHub, media edition with RustyPipe search (user's requests)

- **GitHub:** private repo `NiO0/daily-wisp`. Screenshots, the web redesigns and `crates/core/examples` are gitignored (kept on disk).
- **Rename:** crates `daily-wisp-*`, exe `daily-wisp.exe`, window "Daily Wisp", data folder `%APPDATA%\DailyWisp`, database `daily-wisp.db`, credentials `DailyWisp/<name>`. One-time moves on start: `MinimalFeed` folder → `DailyWisp`, `minimal-feed.db(-wal/-shm)` → `daily-wisp.*`, a credential found only under `MinimalFeed/<name>` is copied to the new name and the old one deleted (`secret::load`). The Figma file is still called "Minimal Feed".
- **Media edition** (`--media`, or an exe named `*-media.exe`): YouTube, Twitch, Music only. No home page or deck, no planner modules loaded, no onboarding wizard, Settings shows only the three media switches (`Modules.media-only`), opens on YouTube, title "Daily Wisp Media". Same database as the full app.
- **RustyPipe search** (core feature `rustypipe`, `yt_search.rs`): one `RustyPipe` client + a 1-worker Tokio runtime per process (`warm()` at feed install), `search_filter` with video-only results, continuations for more pages, state file in the data folder. Only `SearchResult` fields are kept. The media edition uses it by default; `--search-backend ytdlp|rustypipe` overrides in either edition.
- **Search cache** (core `search_cache.rs`, table `ytsearch_cache`, module `ytsearch`): first page per (folded query, filters) with the continuation token. Fresh 1 h → used as is; stale up to 7 d → shown at once and revalidated (grid untouched when the results are the same); older → pruned at start. Settings `ytsearch_fresh_secs`, `ytsearch_max_age_secs`; flags `--search-fresh`, `--search-max-age`.
- **Feed page:** search results arrive page by page (first page shows at once, pages follow until 24 results, then on scroll via `load-more`); a repeat of the search on screen sends no request. Filter chips (upload date, length, sort) cycle on click and re-search. The results line shows "· from cache" or the time to first results; stderr logs network and on-screen times for both paths.
- **Measured (release, 4 Dec 2026, "rust tutorial"):** RustyPipe first page 1.4 s from Enter, second page +0.6 s (40 results at 2.0 s); stale cache 0 ms (40 results), revalidated in 1.4 s; yt-dlp (full app) 24 results in 3.3 s. Cold first RustyPipe search of a run ~2.1-2.8 s. **Verified (screenshots):** media sidebar (YouTube/Twitch/Music), title, filter chips, "from cache, updating…" then "from cache, updated in 1.4 s". **Not verified:** clicking the filter chips, scroll-loading beyond 40, the Settings Modules card in media mode.

### 4 Dec 2026: built-in Twitch Client ID (user's request)

- `BUNDLED_CLIENT_ID` in `src/twitch_view.rs` is now the user's registered Public app (`8xv45fbnsbsv70ei5nv54k74r2ezch`, read from their saved `twitch_client_id`). Users only Connect (device code); the "Register this app" steps never show while it is set, and Settings hides the Client ID field (`TwFeed.bundled-client-id`). A saved Client ID still overrides; if Twitch rejects a saved one, the app clears it and falls back to the built-in ID ("Press Connect again").

### 6 Dec 2026: media edition checked and fixed, new add-task card (user's requests)

- **Second PC:** Rust 1.100.1 (MSVC, rustup) and VS 2022 Build Tools (C++) installed. A fresh clone did not build: `crates/core/Cargo.toml` named the gitignored `poll` example (`[[example]]`); the entry is gone and local examples are still found automatically. Clean release build 31 min; dev rebuild of the app crate 1-3.5 min. Tests ran with `APPDATA` pointed at a scratch folder (this PC's real data is still in `MinimalFeed`, which a normal start would rename).
- **Verified (release, real mouse input):** the media edition's filter chips (date and length re-search and highlight; a repeat combination comes from the cache in 0 ms), scroll-loading past 40 (pages of ~20 every 0.5-0.7 s, 207 results, grid keeps its place), the Settings Modules card (only YouTube, Twitch, Music; a switch hides its sidebar button).
- **Found [verified]:** YouTube dropped sorting by upload date in January 2026 (renamed "Sort by" to "Prioritize": Relevance, Popularity). "Newest" returned relevance order; "Most viewed" is YouTube's Popularity ranking, not a strict view count.
- **Fixes:** sort chip is Relevance / Popular (`yt_search::Sort::Popular = 2` keeps the old view-count cache key; the date sort is gone). The results line drops "from cache" once a page comes from the network. Media edition Settings: the Data card offers only Music for "Delete a module's data" (both editions share the database, so the planner modules' data is not its to delete; `settings_view::deletable`, `data_row(id, media)`), no Week card, no Home or task-stack wording on the Modules and Performance cards. The full app is unchanged (checked).
- **Add-task card redesign** (`AddCard` in `ui/deck.slint`; user picked "draft card" from two directions). Closed: a quiet `bg-inset` tile with `plus.svg` in a ring and "New task" (no dashed outline, no text "+"); pointing at it fills the ring. Open: a draft of the task card it becomes, on the category color with the card's padding and type. The name wraps like a card title (2-4 lines, the note gives up room; Enter adds via a `FocusScope` that never takes focus, so Tab still goes name → note), the note fills the middle, type is three dots in the categories' text colors with the word, priority is the card's signal bars (tap a bar; pointing previews) with the word, then "Due today" and Add (dimmed until there is a name; empty still shakes). New × discards (`AddCard.discard` → `TaskDeck.add-discard` → the existing `add-discard`; no Rust change). Placeholders keep the full text color in italic: on every category color only the text color passes 4.5:1.
- **Verified (dev build, real mouse and keys):** closed, hover, open, typed (Life / High), Add (count 5 → 6, card in deck order), Enter adds, × and Esc discard, header + opens it, long name wraps to three lines, Tab to the note; Ragnarok Online Light, Simple OLED Dark, Warm Dark and Stellar Night. **Seen twice, not reproduced in five tries:** right after the first wheel scroll of a run, a freshly opened draft slid back into the stack and closed. Only Esc and × close it, and neither was sent; watch for it. **Not verified:** release build of these changes, Simple Light, the narrow layout.

### 6 Dec 2026: Odysee, PeerTube and Vimeo channels on the YouTube page (user's request: "add odysee, peertube, vimeo")

- **Approach (no new page, no API keys):** the three sites publish a per-channel RSS feed, so their channels are followed through it and play through mpv's yt-dlp hook like any non-YouTube link. They share the YouTube page: one timeline, one channel list, one "Add channel" field. Search stays YouTube only. The sidebar still says YouTube.
- **Core:** `Platform::Rss` (`"rss"`); a channel's id is its feed URL. `rss.rs`: `feed_link` turns a pasted link into the feed URL (Odysee `odysee.com/@Name:x` → `/$/rss/@Name:x`; Vimeo user, `/channels/` or `/groups/` → `…/videos/rss`; PeerTube on any host by path: `/a/` and `/accounts/` → `feeds/videos.xml?accountName=`, `/c/` and `/video-channels/` → `?videoChannelName=`) or into a lookup (a video link, or an Odysee channel without its `:x`), `parse` reads RSS 2.0 (title, link, guid, pubDate RFC 2822, `media:thumbnail` / `itunes:image` / the description's `<img>`, `media:content@duration` / `itunes:duration`, channel `<image><url>` as the avatar; Odysee's text posts, `text/markdown` enclosures, are skipped), `resolve` checks the feed once and names the channel. `ytdlp::channel_page` finds a video's channel page (Vimeo: the uploader first, since a Vimeo "channel" is a curated collection), 5-10 s. `poll::poll_rss` shares the conditional-GET path with YouTube (`poll_feed`), floor 1 h (Odysee and Vimeo send max-age=3600), and saves the channel's name and avatar from each feed. `Store::get_feed_of(&[Platform])`. Thumbnail download cap 512 KB → 2 MB.
- **App:** `feed_view` reads, checks, adds and removes both platforms (`PLATFORMS`, `platform_of(id)`: an `https://` id is RSS); RSS rows say their site ("PeerTube · 20 new"); cards use the feed's thumbnail URL; the player's Follow check knows RSS channels. `thumb_view::fit`: an image that is not JPEG or is over 480 px (Odysee's WebP, PeerTube's 1400 px squares) is re-encoded once as a ≤480 px JPEG in the cache, transparency on white. New dependency: `image` 0.25 (already built by Slint; jpeg, png, webp), so Slint also decodes WebP now.
- **Verified (dev build, media edition, scratch APPDATA):** `--add` with framatube.org/a/framasoft (20 videos, avatar), an Odysee video link (channel found by yt-dlp, 8 videos, WebP thumbnails), vimeo.com/staff (10 videos); a YouTube channel added beside them; "All channels" mixes them by date; error lines for a missing Vimeo user, an unsupported site and an unknown Odysee channel. mpv + yt-dlp played 3 s of one video per site (no audio/video output, exit 0; Vimeo 720p HLS). Tests: core 83, app 39. **Capture note:** this afternoon PrintWindow returned white for every build (also the morning's release exe); `SLINT_BACKEND=winit-software` captured normally. **Not verified:** playing one in the app's own player, a feed check after the 1 h floor (304 path), PeerTube instances other than framatube.org, release build.

### 6 Dec 2026: Music search, current request vs RustyPipe (user's request: measure only, nothing changed)

- **Bench:** `crates/core/examples/music_bench.rs` (gitignored; `cargo run --release -p daily-wisp-core --features rustypipe --example music_bench -- <state dir> [overlap]`). It includes `crates/music/src/lib.rs`, so the current path is the app's own `search_request` + `parse_search`; RustyPipe is `music_search_tracks` on a client built like `yt_search.rs`. 8 queries × 4 rounds, order alternating, one long-lived client each.
- **Warm (two runs):** median 446 / 453 ms current vs 424 / 412 ms RustyPipe; p90 531 / 533 vs 530 / 512. Same 20 songs per query (24 vs 22 for "lofi hip hop"), all with album, length and art.
- **First search of a fresh client:** current 470-580 ms; RustyPipe 850-1230 ms (it fetches visitor data, and the YTM client version unless its state file has it), once per run.
- **Different songs:** RustyPipe sends `gl: US`, the app's request no region (YouTube uses the IP). With `gl: US` added, the app's top 10 matched RustyPipe's 7-10/10 (five of eight 9-10); the app's request against itself only 6-10/10 (YouTube varies).
- **Not switched.** Reasons to switch later: the Music request hardcodes `clientVersion 1.20241111.01.00` (RustyPipe updates its own), and RustyPipe returns artist and album ids. A switch would have to pick a country for `gl`.

### 6 Dec 2026: faster video start, RustyPipe stream lookups (user's request; measured, not switched)

- **Where a cold click goes [measured, this PC]:** `yt-dlp -J` (youtube_play's lookup) takes 4.8-5.4 s, and 3.2-3.4 s of that is only starting the winget single-file `yt-dlp.exe` (`--version`), which unpacks itself to the temp folder on every run. yt-dlp's folder build (`yt-dlp_win.zip`, 23 MB zip, 41 MB / 146 files unpacked) [measured by the user]: `--version` 4.5 s the first time (Windows checking the new files), then 0.70 / 0.69 s; `-J` 2.6 s.
- **Built: the app's own yt-dlp (core `ytdlp`):** `set_own_dir` (app: `%LOCALAPPDATA%\DailyWisp\yt-dlp`, `main::ytdlp_dir`), `install_own` follows `github.com/yt-dlp/yt-dlp/releases/latest` to the release name, downloads `yt-dlp_win.zip` (arm64/x86 assets by `ARCH`; no folder build elsewhere, so other systems keep the old path), unpacks it into `<dir>\<release>\` (zip crate: checksums, no paths out of the folder), runs `--version` once (pays the first-start check, and a copy that doesn't start is not used), then switches `<dir>\current` by rename. Old release folders are deleted at the next check, never right after a switch (a folder can be renamed while a program runs from it, so that can't tell whether it is in use [checked]). `install.lock` (stale after 15 min) keeps both editions from installing at once. `find_ytdlp` prefers the own copy; `path_with_ytdlp` puts its folder first on mpv's PATH so the ytdl hook uses it too. `update()` installs or updates the own copy and falls back to `-U` / pip on the yt-dlp found otherwise only while there is no own copy. App: `update_ytdlp` runs at once while `own_missing()` (else once a day); Settings / wizard Install downloads it ("Downloading yt-dlp…"), winget only if that fails.
- **Verified:** core tests (`reads_the_release_from_githubs_redirect`; the redirect format checked with curl), `cargo check -p daily-wisp`. **Not verified:** the live install (`cargo test -p daily-wisp-core -- --ignored live_install_own --nocapture`; running the downloaded build was blocked in the session), and a click in the app with the own copy.
- **RustyPipe as the stream lookup:** `crates/core/examples/stream_bench.rs` (gitignored; `cargo run --release -p daily-wisp-core --features rustypipe --example stream_bench -- <state dir> [ids]`) times `player` + `video_details` against `yt-dlp -J` and downloads 4 MiB ranges of the picked streams. Lookup 0.55-1.3 s against 4.9-5.4 s, but **the links do not play**:
  - The default (iOS) client's links carry no PO token. On 3 of 4 test videos googlevideo answered 403 after about the first 1 MiB per stream (the middle of the file: 403 on all of them), on one even from byte 0. Only dQw4w9WgXcQ read everywhere. Smaller ranges do not help.
  - The TV client fails in RustyPipe 0.11.4 itself: "deobfuscation error: could not extract sig fn name". 0.11.4 (23 Apr 2025) is still the latest release.
  - Also: `video_details` gave 0 chapters for BpPEoZW5IiY, which has 100 through yt-dlp (description timestamps), and 3 for jNQXAC9IVRw.
- **Kept:** yt-dlp for streams. RustyPipe search is not affected (no deobfuscation or stream links). Revisit only if a new RustyPipe release fixes deobfuscation; re-run the bench first.

### 7 Dec 2026: local matches while typing in the YouTube search (user's request: "do what you recommended")

- **Asked:** what a local, pre-filled copy of search results would cost and how fast it would be; then build the recommended version: index every result card already received (no fetching just to fill it), show local matches while typing, YouTube on Enter replacing them, cap about 100k videos.
- **Measured first [this PC, synthetic titles of ~60 chars, the app's SQLite 3.46 + `cache_size = -2000`]:** FTS5 file size 10k / 100k / 1M videos = 3 / 26 / 221 MB, with `prefix = '1 2 3'` 5 / 36 / 314 MB. Two-word query 0.1 / 0.3 / 2.3 ms median; as-you-type `word ab*` with prefix index 0.3 / 2.5 / 30 ms. Ranking every match of a word in half the titles: 6 / 60-75 / 680 ms. Ranking only the newest 2,000 matches: 5-9 ms at 100k for that case and for one-letter prefixes (was 75-125 ms). Thumbnails would dominate (11.5 KB average in the cache: ~1.2 GB per 100k), so only text is kept.
- **Built (core `search_cache.rs`, module `ytsearch` migration 2):** table `ytsearch_videos` (video id, title, channel, channel id, length, views, live, `seen_at`) + external-content FTS5 `ytsearch_videos_fts` over title and channel (`unicode61 remove_diacritics 2`, `prefix = '1 2 3'`) with insert/delete/update triggers. Trigger `ytsearch_videos_from_feed` on `feed_items` copies new YouTube feed videos (any connection, so the poll workers too); the migration fills it once from `ytsearch_cache` (JSON cards) and `feed_items`. `remember` (upsert; missing channel, length or views keep the stored ones), `search_saved` (store's `fts_query`: every word, last as prefix; bm25 title 2 : channel 1 over the newest `RANKED` = 2,000 matches), `trim_saved` (keeps `MAX_VIDEOS` = 100,000 by `seen_at`, run at feed install). Feed descriptions are not indexed here (the feed's own FTS has them; one-letter prefixes over it took 10-18 ms at 2.7k items, growing with the feed).
- **App (`feed_view.rs`, `feed.slint`):** `SearchPill.typed` → `YtFeed.typed` → `show_local`: local matches (up to 48) take the grid on each edit, label "N local matches for “q” · Enter searches YouTube"; none: "Press Enter to search YouTube". Typing bumps the search generation (a YouTube answer for older words is dropped, but its cards are still remembered) and does not resolve videos ahead (no `regroup`). Enter: the exact-query cache as before; otherwise the local matches stay ("· searching YouTube…") until YouTube's first page replaces them; a failure leaves them with "couldn’t reach YouTube, Enter tries again". Every page received (both backends) goes into the index. Works in both editions.
- **Verified:** core tests (matching as typed, accents, odd input, update, trim, feed trigger, upgrade fill; FTS `integrity-check` in each), all core and app tests. On a copy of the real database: upgrade fill 93 ms for 3,149 videos (465 from 15 cached searches), typing "rust tutorial" / "how to cook" / "music" key by key 0.1-3.1 ms per key. In the app (media edition, debug build, copy of the data): typing "rust" showed 26 local matches (0.7-2.8 ms per key in the log), Enter kept them with "searching YouTube…", YouTube's 40 results replaced them after 1.5 s, "solo" then found those new cards locally, "zzqx" showed the empty state, clearing returned to the feed. **Not verified:** the yt-dlp backend (full app) in the UI, an index near the 100k cap, a release build.
- **Known:** thumbnails of local matches never shown before are downloaded as they appear; downloads queued for cards that vanished on the next key still finish (newest first, into the disk cache). Local cards from the feed have no view count, so their meta line is empty on the right.

### 8 Dec 2026: YouTube throttled again under mpv 0.42 (user's request: "do the recommended fix")

- **Cause [measured]:** mpv 0.42 (the build on this PC) reads https with its own libcurl stream, on by default (`--curl-enabled`, with `--curl-max-request-size` 0 = one open-ended range). The `stream-lavf-o=request_size=4MiB` that `player::youtube_playable` passes is an ffmpeg option, so it did nothing and googlevideo throttled long videos again. The radio `reconnect` options in `audio.rs` were ignored the same way.
- **Standalone mpv, final URL of a 14 h 1080p VP9 stream (scratchpad `chunkbench.ps1`, session 466b4675…):** the app's options as they were: first frame 9.1-9.3 s (8 s of it opening the WebM: cues, then the first cluster), 0.2-0.3 MiB in 10 s, far seek 3.7-4.1 s. Each fix: first frame 0.2-0.4 s (one run 1.4 s), ~14 MiB/s, far seek 0.14-0.65 s (one run 2.1 s), no HTTP 400: `--curl-enabled=no` (also from an `--include`d file), a `lavf://` URL prefix, or `--curl-max-request-size=4MiB`. `multiple_requests=1` (keep-alive) made no difference; nor did 10 MiB instead of 4 MiB requests.
- **Fix (core `player`):** `curl-enabled=no` goes in the file every mpv gets with `--include` (video and music), so mpv reads https through ffmpeg as it did before 0.42 and `request_size` works again. mpv before 0.42 skips the unknown option there. `quiet_session_arg` is now `include_arg` with `INCLUDED_CONF`; the file is `%TEMP%\daily-wisp-mpv-<hash of its content>.conf` (`$XDG_RUNTIME_DIR` on Linux), checked before every mpv start and rewritten if it is missing or different, so a temp cleaner deleting it mid-session cannot bring the throttling back. Same-content copies of the app share it and never rewrite a good one; a build with other options, such as an older one, has its own file. mpv starts without a missing include file (error in its log only), so a lost file would mean throttling, not a failed start. Test `every_mpv_gets_the_included_options`. Checked: mpv applies the included file with `--config=no` too (the music mpv).
- **In the app [measured, debug build, `--demo --play`, scratch APPDATA, scratchpad `appbench.ps1` reading mpv's state over its IPC pipe; times from app launch, so they include yt-dlp]:**
  - 14 h video (BpPEoZW5IiY): before, playing after 17.7 s, then 4.8 s of video in 20 s (buffering in 31 of ~40 checks); after, 6.4 s, no buffering, read ahead 2.5 h in 20 s.
  - 28 min video (WbM7GP7QoEM): before 10.3 s, 56 s read ahead after 20 s; after 6.1 s, 669 s.
  - 3.5 min video (dQw4w9WgXcQ): 5.8 s before, 5.5 / 6.6 s after (21 s on the first launch of the new exe, Windows checking it). Short files were not throttled.
- **Not verified:** the music player and radio in the app (same include file), Twitch and the yt-dlp hook path (back on ffmpeg's reader as before 0.42), a release build.
- **Next for speed (not built):** a click on a video not resolved ahead still waits for `yt-dlp -J` (~2.6 s) and the redirect check (~1 s, even when the link does not redirect). Candidates to measure: `youtube:player_skip=webpage`, fewer player clients.

### 8 Dec 2026: faster first frame (user's request: "time to first frame is really slow like 3-5 seconds")

- **Cause [measured]:** mpv's yt-dlp hook ran yt-dlp again on the googlevideo stream URLs the app had already resolved. `try_ytdl_first=yes` sends every https link through the hook first, and the exclude list had only `%.m3u8`. yt-dlp took ~1.9 s to answer "direct URL": 1.9 s of a 2.9 s start from `loadfile` to the first frame, on every YouTube start, preloads included. The music mpv had `try_ytdl_first` without any exclude, so every song paid it too.
- **Fix (core `player`):** `ytdl_hook_arg(exclude)` builds the `--script-opts`, and `GOOGLEVIDEO` (`^[^/]*%.googlevideo%.com/`) is excluded in both mpvs (video: `%.m3u8|` + it; music: it alone). mpv's log confirms "URL matches excluded substring. Skipping." Test `ytdl_hook_leaves_resolved_streams_alone`.
- **Fix (core `youtube_play::resolve`):** a click on a video a `Prefetcher` worker is still resolving no longer waits for its own second yt-dlp run. Its yt-dlp is stopped as soon as the prefetcher's answer reaches the cache, and that answer is used. A cancelled yt-dlp is now stopped with the processes it started (`ytdlp::Job`, a job object, killed only on a cancel): winget's single-file build kept its Python child running after `Child::kill` [checked 8 Dec 2026; the app's folder build is one process]. Test `cancelling_stops_what_the_program_started`.
- **Measured, click to first frame through `player::Mpv` (release, 6 videos at 1080p, `click_bench`):**
  - Before (main): from nothing 5.2 s median (4.2-11.3); already resolved 2.3 s (2.0-3.1); prefetch started 1 s before the click 6.0 s (5.0-6.9), slower than from nothing because two yt-dlp runs competed.
  - After (12 runs each): from nothing 3.8 s (2.6-4.9); already resolved 0.64 s (0.19-1.6); prefetch started 1 s before 2.8 s (1.7-3.5). A first run of 6 also had one resolved start at 8.4 s, not seen again.
- **Where a cold click goes now [measured, `start_bench`]:** `yt-dlp -J` 1.5-3.1 s, median ~2.4 s (Python start 0.6-0.75 s, setup 0.25 s, the watch page 0.85 s, the visionos player API 0.2-0.3 s, output and exit 0.25 s), the redirect check 0.1-1.2 s (median ~0.4 s; video and audio in parallel), mpv 0.2-1.9 s (median ~0.8 s). Of mpv's time, opening the separate audio stream typically adds 0.3-0.7 s: mpv opens it only after the video.
- **Checked, not changed:**
  - Without the redirect check, seeks under mpv 0.42 no longer fail with HTTP 400 (6 videos, seeks to 60 % and 20 %), but the first frame was usually slower (mpv follows both redirects one after the other) and some seeks too. The check stays.
  - `player_skip=webpage`: YouTube answers LOGIN_REQUIRED ("confirm you're not a bot") without the watch page's visitor ID. With a saved `visitor_data` it works but saves nothing (the initial data request replaces the page). Also skipping `initial_data` saves ~0.8 s (1.4-1.7 s lookups) but breaks chapters (a 100-chapter video came back with 1), and one visitor ID for every request risks the bot check. `player_skip=webpage,configs` crashes yt-dlp 2026.12.06 (UnboundLocalError).
  - Shader compiling (~250 ms on a first video) happens once per PC: mpv keeps compiled shaders in `%LOCALAPPDATA%\mpv\cache`, also with the app's `--config-dir`.
- **Candidates (not built):** a yt-dlp started ahead and waiting on stdin (`-J -a -`, URL written on the click) saved a median 0.6 s per lookup (-0.2 to 0.9 s, 12 pairs); an idle one uses ~56 MB working set (44 MB private). Separately, `pick` chooses YouTube's DRC ("stable volume") audio, e.g. 251-drc at 132.812 kbps over 251 at 132.805 kbps, because it ranks by bitrate alone.
- **Benches (gitignored, `crates/core/examples`):** `click_bench.rs` (`cargo run --release -p daily-wisp-core --example click_bench -- <scratch dir> <skin dir> [rounds] [ids]`; the skin dir is a copy of crates/app/mpv whose mpv.conf adds `window-minimized=yes` and `mute=yes`); `start_bench.rs` (`-- <scratch dir> [rounds] [ids]`, env `LOOKUPS=cold`, `SEEKTEST=1`, `MPV_EXTRA=opt;opt`). `cargo test -p daily-wisp-core` needs `--lib` while the RustyPipe benches are in examples/ (they need `--features rustypipe`).
- **Not verified:** clicks in the app's UI, the music player and radio in the app (same hook option; radio links are not excluded, so they still go through yt-dlp first), Twitch.

### 9 Dec 2026: subscription import, UTF-16 files and @handle-only lists (user's request, after a report of "no channels" from a CSV in the media edition)

- **Cause [checked, the reporter's file not seen]:** the import is the same code in both editions (unchanged since 4 Dec). Run through the importer, a Takeout CSV (plain, Excel "CSV UTF-8", Excel with semicolons) reads fine; a file saved as UTF-16 (Excel "Unicode Text", PowerShell 5.1 `>` / `Out-File`) and an extension list that links channels by `@handle` only (as youtube.com/feed/channels does) both gave "No channels in that file."
- **Fix (core `import`):** `decode` reads UTF-16 LE/BE by byte order mark, or without one when the first 512 bytes have zeros on one side of most pairs (UTF-8 has none); used for loose files and ZIP entries. `ImportError::NoChannels { handles }` counts distinct `youtube.com/@name` links and bare `@name` fields (3-30 letters, digits, `_ - .`; e-mail addresses are not counted). Tests `utf16_files`, `handle_only_lists_say_how_many_handles`.
- **Fix (app `import_view`):** a list of handles shows "This list has @handles but no channel IDs. It names N channels by @handle, which the app can’t read yet. Use Google Takeout, or an export with channel IDs." (file or paste). The banner is one line high (its wrapped second line is cut), so the text is kept short.
- **Verified:** core and app tests; debug media edition, scratch APPDATA, `--steps --import`: a handles-only CSV shows the banner on one line at the default size; an Excel "Unicode Text" Takeout file opens Review import with both channels (en dash in a name intact).
- **Not verified / left:** resolving handles to channel ids (a request per channel); a list with both ids and handles imports the ids and still drops the handles silently; a failed import dropped on the feed page (steps closed) shows its error nowhere on that page (seen with `--import` without `--steps`).

### 9 Dec 2026: Firefox exporter link, no console window in release (user's requests)

- **Firefox exporter:** `import_view::FIREFOX_EXTENSION_URL` is the published add-on (addons.mozilla.org, `subs-exporter-for-youtube`), so the import steps show a Firefox link instead of "coming soon". The listing itself couldn't be read by a fetch (AMO answers automated clients with a challenge page), so its export format is not checked here; the importer expects Takeout's CSV from it.
- **No console window:** `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]` in main.rs. Debug builds keep the console for the log. Every child (yt-dlp, mpv, winget) already used CREATE_NO_WINDOW, and links open through rundll32 (no console), so nothing else flashes a window.
- **Verified (release, scratch APPDATA):** PE subsystem 2 (was 3); no conhost.exe attached to the app (the debug build has one); the log still reaches a redirected stderr (`Start-Process -RedirectStandardError`); `--media --steps` shows the Firefox link. **Not verified:** clicking the Firefox link (opens the browser).

### 9 Dec 2026: Linux test builds (user's request: "i wanna test a linux build", distribution, installation, a portable version)

- **No Linux on this PC** (no WSL, no Docker), so Linux builds run on GitHub Actions: `.github/workflows/linux.yml`, ubuntu-22.04 (glibc 2.35 floor), on pushes to `linux-build`, by hand, and for `v*` tags (packages attached to that release; the repo is private, so its releases are too). Steps: system -dev libraries, `cargo test --workspace --no-fail-fast`, release build, `ldd`, `desktop-file-validate`, then `.tar.gz`, `cargo deb`, AppImage (linuxdeploy, `APPIMAGE_EXTRACT_AND_RUN`), one artifact `daily-wisp-linux-x86_64`. A run takes ~20 min; doc-only pushes use `[skip ci]`.
- **Fixes the Linux build needed:** rfd needs a backend (`xdg-portal` + `async-std`; with `tokio` its blocking dialog needs a running Tokio runtime); `player_view::free_bytes` was Win32-only (Unix: `statvfs` through `libc`); `import_view`'s path test used a Windows path. RustyPipe has `native-tls-vendored`, so the binary carries OpenSSL instead of linking the distro's (no change on Windows, which uses SChannel). The binary links only glibc, fontconfig, freetype, expat, uuid, libpng, zlib, brotli [ldd, run 48284622783].
- **Packaging:** `crates/app/linux/` has the two menu entries (`daily-wisp`, `daily-wisp --media`) and a placeholder SVG icon. `[package.metadata.deb]` in crates/app/Cargo.toml: depends `$auto, mpv` (came out as libc6 >= 2.35, libfontconfig1 >= 2.12.6, mpv), recommends yt-dlp, skin to `/usr/share/daily-wisp/mpv`. `skin_dir` also looks at `<exe dir>/../share/daily-wisp/mpv` (/usr/bin/mpv is mpv itself). An AppImage named `*-media.AppImage` starts the media edition (`$APPIMAGE`). Where mpv opens its own window (no `--wid`: Linux), it gets `--border=yes` over the skin's `border=no`.
- **Verified [CI run 48284622783]:** all workspace tests pass on Linux (core 93 + 3 ignored, app 39, modules); the three packages build (AppImage 14.7 MB, .deb 10.8 MB, .tar.gz 14.8 MB); the .tar.gz holds the binary, the menu entries, the icon and `mpv/`. **Not verified:** running any of them (no Linux here), the XDG portal file dialog, video in mpv's own window, Wayland vs X11.
- **Checked for later:** yt-dlp publishes `yt-dlp_linux.zip`, a folder build like `yt-dlp_win.zip`: `yt-dlp_linux` (mode 755) next to `_internal/`, unix modes stored in the zip [listed, 2026.12.06]. `folder_asset` could return it on Linux, with the exe name `yt-dlp_linux` and a `yt-dlp` symlink for mpv's hook.
- **Not on Linux yet:** embedded video (video_surface is Win32), the app's own yt-dlp and the Install buttons (winget), media keys (no MPRIS), timer sounds (`chime::play` is a no-op), the Twitch token in a keyring (`secret` falls back to the settings table), the holiday country guess, the window-size fit (`work_area`).

### 9 Dec 2026: Linux-only gaps fixed (user's request: "fix linux only issues and keep it in its own branch for now")

On `linux-build` only. Linux code is compiled and unit-tested on CI (run 48294911223: core 95 + 3 ignored, app 40, no warnings in our crates); none of it has run on a Linux desktop yet.
- **yt-dlp:** `ytdlp::folder_asset` returns (asset, program): Linux x86_64 gets `yt-dlp_linux.zip`, whose program `yt-dlp_linux` gets a `yt-dlp` symlink (`link_as_ytdlp`) so `find_ytdlp`, `path_with_ytdlp` and mpv's hook find it. Same `current` / release-folder switch as Windows. Tests `folder_builds_per_system`, `linux_build_answers_to_ytdlp` (unix).
- **Setup check (`player_setup`):** no winget outside Windows. `missing_text` names the package manager command (`mpv_command`: apt, dnf "from RPM Fusion", pacman, zypper, brew); Install downloads yt-dlp first, then fails with the mpv command; Locate has no `.exe` filter.
- **Twitch login (`secret`):** Linux uses the Secret Service through oo7 0.4.3 (`async-std`, `native_crypto`; attributes `application=daily-wisp`, `name=<name>`; unlocks the collection, which can show the desktop's unlock dialog). No keyring: the settings table, moved into the keyring once there is one. `TwFeed.login-store` names the place in the connect text.
- **Media controls (`media_session`):** an MPRIS player (mpris-server 0.10.0) on its own thread with a futures-lite executor; bus name `org.mpris.MediaPlayer2.daily_wisp.instance<pid>`, desktop entry `daily-wisp` / `daily-wisp-media`; PlayPause picks Play or Pause from the shown state. oo7 0.4 and mpris-server 0.10 are the last versions on zbus 5 / ashpd 0.11 (the tree's); newer ones use zbus 6.
- **Chimes:** unix writes each WAV once per run to the temp folder and plays it with pw-play, paplay or aplay (the previous one is killed first).
- **Holidays:** `calendar::os_country` reads the locale's region (LC_ALL, LC_TIME, LANG). Test `region_from_a_locale`.
- **UI scale fit:** `settings_view::work_area` outside Windows is the winit monitor size less a sixteenth of its height for panels.
- **App id:** `slint::set_xdg_app_id` (`daily-wisp` / `daily-wisp-media`) after `MainWindow::new` (Slint creates the window when the event loop runs), and `StartupWMClass` in both menu entries.
- **Left:** video inside the app window. mpv's `--wid` works on X11 (also XWayland), so a child X window like Windows' `video_surface` is possible there; under Wayland there is no cross-process embedding, so it would need libmpv's render API drawing into the app. Both need a Linux desktop to build against (WSLg runs X11 and Wayland apps).
