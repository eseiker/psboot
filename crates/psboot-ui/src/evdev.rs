//! Linux's input events: linux/input.h and linux/input-event-codes.h.
use std::fs::File;
use std::os::fd::AsRawFd;

pub const EV_SYN: u16 = 0x00;
pub const EV_KEY: u16 = 0x01;
pub const EV_REL: u16 = 0x02;
pub const EV_ABS: u16 = 0x03;

pub const SYN_REPORT: u16 = 0;
pub const SYN_DROPPED: u16 = 3;

pub const KEY_ESC: u16 = 1;
pub const KEY_1: u16 = 2;
pub const KEY_BACKSPACE: u16 = 14;
pub const KEY_TAB: u16 = 15;
pub const KEY_Q: u16 = 16;
pub const KEY_ENTER: u16 = 28;
pub const KEY_LEFTCTRL: u16 = 29;
pub const KEY_A: u16 = 30;
pub const KEY_LEFTSHIFT: u16 = 42;
pub const KEY_BACKSLASH: u16 = 43;
pub const KEY_RIGHTSHIFT: u16 = 54;
pub const KEY_LEFTALT: u16 = 56;
pub const KEY_SPACE: u16 = 57;
pub const KEY_CAPSLOCK: u16 = 58;
pub const KEY_F1: u16 = 59;
pub const KEY_F2: u16 = 60;
pub const KEY_F10: u16 = 68;
pub const KEY_102ND: u16 = 86;
pub const KEY_KPENTER: u16 = 96;
pub const KEY_RIGHTCTRL: u16 = 97;
pub const KEY_RIGHTALT: u16 = 100;
pub const KEY_HOME: u16 = 102;
pub const KEY_UP: u16 = 103;
pub const KEY_PAGEUP: u16 = 104;
pub const KEY_LEFT: u16 = 105;
pub const KEY_RIGHT: u16 = 106;
pub const KEY_END: u16 = 107;
pub const KEY_DOWN: u16 = 108;
pub const KEY_PAGEDOWN: u16 = 109;
pub const KEY_DELETE: u16 = 111;
pub const KEY_POWER: u16 = 116;
pub const KEY_BACK: u16 = 158;

/// A mouse's buttons, BTN_LEFT to BTN_TASK.
/// The first code that is a button, after the keyboards' keys.
pub const BTN_MISC: u16 = 0x100;
pub const BTN_MOUSE: std::ops::RangeInclusive<u16> = 0x110..=0x117;
pub const BTN_LEFT: u16 = 0x110;
/// A pad's buttons and stick switches, BTN_JOYSTICK to the end of the gamepad block.
pub const BTN_PAD: std::ops::RangeInclusive<u16> = 0x120..=0x13f;
pub const BTN_JOYSTICK: u16 = 0x120;
pub const BTN_SOUTH: u16 = 0x130;
pub const BTN_EAST: u16 = 0x131;
pub const BTN_NORTH: u16 = 0x133;
pub const BTN_WEST: u16 = 0x134;
pub const BTN_TL: u16 = 0x136;
pub const BTN_TR: u16 = 0x137;
pub const BTN_TL2: u16 = 0x138;
pub const BTN_TR2: u16 = 0x139;
pub const BTN_SELECT: u16 = 0x13a;
pub const BTN_START: u16 = 0x13b;
pub const BTN_TOOL_FINGER: u16 = 0x145;
pub const BTN_TOUCH: u16 = 0x14a;
pub const BTN_DPAD_UP: u16 = 0x220;
pub const BTN_DPAD_DOWN: u16 = 0x221;
pub const BTN_DPAD_LEFT: u16 = 0x222;
pub const BTN_DPAD_RIGHT: u16 = 0x223;
pub const BTN_DPAD: std::ops::RangeInclusive<u16> = BTN_DPAD_UP..=BTN_DPAD_RIGHT;
pub const KEY_MAX: usize = 0x2ff;

pub const REL_X: u16 = 0x00;
pub const REL_Y: u16 = 0x01;

pub const ABS_X: u16 = 0x00;
pub const ABS_Y: u16 = 0x01;
pub const ABS_HAT0X: u16 = 0x10;
pub const ABS_HAT0Y: u16 = 0x11;

pub const INPUT_PROP_POINTER: u16 = 0x00;
pub const INPUT_PROP_DIRECT: u16 = 0x01;
/// A pad's motion sensors.
pub const INPUT_PROP_ACCELEROMETER: u16 = 0x06;

/// Type, code and value.
pub type Event = (u16, u16, i32);

pub const EVENT_SIZE: usize = size_of::<libc::input_event>();

/// The events in what a read of an event device brought.
pub fn events(b: &[u8]) -> impl Iterator<Item = Event> + '_ {
    b.chunks_exact(EVENT_SIZE).map(|e| {
        // The time first, whatever its size; then type, code and value.
        let e = &e[EVENT_SIZE - 8..];
        (
            u16::from_ne_bytes([e[0], e[1]]),
            u16::from_ne_bytes([e[2], e[3]]),
            i32::from_ne_bytes([e[4], e[5], e[6], e[7]]),
        )
    })
}

/// _IOC(_IOC_READ, 'E', nr, len).
fn read_ioctl(nr: u64, len: usize) -> libc::Ioctl {
    (0x8000_0000 | (len as u64) << 16 | 0x45 << 8 | nr) as libc::Ioctl
}

/// EVIOCGRAB: the device's events are ours alone, kept from the console underneath.
pub fn grab(f: &File) {
    const EVIOCGRAB: libc::Ioctl = 0x4004_4590;
    unsafe { libc::ioctl(f.as_raw_fd(), EVIOCGRAB, 1) };
}

/// EVIOCGID: bus, vendor, product, version.
pub fn id(f: &File) -> [u16; 4] {
    let mut id = [0u16; 4];
    unsafe { libc::ioctl(f.as_raw_fd(), read_ioctl(0x02, size_of_val(&id)), id.as_mut_ptr()) };
    id
}

/// EVIOCGBIT: the codes of type `ev` the device has, as a bitmap.
pub fn bits(f: &File, ev: u16) -> Vec<u8> {
    let len = match ev {
        EV_KEY => KEY_MAX / 8 + 1,
        EV_REL => 2,
        _ => 8,
    };
    let mut b = vec![0u8; len];
    unsafe { libc::ioctl(f.as_raw_fd(), read_ioctl(0x20 + u64::from(ev), len), b.as_mut_ptr()) };
    b
}

/// EVIOCGKEY: the keys that are down, as a bitmap.
pub fn down(f: &File) -> Vec<u8> {
    let mut b = vec![0u8; KEY_MAX / 8 + 1];
    unsafe { libc::ioctl(f.as_raw_fd(), read_ioctl(0x18, b.len()), b.as_mut_ptr()) };
    b
}

/// EVIOCGPROP: the device's INPUT_PROP_* as a bitmap.
pub fn props(f: &File) -> Vec<u8> {
    let mut b = vec![0u8; 4];
    unsafe { libc::ioctl(f.as_raw_fd(), read_ioctl(0x09, b.len()), b.as_mut_ptr()) };
    b
}

/// EVIOCGABS: value, minimum, maximum, fuzz, flat and resolution of an absolute axis.
pub fn abs_info(f: &File, code: u16) -> [i32; 6] {
    let mut a = [0i32; 6];
    unsafe { libc::ioctl(f.as_raw_fd(), read_ioctl(0x40 + u64::from(code), size_of_val(&a)), a.as_mut_ptr()) };
    a
}

/// Whether bit `i` of a bitmap is set.
pub fn has(b: &[u8], i: u16) -> bool {
    let i = usize::from(i);
    b.get(i / 8).is_some_and(|x| x >> (i % 8) & 1 == 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioctls() {
        // As linux/input.h makes them on x86-64 and arm64.
        assert_eq!(read_ioctl(0x02, 8) as u64, 0x8008_4502);
        assert_eq!(read_ioctl(0x18, KEY_MAX / 8 + 1) as u64, 0x8060_4518);
        assert_eq!(read_ioctl(0x20 + u64::from(EV_KEY), 96) as u64, 0x8060_4521);
        assert_eq!(read_ioctl(0x40 + u64::from(ABS_Y), 24) as u64, 0x8018_4541);
    }
}
