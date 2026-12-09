//! The focus timer's start sounds: a bright rising pair of bell notes when a focus (work) phase starts,
//! a softer falling pair when a break starts. Made in code as small WAV files (no assets) and played
//! through Windows' PlaySound (on Linux by the system's sound player, `play`), so they never touch the music
//! player's mpv or interrupt a song.

use std::sync::OnceLock;

const RATE: u32 = 44_100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chime {
    /// A focus (work) phase starts.
    Focus,
    /// A break starts (also on its own, right after a focus phase runs out).
    Break,
}

/// One bell note: (start s, frequency Hz, peak 0..1, decay time constant s).
type Note = (f32, f32, f32, f32);

const FOCUS: &[Note] = &[(0.0, 659.25, 0.30, 0.32), (0.14, 987.77, 0.30, 0.42)];
const BREAK: &[Note] = &[(0.0, 783.99, 0.22, 0.45), (0.18, 523.25, 0.24, 0.60)];

/// A bell: the fundamental plus a quiet inharmonic partial that fades faster, a 6 ms attack and an
/// exponential decay.
fn render(notes: &[Note]) -> Vec<i16> {
    let len = notes.iter().map(|(s, _, _, tau)| s + tau * 5.0).fold(0.0, f32::max);
    let n = (len * RATE as f32) as usize;
    let mut out = vec![0f32; n];
    for &(start, f, peak, tau) in notes {
        let first = (start * RATE as f32) as usize;
        for (i, s) in out.iter_mut().enumerate().skip(first) {
            let t = (i - first) as f32 / RATE as f32;
            let attack = (t / 0.006).min(1.0);
            let w = std::f32::consts::TAU * f * t;
            let tone = w.sin() + 0.25 * (2.76 * w).sin() * (-t / (tau * 0.4)).exp();
            *s += peak * attack * (-t / tau).exp() * tone;
        }
    }
    out.iter().map(|s| (s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16).collect()
}

/// 16-bit mono PCM in a RIFF/WAVE file.
fn wav(samples: &[i16]) -> Vec<u8> {
    let data = samples.len() as u32 * 2;
    let mut b = Vec::with_capacity(44 + data as usize);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes()); // PCM
    b.extend_from_slice(&1u16.to_le_bytes()); // mono
    b.extend_from_slice(&RATE.to_le_bytes());
    b.extend_from_slice(&(RATE * 2).to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data.to_le_bytes());
    for s in samples {
        b.extend_from_slice(&s.to_le_bytes());
    }
    b
}

/// The sound's WAV bytes, made once. 'static: PlaySound reads them while it plays.
fn bytes(c: Chime) -> &'static [u8] {
    static FOCUS_WAV: OnceLock<Vec<u8>> = OnceLock::new();
    static BREAK_WAV: OnceLock<Vec<u8>> = OnceLock::new();
    match c {
        Chime::Focus => FOCUS_WAV.get_or_init(|| wav(&render(FOCUS))),
        Chime::Break => BREAK_WAV.get_or_init(|| wav(&render(BREAK))),
    }
}

/// Plays without waiting; a newer chime cuts off the one still playing.
#[cfg(windows)]
pub fn play(c: Chime) {
    use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
    let wav = bytes(c);
    // SAFETY: with SND_MEMORY the "name" is the WAV image itself, which is 'static.
    unsafe {
        PlaySoundW(wav.as_ptr() as *const u16, std::ptr::null_mut(), SND_MEMORY | SND_ASYNC | SND_NODEFAULT);
    }
}
/// Plays without waiting; a newer chime cuts off the one still playing. Linux and other Unix: the WAV is
/// written once per run to the temp folder and played by the first sound player installed (PipeWire's
/// pw-play, PulseAudio's paplay, ALSA's aplay); with none of them it stays silent.
#[cfg(unix)]
pub fn play(c: Chime) {
    use std::process::{Child, Command, Stdio};
    use std::sync::Mutex;
    static PLAYING: Mutex<Option<Child>> = Mutex::new(None);
    static FOCUS_FILE: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
    static BREAK_FILE: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
    let (cell, name) = match c {
        Chime::Focus => (&FOCUS_FILE, "focus"),
        Chime::Break => (&BREAK_FILE, "break"),
    };
    let file = cell.get_or_init(|| {
        let path = std::env::temp_dir().join(format!("daily-wisp-chime-{name}-{}.wav", std::process::id()));
        std::fs::write(&path, bytes(c)).ok().map(|()| path)
    });
    let Some(file) = file else { return };
    let mut playing = PLAYING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(mut old) = playing.take() {
        let _ = old.kill();
        let _ = old.wait();
    }
    const PLAYERS: [(&str, &[&str]); 3] = [("pw-play", &[]), ("paplay", &[]), ("aplay", &["-q"])];
    for (program, args) in PLAYERS {
        let started = Command::new(program).args(args).arg(file).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
        if let Ok(child) = started {
            *playing = Some(child);
            return;
        }
    }
}

#[cfg(not(any(windows, unix)))]
pub fn play(_c: Chime) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_files_are_well_formed_and_short() {
        for c in [Chime::Focus, Chime::Break] {
            let b = bytes(c);
            assert_eq!(&b[..4], b"RIFF");
            assert_eq!(&b[8..16], b"WAVEfmt ");
            let data = u32::from_le_bytes(b[40..44].try_into().unwrap()) as usize;
            assert_eq!(b.len(), 44 + data);
            let secs = data as f32 / 2.0 / RATE as f32;
            assert!((1.0..3.5).contains(&secs), "{secs}");
        }
    }
}
