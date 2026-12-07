//! loader.conf's `beep`, as systemd-boot beeps: the PC speaker, by the timer's and the speaker's ports as there
//! (/dev/port). On other machines than a PC, and where the kernel is locked down, nothing.
use std::fs::{File, OpenOptions};
use std::os::unix::fs::FileExt;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::{self, sleep};
use std::time::Duration;

/// systemd-boot's pitch, in Hz, and how long a beep and the silence after it are.
const PITCH: u32 = 500;
const BEEP: Duration = Duration::from_millis(100);
const WAIT: Duration = Duration::from_millis(400);

const PIT_FREQUENCY: u32 = 0x1234dd;
const TIMER_CONTROL: u64 = 0x43;
const TIMER_2: u64 = 0x42;
const SPEAKER: u64 = 0x61;
const SPEAKER_ON: u8 = 0x03;

static ON: AtomicBool = AtomicBool::new(false);
/// The beeps asked for last: the ones before stop.
static TURN: AtomicU64 = AtomicU64::new(0);
static ONE: Mutex<()> = Mutex::new(());

/// Whether the menu beeps.
pub fn beeps(on: bool) {
    ON.store(on && cfg!(any(target_arch = "x86", target_arch = "x86_64")), Ordering::Relaxed);
}

fn ports() -> Option<File> {
    OpenOptions::new().read(true).write(true).open("/dev/port").ok()
}

/// What timer 2 counts down from for the pitch, low byte first.
fn divisor() -> [u8; 2] {
    ((PIT_FREQUENCY / PITCH) as u16).to_le_bytes()
}

fn speaker(ports: &File, on: bool) {
    let mut now = [0u8];
    if ports.read_exact_at(&mut now, SPEAKER).is_ok() {
        let _ = ports.write_all_at(&[if on { now[0] | SPEAKER_ON } else { now[0] & !SPEAKER_ON }], SPEAKER);
    }
}

/// `count` beeps, for the menu's entry of that place from 1, as systemd-boot tells its entries apart; the menu
/// goes on meanwhile.
pub(crate) fn beep(count: usize) {
    if !ON.load(Ordering::Relaxed) {
        return;
    }
    let turn = TURN.fetch_add(1, Ordering::Relaxed) + 1;
    thread::spawn(move || {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(ports) = ports() else { return };
        // Square waves from timer 2, at the pitch.
        let _ = ports.write_all_at(&[0xb6], TIMER_CONTROL);
        divisor().iter().for_each(|b| drop(ports.write_all_at(&[*b], TIMER_2)));
        for n in 0..count {
            if TURN.load(Ordering::Relaxed) != turn {
                break;
            }
            speaker(&ports, true);
            sleep(BEEP);
            speaker(&ports, false);
            // The silence, unless other beeps are asked for meanwhile.
            let mut waited = Duration::ZERO;
            while n + 1 < count && waited < WAIT && TURN.load(Ordering::Relaxed) == turn {
                sleep(BEEP / 5);
                waited += BEEP / 5;
            }
        }
    });
}

/// No more beeps of the ones asked for, and none left on for what boots.
pub(crate) fn stop() {
    if ON.load(Ordering::Relaxed) {
        TURN.fetch_add(1, Ordering::Relaxed);
        if let Some(ports) = ports() {
            speaker(&ports, false);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_pitch_is_systemd_boots() {
        // 1193181 Hz / 500 Hz.
        assert_eq!(super::divisor(), [0x52, 0x09]);
    }
}
