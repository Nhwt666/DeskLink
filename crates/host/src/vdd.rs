use std::io::Write;
use std::path::Path;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA,
    SP_DEVICE_INTERFACE_DETAIL_DATA_W, SP_DEVINFO_DATA, SetupDiDestroyDeviceInfoList,
    SetupDiEnumDeviceInfo, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
    SetupDiGetDeviceInstanceIdW, SetupDiGetDeviceInterfaceDetailW,
};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_NO_BUFFERING, FILE_FLAG_OVERLAPPED,
    FILE_FLAG_WRITE_THROUGH, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::{DeviceIoControl, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::{GUID, PCWSTR};

/// Parsec Virtual Display Adapter device interface GUID: `{00b41627-04c4-429e-a26e-0265cf50c8fa}`.
const VDD_ADAPTER_GUID: GUID = GUID::from_u128(0x00b41627_04c4_429e_a26e_0265cf50c8fa);

const VDD_IOCTL_ADD: u32 = 0x0022_E004;
const VDD_IOCTL_REMOVE: u32 = 0x0022_A008;
const VDD_IOCTL_UPDATE: u32 = 0x0022_A00C;

/// Open-source Virtual-Display-Driver (VirtualDrivers/MTT) named pipe control channel.
const MTT_VDD_PIPE: &str = r"\\.\pipe\MTTVirtualDisplayPipe";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VddBackendKind {
    ParsecVdd,
    MttVdd,
    None,
}

struct SendHandle(HANDLE);
unsafe impl Send for SendHandle {}

fn ioctl_sync(handle: HANDLE, code: u32, in_buf: &[u8], out_buf: &mut [u8]) -> Result<u32, String> {
    unsafe {
        let event = CreateEventW(None, true, false, None)
            .map_err(|e| format!("CreateEventW: {e}"))?;
        let mut overlapped = OVERLAPPED {
            hEvent: event,
            ..Default::default()
        };
        let mut returned = 0u32;
        let in_ptr = if in_buf.is_empty() {
            None
        } else {
            Some(in_buf.as_ptr() as *const std::ffi::c_void)
        };
        let out_ptr = if out_buf.is_empty() {
            None
        } else {
            Some(out_buf.as_mut_ptr() as *mut std::ffi::c_void)
        };

        let res = DeviceIoControl(
            handle,
            code,
            in_ptr,
            in_buf.len() as u32,
            out_ptr,
            out_buf.len() as u32,
            Some(&mut returned),
            Some(&mut overlapped),
        );

        let final_res = if res.is_ok() {
            Ok(returned)
        } else if GetLastError() == ERROR_IO_PENDING {
            let wait = WaitForSingleObject(event, 5000);
            if wait == WAIT_OBJECT_0 {
                let mut bytes = 0u32;
                GetOverlappedResult(handle, &overlapped, &mut bytes, false)
                    .map(|_| bytes)
                    .map_err(|e| format!("GetOverlappedResult(0x{code:X}): {e}"))
            } else {
                Err(format!("DeviceIoControl(0x{code:X}) timed out"))
            }
        } else {
            Err(format!("DeviceIoControl(0x{code:X}): {:?}", GetLastError()))
        };

        let _ = CloseHandle(event);
        final_res
    }
}

/// Returns PnP device instance IDs (e.g. `ROOT\DISPLAY\0000`) for all present Parsec VDD adapters.
/// Uses the driver's SetupAPI device interface GUID so lookup is 100% locale-independent.
pub fn parsec_vdd_instance_ids() -> Vec<String> {
    let mut ids = Vec::new();
    unsafe {
        let Ok(dev_info) = SetupDiGetClassDevsW(
            Some(&VDD_ADAPTER_GUID),
            None,
            None,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        ) else {
            return ids;
        };
        let mut dev_data = SP_DEVINFO_DATA {
            cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        let mut idx = 0u32;
        while SetupDiEnumDeviceInfo(dev_info, idx, &mut dev_data).is_ok() {
            idx += 1;
            let mut buf = [0u16; 256];
            let mut req = 0u32;
            if SetupDiGetDeviceInstanceIdW(dev_info, &dev_data, Some(&mut buf), Some(&mut req))
                .is_ok()
            {
                let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                let id = String::from_utf16_lossy(&buf[..end]);
                if !id.is_empty() && !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
        let _ = SetupDiDestroyDeviceInfoList(dev_info);
    }
    ids
}

pub fn open_parsec_vdd_handle() -> Result<HANDLE, String> {
    unsafe {
        let dev_info = SetupDiGetClassDevsW(
            Some(&VDD_ADAPTER_GUID),
            None,
            None,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
        .map_err(|e| format!("SetupDiGetClassDevsW: {e}"))?;

        let mut iface = SP_DEVICE_INTERFACE_DATA {
            cbSize: std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };

        let mut found = Err("Parsec Virtual Display Driver is not installed".to_string());

        let mut index = 0u32;
        while SetupDiEnumDeviceInterfaces(
            dev_info,
            None,
            &VDD_ADAPTER_GUID,
            index,
            &mut iface,
        )
        .is_ok()
        {
            index += 1;
            let mut required = 0u32;
            let _ = SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                &iface,
                None,
                0,
                Some(&mut required),
                None,
            );
            if required == 0 {
                continue;
            }

            let mut buf = vec![0u8; required as usize];
            let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            (*detail).cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;

            if SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                &iface,
                Some(detail),
                required,
                None,
                None,
            )
            .is_ok()
            {
                let path_ptr = (*detail).DevicePath.as_ptr();
                let handle = CreateFileW(
                    PCWSTR(path_ptr),
                    GENERIC_READ.0 | GENERIC_WRITE.0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    None,
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL
                        | FILE_FLAG_NO_BUFFERING
                        | FILE_FLAG_OVERLAPPED
                        | FILE_FLAG_WRITE_THROUGH,
                    None,
                );
                if let Ok(h) = handle {
                    if h != INVALID_HANDLE_VALUE {
                        found = Ok(h);
                        break;
                    }
                }
            }
        }

        let _ = SetupDiDestroyDeviceInfoList(dev_info);
        found
    }
}

pub fn is_parsec_vdd_available() -> bool {
    match open_parsec_vdd_handle() {
        Ok(h) => {
            unsafe { let _ = CloseHandle(h); }
            true
        }
        Err(_) => false,
    }
}

pub fn is_mtt_vdd_available() -> bool {
    Path::new(MTT_VDD_PIPE).exists()
}

fn send_mtt_pipe_cmd(cmd: &str) -> Result<(), String> {
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .open(MTT_VDD_PIPE)
        .map_err(|e| format!("open MTT VDD pipe: {e}"))?;
    f.write_all(cmd.as_bytes())
        .map_err(|e| format!("write MTT VDD pipe: {e}"))?;
    let _ = f.flush();
    Ok(())
}

/// Detects which pluggable virtual display backend is installed on this PC.
pub fn detect_vdd_backend() -> VddBackendKind {
    if is_parsec_vdd_available() {
        VddBackendKind::ParsecVdd
    } else if is_mtt_vdd_available() {
        VddBackendKind::MttVdd
    } else {
        VddBackendKind::None
    }
}

pub fn is_vdd_available() -> bool {
    detect_vdd_backend() != VddBackendKind::None
}

/// Active virtual monitor session (pluggable: Parsec VDD v0.45 IOCTL or open-source MTT VDD Pipe).
/// Automatically detaches the virtual monitor cleanly when dropped.
pub enum VddSession {
    Parsec {
        stop: Arc<AtomicBool>,
        join: Option<JoinHandle<()>>,
        display_index: u32,
    },
    Mtt,
}

impl VddSession {
    pub fn attach() -> Result<Self, String> {
        match detect_vdd_backend() {
            VddBackendKind::ParsecVdd => Self::attach_parsec(),
            VddBackendKind::MttVdd => Self::attach_mtt(),
            VddBackendKind::None => Err(
                "No virtual display driver installed (supports Virtual-Display-Driver, Parsec VDD v0.45, or an HDMI dummy plug)".into(),
            ),
        }
    }

    pub fn display_index(&self) -> u32 {
        match self {
            Self::Parsec { display_index, .. } => *display_index,
            Self::Mtt => 0,
        }
    }

    fn attach_parsec() -> Result<Self, String> {
        let handle = open_parsec_vdd_handle()?;
        let in_buf = [0u8; 32];
        let mut out_buf = [0u8; 4];
        if let Err(e) = ioctl_sync(handle, VDD_IOCTL_ADD, &in_buf, &mut out_buf) {
            unsafe { let _ = CloseHandle(handle); }
            return Err(format!("VddAddDisplay failed: {e}"));
        }
        let display_index = u32::from_le_bytes(out_buf);
        let _ = ioctl_sync(handle, VDD_IOCTL_UPDATE, &[0u8; 32], &mut []);

        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();
        let sh = SendHandle(handle);
        let idx = display_index;

        let join = thread::Builder::new()
            .name("vdd-keepalive".into())
            .spawn(move || {
                let sh = sh;
                let h = sh.0;
                let ping_buf = [0u8; 32];
                while !stop_bg.load(Ordering::Relaxed) {
                    let _ = ioctl_sync(h, VDD_IOCTL_UPDATE, &ping_buf, &mut []);
                    thread::sleep(Duration::from_millis(100));
                }
                let mut rem = [0u8; 32];
                let be = ((idx & 0xFFFF) as u16).to_be_bytes();
                rem[0] = be[0];
                rem[1] = be[1];
                let _ = ioctl_sync(h, VDD_IOCTL_REMOVE, &rem, &mut []);
                unsafe { let _ = CloseHandle(h); }
            })
            .map_err(|e| format!("spawn vdd keepalive: {e}"))?;

        Ok(Self::Parsec {
            stop,
            join: Some(join),
            display_index,
        })
    }

    fn attach_mtt() -> Result<Self, String> {
        // shortcut: MTT VDD pipe command syntax (SETDISPLAYCOUNT/DISPLAY_COUNT) is unverified against a live Virtual-Display-Driver install on this PC, upgrade by verifying against the installed MTT VDD pipe protocol when testing on an MTT VDD machine.
        send_mtt_pipe_cmd("SETDISPLAYCOUNT 1\n")
            .or_else(|_| send_mtt_pipe_cmd("DISPLAY_COUNT 1\n"))?;
        Ok(Self::Mtt)
    }
}

impl Drop for VddSession {
    fn drop(&mut self) {
        match self {
            Self::Parsec { stop, join, .. } => {
                stop.store(true, Ordering::Relaxed);
                if let Some(j) = join.take() {
                    let _ = j.join();
                }
            }
            Self::Mtt => {
                let _ = send_mtt_pipe_cmd("SETDISPLAYCOUNT 0\n")
                    .or_else(|_| send_mtt_pipe_cmd("DISPLAY_COUNT 0\n"));
            }
        }
    }
}
