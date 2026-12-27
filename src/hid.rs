// SPDX-License-Identifier: GPL-2.0

//! Safe wrapper for writing HID drivers.
//!
//! C header: [`include/linux/hid.h`](srctree/include/linux/hid.h)

use crate::bindings;
use core::{marker::PhantomData, ops::Deref, slice};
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

/// What the HID core provides to user space for a device.
pub(crate) struct Connect(c_uint);

impl Connect {
    /// Input devices, hidraw, hiddev and force feedback: `HID_CONNECT_DEFAULT`.
    pub(crate) const DEFAULT: Self = Self(1 << 0 | 1 << 2 | 1 << 3 | 1 << 5);
    /// Only hidraw, for drivers that create their own input devices.
    pub(crate) const HIDRAW: Self = Self(1 << 2);
}

/// A HID driver, instantiated once per matching device.
///
/// An instance only exists while its device is open for I/O.
pub(crate) trait Driver: Send + Sized + 'static {
    /// The devices to bind to.
    const IDS: &'static dyn IdTable<DeviceId, ()>;

    /// What the HID core should provide.
    const CONNECT: Connect;

    /// Whether to bind to a device from the table. If not, other drivers get it.
    fn accepts(_device: &Device) -> bool {
        true
    }

    /// Sets up a newly connected device. May sleep.
    fn new(device: &Device) -> Result<Self>;

    /// Handles an input report. Runs in atomic context.
    fn raw_event(&mut self, report: &[u8]);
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
    pub(crate) fn as_raw(&self) -> *mut bindings::hid_device {
        self.0.get()
    }

    /// Manufacturer and product name.
    pub(crate) fn name(&self) -> &CStr {
        // SAFETY: The HID core terminates the name, and drivers do not change it.
        unsafe { CStr::from_char_ptr((&raw const (*self.0.get()).name).cast()) }
    }

    /// Requests a feature report, which includes the report ID. May sleep.
    pub(crate) fn feature_report(&self, id: u8, size: usize) -> Result<KVec<u8>> {
        // The transport may use the buffer for DMA, so it has to be on the heap.
        let mut buffer = KVec::from_elem(0, size, GFP_KERNEL)?;
        // SAFETY: The device is open for I/O and the buffer has the given size.
        let ret = unsafe {
            bindings::hid_hw_raw_request(
                self.0.get(),
                id,
                buffer.as_mut_ptr(),
                size,
                bindings::hid_report_type_HID_FEATURE_REPORT,
                bindings::hid_class_request_HID_REQ_GET_REPORT,
            )
        };
        to_result(ret)?;
        // Programs using hidraw may cause answers to get mixed up.
        if ret as usize != size || buffer[0] != id {
            return Err(EIO);
        }
        Ok(buffer)
    }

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

/// Something to do for a device outside of atomic context.
pub(crate) trait Job: Send + Sync + 'static {
    /// Does the job. If this returns a delay, it runs again after that. May sleep.
    fn run(&self, device: &Device) -> Option<Msecs>;
}

/// Runs a [`Job`] whenever it is woken up, until dropped.
///
/// To be kept in a [`Driver`], so that it is dropped before the device is closed.
pub(crate) struct Task<J: Job>(Waker<J>);

impl<J: Job> Task<J> {
    /// Prepares a job; it does not run before it is woken up.
    pub(crate) fn new(device: &Device, job: impl PinInit<J, Error>) -> Result<Self> {
        let inner = try_pin_init!(Inner {
            device: device.as_raw(),
            work <- kernel::new_delayed_work!("Task::work"),
            job <- job,
        });
        Ok(Self(Waker(Arc::pin_init(inner, GFP_KERNEL)?)))
    }

    /// Creates a handle that wakes up the job. It has no effect once the task is dropped.
    pub(crate) fn waker(&self) -> Waker<J> {
        Waker(self.0 .0.clone())
    }
}

impl<J: Job> Deref for Task<J> {
    type Target = Waker<J>;

    fn deref(&self) -> &Waker<J> {
        &self.0
    }
}

impl<J: Job> Drop for Task<J> {
    /// Waits for the job to finish if it is running.
    fn drop(&mut self) {
        let inner = Arc::as_ptr(&self.0 .0);
        // SAFETY: `inner` is valid, and its work item is part of a `delayed_work`.
        let was_pending = unsafe {
            let work = Work::raw_get(<Inner<J> as HasWork<Inner<J>>>::raw_get_work(
                inner.cast_mut(),
            ));
            bindings::disable_delayed_work_sync(kernel::container_of!(
                work,
                bindings::delayed_work,
                work
            ))
        };
        if was_pending {
            // SAFETY: The queue owned a reference, which `run` will now never reclaim.
            drop(unsafe { Arc::from_raw(inner) });
        }
    }
}

/// Gives access to the [`Job`] of a [`Task`], and wakes it up.
pub(crate) struct Waker<J: Job>(Arc<Inner<J>>);

impl<J: Job> Waker<J> {
    /// Makes the job run soon, and once more if it is running. Works in atomic context.
    pub(crate) fn wake(&self) {
        Inner::schedule(self.0.clone(), 0);
    }
}

impl<J: Job> Deref for Waker<J> {
    type Target = J;

    fn deref(&self) -> &J {
        &self.0.job
    }
}

#[pin_data]
struct Inner<J: Job> {
    device: *mut bindings::hid_device,
    #[pin]
    work: DelayedWork<Self>,
    #[pin]
    job: J,
}

// SAFETY: HID devices may be used from any thread, and `J` is `Send`.
unsafe impl<J: Job> Send for Inner<J> {}
// SAFETY: HID devices may be used from any thread, and `J` is `Sync`.
unsafe impl<J: Job> Sync for Inner<J> {}

workqueue::impl_has_delayed_work! {
    impl{J: Job} HasDelayedWork<Self> for Inner<J> { self.work }
}

impl<J: Job> Inner<J> {
    fn schedule(self: Arc<Self>, delay: Msecs) {
        // This fails if the job is about to run anyway, or once the task is dropped.
        let _ = workqueue::system_freezable_power_efficient()
            .enqueue_delayed(self, msecs_to_jiffies(delay));
    }
}

impl<J: Job> WorkItem for Inner<J> {
    type Pointer = Arc<Self>;

    fn run(this: Arc<Self>) {
        // SAFETY: The task waits for this function before the device is closed.
        let device = unsafe { &*this.device.cast::<Device>() };
        if let Some(delay) = this.job.run(device) {
            this.schedule(delay);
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
                    (*slot).match_ = Some(Self::matches);
                    (*slot).probe = Some(Self::probe);
                    (*slot).remove = Some(Self::remove);
                    (*slot).raw_event = Some(Self::raw_event);
                    bindings::__hid_register_driver(slot, module.as_ptr(), name.as_char_ptr())
                })
            }),
            _driver: PhantomData,
        })
    }

    extern "C" fn matches(device: *mut bindings::hid_device, only_generic: bool) -> bool {
        // SAFETY: The HID core passes a valid device.
        !only_generic && T::accepts(unsafe { &*device.cast::<Device>() })
    }

    extern "C" fn probe(
        device: *mut bindings::hid_device,
        _id: *const bindings::hid_device_id,
    ) -> c_int {
        from_result(|| {
            // SAFETY: The HID core passes a valid device, here and in every call below.
            to_result(unsafe { bindings::hid_open_report(device) })?;
            // SAFETY: The report descriptor was parsed.
            to_result(unsafe { bindings::hid_hw_start(device, T::CONNECT.0) })?;
            // SAFETY: The device was started.
            let stop = ScopeGuard::new(|| unsafe { bindings::hid_hw_stop(device) });
            // SAFETY: The device was started.
            to_result(unsafe { bindings::hid_hw_open(device) })?;
            // SAFETY: The device was opened.
            let close = ScopeGuard::new(|| unsafe { bindings::hid_hw_close(device) });

            // SAFETY: The device is open, and `remove` drops the driver before closing it.
            let driver = T::new(unsafe { &*device.cast::<Device>() })?;
            let driver = KBox::new(driver, GFP_KERNEL)?;
            // SAFETY: The driver data belongs to us while bound; `remove` takes it back.
            unsafe { (*device).dev.driver_data = KBox::into_raw(driver).cast() };

            close.dismiss();
            stop.dismiss();
            Ok(0)
        })
    }

    extern "C" fn remove(device: *mut bindings::hid_device) {
        // SAFETY: `probe` succeeded and stored this pointer. The HID core runs
        // neither `raw_event` during this function, nor anything after it.
        drop(unsafe { KBox::from_raw((*device).dev.driver_data.cast::<T>()) });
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
        // SAFETY: The HID core only calls this between `probe` and `remove`, and
        // never twice at the same time, so nothing else uses the driver data.
        let driver = unsafe { &mut *(*device).dev.driver_data.cast::<T>() };
        // SAFETY: The HID core passes a buffer of the given, non-negative size.
        driver.raw_event(unsafe { slice::from_raw_parts(data, size as usize) });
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
