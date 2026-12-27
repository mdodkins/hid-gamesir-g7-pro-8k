// SPDX-License-Identifier: GPL-2.0

//! Safe wrapper for writing HID drivers.
//!
//! C header: [`include/linux/hid.h`](srctree/include/linux/hid.h)

use crate::bindings;
use core::{marker::PhantomData, slice};
use kernel::{
    device,
    device_id::{IdTable, RawDeviceId},
    error::{from_result, to_result},
    prelude::*,
    sync::Arc,
    time::{msecs_to_jiffies, Msecs},
    types::{Opaque, ScopeGuard},
    workqueue::{self, DelayedWork, HasWork, Work, WorkItem},
};

/// Input devices, hidraw, hiddev and force feedback: `HID_CONNECT_DEFAULT`.
const CONNECT_DEFAULT: c_uint = 1 << 0 | 1 << 2 | 1 << 3 | 1 << 5;

/// A HID driver, instantiated once per matching device.
///
/// An instance only exists while its device is open for I/O.
pub(crate) trait Driver: Send + Sync + Sized + 'static {
    /// The devices to bind to.
    const IDS: &'static dyn IdTable<DeviceId, ()>;

    /// Creates the state for a newly connected device.
    fn new() -> impl PinInit<Self, Error>;

    /// Handles an input report. Runs in atomic context.
    fn raw_event(&self, report: &[u8]);

    /// Runs right after connecting, then again after the returned delay. May sleep.
    fn poll(&self, device: &Device) -> Msecs;
}

/// Identifies a HID device to bind to.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub(crate) struct DeviceId(bindings::hid_device_id);

impl DeviceId {
    /// Matches a USB device by vendor and product ID.
    pub(crate) const fn usb(vendor: u32, product: u32) -> Self {
        Self(bindings::hid_device_id {
            bus: bindings::BUS_USB as u16,
            group: 0, // HID_GROUP_ANY
            vendor,
            product,
            driver_data: 0,
        })
    }
}

// SAFETY: `DeviceId` is a transparent wrapper around `hid_device_id`.
unsafe impl RawDeviceId for DeviceId {
    type RawType = bindings::hid_device_id;
}

/// A HID device that is open for I/O.
#[repr(transparent)]
pub(crate) struct Device(Opaque<bindings::hid_device>);

impl Device {
    /// Sends an output report, whose first byte is the report ID. May sleep.
    pub(crate) fn send_output(&self, report: &[u8]) -> Result {
        // The transport may use the buffer for DMA, so it has to be on the heap.
        let mut buffer = KVec::with_capacity(report.len(), GFP_KERNEL)?;
        buffer.extend_from_slice(report, GFP_KERNEL)?;

        // SAFETY: The device is open for I/O and the buffer has the given size.
        let ret = unsafe {
            bindings::hid_hw_output_report(self.0.get(), buffer.as_mut_ptr(), buffer.len())
        };
        if ret != -(bindings::ENOSYS as c_int) {
            return to_result(ret);
        }

        // Without an interrupt OUT endpoint, reports go through the control endpoint.
        // SAFETY: As above.
        to_result(unsafe {
            bindings::hid_hw_raw_request(
                self.0.get(),
                report[0],
                buffer.as_mut_ptr(),
                buffer.len(),
                bindings::hid_report_type_HID_OUTPUT_REPORT,
                bindings::hid_class_request_HID_REQ_SET_REPORT,
            )
        })
    }
}

impl AsRef<device::Device> for Device {
    fn as_ref(&self) -> &device::Device {
        // SAFETY: A valid `hid_device` contains a valid `device`.
        unsafe { device::Device::from_raw((&raw mut (*self.0.get()).dev).cast()) }
    }
}

/// A driver instance together with the device it is bound to.
#[pin_data]
struct Bound<T: Driver> {
    device: *mut bindings::hid_device,
    #[pin]
    work: DelayedWork<Self>,
    #[pin]
    driver: T,
}

// SAFETY: HID devices may be used from any thread, and `T` is `Send`.
unsafe impl<T: Driver> Send for Bound<T> {}
// SAFETY: HID devices may be used from any thread, and `T` is `Sync`.
unsafe impl<T: Driver> Sync for Bound<T> {}

workqueue::impl_has_delayed_work! {
    impl{T: Driver} HasDelayedWork<Self> for Bound<T> { self.work }
}

impl<T: Driver> WorkItem for Bound<T> {
    type Pointer = Arc<Self>;

    fn run(this: Arc<Self>) {
        // SAFETY: `remove` waits for this function before it closes the device.
        let device = unsafe { &*this.device.cast::<Device>() };
        let delay = this.driver.poll(device);
        this.schedule(delay);
    }
}

impl<T: Driver> Bound<T> {
    fn new(device: *mut bindings::hid_device) -> impl PinInit<Self, Error> {
        try_pin_init!(Self {
            device,
            work <- kernel::new_delayed_work!("Bound::work"),
            driver <- T::new(),
        })
    }

    fn schedule(self: Arc<Self>, delay: Msecs) {
        // This only fails once `cancel` was called, when polling has to end anyway.
        let _ = workqueue::system_freezable_power_efficient()
            .enqueue_delayed(self, msecs_to_jiffies(delay));
    }

    /// Stops polling for good, waiting for `poll` to return if it is running.
    fn cancel(self: &Arc<Self>) {
        let this = Arc::as_ptr(self);
        // SAFETY: `this` is valid, and its work item is part of a `delayed_work`.
        let was_pending = unsafe {
            let work = Work::raw_get(<Self as HasWork<Self>>::raw_get_work(this.cast_mut()));
            bindings::disable_delayed_work_sync(kernel::container_of!(
                work,
                bindings::delayed_work,
                work
            ))
        };
        if was_pending {
            // SAFETY: The queue owned a reference, which `run` will now never reclaim.
            drop(unsafe { Arc::from_raw(this) });
        }
    }
}

/// Keeps a [`Driver`] registered with the HID core.
#[pin_data(PinnedDrop)]
pub(crate) struct Registration<T: Driver> {
    #[pin]
    driver: Opaque<bindings::hid_driver>,
    _driver: PhantomData<T>,
}

// SAFETY: A registration has no accessible state, and may be dropped by any thread.
unsafe impl<T: Driver> Send for Registration<T> {}
// SAFETY: As above.
unsafe impl<T: Driver> Sync for Registration<T> {}

impl<T: Driver> Registration<T> {
    /// Registers the driver.
    pub(crate) fn new(
        name: &'static CStr,
        module: &'static ThisModule,
    ) -> impl PinInit<Self, Error> {
        try_pin_init!(Self {
            driver <- Opaque::try_ffi_init(|slot: *mut bindings::hid_driver| {
                // SAFETY: `slot` is valid for writes, and all-zeroes is a valid `hid_driver`.
                // It stays pinned until `drop` unregisters it.
                to_result(unsafe {
                    slot.write_bytes(0, 1);
                    (*slot).name = name.as_char_ptr();
                    (*slot).id_table = T::IDS.as_ptr();
                    (*slot).probe = Some(Self::probe);
                    (*slot).remove = Some(Self::remove);
                    (*slot).raw_event = Some(Self::raw_event);
                    bindings::__hid_register_driver(slot, module.as_ptr(), name.as_char_ptr())
                })
            }),
            _driver: PhantomData,
        })
    }

    extern "C" fn probe(
        device: *mut bindings::hid_device,
        _id: *const bindings::hid_device_id,
    ) -> c_int {
        from_result(|| {
            // SAFETY: The HID core passes a valid device, here and in every call below.
            to_result(unsafe { bindings::hid_open_report(device) })?;
            // SAFETY: The report descriptor was parsed.
            to_result(unsafe { bindings::hid_hw_start(device, CONNECT_DEFAULT) })?;
            // SAFETY: The device was started.
            let stop = ScopeGuard::new(|| unsafe { bindings::hid_hw_stop(device) });
            // SAFETY: The device was started.
            to_result(unsafe { bindings::hid_hw_open(device) })?;
            // SAFETY: The device was opened.
            let close = ScopeGuard::new(|| unsafe { bindings::hid_hw_close(device) });

            let bound = Arc::pin_init(Bound::<T>::new(device), GFP_KERNEL)?;
            bound.clone().schedule(0);
            // SAFETY: The driver data belongs to us while bound; `remove` takes it back.
            unsafe { (*device).dev.driver_data = bound.into_raw().cast_mut().cast() };

            close.dismiss();
            stop.dismiss();
            Ok(0)
        })
    }

    extern "C" fn remove(device: *mut bindings::hid_device) {
        // SAFETY: `probe` succeeded and stored this pointer. The HID core runs
        // neither `raw_event` during this function, nor anything after it.
        let bound = unsafe { Arc::from_raw((*device).dev.driver_data.cast::<Bound<T>>()) };
        bound.cancel();
        drop(bound);
        // SAFETY: `probe` opened and started the device, and nothing uses it any more.
        unsafe {
            bindings::hid_hw_close(device);
            bindings::hid_hw_stop(device);
        }
    }

    extern "C" fn raw_event(
        device: *mut bindings::hid_device,
        _report: *mut bindings::hid_report,
        data: *mut u8,
        size: c_int,
    ) -> c_int {
        // SAFETY: The HID core only calls this between `probe` and `remove`.
        let bound = unsafe { &*(*device).dev.driver_data.cast::<Bound<T>>() };
        // SAFETY: The HID core passes a buffer of the given, non-negative size.
        bound
            .driver
            .raw_event(unsafe { slice::from_raw_parts(data, size as usize) });
        0
    }
}

#[pinned_drop]
impl<T: Driver> PinnedDrop for Registration<T> {
    fn drop(self: Pin<&mut Self>) {
        // SAFETY: `new` registered the driver.
        unsafe { bindings::hid_unregister_driver(self.driver.get()) };
    }
}
