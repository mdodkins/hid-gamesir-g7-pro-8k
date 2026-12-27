// SPDX-License-Identifier: GPL-2.0

//! Xbox mode: the controller tells its battery level when asked.

use crate::{
    battery_report::{Reading, Tracker, KEEPALIVE},
    hid, module_parameters,
    power_supply::{self, Status},
};
use kernel::{
    c_str,
    device_id::{IdArray, IdTable},
    new_mutex,
    prelude::*,
    sync::{
        atomic::{Atomic, Relaxed},
        Mutex,
    },
    time::{delay::fsleep, Delta, Msecs},
};

/// Time for the controller to answer; it usually takes less than 10 ms.
const REPLY_TIME: Delta = Delta::from_millis(250);

/// Lower limit for the `poll_interval_ms` parameter.
const MIN_POLL_INTERVAL: Msecs = 500;

const XBOX_TABLE: IdArray<hid::DeviceId, (), 2> = IdArray::new_without_index([
    (hid::DeviceId::usb(0x3537, 0x0927), ()), // USB-C cable
    (hid::DeviceId::usb(0x3537, 0x0928), ()), // 2.4 GHz dongle
]);
kernel::module_device_table!("hid", MODULE_XBOX_TABLE, XBOX_TABLE);

/// The battery level shown to user space.
struct Level(Atomic<i32>);

impl Level {
    fn new(reading: Option<Reading>) -> Self {
        Self(Atomic::new(Reading::pack(reading)))
    }

    fn get(&self) -> Option<Reading> {
        Reading::unpack(self.0.load(Relaxed))
    }

    /// Stores a new reading and returns the previous one.
    fn replace(&self, reading: Option<Reading>) -> Option<Reading> {
        Reading::unpack(self.0.xchg(Reading::pack(reading), Relaxed))
    }
}

impl power_supply::Battery for Level {
    const MANUFACTURER: &'static CStr = c_str!("GameSir");
    const MODEL: &'static CStr = c_str!("G7 Pro 8K");

    fn status(&self) -> Status {
        match self.get() {
            None => Status::Unknown,
            Some(Reading {
                external_power: false,
                ..
            }) => Status::Discharging,
            Some(Reading { capacity: 100, .. }) => Status::Full,
            Some(_) => Status::Charging,
        }
    }

    fn capacity(&self) -> Option<u8> {
        self.get().map(|reading| reading.capacity)
    }
}

/// What user space gets to see.
#[derive(Default)]
struct Shown {
    tracker: Tracker,
    /// Registered once the level is known, so that no made-up level is ever shown.
    battery: Option<power_supply::Registration<Level>>,
}

/// Asks for the battery level at regular intervals.
#[pin_data]
struct Poll {
    /// The latest reading since the last request.
    received: Level,
    #[pin]
    shown: Mutex<Shown>,
}

impl Poll {
    /// Asks for the battery level and gives the controller time to answer.
    fn request(&self, device: &hid::Device) -> Result {
        self.received.replace(None);
        device.send_output(&KEEPALIVE)?;
        fsleep(REPLY_TIME);
        Ok(())
    }

    /// Shows the outcome of the last request to user space.
    fn show(&self, device: &hid::Device) -> Result {
        let shown = &mut *self.shown.lock();
        let reading = shown.tracker.observe(self.received.get());
        match &shown.battery {
            Some(supply) => {
                if supply.battery().replace(reading) != reading {
                    supply.changed();
                }
            }
            None if reading.is_some() => {
                let level = Level::new(reading);
                shown.battery = Some(power_supply::Registration::new(device.as_ref(), level)?);
            }
            None => {}
        }
        Ok(())
    }
}

impl hid::Job for Poll {
    fn run(&self, device: &hid::Device) -> Option<Msecs> {
        if let Err(error) = self.request(device) {
            dev_dbg!(
                device.as_ref(),
                "requesting the battery level failed: {error:?}\n"
            );
        }
        if let Err(error) = self.show(device) {
            dev_err!(
                device.as_ref(),
                "registering the battery failed: {error:?}\n"
            );
        }
        Some((*module_parameters::poll_interval_ms.value()).max(MIN_POLL_INTERVAL))
    }
}

/// Adds the battery; the `xpad` driver takes care of everything else.
pub(crate) struct XboxMode {
    poll: hid::Task<Poll>,
}

impl hid::Driver for XboxMode {
    const IDS: &'static dyn IdTable<hid::DeviceId, ()> = &XBOX_TABLE;
    const CONNECT: hid::Connect = hid::Connect::DEFAULT;

    fn new(device: &hid::Device) -> Result<Self> {
        let poll = hid::Task::new(
            device,
            try_pin_init!(Poll {
                received: Level::new(None),
                shown <- new_mutex!(Shown::default()),
            }),
        )?;
        poll.wake();
        Ok(Self { poll })
    }

    fn raw_event(&mut self, report: &[u8]) {
        if let Some(reading) = Reading::parse(report) {
            self.poll.received.replace(Some(reading));
        }
    }
}
