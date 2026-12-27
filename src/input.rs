// SPDX-License-Identifier: GPL-2.0

//! Safe wrapper for creating input devices.
//!
//! C header: [`include/linux/input.h`](srctree/include/linux/input.h)

use crate::{bindings, hid};
use core::ptr::NonNull;
use kernel::{error::to_result, prelude::*, str::CString};

/// Set in the version of game controllers that follow the kernel's button layout,
/// like `HID_PLAYSTATION_VERSION_PATCH`. Games use it to pick a layout.
const STANDARD_LAYOUT: u16 = 0x8000;

/// An axis with absolute values.
pub(crate) struct Axis {
    pub(crate) code: u32,
    pub(crate) minimum: i32,
    pub(crate) maximum: i32,
    /// Value until the first report.
    pub(crate) initial: i32,
    /// Smaller changes are taken for noise.
    pub(crate) fuzz: i32,
    /// Units per degree per second, or per g.
    pub(crate) resolution: i32,
}

/// What an input device can do.
#[derive(Default)]
pub(crate) struct Capabilities<'a> {
    pub(crate) keys: &'a [u32],
    pub(crate) axes: &'a [Axis],
    /// Whether it has motion sensors, and timestamps for them.
    pub(crate) motion: bool,
}

/// Receives the motor speeds that games ask for.
pub(crate) trait Rumble: Send + Sync + 'static {
    /// Sets the speeds of both motors. Runs in atomic context.
    fn rumble(&self, strong: u16, weak: u16);
}

/// For devices without motors.
impl Rumble for () {
    fn rumble(&self, _strong: u16, _weak: u16) {}
}

/// An input device that is registered until dropped.
pub(crate) struct Device<R: Rumble = ()> {
    device: NonNull<bindings::input_dev>,
    // The C side points to these until the device is unregistered.
    _name: CString,
    _rumble: Option<KBox<R>>,
}

// SAFETY: Input devices may be used from any thread, and `R` is `Send` and `Sync`.
unsafe impl<R: Rumble> Send for Device<R> {}

impl<R: Rumble> Device<R> {
    /// Creates an input device for a HID device. May sleep.
    ///
    /// To be kept in a [`hid::Driver`], so that it is dropped before `parent` is gone.
    pub(crate) fn new(
        parent: &hid::Device,
        name: CString,
        capabilities: &Capabilities<'_>,
        rumble: Option<R>,
    ) -> Result<Self> {
        let rumble = rumble.map(|r| KBox::new(r, GFP_KERNEL)).transpose()?;
        // SAFETY: There are no requirements.
        let device = NonNull::new(unsafe { bindings::input_allocate_device() }).ok_or(ENOMEM)?;
        // SAFETY: The device is allocated and not registered yet, so nothing else uses it.
        // `parent`, `name` and `rumble` outlive the registration.
        let result = unsafe { Self::set_up(device.as_ptr(), parent, &name, capabilities, &rumble) };
        if let Err(error) = result {
            // SAFETY: The device is allocated, but not registered.
            unsafe { bindings::input_free_device(device.as_ptr()) };
            return Err(error);
        }
        Ok(Self {
            device,
            _name: name,
            _rumble: rumble,
        })
    }

    /// Fills in and registers a device.
    ///
    /// # Safety
    ///
    /// `device` must be allocated and unregistered, and all other arguments
    /// must stay in place until it is unregistered.
    unsafe fn set_up(
        device: *mut bindings::input_dev,
        parent: &hid::Device,
        name: &CStr,
        capabilities: &Capabilities<'_>,
        rumble: &Option<KBox<R>>,
    ) -> Result {
        let hid = parent.as_raw();
        // SAFETY: By the requirements of this function, `device` is ours to change.
        // `hid` is valid. All codes come from the kernel's own constants.
        unsafe {
            (*device).name = name.as_char_ptr();
            (*device).uniq = (&raw const (*hid).uniq).cast();
            (*device).id = bindings::input_id {
                bustype: (*hid).bus,
                vendor: (*hid).vendor as u16,
                product: (*hid).product as u16,
                version: (*hid).version as u16 | STANDARD_LAYOUT,
            };
            (*device).dev.parent = &raw mut (*hid).dev;

            for &key in capabilities.keys {
                bindings::input_set_capability(device, bindings::EV_KEY, key);
            }
            for axis in capabilities.axes {
                let (minimum, maximum) = (axis.minimum, axis.maximum);
                bindings::input_set_abs_params(device, axis.code, minimum, maximum, axis.fuzz, 0);
                let info = (*device).absinfo;
                if info.is_null() {
                    return Err(ENOMEM);
                }
                let info = info.add(axis.code as usize);
                (*info).value = axis.initial;
                (*info).resolution = axis.resolution;
            }
            if capabilities.motion {
                (*device).propbit[0] |= 1 << bindings::INPUT_PROP_ACCELEROMETER;
                bindings::input_set_capability(device, bindings::EV_MSC, bindings::MSC_TIMESTAMP);
            }
            if let Some(rumble) = rumble {
                (*device).dev.driver_data = core::ptr::from_ref::<R>(rumble).cast_mut().cast();
                bindings::input_set_capability(device, bindings::EV_FF, bindings::FF_RUMBLE);
                to_result(bindings::input_ff_create_memless(
                    device,
                    core::ptr::null_mut(),
                    Some(Self::play_effect),
                ))?;
            }
            to_result(bindings::input_register_device(device))
        }
    }

    /// Reports changes that belong together. Works in atomic context.
    pub(crate) fn report(&self, changes: impl FnOnce(&Frame<'_>)) {
        let frame = Frame(self.device, core::marker::PhantomData);
        changes(&frame);
        frame.event(bindings::EV_SYN, bindings::SYN_REPORT, 0);
    }

    extern "C" fn play_effect(
        device: *mut bindings::input_dev,
        _data: *mut c_void,
        effect: *mut bindings::ff_effect,
    ) -> c_int {
        // SAFETY: `set_up` stored a pointer to `R`, which is valid until the device is
        // unregistered. That stops all effects. The device only accepts effects that
        // can be turned into rumble, so `rumble` is the active member of the union.
        unsafe {
            let rumble = &*(*device).dev.driver_data.cast::<R>();
            let speeds = (*effect).u.rumble.as_ref();
            rumble.rumble(speeds.strong_magnitude, speeds.weak_magnitude);
        }
        0
    }
}

impl<R: Rumble> Drop for Device<R> {
    fn drop(&mut self) {
        // SAFETY: The device is registered.
        unsafe { bindings::input_unregister_device(self.device.as_ptr()) };
    }
}

/// Changes that belong together.
pub(crate) struct Frame<'a>(
    NonNull<bindings::input_dev>,
    core::marker::PhantomData<&'a ()>,
);

impl Frame<'_> {
    pub(crate) fn key(&self, code: u32, pressed: bool) {
        self.event(bindings::EV_KEY, code, pressed.into());
    }

    pub(crate) fn axis(&self, code: u32, value: i32) {
        self.event(bindings::EV_ABS, code, value);
    }

    /// The time of the motion sensor values in microseconds.
    pub(crate) fn timestamp(&self, microseconds: u32) {
        let value = microseconds as i32;
        self.event(bindings::EV_MSC, bindings::MSC_TIMESTAMP, value);
    }

    fn event(&self, kind: u32, code: u32, value: i32) {
        // SAFETY: The device is registered. Unknown codes are ignored.
        unsafe { bindings::input_event(self.0.as_ptr(), kind, code, value) };
    }
}
