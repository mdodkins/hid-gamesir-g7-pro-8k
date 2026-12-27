// SPDX-License-Identifier: GPL-2.0

//! Driver for the GameSir G7 Pro 8K.
//!
//! In Xbox mode it shows the battery level. In PS4 mode, where the controller
//! only pretends to know its level, it drives the gamepad without a battery.

mod battery_report;
mod bindings;
mod dualshock4;
mod hid;
mod input;
mod power_supply;
mod ps4_mode;
mod xbox_mode;

use kernel::{c_str, prelude::*};

#[pin_data]
struct Module {
    #[pin]
    _xbox_mode: hid::Registration<xbox_mode::XboxMode>,
    #[pin]
    _ps4_mode: hid::Registration<ps4_mode::Ps4Mode>,
}

impl kernel::InPlaceModule for Module {
    fn init(module: &'static ThisModule) -> impl PinInit<Self, Error> {
        try_pin_init!(Self {
            _xbox_mode <- hid::Registration::new(c_str!("hid_gamesir_g7_pro_8k"), module),
            _ps4_mode <- hid::Registration::new(c_str!("hid_gamesir_g7_pro_8k_ps4"), module),
        })
    }
}

module! {
    type: Module,
    name: "hid_gamesir_g7_pro_8k",
    authors: ["Matthew"],
    description: "GameSir G7 Pro 8K driver",
    license: "GPL",
    params: {
        poll_interval_ms: u32 {
            default: 30000,
            description: "Milliseconds between battery level requests (at least 500)",
        },
    },
}
