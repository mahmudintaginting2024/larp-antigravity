//! Zero-overhead structured telemetry (`telemetry.jsonl` & `session_summary.json`)
//! for Larp - Antigravity.
//!
//! All formatting, percentile math, and disk I/O run on a dedicated background
//! thread fed by a bounded `sync_channel` via non-blocking `try_send`, so the
//! render thread never allocates or waits on disk.

use std::fs::{self, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::mpsc::{self, SyncSender};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

const BUILD_LABEL: &str = "Larp-Antigravity-0.3.0";
const STUTTER_THRESHOLD_US: u32 = 50_000;
const MAX_INTERVAL_HISTORY: usize = 120_000;

#[derive(Debug, Clone, Copy)]
pub(crate) struct PeriodicSample {
    pub fps: f64,
    pub frametime_ms: f64,
    pub cpu_prep_ms: f64,
    pub gpu_ms: f64,
    pub copy_mb: f64,
    pub draws: f64,
    pub dropped_pipelines: f64,
    pub making_pipelines: u64,
    pub vram_used_mb: u64,
    pub vram_budget_mb: u64,
    pub shared_gpu_mb: u64,
    pub null_view_hits: u64,
    pub gpu_busy_pct: Option<f64>,
    pub p99_ms: f64,
    pub longest_ms: f64,
}

enum TelemetryEvent {
    Interval {
        ts_ms: u128,
        us: u32,
        making_pipelines: u64,
        shared_gpu_mb: u64,
    },
    Periodic {
        ts_ms: u128,
        sample: PeriodicSample,
    },
}

struct SessionState {
    intervals_us: Vec<u32>,
    total_frames: u64,
    stutters_over_50ms: u64,
    fps_sum: f64,
    fps_samples: u64,
    peak_vram_mb: u64,
    peak_shared_mb: u64,
    last_null_views: u64,
    peak_draws: u64,
    total_pipeline_waits: u64,
}

impl SessionState {
    fn new() -> Self {
        Self {
            intervals_us: Vec::with_capacity(4096),
            total_frames: 0,
            stutters_over_50ms: 0,
            fps_sum: 0.0,
            fps_samples: 0,
            peak_vram_mb: 0,
            peak_shared_mb: 0,
            last_null_views: 0,
            peak_draws: 0,
            total_pipeline_waits: 0,
        }
    }

    fn push_interval(&mut self, us: u32, making_pipelines: u64) {
        self.total_frames += 1;
        if us >= STUTTER_THRESHOLD_US {
            self.stutters_over_50ms += 1;
            if making_pipelines > 0 {
                self.total_pipeline_waits += 1;
            }
        }
        if self.intervals_us.len() < MAX_INTERVAL_HISTORY {
            self.intervals_us.push(us);
        } else {
            let slot = (self.total_frames as usize) % MAX_INTERVAL_HISTORY;
            self.intervals_us[slot] = us;
        }
    }

    fn push_periodic(&mut self, s: &PeriodicSample) {
        if s.draws >= 500.0 && s.fps.is_finite() && s.fps > 0.0 {
            self.fps_sum += s.fps;
            self.fps_samples += 1;
        }
        self.peak_vram_mb = self.peak_vram_mb.max(s.vram_used_mb);
        self.peak_shared_mb = self.peak_shared_mb.max(s.shared_gpu_mb);
        self.last_null_views = self.last_null_views.max(s.null_view_hits);
        self.peak_draws = self.peak_draws.max(s.draws.round().max(0.0) as u64);
    }

    fn percentile_low_fps(&self, high_quantile: f64) -> f64 {
        if self.intervals_us.is_empty() {
            return 0.0;
        }
        let mut sorted = self.intervals_us.clone();
        sorted.sort_unstable();
        let idx = ((sorted.len() - 1) as f64 * high_quantile).round() as usize;
        let us = sorted[idx.min(sorted.len() - 1)];
        if us == 0 {
            0.0
        } else {
            1_000_000.0 / f64::from(us)
        }
    }

    fn format_summary_json(&self) -> String {
        let avg_fps = if self.fps_samples > 0 {
            self.fps_sum / (self.fps_samples as f64)
        } else {
            0.0
        };
        let p1_low = self.percentile_low_fps(0.99);
        let p01_low = self.percentile_low_fps(0.999);
        format!(
            "{{\n  \"build\": \"{BUILD_LABEL}\",\n  \"total_frames\": {},\n  \"avg_fps\": {:.2},\n  \"p1_low_fps\": {:.2},\n  \"p01_low_fps\": {:.2},\n  \"peak_vram_mb\": {},\n  \"peak_shared_mb\": {},\n  \"peak_draws_per_frame\": {},\n  \"stutters_over_50ms\": {},\n  \"pipeline_wait_stutters\": {},\n  \"null_view_hits\": {}\n}}\n",
            self.total_frames,
            avg_fps,
            p1_low,
            p01_low,
            self.peak_vram_mb,
            self.peak_shared_mb,
            self.peak_draws,
            self.stutters_over_50ms,
            self.total_pipeline_waits,
            self.last_null_views,
        )
    }
}

fn unix_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn classify_stall(making_pipelines: u64, shared_gpu_mb: u64) -> &'static str {
    if making_pipelines > 0 {
        "pipeline_compile"
    } else if shared_gpu_mb >= 256 {
        "vram_shared_spill"
    } else {
        "gpu_or_os_stall"
    }
}

fn format_stutter_line(
    ts_ms: u128,
    us: u32,
    making_pipelines: u64,
    shared_gpu_mb: u64,
) -> String {
    let ms = f64::from(us) / 1000.0;
    let cause = classify_stall(making_pipelines, shared_gpu_mb);
    format!(
        "{{\"type\":\"stutter\",\"ts\":{ts_ms},\"frametime_ms\":{ms:.2},\"making_pipelines\":{making_pipelines},\"shared_gpu_mb\":{shared_gpu_mb},\"stall_cause\":\"{cause}\"}}"
    )
}

fn format_periodic_line(ts_ms: u128, s: &PeriodicSample) -> String {
    let busy = match s.gpu_busy_pct {
        Some(v) if v.is_finite() => format!("{v:.1}"),
        _ => "null".to_owned(),
    };
    let cause = if s.making_pipelines > 0 {
        "pipeline_compile"
    } else if s.shared_gpu_mb >= 256 {
        "vram_shared_spill"
    } else {
        "none"
    };
    format!(
        "{{\"type\":\"periodic\",\"ts\":{ts_ms},\"fps\":{:.2},\"frametime_ms\":{:.2},\"cpu_prep_ms\":{:.2},\"gpu_ms\":{:.2},\"copy_mb\":{:.2},\"draws\":{:.0},\"dropped_pipelines\":{:.1},\"making_pipelines\":{},\"vram_used_mb\":{},\"vram_budget_mb\":{},\"shared_gpu_mb\":{},\"null_view_hits\":{},\"gpu_busy_pct\":{busy},\"p99_ms\":{:.2},\"longest_ms\":{:.2},\"stall_cause\":\"{cause}\"}}",
        s.fps,
        s.frametime_ms,
        s.cpu_prep_ms,
        s.gpu_ms,
        s.copy_mb,
        s.draws,
        s.dropped_pipelines,
        s.making_pipelines,
        s.vram_used_mb,
        s.vram_budget_mb,
        s.shared_gpu_mb,
        s.null_view_hits,
        s.p99_ms,
        s.longest_ms,
    )
}

fn resolve_logs_dir() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("LARP_TELEMETRY_DIR") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    if let Ok(data_dir) = std::env::var("LARP_DATA_DIR") {
        let p = PathBuf::from(data_dir.trim());
        if let Some(parent) = p.parent() {
            return Some(parent.join("logs"));
        }
    }
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().and_then(Path::parent).map(|r| r.join("logs")))
}

fn write_atomic(path: &Path, content: &str) {
    let tmp = path.with_extension("json.tmp");
    if fs::write(&tmp, content).is_ok() {
        let _ = fs::rename(&tmp, path);
    } else {
        let _ = fs::write(path, content);
    }
}

fn sender() -> Option<&'static SyncSender<TelemetryEvent>> {
    if cfg!(test) {
        return None;
    }
    static TX: OnceLock<Option<SyncSender<TelemetryEvent>>> = OnceLock::new();
    TX.get_or_init(|| {
        if std::env::var_os("LARP_TELEMETRY").is_some_and(|v| v == "0") {
            return None;
        }
        let dir = resolve_logs_dir()?;
        if fs::create_dir_all(&dir).is_err() {
            return None;
        }
        let jsonl_path = dir.join("telemetry.jsonl");
        let summary_path = dir.join("session_summary.json");
        let (tx, rx) = mpsc::sync_channel::<TelemetryEvent>(1024);

        let _ = thread::Builder::new()
            .name("larp-telemetry".to_owned())
            .spawn(move || {
                let mut writer = OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .open(&jsonl_path)
                    .ok()
                    .map(BufWriter::new);
                let mut state = SessionState::new();

                while let Ok(ev) = rx.recv() {
                    match ev {
                        TelemetryEvent::Interval {
                            ts_ms,
                            us,
                            making_pipelines,
                            shared_gpu_mb,
                        } => {
                            state.push_interval(us, making_pipelines);
                            if us >= STUTTER_THRESHOLD_US
                                && let Some(w) = writer.as_mut()
                            {
                                let line = format_stutter_line(
                                    ts_ms,
                                    us,
                                    making_pipelines,
                                    shared_gpu_mb,
                                );
                                let _ = writeln!(w, "{line}");
                            }
                        }
                        TelemetryEvent::Periodic { ts_ms, sample } => {
                            state.push_periodic(&sample);
                            if let Some(w) = writer.as_mut() {
                                let line = format_periodic_line(ts_ms, &sample);
                                let _ = writeln!(w, "{line}");
                                let _ = w.flush();
                            }
                            write_atomic(&summary_path, &state.format_summary_json());
                        }
                    }
                }
                if let Some(w) = writer.as_mut() {
                    let _ = w.flush();
                }
                write_atomic(&summary_path, &state.format_summary_json());
            });

        tracing::info!(
            "telemetry: active (Larp - Antigravity); writing telemetry.jsonl and session_summary.json to {}",
            dir.display()
        );
        Some(tx)
    })
    .as_ref()
}

pub(crate) fn record_frame_interval(us: u32, making_pipelines: u64, shared_gpu_mb: u64) {
    if let Some(tx) = sender() {
        let _ = tx.try_send(TelemetryEvent::Interval {
            ts_ms: unix_ms(),
            us,
            making_pipelines,
            shared_gpu_mb,
        });
    }
}

pub(crate) fn record_periodic(sample: PeriodicSample) {
    if let Some(tx) = sender() {
        let _ = tx.try_send(TelemetryEvent::Periodic {
            ts_ms: unix_ms(),
            sample,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_valid_jsonl_and_summary() {
        let mut state = SessionState::new();
        for _ in 0..99 {
            state.push_interval(25_000, 0); // 40 fps
        }
        state.push_interval(100_000, 2); // 100 ms stutter (pipeline compile)

        let sample = PeriodicSample {
            fps: 38.5,
            frametime_ms: 25.97,
            cpu_prep_ms: 3.1,
            gpu_ms: 0.4,
            copy_mb: 0.3,
            draws: 3500.0,
            dropped_pipelines: 0.0,
            making_pipelines: 0,
            vram_used_mb: 5800,
            vram_budget_mb: 6400,
            shared_gpu_mb: 0,
            null_view_hits: 0,
            gpu_busy_pct: Some(84.2),
            p99_ms: 42.0,
            longest_ms: 100.0,
        };
        state.push_periodic(&sample);

        let stutter = format_stutter_line(1_700_000_000_000, 100_000, 2, 0);
        assert!(!stutter.contains('\n'));
        assert!(stutter.contains("\"type\":\"stutter\""));
        assert!(stutter.contains("\"stall_cause\":\"pipeline_compile\""));

        let periodic = format_periodic_line(1_700_000_005_000, &sample);
        assert!(!periodic.contains('\n'));
        assert!(periodic.contains("\"vram_used_mb\":5800"));
        assert!(periodic.contains("\"shared_gpu_mb\":0"));

        let summary = state.format_summary_json();
        assert!(summary.contains("\"build\": \"Larp-Antigravity-0.3.0\""));
        assert!(summary.contains("\"stutters_over_50ms\": 1"));
        assert!(summary.contains("\"pipeline_wait_stutters\": 1"));
        assert!(summary.contains("\"peak_vram_mb\": 5800"));
    }
}
