//! Hardware & runtime capability probe for Larp - Antigravity v0.4+.
//!
//! Queries D3D12 feature support (`OPTIONS5` Raytracing Tier, `OPTIONS7` Mesh
//! Shaders / Sampler Feedback, `OPTIONS12` Enhanced Barriers) and checks for
//! optional NVIDIA runtime components (`nvngx_dlssd.dll`, `nvml.dll`) so
//! startup logs and `session_summary.json` report exact hardware readiness.

use std::path::PathBuf;
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::*;

#[derive(Debug, Clone)]
pub(crate) struct CapabilityReport {
    pub(crate) raytracing_tier: &'static str,
    pub(crate) mesh_shader_tier: &'static str,
    pub(crate) enhanced_barriers: bool,
    pub(crate) dxr_1_2_ready: bool,
    pub(crate) ser_supported: bool,
    pub(crate) uma: bool,
    pub(crate) cache_coherent_uma: bool,
    pub(crate) dlssd_dll_present: bool,
    pub(crate) nvml_available: bool,
    pub(crate) async_compute_enabled: bool,
    pub(crate) pipeline_pack_enabled: bool,
    pub(crate) vram_governor_enabled: bool,
    pub(crate) rt_build_mode: &'static str,
    pub(crate) rt_static_fast_trace: bool,
}

static REPORT: OnceLock<CapabilityReport> = OnceLock::new();

fn detect_dlssd_dll() -> bool {
    let mut dirs = Vec::new();
    if let Ok(p) = std::env::var("LARP_DLSS_PATH") {
        let trimmed = p.trim();
        if !trimmed.is_empty() {
            dirs.push(PathBuf::from(trimmed));
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        dirs.push(parent.join("dlss"));
        dirs.push(parent.to_path_buf());
    }
    dirs.into_iter().any(|d| d.join("nvngx_dlssd.dll").is_file())
}

fn raytracing_tier_name(tier: D3D12_RAYTRACING_TIER) -> &'static str {
    match tier.0 {
        0 => "not_supported",
        10 => "1.0",
        11 => "1.1",
        12 => "1.2",
        _ => "unknown",
    }
}

fn mesh_shader_tier_name(tier: D3D12_MESH_SHADER_TIER) -> &'static str {
    match tier.0 {
        0 => "not_supported",
        10 => "1.0",
        _ => "unknown",
    }
}

/// Probes the host D3D12 device and runtime environment once at device startup.
pub(crate) fn probe(device: &ID3D12Device) -> &'static CapabilityReport {
    REPORT.get_or_init(|| {
        let mut o5 = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
        let rt_ok = unsafe {
            device
                .CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS5,
                    (&mut o5 as *mut D3D12_FEATURE_DATA_D3D12_OPTIONS5).cast(),
                    std::mem::size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS5>() as u32,
                )
                .is_ok()
        };
        let mut o7 = D3D12_FEATURE_DATA_D3D12_OPTIONS7::default();
        let mesh_ok = unsafe {
            device
                .CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS7,
                    (&mut o7 as *mut D3D12_FEATURE_DATA_D3D12_OPTIONS7).cast(),
                    std::mem::size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS7>() as u32,
                )
                .is_ok()
        };
        let mut o12 = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
        let eb_ok = unsafe {
            device
                .CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS12,
                    (&mut o12 as *mut D3D12_FEATURE_DATA_D3D12_OPTIONS12).cast(),
                    std::mem::size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS12>() as u32,
                )
                .is_ok()
        };

        // D3D12_FEATURE_D3D12_OPTIONS22 (feature 65):
        // [0] ShaderExecutionReorderingActuallyReorders (DXR 1.2 SER)
        // [1] CreateByteOffsetViewsSupported
        let mut o22 = [0i32; 4];
        let o22_ok = unsafe {
            device
                .CheckFeatureSupport(
                    D3D12_FEATURE(65),
                    o22.as_mut_ptr().cast(),
                    std::mem::size_of_val(&o22) as u32,
                )
                .is_ok()
        };

        // D3D12_FEATURE_ARCHITECTURE1 (Solusi 1.3 True-UMA hardware probe):
        let mut arch1 = D3D12_FEATURE_DATA_ARCHITECTURE1::default();
        let arch1_ok = unsafe {
            device
                .CheckFeatureSupport(
                    D3D12_FEATURE_ARCHITECTURE1,
                    (&mut arch1 as *mut D3D12_FEATURE_DATA_ARCHITECTURE1).cast(),
                    std::mem::size_of::<D3D12_FEATURE_DATA_ARCHITECTURE1>() as u32,
                )
                .is_ok()
        };

        let report = CapabilityReport {
            raytracing_tier: if rt_ok { raytracing_tier_name(o5.RaytracingTier) } else { "unknown" },
            mesh_shader_tier: if mesh_ok { mesh_shader_tier_name(o7.MeshShaderTier) } else { "unknown" },
            enhanced_barriers: eb_ok && o12.EnhancedBarriersSupported.as_bool(),
            dxr_1_2_ready: rt_ok && o5.RaytracingTier.0 >= 12,
            ser_supported: o22_ok && o22[0] != 0,
            uma: arch1_ok && arch1.UMA.as_bool(),
            cache_coherent_uma: arch1_ok && arch1.CacheCoherentUMA.as_bool(),
            dlssd_dll_present: detect_dlssd_dll(),
            nvml_available: crate::nvml::available(),
            async_compute_enabled: crate::queues::async_compute(),
            pipeline_pack_enabled: crate::pipeline::pack::enabled(),
            vram_governor_enabled: crate::cardmem::vram_governor_enabled(),
            rt_build_mode: crate::rt::build_mode_name(),
            rt_static_fast_trace: crate::rt::static_fast_trace_enabled(),
        };

        tracing::info!(
            rt_tier = report.raytracing_tier,
            mesh_tier = report.mesh_shader_tier,
            enhanced_barriers = report.enhanced_barriers,
            dxr_1_2_ready = report.dxr_1_2_ready,
            ser_supported = report.ser_supported,
            uma = report.uma,
            cache_coherent_uma = report.cache_coherent_uma,
            dlssd_dll = report.dlssd_dll_present,
            nvml = report.nvml_available,
            async_compute = report.async_compute_enabled,
            pipeline_pack = report.pipeline_pack_enabled,
            vram_governor = report.vram_governor_enabled,
            rt_build_mode = report.rt_build_mode,
            rt_static_fast_trace = report.rt_static_fast_trace,
            "antigravity v0.6 capabilities"
        );
        report
    })
}

/// Returns the cached capability report if device initialization has run.
pub(crate) fn current() -> Option<&'static CapabilityReport> {
    REPORT.get()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;

    #[test]
    fn tier_names_map_known_d3d12_values() {
        assert_eq!(raytracing_tier_name(D3D12_RAYTRACING_TIER_1_1), "1.1");
        assert_eq!(mesh_shader_tier_name(D3D12_MESH_SHADER_TIER_1), "1.0");
    }

    #[test]
    #[ignore = "requires a D3D12 hardware device"]
    fn capabilities_probe_succeeds_on_hardware() {
        let mut device: Option<ID3D12Device> = None;
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }
            .expect("D3D12CreateDevice failed");
        let dev = device.expect("device should be Some");
        let rep = probe(&dev);
        assert!(rep.enhanced_barriers, "RTX 4060 should support enhanced barriers");
        assert_ne!(rep.raytracing_tier, "not_supported");
        println!("Capabilities probe: {rep:?}");
    }
}
