//! Secrets in the OS credential store (handover 3.7: the Twitch token never goes into the database).
//!
//! Windows: a generic credential in Credential Manager, local to this machine and user. Linux: the desktop's
//! keyring through the Secret Service API (GNOME Keyring, KWallet; oo7), which may ask the user to unlock it.
//! Where there is no keyring (no Secret Service, no session bus) and on other systems, the secret falls back
//! to the settings table (plain text in the app's database file); on Linux it moves into the keyring once
//! there is one.

use daily_wisp_core::Store;

#[cfg(windows)]
mod imp {
    use std::ptr::null_mut;

    use windows_sys::Win32::Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn load(name: &str) -> Option<String> {
        let target = wide(name);
        let mut cred: *mut CREDENTIALW = null_mut();
        // SAFETY: `target` is NUL-terminated; on success `cred` points to a block we free with CredFree.
        unsafe {
            if CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred) == 0 {
                return None;
            }
            let c = &*cred;
            let blob = std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize);
            let value = String::from_utf8(blob.to_vec()).ok();
            CredFree(cred as *const _);
            value
        }
    }

    pub fn save(name: &str, value: &str) -> bool {
        let mut target = wide(name);
        let mut user = wide("daily-wisp");
        let mut blob = value.as_bytes().to_vec();
        // SAFETY: all pointers outlive the call; CredWriteW copies what it needs.
        unsafe {
            let mut cred: CREDENTIALW = std::mem::zeroed();
            cred.Type = CRED_TYPE_GENERIC;
            cred.TargetName = target.as_mut_ptr();
            cred.UserName = user.as_mut_ptr();
            cred.CredentialBlobSize = blob.len() as u32;
            cred.CredentialBlob = blob.as_mut_ptr();
            cred.Persist = CRED_PERSIST_LOCAL_MACHINE;
            CredWriteW(&cred, 0) != 0
        }
    }

    pub fn delete(name: &str) {
        let target = wide(name);
        // SAFETY: `target` is NUL-terminated.
        unsafe {
            CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0);
        }
    }
}

#[cfg(windows)]
pub fn load(_store: &Store, name: &str) -> Option<String> {
    let target = format!("DailyWisp/{name}");
    if let Some(v) = imp::load(&target) {
        return Some(v);
    }
    // Saved under the old app name (Minimal Feed, before 4 Dec 2026): move it to the new name once.
    let old = format!("MinimalFeed/{name}");
    let v = imp::load(&old)?;
    if imp::save(&target, &v) {
        imp::delete(&old);
    }
    Some(v)
}

#[cfg(windows)]
pub fn save(_store: &Store, name: &str, value: &str) -> bool {
    imp::save(&format!("DailyWisp/{name}"), value)
}

#[cfg(windows)]
pub fn delete(_store: &Store, name: &str) {
    imp::delete(&format!("DailyWisp/{name}"));
}

/// The Secret Service (Linux), item by item: attributes `application=daily-wisp`, `name=<name>`. Each call
/// opens its own connection (a login is read or written a few times a day). None / false when there is no
/// keyring to use.
#[cfg(target_os = "linux")]
mod keyring {
    use futures_lite::future::block_on;

    fn attributes(name: &str) -> Vec<(&'static str, &str)> {
        vec![("application", "daily-wisp"), ("name", name)]
    }

    async fn open() -> Option<oo7::Keyring> {
        let keyring = oo7::Keyring::new().await.ok()?;
        // A locked keyring asks the user to unlock it, in the desktop's own dialog.
        keyring.unlock().await.ok()?;
        Some(keyring)
    }

    pub fn load(name: &str) -> Option<String> {
        block_on(async {
            let item = open().await?.search_items(&attributes(name)).await.ok()?.into_iter().next()?;
            String::from_utf8(item.secret().await.ok()?.as_bytes().to_vec()).ok()
        })
    }

    pub fn save(name: &str, value: &str) -> bool {
        block_on(async {
            let Some(keyring) = open().await else { return false };
            keyring.create_item(&format!("Daily Wisp: {name}"), &attributes(name), value, true).await.is_ok()
        })
    }

    pub fn delete(name: &str) {
        block_on(async {
            if let Some(keyring) = open().await {
                let _ = keyring.delete(&attributes(name)).await;
            }
        });
    }
}

/// The settings table: where there is no OS store, or (Linux) no keyring to use.
#[cfg(not(windows))]
mod db {
    use daily_wisp_core::Store;

    pub fn load(store: &Store, name: &str) -> Option<String> {
        store.setting(&format!("secret_{name}")).ok().flatten().filter(|v| !v.is_empty())
    }

    pub fn save(store: &Store, name: &str, value: &str) -> bool {
        store.set_setting(&format!("secret_{name}"), value).is_ok()
    }

    pub fn delete(store: &Store, name: &str) {
        let _ = store.set_setting(&format!("secret_{name}"), "");
    }
}

#[cfg(target_os = "linux")]
pub fn load(store: &Store, name: &str) -> Option<String> {
    if let Some(v) = keyring::load(name) {
        return Some(v);
    }
    // Kept in the database while there was no keyring: into the keyring once there is one.
    let v = db::load(store, name)?;
    if keyring::save(name, &v) {
        db::delete(store, name);
    }
    Some(v)
}

#[cfg(target_os = "linux")]
pub fn save(store: &Store, name: &str, value: &str) -> bool {
    if keyring::save(name, value) {
        db::delete(store, name);
        return true;
    }
    db::save(store, name, value)
}

#[cfg(target_os = "linux")]
pub fn delete(store: &Store, name: &str) {
    keyring::delete(name);
    db::delete(store, name);
}

#[cfg(not(any(windows, target_os = "linux")))]
pub use db::{delete, load, save};