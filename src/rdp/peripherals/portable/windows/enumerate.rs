//! Only use the WPD device-interface class. The selected SetupAPI path is local only.
use super::super::{Local, media_ids};
use rustrdp::pnp;
use sha2::{Digest, Sha256};
use std::ptr;
use windows_sys::Win32::Devices::{
    DeviceAndDriverInstallation::*, PortableDevices::GUID_DEVINTERFACE_WPD,
};

struct List(HDEVINFO);
impl Drop for List {
    fn drop(&mut self) {
        // SAFETY: List takes ownership only after successful SetupDiGetClassDevsW.
        unsafe {
            SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}
fn properties(list: &List, item: &SP_DEVINFO_DATA, property: u32) -> Vec<String> {
    let mut buffer = [0u16; 4096];
    let mut got = 0;
    // SAFETY: the fixed, aligned buffer is sized in bytes and checked on return.
    if unsafe {
        SetupDiGetDeviceRegistryPropertyW(
            list.0,
            item,
            property,
            ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer) as u32,
            &mut got,
        )
    } == 0
        || !got.is_multiple_of(2)
    {
        return Vec::new();
    }
    buffer
        .get(..got as usize / 2)
        .unwrap_or_default()
        .split(|&v| v == 0)
        .take_while(|v| !v.is_empty())
        .filter_map(|v| String::from_utf16(v).ok())
        .filter(|s| s.len() <= 512 && !s.chars().any(char::is_control))
        .take(64)
        .collect()
}
fn describe(list: &List, data: &SP_DEVICE_INTERFACE_DATA) -> Option<Local> {
    let mut item = SP_DEVINFO_DATA {
        cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
        ..Default::default()
    };
    let mut buffer = [0u32; 2048];
    let detail = buffer
        .as_mut_ptr()
        .cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
    // SAFETY: detail is a variable-sized SetupAPI struct starting with DWORD
    // cbSize, then the UTF-16 device path. Keep its allocation alive throughout.
    let path = unsafe {
        (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
        if SetupDiGetDeviceInterfaceDetailW(
            list.0,
            data,
            detail,
            size_of_val(&buffer) as u32,
            ptr::null_mut(),
            &mut item,
        ) == 0
        {
            return None;
        }
        let rest = std::slice::from_raw_parts(
            buffer.as_ptr().add(1).cast::<u16>(),
            (buffer.len() - 1) * 2,
        );
        rest[..=rest.iter().position(|&c| c == 0)?].to_vec()
    };
    let hardware = properties(list, &item, SPDRP_HARDWAREID);
    let compatible = properties(list, &item, SPDRP_COMPATIBLEIDS);
    if !media_ids(&hardware, &compatible) {
        return None;
    }
    let description = properties(list, &item, SPDRP_FRIENDLYNAME)
        .into_iter()
        .next()
        .or_else(|| properties(list, &item, SPDRP_DEVICEDESC).into_iter().next())
        .unwrap_or_else(|| "MTP/PTP".to_owned());
    let token = hex::encode(Sha256::digest(
        path.iter()
            .flat_map(|u| u.to_le_bytes())
            .collect::<Vec<_>>(),
    ));
    let g = GUID_DEVINTERFACE_WPD;
    let mut bytes = [0u8; 16];
    bytes[..4].copy_from_slice(&g.data1.to_le_bytes());
    bytes[4..6].copy_from_slice(&g.data2.to_le_bytes());
    bytes[6..8].copy_from_slice(&g.data3.to_le_bytes());
    bytes[8..].copy_from_slice(&g.data4);
    Some(Local {
        token,
        path,
        wire: pnp::Device {
            id: 0,
            interfaces: vec![bytes],
            hardware,
            compatible,
            description,
        },
    })
}

pub(super) fn scan() -> Vec<Local> {
    let mut devices = vec![];
    // SAFETY: SetupAPI returns a process-local set. Only present WPD device
    // interfaces are enumerated and indices are bounded.
    unsafe {
        let raw = SetupDiGetClassDevsW(
            &GUID_DEVINTERFACE_WPD,
            ptr::null(),
            ptr::null_mut(),
            DIGCF_DEVICEINTERFACE | DIGCF_PRESENT,
        );
        if raw == -1 {
            return devices;
        }
        let list = List(raw);
        for index in 0..256 {
            let mut item = SP_DEVICE_INTERFACE_DATA {
                cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                ..Default::default()
            };
            if SetupDiEnumDeviceInterfaces(
                list.0,
                ptr::null(),
                &GUID_DEVINTERFACE_WPD,
                index,
                &mut item,
            ) == 0
            {
                break;
            }
            if let Some(local) = describe(&list, &item) {
                devices.push(local);
            }
        }
    }
    devices
}
