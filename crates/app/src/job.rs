//! Ties mpv to the app's lifetime. A normal close already kills mpv; this also covers a crash or a
//! force-quit. On Windows, mpv runs in a job object that kills its processes (mpv and the yt-dlp it starts)
//! once the job's last handle closes, which happens when the app's process ends for any reason.
//!
//! Only mpv goes in the job, not the app itself, so a browser opened from the app keeps running.

use daily_wisp_core::audio::Audio;
use daily_wisp_core::player::Mpv;

#[cfg(not(windows))]
pub fn tie_to_app(_mpv: &Mpv) {}
#[cfg(not(windows))]
pub fn tie_audio_to_app(_audio: &Audio) {}

#[cfg(windows)]
pub fn tie_to_app(mpv: &Mpv) {
    use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
    // An embedded mpv (libmpv) has no process of its own to tie.
    if let (Some(job), Some(process)) = (win::job(), mpv.process_handle()) {
        // SAFETY: both handles are valid: the job lives until the process ends, mpv's until it is dropped.
        unsafe {
            AssignProcessToJobObject(job, process as _);
        }
    }
}

/// The music player's mpv (core audio), same job.
#[cfg(windows)]
pub fn tie_audio_to_app(audio: &Audio) {
    use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
    if let (Some(job), Some(process)) = (win::job(), audio.process_handle()) {
        // SAFETY: as in tie_to_app; the audio mpv's handle lives until it is dropped.
        unsafe {
            AssignProcessToJobObject(job, process as _);
        }
    }
}

#[cfg(windows)]
mod win {
    use std::sync::OnceLock;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    /// One job for the app's lifetime. Its handle is never closed: the OS closes it when the process ends,
    /// and that is what kills mpv. None when the job could not be set up (mpv then just isn't tied).
    pub fn job() -> Option<HANDLE> {
        // As an address, since a raw handle is not Sync.
        static JOB: OnceLock<usize> = OnceLock::new();
        let job = *JOB.get_or_init(|| {
            // SAFETY: creates and configures a new, unnamed job; every pointer passed lives for the call.
            unsafe {
                let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if job.is_null() {
                    return 0;
                }
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let ok = SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const _,
                    std::mem::size_of_val(&info) as u32,
                );
                if ok == 0 {
                    CloseHandle(job);
                    return 0;
                }
                job as usize
            }
        });
        (job != 0).then_some(job as HANDLE)
    }
}
