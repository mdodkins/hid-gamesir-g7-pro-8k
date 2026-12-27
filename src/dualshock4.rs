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
}

impl State {
    pub(crate) fn parse(_report: &[u8]) -> Option<Self> {
        None
    }
}

/// Converts raw motion sensor values to standard units.
pub(crate) struct Calibration;

impl Calibration {
    pub(crate) fn parse(_report: &[u8]) -> Self {
        Self
    }

    pub(crate) fn gyro(&self, _raw: [i16; 3]) -> [i32; 3] {
        [0; 3]
    }

    pub(crate) fn accel(&self, _raw: [i16; 3]) -> [i32; 3] {
        [0; 3]
    }
}

/// Turns the timestamps of reports into microseconds.
#[derive(Default)]
pub(crate) struct Clock;

impl Clock {
    pub(crate) fn advance(&mut self, _timestamp: u16) -> u32 {
        0
    }
}

/// Creates the output report that sets the motor speeds.
pub(crate) fn rumble(_strong: u8, _weak: u8) -> [u8; 32] {
    [0; 32]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Captured from the controller at rest.
    const AT_REST: [u8; 25] = [
        0x01, 0x80, 0x80, 0x80, 0x80, 0x0f, 0x00, 0x00, 0x00, 0x00, 0x95, 0x0d, 0x00, 0xfd, 0xff,
        0x00, 0x00, 0x01, 0x00, 0xb1, 0x01, 0xc5, 0x1f, 0x1e, 0xff,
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
    fn ignores_other_reports() {
        assert_eq!(State::parse(&[]), None);
        assert_eq!(State::parse(&report()[..63]), None);
        let mut other = report();
        other[0] = 0x12;
        assert_eq!(State::parse(&other), None);
    }

    #[test]
    fn calibrates_motion_sensors() {
        let calibration = Calibration::parse(&CALIBRATION);
        assert_eq!(calibration.gyro([-3, 0, 1]), [-93, 0, 29]);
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
