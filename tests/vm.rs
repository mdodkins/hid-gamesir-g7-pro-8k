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
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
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
const PS4_DRIVER: &str = "hid_gamesir_g7_pro_8k_ps4";
const WIRED: Model = Model::xbox_mode(0x0927);
const WIRELESS: Model = Model::xbox_mode(0x0928);
const IDLE_DONGLE: Model = Model::xbox_mode(0x0575);
const PS4_MODE: Model =
    Model::dualshock4("Guangzhou Chicken Run Network Technology Co., Ltd. Wireless Controller");
const REAL_DUALSHOCK4: Model =
    Model::dualshock4("Sony Interactive Entertainment Wireless Controller");
/// `BTN_GRIPL` and `BTN_GRIPR`.
const GRIPS: [u16; 2] = [0x224, 0x225];
const MOTION: &str = " Motion Sensors";
const POLL: Duration = Duration::from_millis(500);

/// Report descriptor of the real controller's vendor interface.
const DESCRIPTOR: &str = "050c0901a10185022501150075010ae2000aea000ae9000ab6000ab5000ab7000acd\
    000a230295088102750895038101c005010906a1018503050719e029e715002501750195088102750895018101050719\
    002aff00150026ff007508950a8100050819012903250175019503910295059101c005010902a10185090901a1000509\
    190129051500250195057501810295017503810105010930093116018026ff7f75109502810609381581257f75089501\
    810695018103c0c006f0ff0940a1010600ff09008510150026ff00350046ff007508953f810285120921953f8102850f\
    0922953f9102c0";

/// Report descriptor of the real controller in PS4 mode.
const PS4_DESCRIPTOR: &str = "05010905a10185010930093109320935150026ff007508950481020939150025073500463b0165147504950181426500\
    05091901290e150025017501950e81020600ff0920750695011500257f8102050109330934150026ff00750895028102\
    0600ff09219536810285050922951f9102850409239524b102850209249524b102850809259503b102851009269504b1\
    02851109279502b10285120602ff0921950fb102851309229516b10285140605ff09209510b10285150921952cb10206\
    80ff858009209506b102858109219506b102858209229505b102858309239501b102858409249504b102858509259506\
    b102858609269506b102858709279523b102858809289522b102858909299502b102859009309505b102859109319503\
    b102859209329503b10285930933950cb10285a009409506b10285a109419501b10285a209429501b10285a309439530\
    b10285a40944950db10285a509459515b10285a609469515b10285f00947953fb10285f10948953fb10285f20949950f\
    b10285a7094a9501b10285a8094b9501b10285a9094c9508b10285aa094e9501b10285ab094f9539b10285ac09509539\
    b10285ad0951950bb10285ae09529501b10285af09539502b10285b00954953fb102c0";

/// Motion sensor calibration of the real controller.
const CALIBRATION: [u8; 37] = [
    0x02, 0xfd, 0xff, 0x08, 0x00, 0xf5, 0xff, 0x97, 0x22, 0x6e, 0xdd, 0xee, 0x22, 0x24, 0xdd, 0x74,
    0x24, 0x61, 0xdb, 0x1c, 0x02, 0x1c, 0x02, 0x0f, 0x1f, 0xf1, 0xe0, 0xb7, 0x20, 0x49, 0xdf, 0x73,
    0x20, 0x8e, 0xdf, 0x01, 0x00,
];

/// Report of the real controller at rest in PS4 mode, up to the last byte in use.
const AT_REST: [u8; 40] = [
    0x01, 0x80, 0x80, 0x80, 0x80, 0x0f, 0x00, 0x00, 0x00, 0x00, 0x95, 0x0d, 0x00, 0xfd, 0xff, 0x00,
    0x00, 0x01, 0x00, 0xb1, 0x01, 0xc5, 0x1f, 0x1e, 0xff, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x80, 0, 0,
    0, 0x80,
];

/// How a simulated controller identifies itself.
#[derive(Clone, Copy)]
struct Model {
    name: &'static str,
    vendor: u32,
    product: u32,
    descriptor: &'static str,
}

impl Model {
    const fn xbox_mode(product: u32) -> Self {
        Self {
            name: "Xbox 360 Controller for Windows",
            vendor: 0x3537,
            product,
            descriptor: DESCRIPTOR,
        }
    }

    const fn dualshock4(name: &'static str) -> Self {
        Self {
            name,
            vendor: 0x054c,
            product: 0x09cc,
            descriptor: PS4_DESCRIPTOR,
        }
    }
}

mod uhid {
    pub const DESTROY: u32 = 1;
    pub const OUTPUT: u32 = 6;
    pub const GET_REPORT: u32 = 9;
    pub const GET_REPORT_REPLY: u32 = 10;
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
    outputs: Arc<Mutex<Vec<Vec<u8>>>>,
    path: PathBuf,
}

impl Controller {
    fn plug_in(model: Model, reply: Reply) -> Self {
        static SERIAL: AtomicU32 = AtomicU32::new(0);
        let mac = [
            0x8c,
            0x41,
            0xf2,
            0,
            0,
            SERIAL.fetch_add(1, Ordering::Relaxed) as u8,
        ];
        let uniq = mac.map(|byte| format!("{byte:02x}")).join(":");
        let device = OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/uhid")
            .unwrap();
        let device = Arc::new(device);
        let reply = Arc::new(Mutex::new(reply));
        let keepalives = Arc::new(AtomicU32::new(0));

        let descriptor: Vec<u8> = (0..model.descriptor.len() / 2)
            .map(|i| u8::from_str_radix(&model.descriptor[2 * i..2 * i + 2], 16).unwrap())
            .collect();
        let mut event = uhid::CREATE2.to_ne_bytes().to_vec();
        event.extend(padded(model.name.as_bytes(), 128));
        event.extend(padded(b"", 64));
        event.extend(padded(uniq.as_bytes(), 64));
        event.extend((descriptor.len() as u16).to_ne_bytes());
        event.extend(3u16.to_ne_bytes()); // BUS_USB
        for field in [model.vendor, model.product, 0x0111, 0] {
            event.extend(field.to_ne_bytes());
        }
        event.extend(descriptor);
        (&*device).write_all(&event).unwrap();

        let outputs = Arc::new(Mutex::new(Vec::new()));
        thread::spawn({
            let (device, reply) = (device.clone(), reply.clone());
            let (keepalives, outputs) = (keepalives.clone(), outputs.clone());
            move || Self::serve(&device, mac, &reply, &keepalives, &outputs)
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
            outputs,
            path,
        }
    }

    /// Like the real controller, says nothing unless it gets a keepalive.
    fn serve(
        mut device: &File,
        mac: [u8; 6],
        reply: &Mutex<Reply>,
        keepalives: &AtomicU32,
        outputs: &Mutex<Vec<Vec<u8>>>,
    ) {
        let mut event = [0; uhid::EVENT_SIZE];
        while device.read(&mut event).is_ok_and(|size| size > 0) {
            if event[..4] == uhid::GET_REPORT.to_ne_bytes() {
                let mut answer = uhid::GET_REPORT_REPLY.to_ne_bytes().to_vec();
                answer.extend(&event[4..8]); // request ID
                answer.extend(0u16.to_ne_bytes()); // no error
                let report = feature_report(event[8], mac);
                answer.extend((report.len() as u16).to_ne_bytes());
                answer.extend(report);
                if device.write_all(&answer).is_err() {
                    return;
                }
                continue;
            }
            if event[..4] != uhid::OUTPUT.to_ne_bytes() {
                continue;
            }
            let size = u16::from_ne_bytes([event[4 + 4096], event[5 + 4096]]);
            outputs
                .lock()
                .unwrap()
                .push(event[4..4 + usize::from(size)].to_vec());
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
            for _ in 0..10 {
                if send_input(device, &report).is_err() {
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

    /// Opens the input device with the given name suffix.
    fn input(&self, suffix: &str) -> Input {
        let model_name = fs::read_to_string(self.path.join("uevent")).unwrap();
        let model_name = model_name
            .lines()
            .find_map(|line| line.strip_prefix("HID_NAME="))
            .unwrap();
        let name = format!("{model_name}{suffix}");
        eventually(&name, || {
            let path = fs::read_dir(self.path.join("input"))
                .ok()?
                .flatten()
                .map(|entry| entry.path())
                .find(|path| read(&path.join("name")) == name)?;
            let event = fs::read_dir(&path).ok()?.flatten().find_map(|entry| {
                let name = entry.file_name().into_string().unwrap();
                name.starts_with("event").then_some(name)
            })?;
            const O_NONBLOCK: c_int = 0o4000;
            let device = OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(O_NONBLOCK)
                .open(Path::new("/dev/input").join(event))
                .ok()?;
            Some(Input { path, device })
        })
    }

    fn send(&self, report: &[u8; 64]) {
        send_input(&self.device, report).unwrap();
    }

    /// The last motor speeds the controller was told to use.
    fn motors(&self) -> Option<Vec<u8>> {
        let outputs = self.outputs.lock().unwrap();
        let report = outputs.iter().rev().find(|report| report[0] == 0x05)?;
        assert_eq!(report.len(), 32);
        assert_eq!(report[1] & 1, 1, "motor speeds are marked as valid");
        Some(report[4..6].to_vec())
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

fn send_input(mut device: &File, report: &[u8; 64]) -> std::io::Result<()> {
    let mut event = uhid::INPUT2.to_ne_bytes().to_vec();
    event.extend(64u16.to_ne_bytes());
    event.extend(report);
    device.write_all(&event)
}

/// What a controller in PS4 mode tells about itself.
fn feature_report(id: u8, mac: [u8; 6]) -> Vec<u8> {
    let (size, mut report) = match id {
        0x02 => (37, CALIBRATION.to_vec()),
        0x12 => (16, vec![id]),
        0xa3 => (49, vec![id]), // firmware
        _ => return Vec::new(),
    };
    if id == 0x12 {
        report.extend(mac.iter().rev());
    }
    padded(&report, size)
}

/// An input device as games see it.
struct Input {
    path: PathBuf,
    device: File,
}

/// Type, code and value.
type Event = (u16, u16, i32);

impl Input {
    /// Everything a game can find out about the device, except for its name.
    fn description(&self) -> Vec<String> {
        let mut description: Vec<String> = [
            "id/bustype",
            "id/vendor",
            "id/product",
            "id/version",
            "properties",
            "capabilities/ev",
            "capabilities/abs",
            "capabilities/msc",
            "capabilities/ff",
        ]
        .map(|name| format!("{name} {}", read(&self.path.join(name))))
        .into();
        for axis in 0..0x12 {
            let mut info = [0i32; 6];
            // SAFETY: EVIOCGABS writes a `struct input_absinfo`, which is six integers.
            let ret = unsafe { ioctl(self.device.as_raw_fd(), 0x8018_4540 + axis, &mut info) };
            description.push(format!("axis {axis}: {ret} {info:?}"));
        }
        description
    }

    /// Codes of all keys the device has.
    fn keys(&self) -> Vec<u16> {
        let bits = read(&self.path.join("capabilities/key"));
        let words = bits
            .split(' ')
            .rev()
            .map(|word| u64::from_str_radix(word, 16).unwrap());
        words
            .enumerate()
            .flat_map(|(i, word)| {
                let set = (0..64).filter(move |bit| word >> bit & 1 == 1);
                set.map(move |bit| (i * 64 + bit) as u16)
            })
            .collect()
    }

    /// Reads all available events, sorted within each frame as their order has no meaning.
    fn frames(&self) -> Vec<Vec<Event>> {
        let mut frames = vec![Vec::new()];
        let mut event = [0; 24];
        while (&self.device)
            .read(&mut event)
            .is_ok_and(|size| size == event.len())
        {
            let half = |i| u16::from_ne_bytes([event[i], event[i + 1]]);
            let value = i32::from_ne_bytes(event[20..].try_into().unwrap());
            match (half(16), half(18), value) {
                (0, 0, _) => frames.push(Vec::new()),
                event => frames.last_mut().unwrap().push(event),
            }
        }
        frames.iter_mut().for_each(|frame| frame.sort());
        frames
    }

    /// Uploads a rumble effect and returns its number.
    fn upload_rumble(&self, strong: u16, weak: u16) -> u16 {
        let mut effect = [0u16; 24]; // struct ff_effect
        effect[0] = 0x50; // FF_RUMBLE
        effect[1] = u16::MAX; // new effect
        effect[5] = 10_000; // milliseconds
        effect[8] = strong;
        effect[9] = weak;
        // SAFETY: EVIOCSFF reads and updates a `struct ff_effect` of 48 bytes.
        let ret = unsafe { ioctl(self.device.as_raw_fd(), 0x4030_4580, &mut effect) };
        assert_eq!(ret, 0, "{}", std::io::Error::last_os_error());
        effect[1]
    }

    fn play(&self, effect: u16, on: bool) {
        let mut event = [0; 24];
        event[16..18].copy_from_slice(&0x15u16.to_ne_bytes()); // EV_FF
        event[18..20].copy_from_slice(&effect.to_ne_bytes());
        event[20..].copy_from_slice(&i32::from(on).to_ne_bytes());
        (&self.device).write_all(&event).unwrap();
    }
}

fn read(path: &Path) -> String {
    fs::read_to_string(path)
        .unwrap_or_default()
        .trim()
        .to_owned()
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

/// In PS4 mode the controller always claims to be almost empty.
fn shows_no_battery_in_ps4_mode() {
    let pad = Controller::plug_in(PS4_MODE, Reply::Silence);
    pad.input("");
    pad.input(MOTION);
    assert_eq!(pad.driver(), PS4_DRIVER);
    pad.send(&padded(&AT_REST, 64).try_into().unwrap());
    thread::sleep(POLL);
    assert_eq!(pad.battery(), None);
    assert!(pad.path.join("hidraw").exists());
}

fn leaves_real_dualshock4_controllers_alone() {
    let pad = Controller::plug_in(REAL_DUALSHOCK4, Reply::Silence);
    assert_eq!(pad.driver(), "playstation");
    eventually("battery", || pad.battery());
}

fn plug_in_both_dualshock4s() -> [Controller; 2] {
    [PS4_MODE, REAL_DUALSHOCK4].map(|model| Controller::plug_in(model, Reply::Silence))
}

/// Apart from the flat buttons, games must not notice that another driver is in charge.
fn looks_like_a_real_dualshock4() {
    let pads = plug_in_both_dualshock4s();
    assert_eq!(pads[0].driver(), PS4_DRIVER);
    for suffix in ["", MOTION] {
        let [ours, real] = pads.each_ref().map(|pad| pad.input(suffix));
        assert_eq!(ours.description(), real.description());
        let mut keys = real.keys();
        if suffix.is_empty() {
            keys.extend(GRIPS); // after all others, as some games go by the order
        }
        assert_eq!(ours.keys(), keys);
    }
}

fn plays_like_a_real_dualshock4() {
    let pads = plug_in_both_dualshock4s();
    assert_eq!(pads[0].driver(), PS4_DRIVER);
    let inputs = pads
        .each_ref()
        .map(|pad| ["", MOTION].map(|suffix| pad.input(suffix)));

    let mut report: [u8; 64] = padded(&AT_REST, 64).try_into().unwrap();
    report[10..12].fill(0); // timestamp
    report[5] = 0x18; // square
    for (pad, inputs) in pads.iter().zip(&inputs) {
        // Reports are lost until the driver is completely set up.
        eventually("first events", || {
            pad.send(&report);
            thread::sleep(Duration::from_millis(20));
            (inputs.iter().all(|input| input.frames().len() > 1)).then_some(())
        });
    }

    let mut reports = vec![padded(&AT_REST, 64)];
    // Every direction of the D-pad, then every button.
    reports.extend((0..16).map(|hat| with(5, &[hat])));
    reports.extend((4..24).map(|bit| {
        let buttons = (0x08 | 1u32 << bit).to_le_bytes();
        with(5, &buttons[..3])
    }));
    // Every axis at both ends.
    for byte in [1, 2, 3, 4, 8, 9] {
        reports.extend([0, 255].map(|value| with(byte, &[value])));
    }
    for byte in (13..25).step_by(2) {
        reports.extend([i16::MIN, -1000, 1000, i16::MAX].map(|v| with(byte, &v.to_le_bytes())));
    }
    for (i, report) in reports.iter_mut().enumerate() {
        // Wraps around several times.
        report[10..12].copy_from_slice(&(i as u16).wrapping_mul(12_345).to_le_bytes());
    }

    for (n, report) in reports.iter().enumerate() {
        let report = report.as_slice().try_into().unwrap();
        let [ours, real] = [0, 1].map(|i| {
            pads[i].send(report);
            inputs[i].each_ref().map(Input::frames)
        });
        assert_eq!(ours, real, "report {n}: {report:x?}");
        assert!(ours[1].len() > 1, "motion events for report {n}");
    }
}

/// The report at rest with some bytes replaced.
fn with(offset: usize, bytes: &[u8]) -> Vec<u8> {
    let mut report = padded(&AT_REST, 64);
    report[offset..offset + bytes.len()].copy_from_slice(bytes);
    report
}

fn passes_on_the_flat_buttons_in_ps4_mode() {
    let pad = Controller::plug_in(PS4_MODE, Reply::Silence);
    let gamepad = pad.input("");
    const NONE: &[u8] = &[0x80];
    const LEFT: &[u8] = &[0x16, 0x1d, 0xd1, 0x2a];
    const RIGHT: &[u8] = &[0x17, 0x2c, 0xe6, 0x2a];
    for (touch, code, value) in [
        (LEFT, GRIPS[0], 1),
        (NONE, GRIPS[0], 0),
        (RIGHT, GRIPS[1], 1),
        (NONE, GRIPS[1], 0),
    ] {
        let report = with(35, touch).try_into().unwrap();
        eventually("flat button", || {
            pad.send(&report);
            thread::sleep(Duration::from_millis(10));
            let events = gamepad.frames().concat();
            events.contains(&(1, code, value)).then_some(())
        });
    }
}

fn rumbles_like_a_real_dualshock4() {
    let pads = plug_in_both_dualshock4s();
    assert_eq!(pads[0].driver(), PS4_DRIVER);
    for pad in &pads {
        let gamepad = pad.input("");
        let effect = gamepad.upload_rumble(0xc000, 0x4000);
        for (on, motors) in [(true, [0x40, 0xc0]), (false, [0, 0]), (true, [0x40, 0xc0])] {
            gamepad.play(effect, on);
            eventually("motor speeds", || (pad.motors()? == motors).then_some(()));
        }
        drop(gamepad); // like a game that crashed
        eventually("silence", || (pad.motors()? == [0, 0]).then_some(()));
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
        for delay in (0..100).step_by(5) {
            scope.spawn(move || {
                let pad = Controller::plug_in(PS4_MODE, Reply::Silence);
                for _ in 0..delay {
                    pad.send(&padded(&AT_REST, 64).try_into().unwrap());
                    thread::sleep(Duration::from_millis(1));
                }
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
    let ps4 = Controller::plug_in(PS4_MODE, Reply::Silence);
    let gamepad = ps4.input("");
    gamepad.play(gamepad.upload_rumble(0xc000, 0x4000), true);
    unload(DRIVER);
    eventually("the PlayStation driver to take over", || {
        (ps4.path.join("driver").exists() && ps4.driver() == "playstation").then_some(())
    });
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
    fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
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
        for name in ["evdev", "hid", "hid-generic", "uhid"] {
            load(name, "");
        }
        load_driver();
        // The first driver to be loaded gets the controller; see modprobe.conf.
        for name in ["led-class-multicolor", "hid-playstation"] {
            load(name, "");
        }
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
        ("shows no battery in PS4 mode", shows_no_battery_in_ps4_mode),
        (
            "leaves real DualShock 4 controllers alone",
            leaves_real_dualshock4_controllers_alone,
        ),
        (
            "looks like a real DualShock 4",
            looks_like_a_real_dualshock4,
        ),
        (
            "passes on the flat buttons in PS4 mode",
            passes_on_the_flat_buttons_in_ps4_mode,
        ),
        (
            "plays like a real DualShock 4",
            plays_like_a_real_dualshock4,
        ),
        (
            "rumbles like a real DualShock 4",
            rumbles_like_a_real_dualshock4,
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
        let result = if passed { "ok    " } else { "FAILED" };
        (&*console)
            .write_all(format!("{result} {name}\n").as_bytes())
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
    thread::sleep(Duration::from_millis(100)); // until the serial port has sent it
    exit_vm(failures == 0);
}
