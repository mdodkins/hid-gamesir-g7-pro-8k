// SPDX-License-Identifier: GPL-2.0

//! Battery part of the GameSir G7 Pro 8K vendor protocol (Xbox mode).
//!
//! The controller streams state reports for only two seconds after each
//! keepalive, so the level has to be requested periodically.
//!
//! This file is independent of the kernel: `make unit` tests it in userspace.

/// Size of every vendor report, including the report ID.
pub(crate) const REPORT_SIZE: usize = 64;

/// Asks the controller to stream state reports for two seconds.
pub(crate) const KEEPALIVE: [u8; REPORT_SIZE] = {
    let mut report = [0; REPORT_SIZE];
    report[0] = 0x0f;
    report[1] = 0xf2;
    report
};

/// Report ID of the state report.
const STATE_REPORT: u8 = 0x12;

/// Consecutive unanswered requests after which the level counts as unknown.
const MAX_MISSES: u8 = 3;

/// A battery reading sent by the controller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Reading {
    /// Charge in percent, 0 to 100.
    pub(crate) capacity: u8,
    /// Whether the controller is on its cable or dock.
    pub(crate) external_power: bool,
}

impl Reading {
    /// Decodes a report, or returns `None` if it holds no valid battery level.
    pub(crate) fn parse(report: &[u8]) -> Option<Self> {
        let (&STATE_REPORT, &capacity @ 0..=100) = (report.first()?, report.get(36)?) else {
            return None;
        };
        Some(Self {
            capacity,
            // Which of the two flags is used depends on the edition.
            external_power: report[30] & 0x10 != 0 || report[35] & 0x01 != 0,
        })
    }

    /// Packs an optional reading into an integer, so it can be stored atomically.
    pub(crate) fn pack(reading: Option<Self>) -> i32 {
        reading.map_or(-1, |r| {
            i32::from(r.capacity) | i32::from(r.external_power) << 8
        })
    }

    /// Reverses [`Reading::pack`].
    pub(crate) fn unpack(packed: i32) -> Option<Self> {
        (packed >= 0).then_some(Self {
            capacity: packed as u8,
            external_power: packed & 0x100 != 0,
        })
    }
}

/// Decides which reading to show when the controller misses some requests.
#[derive(Default)]
pub(crate) struct Tracker {
    shown: Option<Reading>,
    misses: u8,
}

impl Tracker {
    /// Records the outcome of one request and returns the reading to show.
    pub(crate) fn observe(&mut self, reading: Option<Reading>) -> Option<Reading> {
        if reading.is_some() {
            self.misses = 0;
            self.shown = reading;
        } else {
            self.misses = self.misses.saturating_add(1);
            if self.misses >= MAX_MISSES {
                self.shown = None;
            }
        }
        self.shown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Captured on 2026-12-27 from 3537:0927: on the USB-C cable at 100%.
    const WIRED: [u8; REPORT_SIZE] = [
        0x12, 0x80, 0x80, 0x80, 0x80, 0x0f, 0x00, 0x00, 0x00, 0x00, 0x70, 0x97, 0x00, 0x02, 0x00,
        0x00, 0x00, 0xfe, 0xff, 0x26, 0x01, 0xd1, 0x1f, 0x25, 0xfe, 0x00, 0xfd, 0xcc, 0xb4, 0xb5,
        0x1b, 0x00, 0x00, 0x00, 0x00, 0x00, 0x64, 0x01, 0xff, 0x00, 0x00, 0xff, 0x00, 0x00, 0xff,
        0x00, 0x00, 0xff, 0x00, 0x00, 0xff, 0x00, 0x00, 0x00, 0x7f, 0x82, 0x7e, 0x80, 0x0f, 0x00,
        0x00, 0x00, 0x00, 0x00,
    ];

    /// Captured on 2026-12-27 from 3537:0928: wireless, on battery at 100%.
    const WIRELESS: [u8; REPORT_SIZE] = [
        0x12, 0x80, 0x80, 0x80, 0x80, 0x0f, 0x00, 0x00, 0x00, 0x00, 0x2c, 0xe1, 0x00, 0x02, 0x00,
        0x00, 0x00, 0x01, 0x00, 0xa4, 0x00, 0xcf, 0x1f, 0x20, 0xfe, 0x00, 0x43, 0xe6, 0xd1, 0x21,
        0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x64, 0x01, 0xff, 0x00, 0x00, 0xff, 0x00, 0x00, 0xff,
        0x00, 0x00, 0xff, 0x00, 0x00, 0xff, 0x00, 0x00, 0x00, 0x7f, 0x82, 0x80, 0x80, 0x0f, 0x00,
        0x00, 0x00, 0x00, 0x00,
    ];

    fn reading(capacity: u8, external_power: bool) -> Reading {
        Reading {
            capacity,
            external_power,
        }
    }

    fn wireless_with(index: usize, value: u8) -> [u8; REPORT_SIZE] {
        let mut report = WIRELESS;
        report[index] = value;
        report
    }

    #[test]
    fn parses_captured_reports() {
        assert_eq!(Reading::parse(&WIRED), Some(reading(100, true)));
        assert_eq!(Reading::parse(&WIRELESS), Some(reading(100, false)));
    }

    #[test]
    fn parses_every_valid_level() {
        for level in 0..=100 {
            let report = wireless_with(36, level);
            assert_eq!(Reading::parse(&report), Some(reading(level, false)));
        }
    }

    /// Other editions of the 8K signal external power in byte 35.
    #[test]
    fn accepts_the_alternative_power_flag() {
        let report = wireless_with(35, 1);
        assert_eq!(Reading::parse(&report), Some(reading(100, true)));
    }

    /// Showing a wrong level is the very problem this driver exists to fix.
    #[test]
    fn never_guesses_from_a_bad_report() {
        assert_eq!(Reading::parse(&wireless_with(0, 0x10)), None);
        assert_eq!(Reading::parse(&wireless_with(36, 101)), None);
        assert_eq!(Reading::parse(&wireless_with(36, 0xff)), None);
        assert_eq!(Reading::parse(&[]), None);
        assert_eq!(Reading::parse(&WIRELESS[..36]), None);
        assert!(Reading::parse(&WIRELESS[..37]).is_some());
    }

    #[test]
    fn keepalive_matches_the_captured_command() {
        assert_eq!(KEEPALIVE[..2], [0x0f, 0xf2]);
        assert!(KEEPALIVE[2..].iter().all(|&byte| byte == 0));
    }

    #[test]
    fn packing_round_trips() {
        assert_eq!(Reading::unpack(Reading::pack(None)), None);
        for level in 0..=100 {
            for power in [false, true] {
                let original = Some(reading(level, power));
                assert_eq!(Reading::unpack(Reading::pack(original)), original);
            }
        }
    }

    #[test]
    fn tracker_shows_nothing_before_the_first_reading() {
        assert_eq!(Tracker::default().observe(None), None);
    }

    #[test]
    fn tracker_rides_out_two_missed_requests_but_not_three() {
        let mut tracker = Tracker::default();
        let level = Some(reading(73, false));
        assert_eq!(tracker.observe(level), level);
        assert_eq!(tracker.observe(None), level);
        assert_eq!(tracker.observe(None), level);
        assert_eq!(tracker.observe(None), None);
        assert_eq!(tracker.observe(None), None);
    }

    #[test]
    fn tracker_recovers_and_starts_counting_again() {
        let mut tracker = Tracker::default();
        let old = Some(reading(73, false));
        let new = Some(reading(72, false));
        for _ in 0..3 {
            tracker.observe(old);
            tracker.observe(None);
        }
        assert_eq!(tracker.observe(None), old);
        assert_eq!(tracker.observe(new), new);
        assert_eq!(tracker.observe(None), new);
    }
}
