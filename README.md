# hid-gamesir-g7-pro-8k

A Linux kernel driver, written in Rust, for the GameSir G7 Pro 8K controller. It
puts an end to the false "5% battery" warnings.

| Mode | USB ID | What this driver does |
| --- | --- | --- |
| Xbox | `3537:0927` (cable), `3537:0928` (dongle) | Shows the real battery level. The kernel's `xpad` driver handles the rest. |
| PS4 | `054c:09cc` | Handles buttons, sticks, motion sensors and rumble, and shows no battery. |

In PS4 mode the controller always claims to be almost empty, and gives no way to
find out the real level. The driver takes the place of the kernel's PlayStation
driver there and looks the same to games, but leaves out the battery, the
touchpad and the light. Real DualShock 4 controllers have the same USB ID; they
are told apart by the manufacturer's name and left to the PlayStation driver.

In PS4 mode the controller sends the two flat buttons underneath as touches on the
left and right of a touchpad. The driver turns them into the buttons `BTN_GRIPL`
and `BTN_GRIPR`. In Xbox mode they do nothing until assigned on the controller.

Hold **View + Menu** for two seconds to switch between Xbox, Switch and PS4 mode.

## Use

Needs a kernel built with `CONFIG_RUST=y`, its build files, and the matching
`rustc` and `bindgen`. Developed on Linux 7.2.9.

    make
    sudo make install
    sudo modprobe -r hid_playstation    # or restart
    sudo modprobe hid_gamesir_g7_pro_8k

From then on it loads by itself. Repeat `make` and `sudo make install` after a
kernel update. `sudo make uninstall` removes it.

In Xbox mode the level is requested every 30 seconds. To change that, set the
module parameter `poll_interval_ms`, for example to 60000.

## Test the buttons

    make buttons

shows what is pressed, in PS4 and Xbox mode, until stopped with Ctrl+C.

## Mode notifications

    make notifier

installs a small program for the current user that shows a notification when the
controller is switched to another mode. It starts at the next login.
`make uninstall-notifier` removes it.

## Develop

    make unit    # report decoding, in user space
    make vm      # the real module with a simulated controller, in QEMU
    make test    # both
    make lint    # rustfmt and clippy

Neither kind of test needs root or touches the running kernel.

| File | Purpose |
| --- | --- |
| `src/xbox_mode.rs`, `src/ps4_mode.rs` | The driver; has no unsafe code of its own |
| `src/battery_report.rs`, `src/dualshock4.rs` | Decoding of reports, and unit tests |
| `src/hid.rs`, `src/input.rs`, `src/power_supply.rs` | Safe wrappers for kernel interfaces that have none yet |
| `tests/vm.rs` | End-to-end tests; the PlayStation driver serves as reference for PS4 mode |
| `modprobe.conf` | Loads this driver before the PlayStation driver |

## Battery protocol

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
