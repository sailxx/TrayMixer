use std::collections::BTreeMap;

use windows::{
    Win32::{
        Foundation::ERROR_SUCCESS,
        Graphics::Gdi::{CreateDCW, DeleteDC, HDC},
        System::Registry::{
            HKEY_CURRENT_USER, REG_BINARY, REG_DWORD, RRF_RT_REG_DWORD, RegDeleteKeyValueW,
            RegGetValueW, RegSetKeyValueW,
        },
    },
    core::{BOOL, HSTRING, PCWSTR, w},
};

use super::active_monitors;

const CONFIG: PCWSTR = w!("Software\\TrayMixer");
const DIRTY: PCWSTR = w!("GammaApplied");
const CHANNEL_VALUES: usize = 256;
type GammaRamp = [u16; 3 * CHANNEL_VALUES];

#[derive(Clone, Copy)]
pub enum GammaControl {
    Filter,
    Dim,
}

#[derive(Clone, Copy, Default)]
pub(super) struct GammaSettings {
    filter: u32,
    dim: u32,
    filter_on: bool,
    dim_on: bool,
}

impl GammaSettings {
    pub(super) fn load() -> Self {
        Self {
            filter: read_dword(w!("BlueFilter"), 0).clamp(0, 100) as u32,
            dim: read_dword(w!("BlueDim"), 0).clamp(0, 100) as u32,
            filter_on: read_dword(w!("BlueFilterOn"), 1) == 1,
            dim_on: read_dword(w!("BlueDimOn"), 1) == 1,
        }
    }

    pub(super) fn save(self) {
        save_dword(w!("BlueFilter"), self.filter);
        save_dword(w!("BlueDim"), self.dim);
        save_dword(w!("BlueFilterOn"), u32::from(self.filter_on));
        save_dword(w!("BlueDimOn"), u32::from(self.dim_on));
    }

    pub(super) fn active(self) -> bool {
        (self.filter_on && self.filter != 0) || (self.dim_on && self.dim != 0)
    }

    pub(super) fn state(self, control: GammaControl) -> (u32, bool) {
        match control {
            GammaControl::Filter => (self.filter, self.filter_on),
            GammaControl::Dim => (self.dim, self.dim_on),
        }
    }

    pub(super) fn set_strength(&mut self, control: GammaControl, value: u32) {
        match control {
            GammaControl::Filter => self.filter = value,
            GammaControl::Dim => self.dim = value,
        }
    }

    pub(super) fn set_on(&mut self, control: GammaControl, on: bool) {
        match control {
            GammaControl::Filter => self.filter_on = on,
            GammaControl::Dim => self.dim_on = on,
        }
    }

    fn multipliers(self) -> [f64; 3] {
        let mut scale = [1.0; 3];
        if self.filter_on && self.filter != 0 {
            let base = kelvin(6500.0);
            let target = kelvin(6500.0 - 4500.0 * f64::from(self.filter) / 100.0);
            for (factor, (target, base)) in scale.iter_mut().zip(target.into_iter().zip(base)) {
                *factor = (target / base).min(1.0);
            }
        }
        if self.dim_on && self.dim != 0 {
            let brightness = 1.0 - 0.8 * f64::from(self.dim) / 100.0;
            scale = scale.map(|factor| factor * brightness);
        }
        scale
    }
}

fn read_dword(name: PCWSTR, default: i32) -> i32 {
    let mut value = 0i32;
    let mut bytes = size_of::<i32>() as u32;
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            CONFIG,
            name,
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut i32).cast()),
            Some(&mut bytes),
        )
    };
    if result == ERROR_SUCCESS {
        value
    } else {
        default
    }
}

fn save_dword(name: PCWSTR, value: u32) -> bool {
    (unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            CONFIG,
            name,
            REG_DWORD.0,
            Some((&value as *const u32).cast()),
            size_of::<u32>() as u32,
        )
    }) == ERROR_SUCCESS
}

pub(super) fn recovery_pending() -> bool {
    read_dword(DIRTY, 0) == 1
}

fn original_name(device: &str) -> HSTRING {
    HSTRING::from(format!("GammaOriginal_{device}"))
}

fn load_original(name: &HSTRING) -> Option<GammaRamp> {
    let bytes = crate::settings::binary(CONFIG, PCWSTR(name.as_ptr()));
    let (pairs, rest) = bytes.as_chunks::<2>();
    let pairs: &[[u8; 2]; 768] = pairs.try_into().ok()?;
    rest.is_empty().then(|| pairs.map(u16::from_le_bytes))
}

fn remember_original(name: &HSTRING, ramp: &GammaRamp) -> bool {
    (unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            CONFIG,
            name,
            REG_BINARY.0,
            Some(ramp.as_ptr().cast()),
            size_of::<GammaRamp>() as u32,
        )
    }) == ERROR_SUCCESS
        && save_dword(DIRTY, 1)
}

#[derive(Default)]
pub(super) struct GammaTables(BTreeMap<String, GammaState>);

struct GammaState {
    original: GammaRamp,
    applied: GammaRamp,
}

impl GammaTables {
    pub(super) fn apply(&mut self, settings: GammaSettings, check: bool) {
        let multipliers = settings.multipliers();
        for (name, _) in active_monitors() {
            let Some(context) = DisplayContext::open(&name) else {
                continue;
            };
            let Some(current) = context.read() else {
                continue;
            };
            let original = match self.0.get(&name) {
                Some(state) if ramps_match(&current, &state.applied) => {
                    if check {
                        continue;
                    }
                    state.original
                }
                Some(_) => current,
                None => load_original(&original_name(&name)).unwrap_or(current),
            };
            if !remember_original(&original_name(&name), &original) {
                continue;
            }
            if let Some(applied) = apply_best(&context, &original, multipliers) {
                self.0.insert(name, GammaState { original, applied });
            }
        }
    }

    pub(super) fn restore(&mut self) -> bool {
        if self.0.is_empty() && !recovery_pending() {
            return true;
        }
        let mut complete = true;
        for (name, _) in active_monitors() {
            let key = original_name(&name);
            let state = self.0.get(&name);
            let Some(original) = state
                .map(|value| value.original)
                .or_else(|| load_original(&key))
            else {
                continue;
            };
            let Some(context) = DisplayContext::open(&name) else {
                complete = false;
                continue;
            };
            let Some(current) = context.read() else {
                complete = false;
                continue;
            };
            if (state.is_none_or(|value| ramps_match(&current, &value.applied))
                && current != original)
                && !context.write(&original)
            {
                complete = false;
                continue;
            }
            let _ = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, CONFIG, &key) };
            self.0.remove(&name);
        }
        if complete && self.0.is_empty() {
            let _ = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, CONFIG, DIRTY) };
            true
        } else {
            false
        }
    }
}

fn kelvin(temperature: f64) -> [f64; 3] {
    let t = temperature / 100.0;
    let red = if t <= 66.0 {
        255.0
    } else {
        329.698727446 * (t - 60.0).powf(-0.1332047592)
    };
    let green = if t <= 66.0 {
        99.4708025861 * t.ln() - 161.1195681661
    } else {
        288.1221695283 * (t - 60.0).powf(-0.0755148492)
    };
    let blue = if t >= 66.0 {
        255.0
    } else if t <= 19.0 {
        0.0
    } else {
        138.5177312231 * (t - 10.0).ln() - 305.0447927307
    };
    [red, green, blue].map(|factor| factor.clamp(0.0, 255.0) / 255.0)
}

fn build_ramp(original: &GammaRamp, multipliers: [f64; 3]) -> GammaRamp {
    let mut ramp = *original;
    for (channel, factor) in ramp.chunks_mut(CHANNEL_VALUES).zip(multipliers) {
        for value in channel {
            *value = (f64::from(*value) * factor).round_ties_even() as u16;
        }
    }
    ramp
}

fn ramps_match(a: &GammaRamp, b: &GammaRamp) -> bool {
    a.iter()
        .zip(b)
        .all(|(&left, &right)| left.abs_diff(right) <= 256)
}

fn apply_best(
    context: &DisplayContext,
    original: &GammaRamp,
    multipliers: [f64; 3],
) -> Option<GammaRamp> {
    let ramp = build_ramp(original, multipliers);
    if context.write(&ramp) {
        return Some(ramp);
    }
    // Drivers may accept a weaker setting when they reject the full table.
    let (mut low, mut high) = (0.0, 1.0);
    let mut best = None;
    for _ in 0..7 {
        let strength = f64::midpoint(low, high);
        let ramp = build_ramp(
            original,
            multipliers.map(|factor| 1.0 - (1.0 - factor) * strength),
        );
        if context.write(&ramp) {
            low = strength;
            best = Some(ramp);
        } else {
            high = strength;
        }
    }
    best
}

struct DisplayContext(HDC);

impl DisplayContext {
    fn open(device: &str) -> Option<Self> {
        let device = HSTRING::from(device);
        let dc = unsafe { CreateDCW(w!("DISPLAY"), &device, PCWSTR::null(), None) };
        (!dc.0.is_null()).then(|| Self(dc))
    }

    fn read(&self) -> Option<GammaRamp> {
        let mut ramp: GammaRamp = [0; 3 * CHANNEL_VALUES];
        unsafe { GetDeviceGammaRamp(self.0, &mut ramp) }
            .as_bool()
            .then_some(ramp)
    }

    fn write(&self, ramp: &GammaRamp) -> bool {
        unsafe { SetDeviceGammaRamp(self.0, ramp) }.as_bool()
    }
}

impl Drop for DisplayContext {
    fn drop(&mut self) {
        let _ = unsafe { DeleteDC(self.0) };
    }
}

// The SDK's gamma-ramp calls are not currently exposed by windows-rs.
#[link(name = "gdi32")]
unsafe extern "system" {
    fn GetDeviceGammaRamp(dc: HDC, ramp: *mut GammaRamp) -> BOOL;
    fn SetDeviceGammaRamp(dc: HDC, ramp: *const GammaRamp) -> BOOL;
}
