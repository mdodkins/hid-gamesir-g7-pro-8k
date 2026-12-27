// SPDX-License-Identifier: GPL-2.0

//! PS4 mode: the controller imitates a DualShock 4, but always claims that its
//! battery is almost empty.
//!
//! Takes the place of the PlayStation driver, and looks the same to games. It just
//! has no battery, touchpad or light, and turns the touches that the flat buttons
//! underneath imitate into buttons.

use crate::{
    bindings::*,
    dualshock4::{
        self, Calibration, Clock, State, ACCEL_RANGE, ACCEL_RESOLUTION, GYRO_RANGE, GYRO_RESOLUTION,
    },
    hid,
    input::{self, Axis, Capabilities},
};
use kernel::{
    device_id::{IdArray, IdTable},
    prelude::*,
    str::CString,
    sync::atomic::{Atomic, Relaxed},
    time::Msecs,
};

const PS4_TABLE: IdArray<hid::DeviceId, (), 1> =
    IdArray::new_without_index([(hid::DeviceId::usb(0x054c, 0x09cc), ())]);
kernel::module_device_table!("hid", MODULE_PS4_TABLE, PS4_TABLE);

/// Tells the controller from a real DualShock 4, which has the same USB ID.
const MANUFACTURER: &[u8] = b"Guangzhou Chicken Run";

/// In the order of [`State::buttons`], followed by [`State::grips`].
const BUTTONS: [u32; 15] = [
    BTN_WEST, BTN_SOUTH, BTN_EAST, BTN_NORTH, BTN_TL, BTN_TR, BTN_TL2, BTN_TR2, BTN_SELECT,
    BTN_START, BTN_THUMBL, BTN_THUMBR, BTN_MODE, BTN_GRIPL, BTN_GRIPR,
];
const STICKS: [u32; 4] = [ABS_X, ABS_Y, ABS_RX, ABS_RY];
const TRIGGERS: [u32; 2] = [ABS_Z, ABS_RZ];
const HAT: [u32; 2] = [ABS_HAT0X, ABS_HAT0Y];
const ACCEL: [u32; 3] = [ABS_X, ABS_Y, ABS_Z];
const GYRO: [u32; 3] = [ABS_RX, ABS_RY, ABS_RZ];

const fn axis(code: u32, minimum: i32, initial: i32, maximum: i32) -> Axis {
    Axis {
        code,
        minimum,
        maximum,
        initial,
        fuzz: 0,
        resolution: 0,
    }
}

const fn sensor(code: u32, range: i32, resolution: i32) -> Axis {
    Axis {
        code,
        minimum: -range,
        maximum: range,
        initial: 0,
        fuzz: 16,
        resolution,
    }
}

/// Forwards motor speeds to the controller.
struct Motors(Atomic<u32>);

impl input::Rumble for hid::Waker<Motors> {
    fn rumble(&self, strong: u16, weak: u16) {
        let speeds = u32::from(strong) << 16 | u32::from(weak);
        self.0.store(speeds, Relaxed);
        self.wake();
    }
}

impl hid::Job for Motors {
    fn run(&self, device: &hid::Device) -> Option<Msecs> {
        let [strong, _, weak, _] = self.0.load(Relaxed).to_be_bytes();
        if let Err(error) = device.send_output(&dualshock4::rumble(strong, weak)) {
            dev_dbg!(device.as_ref(), "setting motor speeds failed: {error:?}\n");
        }
        None
    }
}

pub(crate) struct Ps4Mode {
    gamepad: input::Device<hid::Waker<Motors>>,
    motion: input::Device,
    calibration: Calibration,
    clock: Clock,
    _motors: hid::Task<Motors>,
}

/// Reads the calibration data, or does without if the controller does not answer.
fn read_calibration(device: &hid::Device) -> Calibration {
    let report = (0..3).find_map(|_| {
        device
            .feature_report(Calibration::REPORT, Calibration::REPORT_SIZE)
            .ok()
    });
    if report.is_none() {
        dev_warn!(device.as_ref(), "motion sensors are not calibrated\n");
    }
    Calibration::parse(report.as_deref().unwrap_or_default())
}

impl hid::Driver for Ps4Mode {
    const IDS: &'static dyn IdTable<hid::DeviceId, ()> = &PS4_TABLE;
    const CONNECT: hid::Connect = hid::Connect::HIDRAW;

    fn accepts(device: &hid::Device) -> bool {
        device.name().to_bytes().starts_with(MANUFACTURER)
    }

    fn new(device: &hid::Device) -> Result<Self> {
        let calibration = read_calibration(device);
        let motors = hid::Task::new(device, Ok(Motors(Atomic::new(0))))?;

        let [x, y, rx, ry] = STICKS.map(|code| axis(code, 0, 128, 255));
        let [z, rz] = TRIGGERS.map(|code| axis(code, 0, 0, 255));
        let [hat_x, hat_y] = HAT.map(|code| axis(code, -1, 0, 1));
        let gamepad = input::Device::new(
            device,
            CString::try_from_fmt(fmt!("{}", device.name()))?,
            &Capabilities {
                keys: &BUTTONS,
                axes: &[x, y, rx, ry, z, rz, hat_x, hat_y],
                motion: false,
            },
            Some(motors.waker()),
        )?;

        let [x, y, z] = ACCEL.map(|code| sensor(code, ACCEL_RANGE, ACCEL_RESOLUTION));
        let [rx, ry, rz] = GYRO.map(|code| sensor(code, GYRO_RANGE, GYRO_RESOLUTION));
        let motion = input::Device::new(
            device,
            CString::try_from_fmt(fmt!("{} Motion Sensors", device.name()))?,
            &Capabilities {
                keys: &[],
                axes: &[x, y, z, rx, ry, rz],
                motion: true,
            },
            None,
        )?;

        Ok(Self {
            gamepad,
            motion,
            calibration,
            clock: Clock::default(),
            _motors: motors,
        })
    }

    fn raw_event(&mut self, report: &[u8]) {
        let Some(state) = State::parse(report) else {
            return;
        };
        self.gamepad.report(|frame| {
            for (code, value) in Iterator::chain(STICKS.into_iter(), TRIGGERS).zip(state.axes) {
                frame.axis(code, value.into());
            }
            for (code, value) in HAT.into_iter().zip(state.hat) {
                frame.axis(code, value.into());
            }
            let buttons = (0..13).map(|bit| state.buttons & 1 << bit != 0);
            let pressed = Iterator::chain(buttons, state.grips);
            for (code, pressed) in BUTTONS.into_iter().zip(pressed) {
                frame.key(code, pressed);
            }
        });
        let microseconds = self.clock.advance(state.timestamp);
        self.motion.report(|frame| {
            for (code, value) in GYRO.into_iter().zip(self.calibration.gyro(state.gyro)) {
                frame.axis(code, value);
            }
            for (code, value) in ACCEL.into_iter().zip(self.calibration.accel(state.accel)) {
                frame.axis(code, value);
            }
            frame.timestamp(microseconds);
        });
    }
}
