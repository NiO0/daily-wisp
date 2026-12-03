# Player skin

mpv's config folder for the player inside the app. The app passes `--config-dir` to this folder when it
finds it next to the exe (`mpv\`), or in the source tree for dev builds.

- `scripts/modernz.lua`, `fonts/modernz-icons.ttf`: [ModernZ](https://github.com/Samillion/ModernZ)
  v0.3.3 (LGPL-2.1), the controls.
- No seek-bar thumbnails: thumbfast (a second mpv decoding the video on every hover) was removed on
  19 Nov 2026. YouTube chapters come from the app (`--chapters-file`, see `youtube_play::ffmetadata`)
  and show as ModernZ's seek-bar nibbles and chapter title.
- `mpv.conf`, `input.conf`, `script-opts/`: the app's settings. The seek-bar colors are switched per
  platform at runtime by `skin_colors` in `crates/app/src/player_view.rs`.

Licenses are in `licenses/`. To update ModernZ, replace `modernz.lua` and the icon font from its release
and keep `script-opts/modernz.conf`.
