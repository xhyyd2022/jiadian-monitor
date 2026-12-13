//! Windows HID 访问层（hid.dll + setupapi）。
//!
//! 和 `winusb.rs` 分工不同：本模块只服务「外设电量」——枚举 HID 集合、按需读产品名、
//! 发 Feature / Output 报告、做带超时的 Input 读。小屏设备走 WinUSB（见 `winusb.rs`），两条路互不相干。
//!
//! 两个关键实现选择：
//!
//! 1. **每个设备开两个句柄**。`HidD_GetFeature` / `HidD_SetFeature` 内部用同步 `DeviceIoControl`，
//!    句柄带 `FILE_FLAG_OVERLAPPED` 时它们会失败；而 `ReadFile` 想要超时又必须用重叠句柄。
//!    所以：`feature` 句柄同步、`io` 句柄重叠，各干各的。
//! 2. **同 VID 常有多个集合**（鼠标 7 字节、键盘 20 字节、厂商私有 64 字节），必须按
//!    `UsagePage / Usage / 各报告长度` 精确区分。这里把端点能力全部暴露给 TOML 的 `match` 判定。

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_DevNode_PropertyW, CM_Get_Parent, CM_NOTIFY_ACTION, CM_NOTIFY_EVENT_DATA,
    CM_NOTIFY_FILTER, CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE, CM_Register_Notification, CR_SUCCESS,
    DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, HCMNOTIFICATION, HDEVINFO, SP_DEVICE_INTERFACE_DATA,
    SP_DEVICE_INTERFACE_DETAIL_DATA_W, SP_DEVINFO_DATA, SetupDiDestroyDeviceInfoList,
    SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
    SetupDiGetDevicePropertyW,
};
use windows_sys::Win32::Devices::HumanInterfaceDevice::{
    HIDD_ATTRIBUTES, HIDP_CAPS, HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetFeature,
    HidD_GetHidGuid, HidD_GetPreparsedData, HidD_GetProductString, HidD_SetFeature, HidP_GetCaps,
    PHIDP_PREPARSED_DATA,
};
use windows_sys::Win32::Devices::Properties::{
    DEVPKEY_Device_BusReportedDeviceDesc, DEVPKEY_Device_ContainerId, DEVPKEY_Device_FriendlyName,
    DEVPKEY_Device_LastArrivalDate, DEVPROP_TYPE_FILETIME, DEVPROP_TYPE_GUID, DEVPROP_TYPE_STRING,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, DEVPROPKEY, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, ReadFile,
    WriteFile,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

const ERROR_NO_MORE_ITEMS: u32 = 259;
const WAIT_OBJECT_0: u32 = 0;
const WAIT_TIMEOUT: u32 = 258;

/// 一个 HID 集合的静态能力，用于和 TOML 的 `match` 比对。
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Endpoint {
    pub path: String,
    /// Windows 设备最近接入时间（FILETIME），0 表示系统未提供。
    pub arrival: u64,
    pub vid: u16,
    pub pid: u16,
    pub version: u16,
    pub usage_page: u16,
    pub usage: u16,
    pub input_len: u16,
    pub output_len: u16,
    pub feature_len: u16,
    pub product: String,
    pub manufacturer: String,
    pub serial: String,
    /// 物理设备身份：Windows 的 `ContainerId`（同一只鼠标的键盘/厂商集合共享同一个 GUID）。
    /// 拿不到时为空串，调用方再退回路径指纹。
    ///
    /// 为什么不用序列号：很多设备根本不报 `iSerialNumber`；而 `ContainerId` 由系统按
    /// 物理设备分配，**恰好就是「两只同型号鼠标是两只」这件事的官方答案**。
    pub container: String,
    /// 读写句柄打开失败的原因（系统独占的鼠标/键盘集合、厂商驱动占着私有接口）。
    /// `None` = 正常，能读能写。
    ///
    /// **为什么要留着它**：以前打开失败直接 `continue`，设备在 `--peripherals-hid`
    /// 里凭空消失，用户只看到「什么都没有」，无法判断是自己的鼠标没插、还是被别的软件占了。
    /// 现在改成「仍然列出来 + 带上原因」，能不能读是后面协议层的事。
    pub open_error: Option<String>,
}

fn to_wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn property<const N: usize>(
    set: HDEVINFO,
    info: &SP_DEVINFO_DATA,
    key: &DEVPROPKEY,
    expected: u32,
) -> Option<[u8; N]> {
    let mut kind = 0;
    let mut buf = [0u8; N];
    let mut need: u32 = 0;
    let ok = unsafe {
        SetupDiGetDevicePropertyW(
            set,
            info,
            key,
            &mut kind,
            buf.as_mut_ptr(),
            buf.len() as u32,
            &mut need,
            0,
        )
    };
    (ok != 0 && kind == expected && need as usize == N).then_some(buf)
}

fn device_container_id(set: HDEVINFO, info: &SP_DEVINFO_DATA) -> String {
    let Some(buf) = property::<16>(set, info, &DEVPKEY_Device_ContainerId, DEVPROP_TYPE_GUID)
    else {
        return String::new();
    };
    let d1 = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    let d2 = u16::from_le_bytes([buf[4], buf[5]]);
    let d3 = u16::from_le_bytes([buf[6], buf[7]]);
    format!(
        "{d1:08x}-{d2:04x}-{d3:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        buf[8], buf[9], buf[10], buf[11], buf[12], buf[13], buf[14], buf[15]
    )
}

fn wide_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len]).trim().to_string()
}

/// 仅查系统已有的 PnP 属性。USB 复合设备的产品名通常在 HID 节点的直接父节点上。
fn pnp_product(devinst: u32) -> String {
    fn text(node: u32, key: &DEVPROPKEY) -> Option<String> {
        let mut buf = [0u16; 256];
        let mut size = std::mem::size_of_val(&buf) as u32;
        let mut kind = 0;
        let rc = unsafe {
            CM_Get_DevNode_PropertyW(node, key, &mut kind, buf.as_mut_ptr().cast(), &mut size, 0)
        };
        if rc != CR_SUCCESS || kind != DEVPROP_TYPE_STRING {
            return None;
        }
        let name = wide_string(&buf);
        (!name.is_empty()).then_some(name)
    }
    text(devinst, &DEVPKEY_Device_BusReportedDeviceDesc)
        .or_else(|| {
            let mut parent = 0;
            if unsafe { CM_Get_Parent(&mut parent, devinst, 0) } != CR_SUCCESS {
                return None;
            }
            text(parent, &DEVPKEY_Device_BusReportedDeviceDesc)
        })
        .or_else(|| text(devinst, &DEVPKEY_Device_FriendlyName))
        .unwrap_or_default()
}

/// 仅供需要 productLike 的后台任务调用。部分接收器一次会阻塞数秒，发现阶段禁止调用。
pub(super) fn read_product(ep: &Endpoint) -> String {
    let Some(file) = open_query(&ep.path) else {
        return String::new();
    };
    let mut buf = [0u16; 128];
    let len_bytes = (buf.len() * 2) as u32;
    let ok = unsafe {
        let ok = HidD_GetProductString(file, buf.as_mut_ptr().cast(), len_bytes);
        CloseHandle(file);
        ok
    };
    if ok { wide_string(&buf) } else { String::new() }
}

fn open_path(path: &str, overlapped: bool) -> Result<HANDLE, String> {
    let w = to_wide(path);
    let h = unsafe {
        CreateFileW(
            w.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null_mut(),
            OPEN_EXISTING,
            if overlapped { FILE_FLAG_OVERLAPPED } else { 0 },
            std::ptr::null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE || h.is_null() {
        let err = unsafe { GetLastError() };
        // 文案跟着 errno 走：5（拒绝访问）和 32（共享冲突）都是「被别的程序占着」，
        // 2 是设备已经拔了。以前不论哪个错误码都写「5 = 被独占」，32 的场景会误导。
        let hint = match err {
            5 => "拒绝访问：多半是被厂商驱动或游戏软件独占",
            32 => "共享冲突：设备正被别的程序占用",
            2 => "设备已不存在（可能已被拔出）",
            3 => "路径不对（设备可能已重新枚举）",
            _ => "系统拒绝打开",
        };
        return Err(format!("打开 HID 设备失败：{err}（{hint}）"));
    }
    Ok(h)
}

/// 只查询、不读写的句柄（`dwDesiredAccess = 0`）。
///
/// 系统独占的鼠标 / 键盘集合用读写方式一定打不开（ERROR_ACCESS_DENIED），但 0 权限能拿到
/// VID:PID / UsagePage / 报告长度 / 产品名 —— 诊断输出够用了。
/// 注意：这种句柄**发不了 Feature/Output 报告**，也读不了 Input，只能用来认设备。
fn open_query(path: &str) -> Option<HANDLE> {
    let w = to_wide(path);
    let h = unsafe {
        CreateFileW(
            w.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null_mut(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE || h.is_null() {
        None
    } else {
        Some(h)
    }
}

fn endpoint_of(
    path: String,
    file: HANDLE,
    open_error: Option<String>,
    container: String,
) -> Option<Endpoint> {
    unsafe {
        let mut attrs = HIDD_ATTRIBUTES {
            Size: std::mem::size_of::<HIDD_ATTRIBUTES>() as u32,
            VendorID: 0,
            ProductID: 0,
            VersionNumber: 0,
        };
        if !HidD_GetAttributes(file, &mut attrs) {
            return None;
        }
        // 0 权限句柄上 PreparsedData 可能拿不到：拿不到就退化成
        // 「只有 VID:PID」的端点，也照样列出来，不静默丢掉。
        let mut usage_page = 0u16;
        let mut usage = 0u16;
        let mut input_len = 0u16;
        let mut output_len = 0u16;
        let mut feature_len = 0u16;
        let mut pp: PHIDP_PREPARSED_DATA = 0;
        if HidD_GetPreparsedData(file, &mut pp) && pp != 0 {
            let mut caps = HIDP_CAPS::default();
            let st = HidP_GetCaps(pp, &mut caps);
            HidD_FreePreparsedData(pp);
            if st >= 0 {
                usage_page = caps.UsagePage;
                usage = caps.Usage;
                input_len = caps.InputReportByteLength;
                output_len = caps.OutputReportByteLength;
                feature_len = caps.FeatureReportByteLength;
            }
        }
        Some(Endpoint {
            path,
            vid: attrs.VendorID,
            pid: attrs.ProductID,
            version: attrs.VersionNumber,
            usage_page,
            usage,
            input_len,
            output_len,
            feature_len,
            container,
            open_error,
            ..Endpoint::default()
        })
    }
}

fn hid_guid() -> windows_sys::core::GUID {
    let mut guid = windows_sys::core::GUID::from_u128(0);
    unsafe { HidD_GetHidGuid(&mut guid) };
    guid
}

// 进程级订阅，回调只递增计数，不触碰轮询线程状态，不做任何 I/O。
static CHANGES: AtomicUsize = AtomicUsize::new(0);

unsafe extern "system" fn on_change(
    _: HCMNOTIFICATION,
    _: *const c_void,
    _: CM_NOTIFY_ACTION,
    _: *const CM_NOTIFY_EVENT_DATA,
    _: u32,
) -> u32 {
    CHANGES.fetch_add(1, Ordering::Relaxed);
    0
}

fn watch_interfaces() {
    static WATCHING: OnceLock<()> = OnceLock::new();
    WATCHING.get_or_init(|| {
        let mut filter = CM_NOTIFY_FILTER {
            cbSize: std::mem::size_of::<CM_NOTIFY_FILTER>() as u32,
            FilterType: CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE,
            ..Default::default()
        };
        filter.u.DeviceInterface.ClassGuid = hid_guid();
        let mut handle = std::ptr::null_mut();
        // 注册失败不影响扫描，调用方有周期性兜底。进程退出时由系统释放订阅。
        unsafe {
            CM_Register_Notification(&filter, std::ptr::null(), Some(on_change), &mut handle)
        };
    });
}

struct Present {
    path: String,
    container: String,
    devinst: u32,
    // 同一路径在两次扫描间拔出又插入时，设备节点编号也可能被 Windows 复用。
    arrival: u64,
}

#[derive(Default)]
pub(super) struct Discovery {
    endpoints: BTreeMap<String, Endpoint>,
    seen: usize,
    scanned: usize,
}

impl Discovery {
    pub(super) fn changed(&mut self) -> bool {
        watch_interfaces();
        let now = CHANGES.load(Ordering::Relaxed);
        let changed = self.seen != now;
        self.seen = now;
        changed
    }

    pub(super) fn scan(&mut self) -> Result<Vec<Endpoint>, String> {
        // 先订阅再取在场列表，扫描期间发生的插拔留给下一轮 changed()。
        watch_interfaces();
        self.seen = CHANGES.load(Ordering::Relaxed);
        let present = present_interfaces()?;
        Ok(self.reconcile(present, inspect))
    }

    fn reconcile(
        &mut self,
        present: Vec<Present>,
        mut probe: impl FnMut(Present) -> Option<Endpoint>,
    ) -> Vec<Endpoint> {
        let changed = self.scanned != self.seen;
        self.scanned = self.seen;
        // 每轮只保留在场的集合。查询失败的接口不缓存，下次仍然可以恢复。
        let mut old = std::mem::take(&mut self.endpoints);
        let mut out = Vec::new();
        for item in present {
            let cached = old.remove(&item.path).filter(|ep| {
                ep.container == item.container
                    && ep.arrival == item.arrival
                    && (item.arrival != 0 || !changed)
            });
            if let Some(ep) = cached.or_else(|| probe(item)) {
                self.endpoints.insert(ep.path.clone(), ep.clone());
                out.push(ep);
            }
        }
        out
    }
}

fn inspect(item: Present) -> Option<Endpoint> {
    // 保留诊断所需的读写权限信息。系统独占的键鼠集合降级成查询句柄。
    let (file, error) = match open_path(&item.path, false) {
        Ok(file) => (file, None),
        Err(e) => (open_query(&item.path)?, Some(e)),
    };
    let ep = endpoint_of(item.path, file, error, item.container);
    unsafe { CloseHandle(file) };
    let mut ep = ep?;
    ep.arrival = item.arrival;
    ep.product = pnp_product(item.devinst);
    Some(ep)
}

/// 诊断命令只枚举一次，无需常驻通知。
pub fn list_endpoints() -> Result<Vec<Endpoint>, String> {
    Ok(present_interfaces()?
        .into_iter()
        .filter_map(inspect)
        .collect())
}

fn present_interfaces() -> Result<Vec<Present>, String> {
    let guid = hid_guid();
    let hdev = unsafe {
        SetupDiGetClassDevsW(
            &guid,
            std::ptr::null(),
            std::ptr::null_mut(),
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    };
    if hdev == -1 {
        return Err(format!("SetupDiGetClassDevsW(HID) 失败：{}", unsafe {
            GetLastError()
        }));
    }
    let mut out = Vec::new();
    let mut idx = 0u32;
    loop {
        let mut did: SP_DEVICE_INTERFACE_DATA = unsafe { std::mem::zeroed() };
        did.cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
        if unsafe { SetupDiEnumDeviceInterfaces(hdev, std::ptr::null(), &guid, idx, &mut did) } == 0
        {
            let err = unsafe { GetLastError() };
            if err != ERROR_NO_MORE_ITEMS {
                unsafe { SetupDiDestroyDeviceInfoList(hdev) };
                return Err(format!("SetupDiEnumDeviceInterfaces(HID) 失败：{err}"));
            }
            break;
        }
        idx += 1;

        let mut need: u32 = 0;
        unsafe {
            SetupDiGetDeviceInterfaceDetailW(
                hdev,
                &did,
                std::ptr::null_mut(),
                0,
                &mut need,
                std::ptr::null_mut(),
            )
        };
        if need < 8 {
            continue;
        }
        // 以 u32 分配保证头部对齐。DevicePath 紧接 cbSize，包含末尾的 NUL。
        let mut buf = vec![0u32; (need as usize).div_ceil(4)];
        buf[0] = std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
        let mut devinfo: SP_DEVINFO_DATA = unsafe { std::mem::zeroed() };
        devinfo.cbSize = std::mem::size_of::<SP_DEVINFO_DATA>() as u32;
        let ok = unsafe {
            SetupDiGetDeviceInterfaceDetailW(
                hdev,
                &did,
                buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W,
                need,
                &mut need,
                &mut devinfo,
            )
        };
        if ok == 0 {
            continue;
        }
        let path = unsafe {
            std::slice::from_raw_parts(buf[1..].as_ptr().cast::<u16>(), (buf.len() - 1) * 2)
        };
        out.push(Present {
            path: wide_string(path),
            container: device_container_id(hdev, &devinfo),
            devinst: devinfo.DevInst,
            arrival: property(
                hdev,
                &devinfo,
                &DEVPKEY_Device_LastArrivalDate,
                DEVPROP_TYPE_FILETIME,
            )
            .map(u64::from_le_bytes)
            .unwrap_or_default(),
        });
    }
    unsafe { SetupDiDestroyDeviceInfoList(hdev) };
    Ok(out)
}

/// 打开的 HID 设备（两个句柄：feature 同步、io 重叠）。
#[allow(dead_code)]
pub struct HidDevice {
    feature_file: HANDLE,
    io_file: HANDLE,
    pub path: String,
    pub input_len: usize,
    pub output_len: usize,
    pub feature_len: usize,
}

// HID 句柄是裸指针，默认非 Send。本模块只在一个采集线程里串行使用它。
unsafe impl Send for HidDevice {}

impl HidDevice {
    pub fn open(ep: &Endpoint) -> Result<HidDevice, String> {
        let feature_file = open_path(&ep.path, false)?;
        let io_file = match open_path(&ep.path, true) {
            Ok(h) => h,
            Err(e) => {
                unsafe { CloseHandle(feature_file) };
                return Err(e);
            }
        };
        Ok(HidDevice {
            feature_file,
            io_file,
            path: ep.path.clone(),
            input_len: ep.input_len as usize,
            output_len: ep.output_len as usize,
            feature_len: ep.feature_len as usize,
        })
    }

    /// 读 Feature 报告。`buf` 长度须等于 FeatureReportByteLength。
    pub fn get_feature(&self, buf: &mut [u8]) -> Result<(), String> {
        let ok = unsafe {
            HidD_GetFeature(
                self.feature_file,
                buf.as_mut_ptr() as *mut c_void,
                buf.len() as u32,
            )
        };
        if !ok {
            return Err(format!("HidD_GetFeature 失败：{}", unsafe {
                GetLastError()
            }));
        }
        Ok(())
    }

    /// 写 Feature 报告。
    pub fn set_feature(&self, buf: &[u8]) -> Result<(), String> {
        let ok = unsafe {
            HidD_SetFeature(
                self.feature_file,
                buf.as_ptr() as *const c_void,
                buf.len() as u32,
            )
        };
        if !ok {
            return Err(format!("HidD_SetFeature 失败：{}", unsafe {
                GetLastError()
            }));
        }
        Ok(())
    }

    /// 写 Output 报告（走中断 OUT 端点）。
    ///
    /// 用 `WriteFile` 而不是 `HidD_SetOutputReport`：后者在部分固件上不触发设备动作，
    /// 而 `WriteFile` 是厂商工具普遍做法。
    pub fn write_output(&self, buf: &[u8]) -> Result<(), String> {
        let ev = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if ev.is_null() {
            return Err("CreateEventW 失败".into());
        }
        let mut ov = OVERLAPPED::default();
        ov.hEvent = ev;
        let mut sent: u32 = 0;
        let ok = unsafe {
            WriteFile(
                self.io_file,
                buf.as_ptr(),
                buf.len() as u32,
                &mut sent,
                &mut ov,
            )
        };
        let res = if ok != 0 {
            Ok(())
        } else {
            let err = unsafe { GetLastError() };
            if err == ERROR_IO_PENDING {
                let w = unsafe { WaitForSingleObject(ev, 1000) };
                if w == WAIT_OBJECT_0 {
                    let mut n: u32 = 0;
                    if unsafe { GetOverlappedResult(self.io_file, &ov, &mut n, 0) } != 0 {
                        Ok(())
                    } else {
                        Err(format!("WriteFile(HID) 完成失败：{}", unsafe {
                            GetLastError()
                        }))
                    }
                } else {
                    unsafe { CancelIoEx(self.io_file, &ov) };
                    Err("WriteFile(HID) 超时".into())
                }
            } else {
                Err(format!("WriteFile(HID) 失败：{err}"))
            }
        };
        unsafe { CloseHandle(ev) };
        res
    }

    /// 读一条 Input 报告，最多等 `timeout_ms`；没数据返回 `Ok(None)`。
    pub fn read_input(&self, timeout_ms: u32) -> Result<Option<Vec<u8>>, String> {
        let n = self.input_len.max(1);
        let mut buf = vec![0u8; n];
        let ev = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if ev.is_null() {
            return Err("CreateEventW 失败".into());
        }
        let mut ov = OVERLAPPED::default();
        ov.hEvent = ev;
        let mut got: u32 = 0;
        let ok = unsafe { ReadFile(self.io_file, buf.as_mut_ptr(), n as u32, &mut got, &mut ov) };
        let res = if ok != 0 {
            Ok((got as usize, true))
        } else {
            let err = unsafe { GetLastError() };
            if err != ERROR_IO_PENDING {
                Err(format!("ReadFile(HID) 失败：{err}"))
            } else {
                let w = unsafe { WaitForSingleObject(ev, timeout_ms) };
                if w == WAIT_OBJECT_0 {
                    let mut cnt: u32 = 0;
                    if unsafe { GetOverlappedResult(self.io_file, &ov, &mut cnt, 0) } != 0 {
                        Ok((cnt as usize, true))
                    } else {
                        let e2 = unsafe { GetLastError() };
                        // 取消/设备断开都会走到这里，视为「没数据」
                        if e2 == 995 || e2 == 1167 || e2 == 31 {
                            Ok((0, false))
                        } else {
                            Err(format!("ReadFile(HID) 完成失败：{e2}"))
                        }
                    }
                } else if w == WAIT_TIMEOUT {
                    unsafe { CancelIoEx(self.io_file, &ov) };
                    // 必须等取消落地，否则这条 OVERLAPPED 还挂在内核里
                    let mut cnt: u32 = 0;
                    unsafe { GetOverlappedResult(self.io_file, &ov, &mut cnt, 1) };
                    Ok((0, false))
                } else {
                    unsafe { CancelIoEx(self.io_file, &ov) };
                    Err(format!("WaitForSingleObject(HID) 返回 {w}"))
                }
            }
        };
        unsafe { CloseHandle(ev) };
        let (cnt, done) = res?;
        if !done || cnt == 0 {
            return Ok(None);
        }
        buf.truncate(cnt.min(n));
        Ok(Some(buf))
    }
}

impl Drop for HidDevice {
    fn drop(&mut self) {
        unsafe {
            if self.io_file != INVALID_HANDLE_VALUE && !self.io_file.is_null() {
                CancelIoEx(self.io_file, std::ptr::null());
                CloseHandle(self.io_file);
            }
            if self.feature_file != INVALID_HANDLE_VALUE && !self.feature_file.is_null() {
                CloseHandle(self.feature_file);
            }
        }
    }
}

#[cfg(test)]
mod discovery_tests {
    use super::*;

    fn node(path: &str, arrival: u64) -> Present {
        Present {
            path: path.into(),
            container: "mouse".into(),
            devinst: 1,
            arrival,
        }
    }

    fn probe(item: Present) -> Option<Endpoint> {
        Some(Endpoint {
            path: item.path,
            arrival: item.arrival,
            container: item.container,
            ..Default::default()
        })
    }

    #[test]
    fn keeps_unchanged_collections_and_forgets_removed_paths() {
        let mut d = Discovery::default();
        let first = d.reconcile(vec![node("a", 1), node("b", 1)], probe);
        let next = d.reconcile(vec![node("b", 1)], |_| panic!("unchanged device reopened"));
        assert_eq!(next, first[1..]);
        let mut opened = Vec::new();
        let now = d.reconcile(vec![node("b", 1), node("a", 1)], |item| {
            opened.push(item.path.clone());
            probe(item)
        });
        assert_eq!(opened, ["a"]);
        assert_eq!(now.len(), 2);
    }

    #[test]
    fn invalidates_same_path_on_reattach_or_container_change() {
        let mut d = Discovery::default();
        d.reconcile(vec![node("a", 1)], probe);
        let newer = d.reconcile(vec![node("a", 2)], probe);
        assert_eq!(newer[0].arrival, 2);
        let mut changed = node("a", 2);
        changed.container = "other".into();
        assert_eq!(d.reconcile(vec![changed], probe)[0].container, "other");
    }

    #[test]
    fn retries_failed_probe_and_rechecks_unstamped_nodes_on_notification() {
        let mut d = Discovery::default();
        assert!(d.reconcile(vec![node("a", 0)], |_| None).is_empty());
        assert_eq!(d.reconcile(vec![node("a", 0)], probe).len(), 1);
        d.seen += 1;
        assert!(d.reconcile(vec![node("a", 0)], |_| None).is_empty());
    }
}
