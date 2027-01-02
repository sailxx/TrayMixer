use std::collections::HashMap;

#[path = "battery_tray.rs"]
mod tray;
pub use tray::{BatteryTray, Placement, find_placement};

use windows::{
    Devices::Enumeration::{DeviceInformation, DeviceInformationKind},
    Foundation::IPropertyValue,
    Win32::{
        Devices::{
            DeviceAndDriverInstallation::{
                CM_GETIDLIST_FILTER_ENUMERATOR, CM_GETIDLIST_FILTER_PRESENT,
                CM_Get_DevNode_PropertyW, CM_Get_Device_ID_List_SizeW, CM_Get_Device_ID_ListW,
                CM_LOCATE_DEVNODE_NORMAL, CM_Locate_DevNodeW, CR_BUFFER_SMALL, CR_SUCCESS,
            },
            Properties::{DEVPROP_TYPE_BYTE, DEVPROP_TYPE_GUID, DEVPROPTYPE},
        },
        Foundation::DEVPROPKEY,
        System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS},
    },
    core::{GUID, HSTRING, Interface, PCWSTR, Result, w},
};

const BATTERY_LEVEL: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x104ea319_6ee2_4701_bd47_8ddbf425bbe5),
    pid: 2,
};
const CONTAINER_ID: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x8c7ed206_3f8a_4827_b3ab_ae9e1faefc6c),
    pid: 2,
};
const CLASS_GUID: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
    pid: 10,
};
const KEYBOARD_CLASS: GUID = GUID::from_u128(0x4d36e96b_e325_11ce_bfc1_08002be10318);
const MOUSE_CLASS: GUID = GUID::from_u128(0x4d36e96f_e325_11ce_bfc1_08002be10318);
const ADDRESS: &str = "System.Devices.Aep.DeviceAddress";
const AEP_CONTAINER: &str = "System.Devices.Aep.ContainerId";
const APPEARANCE: &str = "System.Devices.Aep.Bluetooth.Le.Appearance";
const MAJOR: &str = "System.Devices.Aep.Bluetooth.Cod.Major";
const MINOR: &str = "System.Devices.Aep.Bluetooth.Cod.Minor";
const CONNECTED_BLUETOOTH: &str = concat!(
    "System.Devices.Aep.IsConnected:=System.StructuredQueryType.Boolean#True AND ",
    "(System.Devices.Aep.ProtocolId:=\"{e0cbf06c-cd8b-4647-bb8a-263b43f0f974}\" OR ",
    "System.Devices.Aep.ProtocolId:=\"{bb7bb05e-5972-42b5-94fc-76eaa7084d49}\")",
);

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum WirelessKind {
    Other,
    Mouse,
    Keyboard,
    Headphones,
}

#[derive(Clone, PartialEq, Eq)]
pub struct WirelessCharge {
    pub name: String,
    pub kind: WirelessKind,
    pub percent: u8,
}

pub const SYSTEM_BATTERY: GUID = GUID::from_u128(0x61dad437_d13e_46a2_8c51_ef79d70de413);

pub fn read_system(russian: bool) -> Option<WirelessCharge> {
    let mut status = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut status) }.ok()?;
    // Bit 7 means no system battery. A percentage of 255 means unknown.
    if status.BatteryFlag & 128 != 0 || status.BatteryLifePercent > 100 {
        return None;
    }
    Some(WirelessCharge {
        name: if russian {
            "Батарея компьютера"
        } else {
            "Computer battery"
        }
        .into(),
        kind: WirelessKind::Other,
        percent: status.BatteryLifePercent,
    })
}

pub fn read_headsets<'a>(ids: impl IntoIterator<Item = &'a str>) -> HashMap<String, u8> {
    let mut ids = ids.into_iter().peekable();
    if ids.peek().is_none() {
        return HashMap::new();
    }
    let levels = read_levels(None);
    if levels.is_empty() {
        return HashMap::new();
    }
    ids.filter_map(|id| {
        let endpoint = HSTRING::from(format!("SWD\\MMDEVAPI\\{id}"));
        let node = locate_node(PCWSTR(endpoint.as_ptr()))?;
        Some((format!("dev:{id}"), *levels.get(&container(node)?)?))
    })
    .collect()
}

/// Enumerates connected wireless devices. Use a worker initialized for COM.
pub fn read_connected() -> Result<HashMap<GUID, WirelessCharge>> {
    let mut by_address = HashMap::new();
    let levels = read_levels(Some(&mut by_address));
    if levels.is_empty() {
        return Ok(HashMap::new());
    }

    let properties = [ADDRESS, AEP_CONTAINER, APPEARANCE, MAJOR, MINOR]
        .into_iter()
        .map(HSTRING::from)
        .collect::<Vec<_>>();
    let endpoints = DeviceInformation::FindAllAsyncWithKindAqsFilterAndAdditionalProperties(
        &HSTRING::from(CONNECTED_BLUETOOTH),
        &windows_collections::IIterable::<HSTRING>::from(properties),
        DeviceInformationKind::AssociationEndpoint,
    )?
    .join()?;
    let mut result = HashMap::<GUID, WirelessCharge>::new();
    for endpoint in endpoints {
        let Ok(props) = endpoint.Properties() else {
            continue;
        };
        let property = |name| -> Option<IPropertyValue> {
            props.Lookup(&HSTRING::from(name)).ok()?.cast().ok()
        };
        let address = property(ADDRESS).and_then(|value| value.GetString().ok());
        let aep_container = property(AEP_CONTAINER).and_then(|value| value.GetGuid().ok());
        let mapped_container = address.as_ref().and_then(|address| {
            let address = address
                .to_string_lossy()
                .replace([':', '-'], "")
                .to_ascii_uppercase();
            by_address
                .get(&address)
                .filter(|id| levels.contains_key(id))
                .copied()
        });
        let Some(container) = mapped_container.or(aep_container) else {
            continue;
        };
        let Some(&percent) = levels.get(&container) else {
            continue;
        };
        let ushort = |name| {
            property(name)
                .and_then(|value| value.GetUInt16().ok())
                .unwrap_or_default()
        };
        let kind = classify(ushort(APPEARANCE), ushort(MAJOR), ushort(MINOR));
        if result
            .get(&container)
            .is_none_or(|charge| kind > charge.kind)
        {
            let name = endpoint.Name().unwrap_or_default().to_string_lossy();
            result.insert(
                container,
                WirelessCharge {
                    kind,
                    name,
                    percent,
                },
            );
        }
    }
    add_hid_kinds(&mut result);
    Ok(result)
}

fn classify(appearance: u16, major: u16, minor: u16) -> WirelessKind {
    match (appearance, major, minor) {
        (0x03c1, _, _) => WirelessKind::Keyboard,
        (0x03c2 | 0x03c9, _, _) => WirelessKind::Mouse,
        (appearance, _, _) if appearance >> 6 == 0x25 => WirelessKind::Headphones,
        (_, 4, 1 | 2 | 6) => WirelessKind::Headphones,
        (_, 5, minor) if minor & 0x10 != 0 => WirelessKind::Keyboard,
        (_, 5, minor) if minor & 0x20 != 0 => WirelessKind::Mouse,
        _ => WirelessKind::Other,
    }
}

fn add_hid_kinds(charges: &mut HashMap<GUID, WirelessCharge>) {
    if charges
        .values()
        .all(|charge| charge.kind != WirelessKind::Other)
    {
        return;
    }
    for id in present_ids(w!("HID")) {
        let Some(node) = locate_node(PCWSTR(id.as_ptr())) else {
            continue;
        };
        let Some(charge) = container(node).and_then(|container| charges.get_mut(&container)) else {
            continue;
        };
        let kind = match read_property(node, &CLASS_GUID, DEVPROP_TYPE_GUID).map(parse_guid) {
            Some(KEYBOARD_CLASS) => WirelessKind::Keyboard,
            Some(MOUSE_CLASS) => WirelessKind::Mouse,
            _ => WirelessKind::Other,
        };
        charge.kind = charge.kind.max(kind);
    }
}

fn read_levels(mut by_address: Option<&mut HashMap<String, GUID>>) -> HashMap<GUID, u8> {
    let mut levels = HashMap::new();
    for (enumerator, len) in [(w!("BTHLE"), 5), (w!("BTHENUM"), 7), (w!("BTHLEENUM"), 9)] {
        for id in present_ids(enumerator) {
            let address = by_address.as_ref().and_then(|_| address_from_id(&id, len));
            let Some(node) = locate_node(PCWSTR(id.as_ptr())) else {
                continue;
            };
            let percent = read_property::<1>(node, &BATTERY_LEVEL, DEVPROP_TYPE_BYTE)
                .map(|buffer| buffer[0])
                .filter(|percent| *percent <= 100);
            if percent.is_none() && address.is_none() {
                continue;
            }
            let Some(container) = container(node) else {
                continue;
            };
            if let Some(percent) = percent {
                levels.entry(container).or_insert(percent);
            }
            if let (Some(address), Some(addresses)) = (address, by_address.as_mut()) {
                if percent.is_some() {
                    addresses.insert(address, container);
                } else {
                    addresses.entry(address).or_insert(container);
                }
            }
        }
    }
    levels
}

fn address_from_id(id: &[u16], enumerator_len: usize) -> Option<String> {
    let start = enumerator_len + 1;
    let prefix = id.get(start..start + 4)?;
    let address = id.get(start + 4..start + 16)?;
    if id.get(start + 16).copied() != Some(u16::from(b'\\'))
        || !String::from_utf16(prefix)
            .ok()?
            .eq_ignore_ascii_case("DEV_")
    {
        return None;
    }
    Some(String::from_utf16(address).ok()?.to_ascii_uppercase())
}

fn present_ids(filter: PCWSTR) -> Vec<Vec<u16>> {
    let flags = CM_GETIDLIST_FILTER_ENUMERATOR | CM_GETIDLIST_FILTER_PRESENT;
    // PnP can grow the multi-string buffer between the size request and its read.
    for _ in 0..3 {
        let mut length = 0;
        let status = unsafe { CM_Get_Device_ID_List_SizeW(&mut length, filter, flags) };
        if status != CR_SUCCESS || length < 2 {
            break;
        }
        let mut buffer = vec![0_u16; length as usize];
        match unsafe { CM_Get_Device_ID_ListW(filter, &mut buffer, flags) } {
            CR_BUFFER_SMALL => continue,
            CR_SUCCESS => {
                return buffer
                    .split_inclusive(|unit| *unit == 0)
                    .take_while(|id| id != &[0])
                    .filter(|id| id.last() == Some(&0))
                    .map(<[u16]>::to_vec)
                    .collect();
            }
            _ => break,
        }
    }
    Vec::new()
}

fn locate_node(id: PCWSTR) -> Option<u32> {
    let mut node = 0;
    let status = unsafe { CM_Locate_DevNodeW(&mut node, id, CM_LOCATE_DEVNODE_NORMAL) };
    (status == CR_SUCCESS).then_some(node)
}

fn read_property<const N: usize>(
    node: u32,
    key: &DEVPROPKEY,
    expected: DEVPROPTYPE,
) -> Option<[u8; N]> {
    let mut bytes = [0; N];
    let mut size = N as u32;
    let mut kind = DEVPROPTYPE::default();
    let status = unsafe {
        CM_Get_DevNode_PropertyW(node, key, &mut kind, Some(bytes.as_mut_ptr()), &mut size, 0)
    };
    (status == CR_SUCCESS && kind == expected && size == N as u32).then_some(bytes)
}

fn parse_guid(bytes: [u8; 16]) -> GUID {
    GUID::from_values(
        u32::from_le_bytes(bytes[..4].try_into().unwrap()),
        u16::from_le_bytes(bytes[4..6].try_into().unwrap()),
        u16::from_le_bytes(bytes[6..8].try_into().unwrap()),
        bytes[8..].try_into().unwrap(),
    )
}

fn container(node: u32) -> Option<GUID> {
    read_property(node, &CONTAINER_ID, DEVPROP_TYPE_GUID)
        .map(parse_guid)
        .filter(|guid| *guid != GUID::zeroed())
}
