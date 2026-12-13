use std::{
    collections::BTreeMap,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU32, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use windows::Win32::{
    Devices::Display::*,
    Foundation::{HANDLE, HWND, LPARAM, RECT, WPARAM},
    Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW},
    UI::WindowsAndMessaging::{PostMessageW, WM_APP},
};
use windows::core::BOOL;

#[path = "display_gamma.rs"]
mod gamma;
#[path = "display_wmi.rs"]
mod wmi;

pub use gamma::GammaControl;
use gamma::{GammaSettings, GammaTables};

pub const DISPLAY_CHANGED: u32 = WM_APP + 20;
const GAMMA_GUARD_INTERVAL: Duration = Duration::from_secs(5);
const WORKER_IDLE_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone)]
pub struct Display {
    pub key: String,
    pub name: String,
    pub internal: bool,
    fallback_number: usize,
    level: Arc<AtomicU32>,
    output: Arc<Output>,
}

impl Display {
    pub fn label(&self, russian: bool) -> String {
        if !self.name.is_empty() {
            return self.name.clone();
        }
        match (self.internal, russian) {
            (true, false) => "Built-in display".into(),
            (true, true) => "Встроенный экран".into(),
            (false, false) => format!("Monitor {}", self.fallback_number),
            (false, true) => format!("Монитор {}", self.fallback_number),
        }
    }

    pub fn percent(&self) -> u32 {
        self.level.load(Ordering::Relaxed)
    }

    fn read(&self, wmi: Option<&wmi::Connection>) -> Option<u32> {
        match self.output.as_ref() {
            Output::Internal => wmi?.brightness(),
            Output::External(monitor) => monitor.read(),
        }
    }

    fn write(&self, percent: u32) {
        match self.output.as_ref() {
            Output::Internal => {
                if let Some(wmi) = wmi::Connection::open() {
                    wmi.set_brightness(percent);
                }
            }
            Output::External(monitor) => monitor.write(percent),
        }
    }
}

pub struct DisplayService(Arc<Shared>);

impl DisplayService {
    pub fn new(window: HWND) -> Self {
        let service = Self(Arc::new(Shared {
            window: window.0 as isize,
            work: Mutex::new(Work {
                gamma: GammaSettings::load(),
                ..Work::default()
            }),
            ready: Condvar::new(),
        }));
        let is_active = service.0.work.lock().unwrap().gamma.active();
        if is_active || gamma::recovery_pending() {
            service.update(|work| work.apply_gamma = true);
        }
        service
    }

    pub fn scan(&self) {
        self.update(|work| {
            if !work.scanning || work.invalidate_monitors {
                work.scan = true;
            }
        });
    }

    pub fn invalidate(&self) {
        self.update(|work| {
            work.invalidate_monitors = true;
            work.apply_gamma |= work.gamma.active();
        });
    }

    pub fn displays(&self) -> Vec<Display> {
        self.0.work.lock().unwrap().monitors.clone()
    }

    pub fn set_brightness(&self, display: &Display, percent: u32) {
        let percent = percent.min(100);
        self.update(|work| {
            if !work
                .monitors
                .iter()
                .any(|monitor| Arc::ptr_eq(&monitor.output, &display.output))
            {
                return;
            }
            display.level.store(percent, Ordering::Relaxed);
            work.brightness
                .insert(display.key.clone(), (display.clone(), percent));
        });
    }

    pub fn gamma_state(&self, control: GammaControl) -> (u32, bool) {
        self.0.work.lock().unwrap().gamma.state(control)
    }

    pub fn set_gamma(&self, control: GammaControl, percent: u32) {
        self.update(|work| {
            work.gamma.set_strength(control, percent.min(100));
            work.apply_gamma = true;
            work.save_gamma = true;
        });
    }

    pub fn set_gamma_on(&self, control: GammaControl, on: bool) {
        self.update(|work| {
            work.gamma.set_on(control, on);
            work.apply_gamma = true;
            work.save_gamma = true;
        });
    }

    fn update(&self, edit: impl FnOnce(&mut Work)) {
        let mut work = self.0.work.lock().unwrap();
        edit(&mut work);
        if work.running {
            self.0.ready.notify_one();
        } else if work.has_job() {
            work.running = true;
            let shared = Arc::clone(&self.0);
            if thread::Builder::new()
                .name("TrayMixer display".into())
                .spawn(move || {
                    shared.run();
                })
                .is_err()
            {
                work.running = false;
            }
        }
    }
}

pub fn reset_gamma() -> bool {
    GammaTables::default().restore()
}

impl Drop for DisplayService {
    fn drop(&mut self) {
        let mut work = self.0.work.lock().unwrap();
        work.stop = true;
        self.0.ready.notify_one();
        let work = self.0.ready.wait_while(work, |work| work.running).unwrap();
        if work.save_gamma {
            work.gamma.save();
        }
    }
}

struct Shared {
    window: isize,
    work: Mutex<Work>,
    ready: Condvar,
}

#[derive(Default)]
struct Work {
    running: bool,
    stop: bool,
    scanning: bool,
    scan: bool,
    invalidate_monitors: bool,
    apply_gamma: bool,
    save_gamma: bool,
    gamma: GammaSettings,
    brightness: BTreeMap<String, (Display, u32)>,
    monitors: Vec<Display>,
}

impl Work {
    fn has_job(&self) -> bool {
        self.scan || self.apply_gamma || !self.brightness.is_empty()
    }
}

enum Job {
    Scan {
        reuse: bool,
        previous: Vec<Display>,
    },
    Write(Display, u32),
    Gamma {
        settings: GammaSettings,
        check: bool,
        save: bool,
    },
    Stop,
}

impl Shared {
    fn run(&self) {
        let mut tables = GammaTables::default();
        let mut next_guard = None;
        loop {
            let job = self.next_job(next_guard);
            match job {
                Job::Scan { reuse, previous } => {
                    let scanned = scan_monitors(reuse, &previous);
                    let mut work = self.work.lock().unwrap();
                    work.scanning = false;
                    if !work.invalidate_monitors {
                        let mut monitors = Vec::with_capacity(scanned.len());
                        for (display, level) in scanned {
                            if let Some(level) = level
                                && !work.brightness.contains_key(&display.key)
                            {
                                display.level.store(level, Ordering::Relaxed);
                            }
                            monitors.push(display);
                        }
                        work.monitors = monitors;
                    }
                    let _ = unsafe {
                        PostMessageW(
                            Some(HWND(self.window as _)),
                            DISPLAY_CHANGED,
                            WPARAM(0),
                            LPARAM(0),
                        )
                    };
                }
                Job::Write(display, percent) => display.write(percent),
                Job::Gamma {
                    settings,
                    check,
                    save,
                } => {
                    if settings.active() {
                        tables.apply(settings, check);
                        next_guard = Some(Instant::now() + GAMMA_GUARD_INTERVAL);
                    } else {
                        tables.restore();
                        next_guard = None;
                    }
                    if save {
                        settings.save();
                    }
                }
                Job::Stop => {
                    tables.restore();
                    let mut work = self.work.lock().unwrap();
                    // This lock distinguishes an idle shutdown from a request
                    // queued while the worker was leaving its wait.
                    if !work.stop && work.has_job() {
                        continue;
                    }
                    work.running = false;
                    self.ready.notify_all();
                    return;
                }
            }
        }
    }

    fn next_job(&self, next_guard: Option<Instant>) -> Job {
        let mut work = self.work.lock().unwrap();
        loop {
            if work.stop {
                return Job::Stop;
            }
            if work.apply_gamma {
                work.apply_gamma = false;
                return Job::Gamma {
                    settings: work.gamma,
                    check: false,
                    save: std::mem::take(&mut work.save_gamma),
                };
            }
            if let Some((_, (display, percent))) = work.brightness.pop_first() {
                return Job::Write(display, percent);
            }
            if work.scan {
                work.scan = false;
                work.scanning = true;
                return Job::Scan {
                    reuse: !std::mem::take(&mut work.invalidate_monitors),
                    previous: work.monitors.clone(),
                };
            }
            let timeout = match next_guard {
                Some(guard) if Instant::now() >= guard => {
                    return Job::Gamma {
                        settings: work.gamma,
                        check: true,
                        save: false,
                    };
                }
                Some(guard) => guard.saturating_duration_since(Instant::now()),
                None => WORKER_IDLE_TIMEOUT,
            };
            let (waiting, result) = self.ready.wait_timeout(work, timeout).unwrap();
            work = waiting;
            if result.timed_out() && next_guard.is_none() && !work.has_job() {
                return Job::Stop;
            }
        }
    }
}

enum Output {
    Internal,
    External(PhysicalMonitor),
}

struct PhysicalMonitor {
    handle: isize,
    limits: Mutex<(u32, u32)>,
}

impl PhysicalMonitor {
    fn read(&self) -> Option<u32> {
        let (mut min, mut current, mut max) = (0, 0, 0);
        let okay = unsafe {
            GetMonitorBrightness(HANDLE(self.handle as _), &mut min, &mut current, &mut max)
        };
        if okay == 0 || max <= min {
            return None;
        }
        *self.limits.lock().unwrap() = (min, max);
        let scaled = f64::from(current.clamp(min, max) - min) * 100.0 / f64::from(max - min);
        Some(scaled.round_ties_even() as u32)
    }

    fn write(&self, percent: u32) {
        let (min, max) = *self.limits.lock().unwrap();
        let scaled = u64::from(max - min) * u64::from(percent) / 100;
        let _ = unsafe { SetMonitorBrightness(HANDLE(self.handle as _), min + scaled as u32) };
    }
}

impl Drop for PhysicalMonitor {
    fn drop(&mut self) {
        let _ = unsafe { DestroyPhysicalMonitor(HANDLE(self.handle as _)) };
    }
}

fn scan_monitors(reuse: bool, previous: &[Display]) -> Vec<(Display, Option<u32>)> {
    let mut identities = display_identities();
    let mut displays = Vec::new();
    for (device, monitor) in active_monitors() {
        let identity = identities
            .remove(&device.to_ascii_lowercase())
            .unwrap_or_else(|| Identity {
                key: device,
                name: String::new(),
                internal: false,
            });
        let previous_display = previous
            .iter()
            .find(|display| reuse && display.key == identity.key);
        let display = match previous_display {
            Some(display) => display.clone(),
            None => {
                let mut name = identity.name;
                let output = if identity.internal {
                    Output::Internal
                } else {
                    let Some((physical, description)) = open_monitor(monitor) else {
                        continue;
                    };
                    if name.is_empty() && !description.starts_with("Generic") {
                        name = description;
                    }
                    Output::External(physical)
                };
                Display {
                    key: identity.key,
                    name,
                    internal: identity.internal,
                    fallback_number: 0,
                    level: Arc::new(AtomicU32::new(0)),
                    output: Arc::new(output),
                }
            }
        };
        displays.push((display, previous_display.is_some()));
    }

    let wmi = displays
        .iter()
        .any(|(display, _)| display.internal)
        .then(wmi::Connection::open)
        .flatten();
    let mut fallback_number = 0;
    let mut result = Vec::new();
    for (mut display, known) in displays {
        let level = display.read(wmi.as_ref());
        if level.is_none() && !known {
            continue;
        }
        if display.name.is_empty() && !display.internal {
            fallback_number += 1;
            display.fallback_number = fallback_number;
        }
        result.push((display, level));
    }
    result.sort_by(|(a, _), (b, _)| {
        b.internal.cmp(&a.internal).then_with(|| {
            a.label(false)
                .to_lowercase()
                .cmp(&b.label(false).to_lowercase())
        })
    });
    result
}

fn open_monitor(monitor: HMONITOR) -> Option<(PhysicalMonitor, String)> {
    let mut count = 0;
    unsafe { GetNumberOfPhysicalMonitorsFromHMONITOR(monitor, &mut count).ok()? };
    if count == 0 {
        return None;
    }
    let mut handles = vec![PHYSICAL_MONITOR::default(); count as usize];
    unsafe { GetPhysicalMonitorsFromHMONITOR(monitor, &mut handles).ok()? };
    for physical in &handles[1..] {
        let _ = unsafe { DestroyPhysicalMonitor(physical.hPhysicalMonitor) };
    }
    let description = handles[0].szPhysicalMonitorDescription;
    Some((
        PhysicalMonitor {
            handle: handles[0].hPhysicalMonitor.0 as isize,
            limits: Mutex::new((0, 100)),
        },
        from_buffer(&description),
    ))
}

fn active_monitors() -> Vec<(String, HMONITOR)> {
    unsafe extern "system" fn collect(
        monitor: HMONITOR,
        _: HDC,
        _: *mut RECT,
        context: LPARAM,
    ) -> BOOL {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo) }.as_bool() {
            let devices = unsafe { &mut *(context.0 as *mut Vec<(String, HMONITOR)>) };
            devices.push((from_buffer(&info.szDevice), monitor));
        }
        BOOL(1)
    }

    let mut devices: Vec<(String, HMONITOR)> = Vec::new();
    let _ = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(collect),
            LPARAM(&mut devices as *mut _ as isize),
        )
    };
    devices
}

struct Identity {
    key: String,
    name: String,
    internal: bool,
}

fn display_identities() -> BTreeMap<String, Identity> {
    let flags = QDC_ONLY_ACTIVE_PATHS;
    let mut identities = BTreeMap::new();
    let (mut path_count, mut mode_count) = (0, 0);
    if unsafe { GetDisplayConfigBufferSizes(flags, &mut path_count, &mut mode_count) }.is_err()
        || path_count == 0
    {
        return identities;
    }
    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); (mode_count as usize).max(1)];
    if unsafe {
        QueryDisplayConfig(
            flags,
            &mut path_count,
            paths.as_mut_ptr(),
            &mut mode_count,
            modes.as_mut_ptr(),
            None,
        )
    }
    .is_err()
    {
        return identities;
    }
    paths.truncate(path_count as usize);
    for path in paths {
        let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                adapterId: path.sourceInfo.adapterId,
                id: path.sourceInfo.id,
            },
            ..Default::default()
        };
        let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                size: size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
                adapterId: path.targetInfo.adapterId,
                id: path.targetInfo.id,
            },
            ..Default::default()
        };
        if unsafe { DisplayConfigGetDeviceInfo(&mut source.header) } != 0
            || unsafe { DisplayConfigGetDeviceInfo(&mut target.header) } != 0
        {
            continue;
        }
        let device = from_buffer(&source.viewGdiDeviceName);
        let key = from_buffer(&target.monitorDevicePath);
        let internal = matches!(
            target.outputTechnology,
            DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL
                | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED
                | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED
        );
        identities.insert(
            device.to_ascii_lowercase(),
            Identity {
                key: if key.is_empty() { device } else { key },
                name: from_buffer(&target.monitorFriendlyDeviceName),
                internal,
            },
        );
    }
    identities
}

fn from_buffer(buffer: &[u16]) -> String {
    let end = buffer
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}
