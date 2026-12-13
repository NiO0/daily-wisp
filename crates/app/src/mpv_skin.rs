//! The player skin (crates/app/mpv: the ModernZ controls, the app's mpv.conf, its VLC-style keys and its
//! right-click menu), built into the exe so a shipped copy is the exe alone. mpv reads its config from a
//! folder, so the files are written out to local app data, in a folder named after their content: a newer
//! build gets a folder of its own and never mixes its files with an older one's, and copies of the same build
//! share one.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// (path inside mpv's config folder, content).
const FILES: &[(&str, &[u8])] = &[
    ("mpv.conf", include_bytes!("../mpv/mpv.conf")),
    ("input.conf", include_bytes!("../mpv/input.conf")),
    // The right-click menu, read by mpv's select script from the config folder.
    ("menu.conf", include_bytes!("../mpv/menu.conf")),
    ("script-opts/modernz.conf", include_bytes!("../mpv/script-opts/modernz.conf")),
    ("scripts/modernz.lua", include_bytes!("../mpv/scripts/modernz.lua")),
    ("fonts/modernz-icons.ttf", include_bytes!("../mpv/fonts/modernz-icons.ttf")),
];

/// In each skin folder: when a copy of the app last used it (unix seconds).
const LAST_USED: &str = "last-used";
/// Another build's skin is removed once no copy of the app has used it for this long. Not at once: an older
/// and a newer build open together (an installed copy and a dev build) would delete each other's skin.
const UNUSED_FOR: Duration = Duration::from_secs(30 * 24 * 3600);

/// mpv's `--config-dir` for the player: the built-in skin, written out where it is missing or differs.
/// Checked at every mpv start, not once per run, so a skin deleted while the app is open (a cleaner, another
/// copy of the app) comes back. None when it can't be written; mpv then plays with its own controls and keys.
pub fn dir() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(|d| PathBuf::from(d).join("DailyWisp"))
        .unwrap_or_else(crate::data_dir);
    match write_out(&base.join("mpv-skin"), SystemTime::now()) {
        Ok(dir) => Some(dir),
        Err(e) => {
            eprintln!("The player skin couldn't be written, mpv uses its own controls: {e}");
            None
        }
    }
}

fn content_hash() -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    FILES.hash(&mut h);
    h.finish()
}

fn unix_secs(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// When the skin folder `dir` was last used: its `LAST_USED` stamp, else (a folder without one) its own
/// modification time.
fn last_used(dir: &Path) -> Option<SystemTime> {
    let stamp = std::fs::read_to_string(dir.join(LAST_USED)).ok().and_then(|s| s.trim().parse::<u64>().ok());
    match stamp {
        Some(secs) => Some(UNIX_EPOCH + Duration::from_secs(secs)),
        None => std::fs::metadata(dir).and_then(|m| m.modified()).ok(),
    }
}

/// Writes the files into `root/<hash>` where they differ (a first start, or a file someone deleted or
/// changed), stamps it as used at `now`, removes other builds' folders unused for `UNUSED_FOR`, and returns
/// the folder.
fn write_out(root: &Path, now: SystemTime) -> std::io::Result<PathBuf> {
    let name = format!("{:016x}", content_hash());
    let dir = root.join(&name);
    for (rel, bytes) in FILES {
        let path = dir.join(rel);
        if std::fs::read(&path).ok().as_deref() == Some(*bytes) {
            continue;
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, bytes)?;
    }
    let _ = std::fs::write(dir.join(LAST_USED), unix_secs(now).to_string());
    if let Ok(entries) = std::fs::read_dir(root) {
        for e in entries.flatten() {
            let path = e.path();
            let unused = last_used(&path).is_some_and(|t| now.duration_since(t).is_ok_and(|d| d > UNUSED_FOR));
            if e.file_name() != name.as_str() && path.is_dir() && unused {
                let _ = std::fs::remove_dir_all(path);
            }
        }
    }
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_the_skin_repairs_it_and_keeps_recent_builds() {
        let root = std::env::temp_dir().join(format!("daily-wisp-skin-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let now = SystemTime::now();
        // Another build's skin, used a minute ago (an installed copy open next to a dev build), and one
        // nobody has used for two months.
        let recent = root.join("1111111111111111");
        let stale = root.join("0000000000000000");
        for (d, ago) in [(&recent, 60), (&stale, 60 * 24 * 3600)] {
            std::fs::create_dir_all(d).unwrap();
            std::fs::write(d.join(LAST_USED), unix_secs(now - Duration::from_secs(ago)).to_string()).unwrap();
        }
        let dir = write_out(&root, now).unwrap();
        assert!(dir.join("scripts").join("modernz.lua").is_file());
        assert!(recent.exists(), "a build used lately keeps its skin");
        assert!(!stale.exists(), "a build unused for long loses its skin");
        // A damaged file is written again, and a deleted folder comes back.
        std::fs::write(dir.join("input.conf"), "").unwrap();
        write_out(&root, now).unwrap();
        assert_eq!(std::fs::read(dir.join("input.conf")).unwrap(), FILES[1].1);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(write_out(&root, now).unwrap(), dir);
        assert!(dir.join("menu.conf").is_file());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
