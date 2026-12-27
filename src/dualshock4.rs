// SPDX-License-Identifier: GPL-2.0

//! The reports of a DualShock 4, which the controller imitates in PS4 mode.

/// What an input report says.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct State {
    /// Left stick, right stick and triggers: X, Y, RX, RY, Z, RZ.
    pub(crate) axes: [u8; 6],
    /// Direction of the D-pad: X, Y.
    pub(crate) hat: [i8; 2],
    /// One bit per button, in the order of the report.
    pub(crate) buttons: u16,
    pub(crate) gyro: [i16; 3],
    pub(crate) accel: [i16; 3],
    pub(crate) timestamp: u16,
    /// The flat buttons underneath: left, right.
    pub(crate) grips: [bool; 2],
}

/// Directions of the D-pad, clockwise from the top.
const HAT: [[i8; 2]; 8] = [
    [0, -1],
    [1, -1],
    [1, 0],
    [1, 1],
    [0, 1],
    [-1, 1],
    [-1, 0],
    [-1, -1],
];

impl State {
    /// Reads an input report; `None` if it is of another kind.
    pub(crate) fn parse(report: &[u8]) -> Option<Self> {
        let report: &[u8; 64] = report.try_into().ok()?;
        if report[0] != 0x01 {
            return None;
        }
        let [x, y, rx, ry, buttons @ .., z, rz] = *report[1..].first_chunk::<9>()?;
        let [hat, buttons @ ..] = [
            buttons[0] & 0x0f,
            buttons[0] >> 4,
            buttons[1],
            buttons[2] & 1,
        ];
        Some(Self {
            axes: [x, y, rx, ry, z, rz],
            hat: HAT.get(usize::from(hat)).copied().unwrap_or([0, 0]),
            buttons: u16::from(buttons[0])
                | u16::from(buttons[1]) << 4
                | u16::from(buttons[2]) << 12,
            timestamp: word(report, 10) as u16,
            gyro: [13, 15, 17].map(|offset| word(report, offset)),
            accel: [19, 21, 23].map(|offset| word(report, offset)),
            grips: grips(report),
        })
    }
}

/// Each flat button imitates a finger on its side of the touchpad.
fn grips(report: &[u8; 64]) -> [bool; 2] {
    const MIDDLE: u16 = 1920 / 2;
    let touches = [35, 39].map(|offset| {
        let touching = report[offset] & 0x80 == 0;
        let x = u16::from_le_bytes([report[offset + 1], report[offset + 2] & 0x0f]);
        touching.then_some(x)
    });
    let touched = |right| touches.iter().flatten().any(|&x| (x >= MIDDLE) == right);
    [touched(false), touched(true)]
}

fn word(report: &[u8], offset: usize) -> i16 {
    i16::from_le_bytes([report[offset], report[offset + 1]])
}

/// Units per degree per second.
pub(crate) const GYRO_RESOLUTION: i32 = 1024;
pub(crate) const GYRO_RANGE: i32 = 2048 * GYRO_RESOLUTION;

/// Units per g.
pub(crate) const ACCEL_RESOLUTION: i32 = 8192;
pub(crate) const ACCEL_RANGE: i32 = 4 * ACCEL_RESOLUTION;

/// Maps raw values of one axis to standard units.
#[derive(Clone, Copy)]
struct Scale {
    bias: i32,
    numerator: i32,
    denominator: i32,
}

impl Scale {
    /// Maps the full range of raw values to `range` if the denominator is unusable.
    fn new(bias: i32, numerator: i32, denominator: i32, range: i32) -> Self {
        if denominator == 0 {
            return Self {
                bias: 0,
                numerator: range,
                denominator: i16::MAX.into(),
            };
        }
        Self {
            bias,
            numerator,
            denominator,
        }
    }

    fn apply(self, raw: i16) -> i32 {
        let raw = i64::from(i32::from(raw) - self.bias);
        (raw * i64::from(self.numerator) / i64::from(self.denominator)) as i32
    }
}

/// Converts raw motion sensor values to standard units.
pub(crate) struct Calibration {
    gyro: [Scale; 3],
    accel: [Scale; 3],
}

impl Calibration {
    /// Feature report with the calibration data.
    pub(crate) const REPORT: u8 = 0x02;
    pub(crate) const REPORT_SIZE: usize = 37;

    /// Reads the calibration report. Axes without usable data are not calibrated.
    pub(crate) fn parse(report: &[u8]) -> Self {
        let mut data = [0; Self::REPORT_SIZE];
        if report.len() == data.len() {
            data.copy_from_slice(report);
        }
        let value = |offset| i32::from(word(&data, offset));
        let speed = value(19) + value(21);
        Self {
            gyro: [0, 1, 2].map(|axis| {
                let bias = value(1 + 2 * axis);
                let (plus, minus) = (value(7 + 4 * axis), value(9 + 4 * axis));
                let range = (plus - bias).abs() + (minus - bias).abs();
                Scale::new(0, speed * GYRO_RESOLUTION, range, GYRO_RANGE)
            }),
            accel: [0, 1, 2].map(|axis| {
                let (plus, minus) = (value(23 + 4 * axis), value(25 + 4 * axis));
                let range = plus - minus;
                Scale::new(plus - range / 2, 2 * ACCEL_RESOLUTION, range, ACCEL_RANGE)
            }),
        }
    }

    /// Rotation in units of 1/[`GYRO_RESOLUTION`] degree per second.
    pub(crate) fn gyro(&self, raw: [i16; 3]) -> [i32; 3] {
        [0, 1, 2].map(|axis| self.gyro[axis].apply(raw[axis]))
    }

    /// Acceleration in units of 1/[`ACCEL_RESOLUTION`] g.
    pub(crate) fn accel(&self, raw: [i16; 3]) -> [i32; 3] {
        [0, 1, 2].map(|axis| self.accel[axis].apply(raw[axis]))
    }
}

/// Turns the timestamps of reports, in units of 16/3 microseconds, into microseconds.
#[derive(Default)]
pub(crate) struct Clock {
    timestamp: u16,
    microseconds: u32,
}

impl Clock {
    pub(crate) fn advance(&mut self, timestamp: u16) -> u32 {
        let elapsed = u32::from(timestamp.wrapping_sub(self.timestamp));
        self.timestamp = timestamp;
        self.microseconds = self.microseconds.wrapping_add((elapsed * 16 + 1) / 3);
        self.microseconds
    }
}

/// Creates the output report that sets the motor speeds.
pub(crate) fn rumble(strong: u8, weak: u8) -> [u8; 32] {
    let mut report = [0; 32];
    // Some imitations expect motor speeds and light together, so the light is
    // set as well, to the blue of the first player.
    report[..9].copy_from_slice(&[0x05, 0x03, 0, 0, weak, strong, 0, 0, 0x40]);
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Captured from the controller at rest.
    const AT_REST: [u8; 40] = [
        0x01, 0x80, 0x80, 0x80, 0x80, 0x0f, 0x00, 0x00, 0x00, 0x00, 0x95, 0x0d, 0x00, 0xfd, 0xff,
        0x00, 0x00, 0x01, 0x00, 0xb1, 0x01, 0xc5, 0x1f, 0x1e, 0xff, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0x80, 0, 0, 0, 0x80,
    ];

    /// Captured from the controller.
    const CALIBRATION: [u8; 37] = [
        0x02, 0xfd, 0xff, 0x08, 0x00, 0xf5, 0xff, 0x97, 0x22, 0x6e, 0xdd, 0xee, 0x22, 0x24, 0xdd,
        0x74, 0x24, 0x61, 0xdb, 0x1c, 0x02, 0x1c, 0x02, 0x0f, 0x1f, 0xf1, 0xe0, 0xb7, 0x20, 0x49,
        0xdf, 0x73, 0x20, 0x8e, 0xdf, 0x01, 0x00,
    ];

    fn report() -> [u8; 64] {
        let mut report = [0; 64];
        report[..AT_REST.len()].copy_from_slice(&AT_REST);
        report
    }

    #[test]
    fn reads_a_controller_at_rest() {
        let expected = State {
            axes: [0x80, 0x80, 0x80, 0x80, 0, 0],
            hat: [0, 0],
            buttons: 0,
            gyro: [-3, 0, 1],
            accel: [433, 8133, -226],
            timestamp: 0x0d95,
            grips: [false; 2],
        };
        assert_eq!(State::parse(&report()), Some(expected));
    }

    #[test]
    fn reads_axes_in_order() {
        let mut report = report();
        report[1..5].copy_from_slice(&[1, 2, 3, 4]);
        report[8..10].copy_from_slice(&[5, 6]);
        assert_eq!(State::parse(&report).unwrap().axes, [1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn reads_the_direction_pad() {
        let hat = |value| {
            let mut report = report();
            report[5] = value;
            State::parse(&report).unwrap().hat
        };
        assert_eq!(hat(0), [0, -1]);
        assert_eq!(hat(3), [1, 1]);
        assert_eq!(hat(6), [-1, 0]);
        assert_eq!(hat(8), [0, 0]);
        assert_eq!(hat(15), [0, 0]);
    }

    #[test]
    fn reads_buttons_without_direction_pad_and_counter() {
        let mut report = report();
        report[5] = 0x1f; // square
        assert_eq!(State::parse(&report).unwrap().buttons, 1);
        report[5..8].copy_from_slice(&[0x0f, 0x00, 0x01]); // home
        assert_eq!(State::parse(&report).unwrap().buttons, 1 << 12);
        report[5..8].copy_from_slice(&[0x0f, 0x00, 0xfe]); // touchpad and counter
        assert_eq!(State::parse(&report).unwrap().buttons, 0);
    }

    #[test]
    fn tells_the_flat_buttons_apart() {
        // Captured from the controller.
        const LEFT: [u8; 4] = [0x16, 0x1d, 0xd1, 0x2a];
        const RIGHT: [u8; 4] = [0x17, 0x2c, 0xe6, 0x2a];
        const NONE: [u8; 4] = [0x80, 0, 0, 0];
        for (touches, expected) in [
            ([LEFT, NONE], [true, false]),
            ([RIGHT, NONE], [false, true]),
            ([LEFT, RIGHT], [true, true]),
            ([NONE, RIGHT], [false, true]),
        ] {
            let mut report = report();
            report[35..43].copy_from_slice(&touches.concat());
            assert_eq!(State::parse(&report).unwrap().grips, expected);
        }
    }

    #[test]
    fn ignores_other_reports() {
        assert_eq!(State::parse(&[]), None);
        assert_eq!(State::parse(&report()[..63]), None);
        let mut other = report();
        other[0] = 0x12;
        assert_eq!(State::parse(&other), None);
    }

    #[test]
    fn calibrates_motion_sensors() {
        assert_eq!(CALIBRATION[0], Calibration::REPORT);
        let calibration = Calibration::parse(&CALIBRATION);
        assert_eq!(calibration.gyro([-3, 0, 1]), [-187, 0, 59]);
        assert_eq!(calibration.accel([433, 8133, -226]), [446, 7955, -223]);
    }

    #[test]
    fn copes_with_useless_calibration_data() {
        for data in [&[][..], &[0; 37]] {
            let calibration = Calibration::parse(data);
            assert_eq!(calibration.gyro([i16::MAX, 0, 0]), [2048 * 1024, 0, 0]);
            assert_eq!(calibration.accel([0, i16::MAX, 0]), [0, 4 * 8192, 0]);
        }
    }

    #[test]
    fn counts_microseconds_across_overflows() {
        let mut clock = Clock::default();
        assert_eq!(clock.advance(3), 16);
        assert_eq!(clock.advance(3), 16);
        assert_eq!(clock.advance(6), 32);
        assert_eq!(clock.advance(5), 32 + 65535 * 16 / 3);
    }

    #[test]
    fn sets_motor_speeds() {
        let mut expected = [0; 32];
        expected[..9].copy_from_slice(&[0x05, 0x03, 0, 0, 0x40, 0xc0, 0, 0, 0x40]);
        assert_eq!(rumble(0xc0, 0x40), expected);
    }
}
