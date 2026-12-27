// SPDX-License-Identifier: GPL-2.0

//! Safe wrapper for showing the battery of a peripheral to user space.
//!
//! C header: [`include/linux/power_supply.h`](srctree/include/linux/power_supply.h)

use crate::bindings::{
    self, power_supply, power_supply_config, power_supply_desc, power_supply_property,
    power_supply_property_POWER_SUPPLY_PROP_CAPACITY as PROP_CAPACITY,
    power_supply_property_POWER_SUPPLY_PROP_MANUFACTURER as PROP_MANUFACTURER,
    power_supply_property_POWER_SUPPLY_PROP_MODEL_NAME as PROP_MODEL_NAME,
    power_supply_property_POWER_SUPPLY_PROP_PRESENT as PROP_PRESENT,
    power_supply_property_POWER_SUPPLY_PROP_SCOPE as PROP_SCOPE,
    power_supply_property_POWER_SUPPLY_PROP_STATUS as PROP_STATUS, power_supply_propval,
};
use core::{mem::zeroed, ptr::NonNull};
use kernel::{
    device,
    error::{from_err_ptr, from_result, Error},
    prelude::*,
    str::CString,
};

/// What a battery is doing.
#[derive(Clone, Copy)]
#[repr(u32)]
pub(crate) enum Status {
    Unknown = bindings::POWER_SUPPLY_STATUS_UNKNOWN,
    Charging = bindings::POWER_SUPPLY_STATUS_CHARGING,
    Discharging = bindings::POWER_SUPPLY_STATUS_DISCHARGING,
    Full = bindings::POWER_SUPPLY_STATUS_FULL,
}

/// The battery of a peripheral.
pub(crate) trait Battery: Send + Sync + 'static {
    const MANUFACTURER: &'static CStr;
    const MODEL: &'static CStr;

    /// What the battery is doing.
    fn status(&self) -> Status;

    /// The charge in percent, if known.
    fn capacity(&self) -> Option<u8>;
}

const PROPERTIES: &[power_supply_property] = &[
    PROP_STATUS,
    PROP_PRESENT,
    PROP_CAPACITY,
    PROP_SCOPE,
    PROP_MODEL_NAME,
    PROP_MANUFACTURER,
];

/// The power supply core leaves out properties that fail with `ENODATA`.
fn no_data() -> Error {
    Error::from_errno(-(bindings::ENODATA as c_int))
}

/// Everything the C side points to; must not move while registered.
struct Inner<T> {
    desc: power_supply_desc,
    _name: CString,
    battery: T,
}

/// Shows a [`Battery`] to user space until dropped.
pub(crate) struct Registration<T: Battery> {
    supply: NonNull<power_supply>,
    inner: NonNull<Inner<T>>,
}

// SAFETY: Power supplies may be used from any thread, and `T` is `Send` and `Sync`.
unsafe impl<T: Battery> Send for Registration<T> {}

impl<T: Battery> Registration<T> {
    /// Registers a battery that belongs to the given device.
    pub(crate) fn new(parent: &device::Device, battery: T) -> Result<Self> {
        let name = CString::try_from_fmt(fmt!("hid-{}-battery", parent.name()))?;
        let desc = power_supply_desc {
            name: name.as_char_ptr(),
            type_: bindings::power_supply_type_POWER_SUPPLY_TYPE_BATTERY,
            properties: PROPERTIES.as_ptr(),
            num_properties: PROPERTIES.len(),
            get_property: Some(Self::get_property),
            // SAFETY: All other fields are optional, with zero meaning absent.
            ..unsafe { zeroed() }
        };
        let inner = KBox::new(
            Inner {
                desc,
                _name: name,
                battery,
            },
            GFP_KERNEL,
        )?;
        let inner = NonNull::from(KBox::leak(inner));
        let config = power_supply_config {
            drv_data: inner.as_ptr().cast(),
            // SAFETY: As above.
            ..unsafe { zeroed() }
        };

        // SAFETY: `parent` is a valid device. `inner` stays in place until after
        // the power supply is unregistered.
        let supply = from_err_ptr(unsafe {
            let parent = core::ptr::from_ref(parent).cast_mut().cast();
            bindings::power_supply_register(parent, &raw const (*inner.as_ptr()).desc, &config)
        });
        match supply {
            Ok(supply) => Ok(Self {
                // SAFETY: Successful registration returns a non-null pointer.
                supply: unsafe { NonNull::new_unchecked(supply) },
                inner,
            }),
            Err(error) => {
                // SAFETY: Leaked above, and registration failed, so nothing else uses it.
                drop(unsafe { KBox::from_raw(inner.as_ptr()) });
                Err(error)
            }
        }
    }

    /// The registered battery.
    pub(crate) fn battery(&self) -> &T {
        // SAFETY: `inner` is valid until `self` is dropped, and never borrowed mutably.
        unsafe { &(*self.inner.as_ptr()).battery }
    }

    /// Notifies user space that the battery has changed.
    pub(crate) fn changed(&self) {
        // SAFETY: The power supply is registered.
        unsafe { bindings::power_supply_changed(self.supply.as_ptr()) };
    }

    extern "C" fn get_property(
        supply: *mut power_supply,
        property: power_supply_property,
        value: *mut power_supply_propval,
    ) -> c_int {
        // SAFETY: `new` set the driver data to an `Inner<T>` that outlives the power supply.
        let battery =
            unsafe { &(*bindings::power_supply_get_drvdata(supply).cast::<Inner<T>>()).battery };
        from_result(|| {
            let intval = |intval| power_supply_propval { intval };
            let strval = |s: &CStr| power_supply_propval {
                strval: s.as_char_ptr(),
            };
            let result = match property {
                PROP_STATUS => intval(battery.status() as c_int),
                PROP_PRESENT => intval(1),
                PROP_CAPACITY => intval(battery.capacity().ok_or(no_data())?.into()),
                PROP_SCOPE => intval(bindings::POWER_SUPPLY_SCOPE_DEVICE as c_int),
                PROP_MODEL_NAME => strval(T::MODEL),
                PROP_MANUFACTURER => strval(T::MANUFACTURER),
                _ => return Err(EINVAL),
            };
            // SAFETY: The caller passes a pointer that is valid for writes.
            unsafe { value.write(result) };
            Ok(0)
        })
    }
}

impl<T: Battery> Drop for Registration<T> {
    fn drop(&mut self) {
        // SAFETY: `new` registered the power supply and leaked `inner`. Unregistering
        // waits for running `get_property` calls, so nothing uses `inner` afterwards.
        unsafe {
            bindings::power_supply_unregister(self.supply.as_ptr());
            drop(KBox::from_raw(self.inner.as_ptr()));
        }
    }
}
