//! The player skin (crates/app/mpv: the ModernZ controls, the app's mpv.conf and its VLC-style keys), built
//! into the exe so a shipped copy is the exe alone. mpv reads its config from a folder, so the files are
//! written out once to local app data, in a folder named after their content: a newer build gets a folder of
//! its own and never mixes its files with an older one's, and copies of the same build share one.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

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

/// mpv's `--config-dir` for the player: the built-in skin, written out on first use. None when it can't be
/// written; mpv then plays with its own controls and keys.
pub fn dir() -> Option<PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(|d| PathBuf::from(d).join("DailyWisp"))
            .unwrap_or_else(crate::data_dir);
        match write_out(&base.join("mpv-skin")) {
            Ok(dir) => Some(dir),
            Err(e) => {
                eprintln!("The player skin couldn't be written, mpv uses its own controls: {e}");
                None
            }
        }
    })
    .clone()
}

fn content_hash() -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    FILES.hash(&mut h);
    h.finish()
}

/// Writes the files into `root/<hash>` where they differ (a first start, or a file someone deleted or
/// changed), drops other builds' folders, and returns the folder.
fn write_out(root: &Path) -> std::io::Result<PathBuf> {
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
    // Older builds' skins. One still open in another copy of the app keeps its files until mpv lets go.
    if let Ok(entries) = std::fs::read_dir(root) {
        for e in entries.flatten() {
            if e.file_name() != name.as_str() && e.path().is_dir() {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_the_skin_once_and_repairs_it() {
        let root = std::env::temp_dir().join(format!("daily-wisp-skin-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("0000000000000000")).unwrap();
        let dir = write_out(&root).unwrap();
        assert!(dir.join("scripts").join("modernz.lua").is_file());
        assert!(!root.join("0000000000000000").exists(), "an older build's skin is removed");
        std::fs::write(dir.join("input.conf"), "").unwrap();
        write_out(&root).unwrap();
        assert_eq!(std::fs::read(dir.join("input.conf")).unwrap(), FILES[1].1);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
