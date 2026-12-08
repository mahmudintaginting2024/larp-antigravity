//! Dynamic NVIDIA Management Library (`nvml.dll`) telemetry reader.
//!
//! Loaded dynamically at runtime via `LoadLibraryA` / `GetProcAddress` with
//! zero link-time dependency so AMD/Intel GPUs or systems without NVML
//! gracefully return `None`. Designed to be polled only from the background
//! `larp-telemetry` thread (never on a render or recording thread).

use std::ffi::c_void;
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};

const NVML_SUCCESS: i32 = 0;
const NVML_TEMPERATURE_GPU: u32 = 0;
const NVML_CLOCK_GRAPHICS: u32 = 0;

// NVML clocks throttle reason bitmasks (nvml.h).
const THROTTLE_GPU_IDLE: u64 = 0x0000_0000_0000_0001;
const THROTTLE_APPLICATIONS_CLOCKS: u64 = 0x0000_0000_0000_0002;
const THROTTLE_SW_POWER_CAP: u64 = 0x0000_0000_0000_0004;
const THROTTLE_HW_SLOWDOWN: u64 = 0x0000_0000_0000_0008;
const THROTTLE_SYNC_BOOST: u64 = 0x0000_0000_0000_0010;
const THROTTLE_SW_THERMAL: u64 = 0x0000_0000_0000_0020;
const THROTTLE_HW_THERMAL: u64 = 0x0000_0000_0000_0040;
const THROTTLE_HW_POWER_BRAKE: u64 = 0x0000_0000_0000_0080;
const THROTTLE_DISPLAY_CLOCK: u64 = 0x0000_0000_0000_0100;

type NvmlDevice = *mut c_void;

type FnInitV2 = unsafe extern "C" fn() -> i32;
type FnGetHandleByIndexV2 = unsafe extern "C" fn(u32, *mut NvmlDevice) -> i32;
type FnGetTemperature = unsafe extern "C" fn(NvmlDevice, u32, *mut u32) -> i32;
type FnGetPowerUsage = unsafe extern "C" fn(NvmlDevice, *mut u32) -> i32;
type FnGetClockInfo = unsafe extern "C" fn(NvmlDevice, u32, *mut u32) -> i32;
type FnGetThrottleReasons = unsafe extern "C" fn(NvmlDevice, *mut u64) -> i32;

struct NvmlApi {
    _module: HMODULE,
    device: NvmlDevice,
    get_temp: Option<FnGetTemperature>,
    get_power: Option<FnGetPowerUsage>,
    get_clock: Option<FnGetClockInfo>,
    get_throttle: Option<FnGetThrottleReasons>,
}

// SAFETY: NVML device handles and function pointers are thread-safe per NVIDIA NVML docs.
unsafe impl Send for NvmlApi {}
unsafe impl Sync for NvmlApi {}

/// Snapshot of live NVIDIA GPU sensors.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct NvmlSample {
    pub(crate) gpu_temp_c: Option<u32>,
    pub(crate) gpu_power_w: Option<f64>,
    pub(crate) gpu_clock_mhz: Option<u32>,
    pub(crate) gpu_throttle: &'static str,
}

static NVML: OnceLock<Option<NvmlApi>> = OnceLock::new();

unsafe fn load_sym<T>(module: HMODULE, name: &[u8]) -> Option<T> {
    let p = unsafe { GetProcAddress(module, name.as_ptr()) }?;
    Some(unsafe { std::mem::transmute_copy(&p) })
}

fn init_nvml() -> Option<NvmlApi> {
    let candidates: [&[u8]; 2] = [
        b"nvml.dll\0",
        b"C:\\Windows\\System32\\nvml.dll\0",
    ];
    let mut module: HMODULE = std::ptr::null_mut();
    for path in candidates {
        // SAFETY: NUL-terminated static ASCII string.
        let m = unsafe { LoadLibraryA(path.as_ptr()) };
        if !m.is_null() {
            module = m;
            break;
        }
    }
    if module.is_null() {
        return None;
    }
    // SAFETY: valid DLL handle just loaded.
    let init: FnInitV2 = unsafe { load_sym(module, b"nvmlInit_v2\0") }?;
    let get_handle: FnGetHandleByIndexV2 = unsafe { load_sym(module, b"nvmlDeviceGetHandleByIndex_v2\0") }?;
    if unsafe { init() } != NVML_SUCCESS {
        return None;
    }
    let mut device: NvmlDevice = std::ptr::null_mut();
    if unsafe { get_handle(0, &mut device) } != NVML_SUCCESS || device.is_null() {
        return None;
    }
    Some(NvmlApi {
        _module: module,
        device,
        get_temp: unsafe { load_sym(module, b"nvmlDeviceGetTemperature\0") },
        get_power: unsafe { load_sym(module, b"nvmlDeviceGetPowerUsage\0") },
        get_clock: unsafe { load_sym(module, b"nvmlDeviceGetClockInfo\0") },
        get_throttle: unsafe { load_sym(module, b"nvmlDeviceGetCurrentClocksThrottleReasons\0") },
    })
}

fn api() -> Option<&'static NvmlApi> {
    NVML.get_or_init(init_nvml).as_ref()
}

/// Whether `nvml.dll` initialized successfully on this machine.
pub(crate) fn available() -> bool {
    api().is_some()
}

/// Maps NVML throttle bitmask to a concise human-readable label.
pub(crate) fn classify_throttle(reasons: u64) -> &'static str {
    if reasons & THROTTLE_HW_THERMAL != 0 {
        "hw_thermal"
    } else if reasons & THROTTLE_SW_THERMAL != 0 {
        "sw_thermal"
    } else if reasons & THROTTLE_HW_POWER_BRAKE != 0 {
        "hw_power_brake"
    } else if reasons & THROTTLE_SW_POWER_CAP != 0 {
        "power"
    } else if reasons & THROTTLE_HW_SLOWDOWN != 0 {
        "hw_slowdown"
    } else if reasons & THROTTLE_SYNC_BOOST != 0 {
        "sync_boost"
    } else if reasons & THROTTLE_APPLICATIONS_CLOCKS != 0 {
        "app_clocks"
    } else if reasons & THROTTLE_DISPLAY_CLOCK != 0 {
        "display_clock"
    } else if reasons & THROTTLE_GPU_IDLE != 0 {
        "idle"
    } else if reasons == 0 {
        "none"
    } else {
        "vrel_or_other"
    }
}

/// Polls live temperature, power draw, graphics clock, and throttle reason.
pub(crate) fn sample() -> Option<NvmlSample> {
    let a = api()?;
    let gpu_temp_c = a.get_temp.and_then(|f| {
        let mut t = 0u32;
        (unsafe { f(a.device, NVML_TEMPERATURE_GPU, &mut t) } == NVML_SUCCESS).then_some(t)
    });
    let gpu_power_w = a.get_power.and_then(|f| {
        let mut mw = 0u32;
        (unsafe { f(a.device, &mut mw) } == NVML_SUCCESS).then_some(mw as f64 / 1000.0)
    });
    let gpu_clock_mhz = a.get_clock.and_then(|f| {
        let mut mhz = 0u32;
        (unsafe { f(a.device, NVML_CLOCK_GRAPHICS, &mut mhz) } == NVML_SUCCESS).then_some(mhz)
    });
    let gpu_throttle = a
        .get_throttle
        .and_then(|f| {
            let mut bits = 0u64;
            (unsafe { f(a.device, &mut bits) } == NVML_SUCCESS).then(|| classify_throttle(bits))
        })
        .unwrap_or("unknown");
    Some(NvmlSample { gpu_temp_c, gpu_power_w, gpu_clock_mhz, gpu_throttle })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn throttle_classification_prioritizes_thermal_and_power() {
        assert_eq!(classify_throttle(0), "none");
        assert_eq!(classify_throttle(THROTTLE_GPU_IDLE), "idle");
        assert_eq!(classify_throttle(THROTTLE_SW_POWER_CAP), "power");
        assert_eq!(classify_throttle(THROTTLE_SW_POWER_CAP | THROTTLE_SW_THERMAL), "sw_thermal");
        assert_eq!(classify_throttle(THROTTLE_HW_THERMAL | THROTTLE_SW_POWER_CAP), "hw_thermal");
    }

    #[test]
    #[ignore = "requires an NVIDIA GPU with nvml.dll"]
    fn nvml_reads_live_gpu_telemetry_on_hardware() {
        let s = sample().expect("nvml.dll should initialize on NVIDIA hardware");
        assert!(s.gpu_temp_c.is_some_and(|t| (15..=115).contains(&t)), "unexpected temp: {:?}", s);
        assert!(s.gpu_clock_mhz.is_some_and(|c| c > 0), "unexpected clock: {:?}", s);
        println!("NVML live sample: {s:?}");
    }
}
