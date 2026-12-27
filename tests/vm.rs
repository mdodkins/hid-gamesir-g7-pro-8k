// SPDX-License-Identifier: GPL-2.0

//! End-to-end driver tests. Runs as PID 1 of a throwaway virtual machine.
//!
//! Each test plugs in a simulated controller through `/dev/uhid` and checks
//! what the driver shows in sysfs.

use std::{
    arch::asm,
    ffi::{c_char, c_int, c_long, c_ulong, CString},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::fd::AsRawFd,
    panic,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU32, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

const DRIVER: &str = "hid_gamesir_g7_pro_8k";
const WIRED: u32 = 0x0927;
const WIRELESS: u32 = 0x0928;
const IDLE_DONGLE: u32 = 0x0575;
const POLL: Duration = Duration::from_millis(500);

/// Report descriptor of the real controller's vendor interface.
const DESCRIPTOR: &str = "050c0901a10185022501150075010ae2000aea000ae9000ab6000ab5000ab7000acd\
    000a230295088102750895038101c005010906a1018503050719e029e715002501750195088102750895018101050719\
    002aff00150026ff007508950a8100050819012903250175019503910295059101c005010902a10185090901a1000509\
    190129051500250195057501810295017503810105010930093116018026ff7f75109502810609381581257f75089501\
    810695018103c0c006f0ff0940a1010600ff09008510150026ff00350046ff007508953f810285120921953f8102850f\
    0922953f9102c0";

mod uhid {
    pub const DESTROY: u32 = 1;
    pub const OUTPUT: u32 = 6;
    pub const CREATE2: u32 = 11;
    pub const INPUT2: u32 = 12;
    pub const EVENT_SIZE: usize = 4 + 128 + 64 + 64 + 2 + 2 + 4 * 4 + 4096;
}

/// How the simulated controller answers a keepalive.
#[derive(Clone, Copy)]
enum Reply {
    Silence,
    Level { percent: u8, external_power: bool },
}

struct Controller {
    device: Arc<File>,
    reply: Arc<Mutex<Reply>>,
    keepalives: Arc<AtomicU32>,
    path: PathBuf,
}

impl Controller {
    fn plug_in(product: u32, reply: Reply) -> Self {
        static SERIAL: AtomicU32 = AtomicU32::new(0);
        let uniq = format!("test-{}", SERIAL.fetch_add(1, Ordering::Relaxed));
        let device = OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/uhid")
            .unwrap();
        let device = Arc::new(device);
        let reply = Arc::new(Mutex::new(reply));
        let keepalives = Arc::new(AtomicU32::new(0));

        let descriptor: Vec<u8> = (0..DESCRIPTOR.len() / 2)
            .map(|i| u8::from_str_radix(&DESCRIPTOR[2 * i..2 * i + 2], 16).unwrap())
            .collect();
        let mut event = uhid::CREATE2.to_ne_bytes().to_vec();
        event.extend(padded(b"Xbox 360 Controller for Windows", 128));
        event.extend(padded(b"", 64));
        event.extend(padded(uniq.as_bytes(), 64));
        event.extend((descriptor.len() as u16).to_ne_bytes());
        event.extend(3u16.to_ne_bytes()); // BUS_USB
        for field in [0x3537, product, 0, 0] {
            event.extend(field.to_ne_bytes());
        }
        event.extend(descriptor);
        (&*device).write_all(&event).unwrap();

        thread::spawn({
            let (device, reply, keepalives) = (device.clone(), reply.clone(), keepalives.clone());
            move || Self::serve(&device, &reply, &keepalives)
        });

        let path = eventually("device in sysfs", || {
            fs::read_dir("/sys/bus/hid/devices")
                .ok()?
                .flatten()
                .map(|e| e.path())
                .find(|path| {
                    let uevent = fs::read_to_string(path.join("uevent")).unwrap_or_default();
                    uevent
                        .lines()
                        .any(|line| line == format!("HID_UNIQ={uniq}"))
                        && path.join("driver").exists()
                })
        });
        Self {
            device,
            reply,
            keepalives,
            path,
        }
    }

    /// Like the real controller, says nothing unless it gets a keepalive.
    fn serve(mut device: &File, reply: &Mutex<Reply>, keepalives: &AtomicU32) {
        let mut event = [0; uhid::EVENT_SIZE];
        while device.read(&mut event).is_ok_and(|size| size > 0) {
            if event[..4] != uhid::OUTPUT.to_ne_bytes() {
                continue;
            }
            let size = u16::from_ne_bytes([event[4 + 4096], event[5 + 4096]]);
            if size != 64 || event[4..6] != [0x0f, 0xf2] {
                continue;
            }
            keepalives.fetch_add(1, Ordering::Relaxed);
            let Reply::Level {
                percent,
                external_power,
            } = *reply.lock().unwrap()
            else {
                continue;
            };
            let mut report = [0; 64];
            report[0] = 0x12;
            report[30] = if external_power { 0x1b } else { 0x0a };
            report[36] = percent;
            let mut input = uhid::INPUT2.to_ne_bytes().to_vec();
            input.extend(64u16.to_ne_bytes());
            input.extend(report);
            for _ in 0..10 {
                if device.write_all(&input).is_err() {
                    return;
                }
                thread::sleep(Duration::from_millis(8));
            }
        }
    }

    fn set(&self, reply: Reply) {
        *self.reply.lock().unwrap() = reply;
    }

    fn driver(&self) -> String {
        let link = fs::read_link(self.path.join("driver")).unwrap();
        link.file_name().unwrap().to_string_lossy().into_owned()
    }

    fn battery(&self) -> Option<PathBuf> {
        Some(
            fs::read_dir(self.path.join("power_supply"))
                .ok()?
                .next()?
                .ok()?
                .path(),
        )
    }

    /// Reads a battery property; `None` if missing or if reading it fails.
    fn property(&self, name: &str) -> Option<String> {
        let value = fs::read_to_string(self.battery()?.join(name)).ok()?;
        Some(value.trim().to_owned())
    }

    fn expect(&self, capacity: Option<&str>, status: &str) {
        eventually(&format!("{capacity:?} {status}"), || {
            (self.property("status")? == status && self.property("capacity").as_deref() == capacity)
                .then_some(())
        });
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        (&*self.device)
            .write_all(&uhid::DESTROY.to_ne_bytes())
            .unwrap();
        // The driver must be completely gone once the device is.
        eventually("device removal", || (!self.path.exists()).then_some(()));
    }
}

fn padded(bytes: &[u8], size: usize) -> Vec<u8> {
    let mut bytes = bytes.to_vec();
    bytes.resize(size, 0);
    bytes
}

fn eventually<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(value) = check() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

fn discharging(percent: u8) -> Reply {
    Reply::Level {
        percent,
        external_power: false,
    }
}

fn on_cable(percent: u8) -> Reply {
    Reply::Level {
        percent,
        external_power: true,
    }
}

fn binds_only_to_the_controller_in_xbox_mode() {
    for product in [WIRED, WIRELESS] {
        assert_eq!(
            Controller::plug_in(product, Reply::Silence).driver(),
            DRIVER
        );
    }
    let dongle = Controller::plug_in(IDLE_DONGLE, Reply::Silence);
    assert_eq!(dongle.driver(), "hid-generic");
}

fn shows_level_and_status() {
    let pad = Controller::plug_in(WIRELESS, discharging(73));
    pad.expect(Some("73"), "Discharging");
    pad.set(discharging(5));
    pad.expect(Some("5"), "Discharging");
    pad.set(discharging(0));
    pad.expect(Some("0"), "Discharging");
    pad.set(on_cable(40));
    pad.expect(Some("40"), "Charging");
    pad.set(on_cable(100));
    pad.expect(Some("100"), "Full");
    pad.set(discharging(100));
    pad.expect(Some("100"), "Discharging");
}

fn describes_the_battery() {
    let pad = Controller::plug_in(WIRED, on_cable(50));
    pad.expect(Some("50"), "Charging");
    for (name, value) in [
        ("type", "Battery"),
        ("scope", "Device"),
        ("present", "1"),
        ("manufacturer", "GameSir"),
        ("model_name", "G7 Pro 8K"),
    ] {
        assert_eq!(pad.property(name).as_deref(), Some(value), "{name}");
    }
}

fn shows_no_battery_until_the_level_is_known() {
    let pad = Controller::plug_in(WIRELESS, Reply::Silence);
    eventually("two requests", || {
        (pad.keepalives.load(Ordering::Relaxed) >= 2).then_some(())
    });
    assert_eq!(pad.battery(), None);
    pad.set(discharging(200)); // not a valid percentage
    thread::sleep(3 * POLL);
    assert_eq!(pad.battery(), None);
    pad.set(discharging(61));
    pad.expect(Some("61"), "Discharging");
}

fn reports_unknown_when_the_controller_falls_silent() {
    let pad = Controller::plug_in(WIRELESS, discharging(73));
    pad.expect(Some("73"), "Discharging");
    pad.set(Reply::Silence);
    pad.expect(None, "Unknown");
    pad.set(discharging(72));
    pad.expect(Some("72"), "Discharging");
}

fn keeps_two_controllers_apart() {
    let first = Controller::plug_in(WIRELESS, discharging(11));
    let second = Controller::plug_in(WIRELESS, discharging(22));
    first.expect(Some("11"), "Discharging");
    second.expect(Some("22"), "Discharging");
    drop(first);
    second.set(discharging(21));
    second.expect(Some("21"), "Discharging");
}

/// Tools such as Deadband talk to the controller through hidraw.
fn leaves_hidraw_and_input_available() {
    let pad = Controller::plug_in(WIRELESS, discharging(50));
    for name in ["hidraw", "input"] {
        eventually(name, || pad.path.join(name).exists().then_some(()));
    }
}

fn survives_unplugging_at_any_moment() {
    thread::scope(|scope| {
        for delay in (0..1000).step_by(25) {
            scope.spawn(move || {
                let pad = Controller::plug_in(WIRELESS, discharging(50));
                thread::sleep(Duration::from_millis(delay));
                drop(pad);
            });
        }
    });
}

fn survives_unloading_while_in_use() {
    // By the time of unloading, the controllers are in different stages of polling.
    let pads = [400, 200, 90, 10, 0].map(|delay| {
        let pad = Controller::plug_in(WIRELESS, discharging(50));
        thread::sleep(Duration::from_millis(delay));
        pad
    });
    unload(DRIVER);
    assert!(pads.iter().all(|pad| pad.battery().is_none()));
    load_driver();
    for pad in &pads {
        pad.expect(Some("50"), "Discharging");
        assert_eq!(pad.driver(), DRIVER);
    }
}

fn kernel_log_is_clean() {
    let mut buffer = vec![0u8; 1 << 20];
    // SAFETY: Reads the kernel log (SYSLOG_ACTION_READ_ALL) into a buffer of the given size.
    let size = unsafe { klogctl(3, buffer.as_mut_ptr().cast(), buffer.len() as c_int) };
    let log = String::from_utf8_lossy(&buffer[..size as usize]).into_owned();
    for bad in [
        "BUG:",
        "WARNING:",
        "Oops",
        "Call Trace",
        "refcount_t",
        "use-after-free",
    ] {
        let line = log.lines().find(|line| line.contains(bad));
        assert_eq!(line, None, "kernel log contains {bad:?}");
    }
}

extern "C" {
    fn syscall(number: c_long, ...) -> c_long;
    fn klogctl(action: c_int, buffer: *mut c_char, size: c_int) -> c_int;
    fn mount(
        source: *const c_char,
        target: *const c_char,
        kind: *const c_char,
        flags: c_ulong,
        data: *const c_char,
    ) -> c_int;
}

fn load(name: &str, parameters: &str) {
    const SYS_FINIT_MODULE: c_long = 313;
    let file = File::open(format!("/modules/{name}.ko")).unwrap();
    let parameters = CString::new(parameters).unwrap();
    // SAFETY: Passes a valid file descriptor and string.
    let ret = unsafe { syscall(SYS_FINIT_MODULE, file.as_raw_fd(), parameters.as_ptr(), 0) };
    assert_eq!(
        ret,
        0,
        "loading {name}: {}",
        std::io::Error::last_os_error()
    );
}

fn load_driver() {
    load(DRIVER, &format!("poll_interval_ms={}", POLL.as_millis()));
}

fn unload(name: &str) {
    const SYS_DELETE_MODULE: c_long = 176;
    let name = CString::new(name).unwrap();
    // SAFETY: Passes a valid string.
    let ret = unsafe { syscall(SYS_DELETE_MODULE, name.as_ptr(), 0) };
    assert_eq!(ret, 0, "unloading: {}", std::io::Error::last_os_error());
}

fn mount_all() {
    for (kind, target) in [("devtmpfs", "/dev"), ("proc", "/proc"), ("sysfs", "/sys")] {
        fs::create_dir_all(target).unwrap();
        let [kind, target] = [kind, target].map(|s| CString::new(s).unwrap());
        // SAFETY: All pointers are valid strings; these file systems take no data.
        let ret = unsafe {
            mount(
                kind.as_ptr(),
                target.as_ptr(),
                kind.as_ptr(),
                0,
                std::ptr::null(),
            )
        };
        assert_eq!(ret, 0);
    }
}

/// Ends the virtual machine through QEMU's isa-debug-exit device.
fn exit_vm(success: bool) -> ! {
    // SAFETY: PID 1 may use I/O ports after iopl(3); nothing else uses this one.
    unsafe {
        const SYS_IOPL: c_long = 172;
        syscall(SYS_IOPL, 3 as c_long);
        asm!("out dx, eax", in("dx") 0xf4u16, in("eax") if success { 0u32 } else { 1 });
    }
    loop {
        thread::park();
    }
}

fn main() {
    mount_all();
    let console = Arc::new(File::create("/dev/ttyS0").unwrap());
    panic::set_hook(Box::new({
        let console = console.clone();
        move |info| writeln!(&*console, "    {info}").unwrap()
    }));

    let ready = panic::catch_unwind(|| {
        assert!(Path::new("/modules").exists());
        for name in ["hid", "hid-generic", "uhid"] {
            load(name, "");
        }
        load_driver();
    });

    type Test = (&'static str, fn());
    let independent: &[Test] = &[
        (
            "binds only to the controller in Xbox mode",
            binds_only_to_the_controller_in_xbox_mode,
        ),
        ("shows level and status", shows_level_and_status),
        ("describes the battery", describes_the_battery),
        (
            "shows no battery until the level is known",
            shows_no_battery_until_the_level_is_known,
        ),
        (
            "reports unknown when silent",
            reports_unknown_when_the_controller_falls_silent,
        ),
        ("keeps two controllers apart", keeps_two_controllers_apart),
        (
            "leaves hidraw and input available",
            leaves_hidraw_and_input_available,
        ),
        (
            "survives unplugging at any moment",
            survives_unplugging_at_any_moment,
        ),
    ];
    let exclusive: &[Test] = &[
        (
            "survives unloading while in use",
            survives_unloading_while_in_use,
        ),
        ("kernel log is clean", kernel_log_is_clean),
    ];

    let failures = AtomicU32::new(ready.is_err().into());
    let run = |&(name, test): &Test| {
        let passed = panic::catch_unwind(test).is_ok();
        failures.fetch_add((!passed).into(), Ordering::Relaxed);
        writeln!(
            &*console,
            "{} {name}",
            if passed { "ok    " } else { "FAILED" }
        )
        .unwrap();
    };
    thread::scope(|scope| {
        for test in independent {
            scope.spawn(|| run(test));
        }
    });
    exclusive.iter().for_each(run);

    let (total, failures) = (independent.len() + exclusive.len(), failures.into_inner());
    writeln!(&*console, "vm: {total} tests, {failures} failures").unwrap();
    exit_vm(failures == 0);
}
