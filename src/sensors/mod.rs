pub mod hwinfo;
pub mod nvml;
pub mod pawnio;
pub mod win_cpu;

use parking_lot::RwLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct SystemMetrics {
    pub cpu_name: String,
    pub cpu_temp_c: Option<f32>,
    pub cpu_temp_source: String,
    pub cpu_load_pct: f32,
    pub cpu_clock_mhz: u32,
    pub cpu_power_w: Option<f32>,

    pub gpu_name: String,
    pub gpu_temp_c: Option<f32>,
    pub gpu_load_pct: Option<f32>,
    pub gpu_clock_mhz: Option<u32>,
    pub gpu_vram_used_mb: Option<u32>,
    pub gpu_vram_total_mb: Option<u32>,
    pub gpu_power_w: Option<f32>,

    pub ram_used_gb: f32,
    pub ram_total_gb: f32,
    pub ram_load_pct: f32,

    pub pawnio_note: Option<String>,
}

impl Default for SystemMetrics {
    fn default() -> Self {
        Self {
            cpu_name: "CPU".to_string(),
            cpu_temp_c: None,
            cpu_temp_source: "未连接".to_string(),
            cpu_load_pct: 0.0,
            cpu_clock_mhz: 0,
            cpu_power_w: None,
            gpu_name: "GPU".to_string(),
            gpu_temp_c: None,
            gpu_load_pct: None,
            gpu_clock_mhz: None,
            gpu_vram_used_mb: None,
            gpu_vram_total_mb: None,
            gpu_power_w: None,
            ram_used_gb: 0.0,
            ram_total_gb: 0.0,
            ram_load_pct: 0.0,
            pawnio_note: None,
        }
    }
}

pub struct SensorHub {
    metrics: Arc<RwLock<SystemMetrics>>,
    generation: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl SensorHub {
    pub fn start() -> Self {
        let metrics = Arc::new(RwLock::new(SystemMetrics::default()));
        let generation = Arc::new(AtomicU64::new(1));
        let stop = Arc::new(AtomicBool::new(false));
        let m_clone = Arc::clone(&metrics);
        let g_clone = Arc::clone(&generation);
        let s_clone = Arc::clone(&stop);

        let worker = thread::Builder::new()
            .name("vk-sensors".to_string())
            .spawn(move || sensor_loop(m_clone, g_clone, s_clone))
            .expect("spawn vk-sensors thread");

        Self {
            metrics,
            generation,
            stop,
            worker: Some(worker),
        }
    }

    pub fn snapshot(&self) -> SystemMetrics {
        self.metrics.read().clone()
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }
}

impl Drop for SensorHub {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

#[derive(PartialEq, Eq)]
struct DisplayFingerprint {
    cpu_temp: Option<i32>,
    cpu_load: i32,
    cpu_clock_10: u32,
    cpu_power: Option<i32>,
    gpu_temp: Option<i32>,
    gpu_load: Option<i32>,
    gpu_clock_10: Option<u32>,
    gpu_vram_tenth: Option<i32>,
    gpu_power: Option<i32>,
    ram_used_tenth: i32,
}

fn sensor_loop(
    metrics: Arc<RwLock<SystemMetrics>>,
    generation: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
) {
    let mut cpu = win_cpu::WinCpuSensor::new();
    let nvml = match nvml::NvmlSensor::try_open() {
        Ok(n) => Some(n),
        Err(e) => {
            tracing::warn!("NVML 不可用: {e:#}");
            None
        }
    };

    let (mut pawnio, pawnio_note) = match pawnio::PawnIoAmd::try_open() {
        Ok(p) => (Some(p), None),
        Err(e) => {
            let msg = format!("{e:#}");
            tracing::warn!("PawnIO AMD 传感器未启用: {msg}");
            (None, Some(msg))
        }
    };

    {
        let mut m = metrics.write();
        m.cpu_name = cpu.cpu_name.clone();
        m.pawnio_note = pawnio_note.clone();
    }

    // Warm up GetSystemTimes / PDH delta
    thread::sleep(Duration::from_millis(200));

    let mut last_fp: Option<DisplayFingerprint> = None;

    while !stop.load(Ordering::Relaxed) {
        let tick_start = Instant::now();

        let cpu_load = cpu.poll_cpu_load_pct();
        let cpu_clock = cpu.poll_cpu_clock_mhz();
        let (ram_used, ram_total, ram_pct) = cpu.poll_memory();

        let mut cpu_temp: Option<f32> = None;
        let mut cpu_temp_source = "无温度源".to_string();
        let mut cpu_power: Option<f32> = None;

        if let Some(ref mut p) = pawnio {
            if let Ok(t) = p.read_tctl_temp() {
                cpu_temp = Some(t);
                cpu_temp_source = "PawnIO (AMD SMN)".to_string();
            }
            cpu_power = p.read_package_power_w();
        }

        if cpu_temp.is_none() {
            if let Some(t) = hwinfo::read_cpu_temp_c() {
                cpu_temp = Some(t);
                cpu_temp_source = "HWiNFO64 共享内存".to_string();
            }
        }

        let gpu = nvml.as_ref().map(|n| n.poll());

        let fp = DisplayFingerprint {
            cpu_temp: cpu_temp.map(|t| t.round() as i32),
            cpu_load: cpu_load.round() as i32,
            cpu_clock_10: cpu_clock / 10,
            cpu_power: cpu_power.map(|w| w.round() as i32),
            gpu_temp: gpu.as_ref().and_then(|g| g.temp_c).map(|t| t.round() as i32),
            gpu_load: gpu.as_ref().and_then(|g| g.load_pct).map(|l| l.round() as i32),
            gpu_clock_10: gpu.as_ref().and_then(|g| g.clock_mhz).map(|c| c / 10),
            gpu_vram_tenth: gpu
                .as_ref()
                .and_then(|g| g.vram_used_mb)
                .map(|mb| ((mb as f32 / 1024.0) * 10.0).round() as i32),
            gpu_power: gpu.as_ref().and_then(|g| g.power_w).map(|w| w.round() as i32),
            ram_used_tenth: (ram_used * 10.0).round() as i32,
        };

        {
            let mut m = metrics.write();
            m.cpu_load_pct = cpu_load;
            m.cpu_clock_mhz = cpu_clock;
            m.cpu_temp_c = cpu_temp;
            m.cpu_temp_source = cpu_temp_source;
            m.cpu_power_w = cpu_power;
            m.ram_used_gb = ram_used;
            m.ram_total_gb = ram_total;
            m.ram_load_pct = ram_pct;
            if let Some(g) = gpu {
                m.gpu_name = g.name;
                m.gpu_temp_c = g.temp_c;
                m.gpu_load_pct = g.load_pct;
                m.gpu_clock_mhz = g.clock_mhz;
                m.gpu_vram_used_mb = g.vram_used_mb;
                m.gpu_vram_total_mb = g.vram_total_mb;
                m.gpu_power_w = g.power_w;
            }
        }

        if last_fp.as_ref() != Some(&fp) {
            last_fp = Some(fp);
            generation.fetch_add(1, Ordering::Relaxed);
        }

        let elapsed = tick_start.elapsed();
        let remain = Duration::from_secs(1).saturating_sub(elapsed);
        let mut slept = Duration::ZERO;
        while slept < remain && !stop.load(Ordering::Relaxed) {
            let step = (remain - slept).min(Duration::from_millis(50));
            thread::sleep(step);
            slept += step;
        }
    }
}
