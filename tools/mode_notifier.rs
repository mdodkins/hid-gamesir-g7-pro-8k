// SPDX-License-Identifier: GPL-2.0

//! Shows a notification when the controller is switched to another mode.

mod controller;

use controller::{battery, entries, read};
use std::{
    ffi::{c_int, c_uint},
    fs::File,
    io::{self, Read},
    os::fd::FromRawFd,
    process::Command,
    thread,
    time::Duration,
};

/// Follows the controller from mode to mode.
#[derive(Default)]
struct Tracker {
    /// USB port at which the controller was seen. In Switch mode it does not say
    /// who made it, so this is what tells it from a real Switch controller.
    port: Option<String>,
    mode: Option<&'static str>,
}

impl Tracker {
    /// Takes the `uevent` files of all HID devices. Returns the mode if it is news.
    fn update(&mut self, devices: &[String]) -> Option<&'static str> {
        let mut current = None;
        for device in devices {
            let value = |key| {
                let values = device.lines().filter_map(|line| line.split_once('='));
                values.into_iter().find(|(k, _)| *k == key).map(|(_, v)| v)
            };
            let port = value("HID_PHYS").and_then(|path| Some(path.rsplit_once('/')?.0));
            let name = value("HID_NAME").unwrap_or_default();
            let mode = match value("HID_ID") {
                Some("0003:00003537:00000575") => None, // the dongle without the controller
                Some("0003:00003537:00000927" | "0003:00003537:00000928") => Some("Xbox"),
                Some("0003:0000054C:000009CC") if name.starts_with("Guangzhou Chicken Run") => {
                    Some("PS4")
                }
                Some("0003:0000057E:00002009") if port == self.port.as_deref() => Some("Switch"),
                _ => continue,
            };
            self.port = port.map(str::to_owned);
            current = mode;
        }
        let last = std::mem::replace(&mut self.mode, current);
        current.filter(|_| current != last)
    }
}

extern "C" {
    fn socket(domain: c_int, kind: c_int, protocol: c_int) -> c_int;
    fn bind(socket: c_int, address: *const Address, size: c_uint) -> c_int;
}

/// `struct sockaddr_nl`
#[repr(C)]
struct Address {
    family: u16,
    padding: u16,
    port: u32,
    groups: u32,
}

/// Opens a socket on which the kernel announces every change of a device.
fn device_changes() -> io::Result<File> {
    const AF_NETLINK: c_int = 16;
    const SOCK_DGRAM_CLOEXEC: c_int = 0o2000002;
    const NETLINK_KOBJECT_UEVENT: c_int = 15;
    let address = Address {
        family: AF_NETLINK as u16,
        padding: 0,
        port: 0,
        groups: 1, // messages from the kernel
    };
    // SAFETY: Creates a socket, which only the returned file owns.
    let (fd, file) = unsafe {
        let fd = socket(AF_NETLINK, SOCK_DGRAM_CLOEXEC, NETLINK_KOBJECT_UEVENT);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        (fd, File::from_raw_fd(fd))
    };
    // SAFETY: Passes a valid socket, and a valid address with its size.
    if unsafe { bind(fd, &address, size_of::<Address>() as c_uint) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(file)
}

/// Shows a notification in place of the last one, and returns its number.
fn notify(mode: &str, last: Option<&str>) -> io::Result<String> {
    let mut command = Command::new("notify-send");
    command.args(["--print-id", "--transient", "--app-name=GameSir G7 Pro 8K"]);
    command.arg("--icon=input-gamepad");
    if let Some(last) = last {
        command.arg(format!("--replace-id={last}"));
    }
    command.arg(format!("Controller: {mode} mode"));
    if mode == "Xbox" {
        // The level is known a moment after the controller has connected.
        thread::sleep(Duration::from_secs(1));
        command.args(battery().map(|battery| format!("Battery: {battery}")));
    }
    Ok(String::from_utf8_lossy(&command.output()?.stdout)
        .trim()
        .to_owned())
}

fn main() -> io::Result<()> {
    let mut changes = device_changes()?;
    let mut tracker = Tracker::default();
    let mut notification = None;
    let mut message = [0; 8192];
    loop {
        let devices: Vec<_> = entries("/sys/bus/hid/devices")
            .map(|path| read(path.join("uevent")))
            .collect();
        if let Some(mode) = tracker.update(&devices) {
            match notify(mode, notification.as_deref()) {
                Ok(id) => notification = Some(id).filter(|id| !id.is_empty()),
                Err(error) => eprintln!("notify-send: {error}"),
            }
        }
        loop {
            match changes.read(&mut message) {
                Ok(size) if !message[..size].windows(14).any(|w| w == b"SUBSYSTEM=hid\0") => {}
                // An error means that messages were lost, so better have a look.
                _ => break,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PS4: &str = "HID_ID=0003:0000054C:000009CC\n\
        HID_NAME=Guangzhou Chicken Run Network Technology Co., Ltd. Wireless Controller\n\
        HID_PHYS=usb-0000:00:14.0-3/input0";
    const REAL_DUALSHOCK4: &str = "HID_ID=0003:0000054C:000009CC\n\
        HID_NAME=Sony Interactive Entertainment Wireless Controller\n\
        HID_PHYS=usb-0000:00:14.0-3/input0";
    const XBOX: &str = "HID_ID=0003:00003537:00000928\nHID_NAME=\n\
        HID_PHYS=usb-0000:00:14.0-3/input1";
    const IDLE: &str = "HID_ID=0003:00003537:00000575\nHID_NAME=\n\
        HID_PHYS=usb-0000:00:14.0-3/input0";
    const SWITCH: &str = "HID_ID=0003:0000057E:00002009\nHID_NAME=\n\
        HID_PHYS=usb-0000:00:14.0-3/input0";
    const OTHER_SWITCH: &str = "HID_ID=0003:0000057E:00002009\nHID_NAME=\n\
        HID_PHYS=usb-0000:00:14.0-9/input0";
    const MOUSE: &str = "HID_ID=0003:000025A7:0000FA61\nHID_NAME=Compx 2.4G Receiver\n\
        HID_PHYS=usb-0000:00:14.0-9/input0";

    fn follow(steps: &[(&[&str], Option<&str>)]) {
        let mut tracker = Tracker::default();
        for (devices, expected) in steps {
            let devices: Vec<_> = devices.iter().map(|&device| device.to_owned()).collect();
            assert_eq!(tracker.update(&devices), *expected, "{devices:?}");
        }
    }

    #[test]
    fn announces_each_mode_once() {
        follow(&[
            (&[MOUSE, PS4], Some("PS4")),
            (&[PS4, MOUSE], None),
            (&[MOUSE], None),
            (&[MOUSE, XBOX], Some("Xbox")),
            (&[SWITCH, MOUSE], Some("Switch")),
            (&[PS4], Some("PS4")),
        ]);
    }

    #[test]
    fn announces_the_mode_again_after_a_break() {
        follow(&[
            (&[XBOX], Some("Xbox")),
            (&[IDLE], None),
            (&[XBOX], Some("Xbox")),
        ]);
    }

    #[test]
    fn recognises_switch_mode_after_a_break() {
        follow(&[(&[IDLE], None), (&[SWITCH], Some("Switch"))]);
    }

    #[test]
    fn ignores_other_controllers() {
        follow(&[
            (&[REAL_DUALSHOCK4], None),
            (&[SWITCH], None),
            (&[PS4], Some("PS4")),
            (&[OTHER_SWITCH], None),
        ]);
    }
}
