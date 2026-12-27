# hid-gamesir-g7-pro-8k

A Linux kernel driver, written in Rust, that shows the real battery level of the
GameSir G7 Pro 8K controller.

In PS4 mode the controller does not tell Linux its battery level, which then
shows up as 5%. In Xbox mode Linux shows no level at all. This driver asks for
the level in Xbox mode and shows it like that of any other battery, in
`/sys/class/power_supply` and in desktop battery indicators.

Buttons, sticks and rumble are still handled by the kernel's `xpad` driver.

## Use

Needs a kernel built with `CONFIG_RUST=y`, its build files, and the matching
`rustc` and `bindgen`. Developed on Linux 7.2.9.

    make
    sudo insmod src/hid_gamesir_g7_pro_8k.ko    # try it until the next reboot

    sudo make install                           # or install it permanently
    sudo make uninstall

Repeat `make` and `sudo make install` after a kernel update.

Hold **View + Menu** for two seconds to switch the controller to Xbox mode. The
supported USB IDs are `3537:0927` (cable) and `3537:0928` (2.4 GHz dongle).

The level is requested every 30 seconds. To change that, load the module with
`poll_interval_ms=`, for example 60000.

## Develop

    make unit    # report decoding, in user space
    make vm      # the real module with a simulated controller, in QEMU
    make test    # both
    make lint    # rustfmt and clippy

Neither kind of test needs root or touches the running kernel.

| File | Purpose |
| --- | --- |
| `src/hid_gamesir_g7_pro_8k.rs` | The driver; has no unsafe code of its own |
| `src/protocol.rs` | Decoding of reports, and its unit tests |
| `src/hid.rs`, `src/power_supply.rs` | Safe wrappers for kernel interfaces that have none yet |
| `tests/vm.rs` | End-to-end tests |

## Protocol

| Direction | Report | Meaning |
| --- | --- | --- |
| to controller | `0f f2`, padded to 64 bytes | Send state reports for two seconds |
| from controller | `12 ...`, 64 bytes | Byte 36: level in percent. Byte 30, bit 4: on external power |

PS4 mode (`054c:09cc`) has no counterpart to this. There the controller ignores
the request, sends a battery field of zero when wireless, and none of its
readable feature reports contains the level. In report `0x12` the byte `64` is
part of a Bluetooth address, not a level of 100%.

The position of the level was found by the
[Deadband](https://github.com/broroeror/deadband) project.

## Licence

GPL-2.0
