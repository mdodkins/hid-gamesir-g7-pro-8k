// SPDX-License-Identifier: GPL-2.0

//! Prints what is pressed on the controller, in PS4 and Xbox mode.

use std::{
    collections::HashMap,
    ffi::{c_int, c_ulong},
    fs::{self, File},
    io::{self, Read},
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

const EV_KEY: u16 = 1;
const EV_ABS: u16 = 3;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Ps4,
    Xbox,
}

/// Turns input events into messages.
struct Decoder {
    mode: Mode,
    /// Minimum and maximum of each axis.
    ranges: HashMap<u16, (i32, i32)>,
    /// Position of each axis, from -1 to 1.
    positions: HashMap<u16, f32>,
    /// The last message about each stick, trigger or D-pad.
    shown: HashMap<&'static str, String>,
}

impl Decoder {
    fn new(mode: Mode, ranges: HashMap<u16, (i32, i32)>) -> Self {
        Self {
            mode,
            ranges,
            positions: HashMap::new(),
            shown: HashMap::new(),
        }
    }

    fn decode(&mut self, kind: u16, code: u16, value: i32) -> Option<String> {
        match kind {
            EV_KEY => self.key(code, value),
            EV_ABS => self.axis(code, value),
            _ => None,
        }
    }

    fn key(&self, code: u16, value: i32) -> Option<String> {
        let name = match (code, self.mode) {
            (0x130, _) => "A (cross)",
            (0x131, _) => "B (circle)",
            // The two kernel drivers disagree about these.
            (0x134, Mode::Ps4) | (0x133, Mode::Xbox) => "X (square)",
            (0x133, Mode::Ps4) | (0x134, Mode::Xbox) => "Y (triangle)",
            (0x136, _) => "LB",
            (0x137, _) => "RB",
            (0x138 | 0x139, _) => return None, // triggers are shown as axes
            (0x13a, _) => "View",
            (0x13b, _) => "Menu",
            (0x13c, _) => "Logo (home)",
            (0x13d, _) => "Left stick click",
            (0x13e, _) => "Right stick click",
            _ => return Some(format!("Unknown button {code:#x}: {value}")),
        };
        Some(message(name, value != 0))
    }

    fn axis(&mut self, code: u16, value: i32) -> Option<String> {
        let &(minimum, maximum) = self.ranges.get(&code)?;
        let range = (maximum - minimum).max(1) as f32;
        let position = (value - minimum) as f32 / range * 2.0 - 1.0;
        self.positions.insert(code, position);

        let (name, x, y) = match code {
            0 | 1 => ("Left stick", 0, 1),
            3 | 4 => ("Right stick", 3, 4),
            16 | 17 => ("D-pad", 16, 17),
            2 => return self.change("LT", message("LT", position > 0.0)),
            5 => return self.change("RT", message("RT", position > 0.0)),
            _ => return None,
        };
        let side = |axis, low, high| match self.positions.get(&axis) {
            Some(..-0.5) => low,
            Some(0.5..) => high,
            _ => "",
        };
        let direction = match (side(y, "up", "down"), side(x, "left", "right")) {
            ("", "") => "centred".to_owned(),
            (vertical, "") => vertical.to_owned(),
            ("", horizontal) => horizontal.to_owned(),
            (vertical, horizontal) => format!("{vertical}-{horizontal}"),
        };
        self.change(name, format!("{name} {direction}"))
    }

    /// Returns the message if it differs from the last one. Resting is not news at first.
    fn change(&mut self, name: &'static str, message: String) -> Option<String> {
        let last = self.shown.insert(name, message.clone());
        let resting = message.ends_with("released") || message.ends_with("centred");
        match last {
            None => !resting,
            Some(last) => last != message,
        }
        .then_some(message)
    }
}

fn message(name: &str, pressed: bool) -> String {
    format!("{name} {}", if pressed { "pressed" } else { "released" })
}

/// Whether the left and right flat buttons underneath are pressed.
///
/// In PS4 mode each imitates a finger on one side of a touchpad.
fn flat_buttons(report: &[u8]) -> Option<[bool; 2]> {
    const MIDDLE: u16 = 1920 / 2;
    if report.len() != 64 || report[0] != 0x01 {
        return None;
    }
    let mut pressed = [false; 2];
    for point in report[35..43].chunks_exact(4) {
        if point[0] & 0x80 == 0 {
            let x = u16::from_le_bytes([point[1], point[2] & 0x0f]);
            pressed[usize::from(x >= MIDDLE)] = true;
        }
    }
    Some(pressed)
}

fn read(path: PathBuf) -> String {
    fs::read_to_string(path)
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn entries(path: impl AsRef<Path>) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
}

/// Finds the gamepad: its mode and its directory in `/sys/class/input`.
fn find() -> Option<(Mode, PathBuf)> {
    entries("/sys/class/input").find_map(|path| {
        let id = |name| read(path.join("device/id").join(name));
        let mode = match (id("vendor").as_str(), id("product").as_str()) {
            ("054c", "09cc") => Mode::Ps4,
            ("3537", "0927" | "0928") => Mode::Xbox,
            _ => return None,
        };
        let is_event = path.file_name()?.to_str()?.starts_with("event");
        // Other input devices of the controller have no A button (0x130).
        let keys = read(path.join("device/capabilities/key"));
        let word = u64::from_str_radix(keys.split(' ').rev().nth(0x130 / 64)?, 16).ok()?;
        (is_event && word >> (0x130 % 64) & 1 == 1).then_some((mode, path))
    })
}

/// The battery level our driver shows in Xbox mode.
fn battery() -> Option<String> {
    let supply = entries("/sys/class/power_supply")
        .find(|path| read(path.join("model_name")) == "G7 Pro 8K")?;
    let [capacity, status] = ["capacity", "status"].map(|name| read(supply.join(name)));
    Some(format!("{capacity}% ({})", status.to_lowercase()))
}

extern "C" {
    fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
}

fn axis_ranges(device: &File) -> HashMap<u16, (i32, i32)> {
    (0..0x12)
        .filter_map(|axis: u16| {
            let mut info = [0i32; 6];
            let request = 0x8018_4540 + c_ulong::from(axis);
            // SAFETY: EVIOCGABS writes a `struct input_absinfo`, which is six integers.
            let ret = unsafe { ioctl(device.as_raw_fd(), request, &mut info) };
            (ret == 0 && info[1] < info[2]).then_some((axis, (info[1], info[2])))
        })
        .collect()
}

/// Prints presses of the flat buttons until the controller is gone.
fn watch_flat_buttons(mut device: File) {
    let (mut report, mut last) = ([0; 64], [false; 2]);
    while let Ok(size) = device.read(&mut report) {
        let Some(pressed) = flat_buttons(&report[..size]) else {
            continue;
        };
        for (side, name) in ["Left flat button", "Right flat button"].iter().enumerate() {
            if pressed[side] != last[side] {
                println!("{}", message(name, pressed[side]));
            }
        }
        last = pressed;
    }
}

/// Prints what is pressed until the controller is gone.
fn watch(mode: Mode, path: &Path) -> io::Result<()> {
    let mut device = File::open(Path::new("/dev/input").join(path.file_name().unwrap()))?;
    match mode {
        Mode::Ps4 => println!("\nConnected in PS4 mode, which has no battery level."),
        Mode::Xbox => {
            thread::sleep(Duration::from_secs(1)); // until the level is known
            let battery = battery().unwrap_or("unknown".to_owned());
            println!("\nConnected in Xbox mode. Battery: {battery}");
        }
    }
    if mode == Mode::Ps4 {
        let hidraw = entries(path.join("device/device/hidraw")).next();
        let hidraw =
            hidraw.and_then(|path| File::open(Path::new("/dev").join(path.file_name()?)).ok());
        match hidraw {
            Some(device) => drop(thread::spawn(|| watch_flat_buttons(device))),
            None => println!("The flat buttons cannot be shown: no access to hidraw."),
        }
    }

    let mut decoder = Decoder::new(mode, axis_ranges(&device));
    let mut event = [0; 24]; // struct input_event
    while device.read_exact(&mut event).is_ok() {
        let half = |i| u16::from_ne_bytes([event[i], event[i + 1]]);
        let value = i32::from_ne_bytes([event[20], event[21], event[22], event[23]]);
        if let Some(message) = decoder.decode(half(16), half(18), value) {
            println!("{message}");
        }
    }
    println!("Disconnected.");
    Ok(())
}

fn main() {
    println!("Press anything on the controller. Ctrl+C ends the program.");
    println!("Waiting for the controller in PS4 or Xbox mode...");
    let mut failures = 0;
    loop {
        if let Some((mode, path)) = find() {
            match watch(mode, &path) {
                Ok(()) => failures = 0,
                // Access is granted a moment after the controller has appeared.
                Err(error) => {
                    failures += 1;
                    if failures == 5 {
                        println!("Cannot open the controller: {error}");
                    }
                }
            }
        }
        thread::sleep(Duration::from_millis(500));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decoder(mode: Mode) -> Decoder {
        let sticks = [0, 1, 3, 4].map(|axis| (axis, (0, 255)));
        let triggers = [2, 5].map(|axis| (axis, (0, 255)));
        let hat = [16, 17].map(|axis| (axis, (-1, 1)));
        let ranges = sticks.into_iter().chain(triggers).chain(hat).collect();
        Decoder::new(mode, ranges)
    }

    fn check(decoder: &mut Decoder, kind: u16, code: u16, value: i32, expected: Option<&str>) {
        let message = decoder.decode(kind, code, value);
        assert_eq!(message.as_deref(), expected);
    }

    #[test]
    fn names_buttons_as_printed_in_both_modes() {
        for (mode, x, y) in [(Mode::Ps4, 0x134, 0x133), (Mode::Xbox, 0x133, 0x134)] {
            let mut decoder = decoder(mode);
            check(&mut decoder, EV_KEY, x, 1, Some("X (square) pressed"));
            check(&mut decoder, EV_KEY, x, 0, Some("X (square) released"));
            check(&mut decoder, EV_KEY, y, 1, Some("Y (triangle) pressed"));
            check(&mut decoder, EV_KEY, 0x13c, 1, Some("Logo (home) pressed"));
        }
    }

    #[test]
    fn shows_triggers_once() {
        let mut decoder = decoder(Mode::Ps4);
        check(&mut decoder, EV_KEY, 0x138, 1, None);
        check(&mut decoder, EV_ABS, 2, 20, None);
        check(&mut decoder, EV_ABS, 2, 200, Some("LT pressed"));
        check(&mut decoder, EV_ABS, 2, 255, None);
        check(&mut decoder, EV_ABS, 2, 0, Some("LT released"));
    }

    #[test]
    fn shows_directions_only_when_they_change() {
        let mut decoder = decoder(Mode::Ps4);
        check(&mut decoder, EV_ABS, 0, 130, None);
        check(&mut decoder, EV_ABS, 1, 0, Some("Left stick up"));
        check(&mut decoder, EV_ABS, 1, 3, None);
        check(&mut decoder, EV_ABS, 0, 255, Some("Left stick up-right"));
        check(&mut decoder, EV_ABS, 1, 128, Some("Left stick right"));
        check(&mut decoder, EV_ABS, 0, 128, Some("Left stick centred"));
        check(&mut decoder, EV_ABS, 17, 1, Some("D-pad down"));
        check(&mut decoder, EV_ABS, 17, 0, Some("D-pad centred"));
    }

    #[test]
    fn tells_the_flat_buttons_apart() {
        // As captured; a point is four bytes.
        const LEFT: [u8; 4] = [0x16, 0x1d, 0xd1, 0x2a];
        const RIGHT: [u8; 4] = [0x17, 0x2c, 0xe6, 0x2a];
        const NONE: [u8; 4] = [0x80, 0, 0, 0];
        for (points, expected) in [
            ([NONE, NONE], [false, false]),
            ([LEFT, NONE], [true, false]),
            ([RIGHT, NONE], [false, true]),
            ([LEFT, RIGHT], [true, true]),
            ([NONE, RIGHT], [false, true]),
        ] {
            let mut report = [0; 64];
            report[0] = 0x01;
            report[35..43].copy_from_slice(&points.concat());
            assert_eq!(flat_buttons(&report), Some(expected));
        }
        assert_eq!(flat_buttons(&[0x01; 10]), None);
    }
}
