// SPDX-License-Identifier: GPL-2.0

//! What sysfs tells about the controller.

use std::{
    fs,
    path::{Path, PathBuf},
};

pub fn read(path: PathBuf) -> String {
    fs::read_to_string(path)
        .unwrap_or_default()
        .trim()
        .to_owned()
}

pub fn entries(path: impl AsRef<Path>) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
}

/// The battery level our driver shows in Xbox mode.
pub fn battery() -> Option<String> {
    let supply = entries("/sys/class/power_supply")
        .find(|path| read(path.join("model_name")) == "G7 Pro 8K")?;
    let [capacity, status] = ["capacity", "status"].map(|name| read(supply.join(name)));
    Some(format!("{capacity}% ({})", status.to_lowercase()))
}
