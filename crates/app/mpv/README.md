# Player skin

mpv's config folder for the player inside the app. Every file here is built into the exe (`src/mpv_skin.rs`,
which lists them): at the first video the app writes them to `%LOCALAPPDATA%\DailyWisp\mpv-skin\<hash>\` and
passes that folder as `--config-dir`. Nothing needs to ship next to the exe. A new file here must be added to
`FILES` in `mpv_skin.rs`.

- `scripts/modernz.lua`, `fonts/modernz-icons.ttf`: [ModernZ](https://github.com/Samillion/ModernZ)
  v0.3.3 (LGPL-2.1), the controls.
- No seek-bar thumbnails: thumbfast (a second mpv decoding the video on every hover) was removed on
  19 Nov 2026. YouTube chapters come from the app (`--chapters-file`, see `youtube_play::ffmetadata`)
  and show as ModernZ's seek-bar nibbles and chapter title.
- `input.conf`: VLC-style keys (arrows seek and change volume, the wheel changes volume, `[` `]` speed, `e` frame
  step, `b`/`v` tracks, `l` loop, Shift+L A-B loop, `n` normalize loudness, Alt+m mirror, Alt+r rotate,
  Alt++/Alt+- zoom).
- `menu.conf`: the right-click menu (mpv 0.40+ reads it in place of its built-in one). Only what the
  embedded player supports: no Open, Playlist, Window, Screenshot or Quit. Tab-separated, no comments
  allowed. An item shows a key only when its command is exactly the key's command in `input.conf`, so keep
  the two in step. Its Quality items send `script-message daily-wisp-quality <key>` to the app
  (`player::QUALITY_MESSAGE`); the app keeps `user-data/daily-wisp-quality` set for the checkmark.
- `mpv.conf`, `script-opts/`: the app's settings. The seek-bar colors are switched per
  platform at runtime by `skin_colors` in `crates/app/src/player_view.rs`.

Licenses are in `licenses/`. To update ModernZ, replace `modernz.lua` and the icon font from its release
and keep `script-opts/modernz.conf`.
