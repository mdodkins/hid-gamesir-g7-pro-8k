// SPDX-License-Identifier: GPL-2.0

//! Battery driver for the GameSir G7 Pro 8K in Xbox mode.
//!
//! The controller has two interfaces: `xpad` drives the gamepad, and this
//! driver gets the battery level from the vendor-specific HID interface.

mod bindings;
mod hid;
mod power_supply;
mod protocol;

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
use power_supply::Status;
use protocol::{Reading, Tracker, KEEPALIVE};

/// Time for the controller to answer; it usually takes less than 10 ms.
const REPLY_TIME: Delta = Delta::from_millis(250);

/// Lower limit for the `poll_interval_ms` parameter.
const MIN_POLL_INTERVAL: Msecs = 500;

const HID_TABLE: IdArray<hid::DeviceId, (), 2> = IdArray::new_without_index([
    (hid::DeviceId::usb(0x3537, 0x0927), ()), // USB-C cable
    (hid::DeviceId::usb(0x3537, 0x0928), ()), // 2.4 GHz dongle
]);
kernel::module_device_table!("hid", MODULE_HID_TABLE, HID_TABLE);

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

#[pin_data]
struct G7Pro8k {
    /// The latest reading since the last request.
    received: Level,
    #[pin]
    shown: Mutex<Shown>,
}

impl G7Pro8k {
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

impl hid::Driver for G7Pro8k {
    const IDS: &'static dyn IdTable<hid::DeviceId, ()> = &HID_TABLE;

    fn new() -> impl PinInit<Self, Error> {
        try_pin_init!(Self {
            received: Level::new(None),
            shown <- new_mutex!(Shown::default()),
        })
    }

    fn raw_event(&self, report: &[u8]) {
        if let Some(reading) = Reading::parse(report) {
            self.received.replace(Some(reading));
        }
    }

    fn poll(&self, device: &hid::Device) -> Msecs {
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
        (*module_parameters::poll_interval_ms.value()).max(MIN_POLL_INTERVAL)
    }
}

#[pin_data]
struct Module {
    #[pin]
    _driver: hid::Registration<G7Pro8k>,
}

impl kernel::InPlaceModule for Module {
    fn init(module: &'static ThisModule) -> impl PinInit<Self, Error> {
        try_pin_init!(Self {
            _driver <- hid::Registration::new(<Self as kernel::ModuleMetadata>::NAME, module),
        })
    }
}

module! {
    type: Module,
    name: "hid_gamesir_g7_pro_8k",
    authors: ["Matthew"],
    description: "GameSir G7 Pro 8K battery driver",
    license: "GPL",
    params: {
        poll_interval_ms: u32 {
            default: 30000,
            description: "Milliseconds between battery level requests (at least 500)",
        },
    },
}
