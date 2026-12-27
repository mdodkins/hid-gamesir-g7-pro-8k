// SPDX-License-Identifier: GPL-2.0

//! Battery driver for the GameSir G7 Pro 8K.

use kernel::prelude::*;

module! {
    type: Module,
    name: "hid_gamesir_g7_pro_8k",
    authors: ["Matthew"],
    description: "GameSir G7 Pro 8K battery driver",
    license: "GPL",
    params: {
        poll_interval_ms: u32 {
            default: 30000,
            description: "Milliseconds between battery level requests",
        },
    },
}

struct Module;

impl kernel::Module for Module {
    fn init(_module: &'static ThisModule) -> Result<Self> {
        Ok(Self)
    }
}
