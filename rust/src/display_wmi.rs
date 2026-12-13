use windows::{
    Win32::System::{
        Com::{
            CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
            CoSetProxyBlanket, CoUninitialize, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL,
            RPC_C_IMP_LEVEL_IMPERSONATE,
        },
        Variant::{VARENUM, VARIANT, VARIANT_0_0_0, VT_BSTR, VT_I4, VT_UI1, VT_UI4, VariantClear},
        Wmi::*,
    },
    core::{BSTR, PCWSTR, w},
};

const RPC_C_AUTHN_WINNT: u32 = 10;
const RPC_C_AUTHZ_NONE: u32 = 0;
const QUERY_TIMEOUT_MS: i32 = 1_000;

pub(super) struct Connection {
    services: IWbemServices,
    _apartment: Apartment,
}

impl Connection {
    pub(super) fn open() -> Option<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
            let apartment = Apartment;
            let locator: IWbemLocator =
                CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER).ok()?;
            let empty = BSTR::new();
            let services = locator
                .ConnectServer(
                    &BSTR::from("ROOT\\WMI"),
                    &empty,
                    &empty,
                    &empty,
                    WBEM_FLAG_CONNECT_USE_MAX_WAIT.0,
                    &empty,
                    None,
                )
                .ok()?;
            CoSetProxyBlanket(
                &services,
                RPC_C_AUTHN_WINNT,
                RPC_C_AUTHZ_NONE,
                PCWSTR::null(),
                RPC_C_AUTHN_LEVEL_CALL,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                EOAC_NONE,
            )
            .ok()?;
            Some(Self {
                services,
                _apartment: apartment,
            })
        }
    }

    pub(super) fn brightness(&self) -> Option<u32> {
        let query =
            self.query("SELECT CurrentBrightness FROM WmiMonitorBrightness WHERE Active=TRUE")?;
        let monitor = query_next(&query)?;
        let value = Value::get(&monitor, w!("CurrentBrightness"))?;
        value.number().filter(|value| *value <= 100)
    }

    pub(super) fn set_brightness(&self, percent: u32) -> bool {
        let Some(params) = self.brightness_parameters(percent) else {
            return false;
        };
        let Some(monitors) = self.query("SELECT * FROM WmiMonitorBrightnessMethods") else {
            return false;
        };
        let method = BSTR::from("WmiSetBrightness");
        let mut applied = false;
        while let Some(monitor) = query_next(&monitors) {
            let Some(path) = Value::get(&monitor, w!("__PATH")) else {
                continue;
            };
            let Some(path) = path.bstr() else { continue };
            let result = unsafe {
                self.services.ExecMethod(
                    path,
                    &method,
                    WBEM_FLAG_BIDIRECTIONAL,
                    None,
                    &params,
                    None,
                    None,
                )
            };
            applied |= result.is_ok();
        }
        applied
    }

    fn query(&self, query: &str) -> Option<IEnumWbemClassObject> {
        let flags =
            WBEM_GENERIC_FLAG_TYPE(WBEM_FLAG_FORWARD_ONLY.0 | WBEM_FLAG_RETURN_IMMEDIATELY.0);
        unsafe {
            self.services
                .ExecQuery(&BSTR::from("WQL"), &BSTR::from(query), flags, None)
                .ok()
        }
    }

    fn brightness_parameters(&self, percent: u32) -> Option<IWbemClassObject> {
        unsafe {
            let mut class = None;
            self.services
                .GetObject(
                    &BSTR::from("WmiMonitorBrightnessMethods"),
                    WBEM_FLAG_BIDIRECTIONAL,
                    None,
                    Some(&mut class),
                    None,
                )
                .ok()?;
            let mut method = None;
            class?
                .GetMethod(w!("WmiSetBrightness"), 0, &mut method, std::ptr::null_mut())
                .ok()?;
            let params = method?.SpawnInstance(0).ok()?;
            let timeout = Value::new(VT_I4, VARIANT_0_0_0 { lVal: 1 });
            let brightness = Value::new(
                VT_UI1,
                VARIANT_0_0_0 {
                    bVal: percent.min(100) as u8,
                },
            );
            params.Put(w!("Timeout"), 0, &timeout.0, 0).ok()?;
            params.Put(w!("Brightness"), 0, &brightness.0, 0).ok()?;
            Some(params)
        }
    }
}

fn query_next(objects: &IEnumWbemClassObject) -> Option<IWbemClassObject> {
    let mut batch = [None];
    let mut returned = 0;
    unsafe {
        objects
            .Next(QUERY_TIMEOUT_MS, &mut batch, &mut returned)
            .ok()
            .ok()?
    };
    batch[0].take()
}

struct Apartment;

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

#[derive(Default)]
struct Value(VARIANT);

impl Value {
    fn new(kind: VARENUM, raw: VARIANT_0_0_0) -> Self {
        let mut value = Self::default();
        unsafe {
            let data = &mut *value.0.Anonymous.Anonymous;
            data.vt = kind;
            data.Anonymous = raw;
        }
        value
    }

    fn get(object: &IWbemClassObject, property: PCWSTR) -> Option<Self> {
        let mut value = Self::default();
        unsafe { object.Get(property, 0, &mut value.0, None, None).ok()? };
        Some(value)
    }

    fn number(&self) -> Option<u32> {
        unsafe {
            let data = &*self.0.Anonymous.Anonymous;
            match data.vt {
                VT_UI1 => Some(u32::from(data.Anonymous.bVal)),
                VT_I4 => u32::try_from(data.Anonymous.lVal).ok(),
                VT_UI4 => Some(data.Anonymous.ulVal),
                _ => None,
            }
        }
    }

    fn bstr(&self) -> Option<&BSTR> {
        unsafe {
            let data = &*self.0.Anonymous.Anonymous;
            (data.vt == VT_BSTR).then(|| &*data.Anonymous.bstrVal)
        }
    }
}

impl Drop for Value {
    fn drop(&mut self) {
        let _ = unsafe { VariantClear(&mut self.0) };
    }
}
