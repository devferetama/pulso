//! Shared data: the latest snapshot, its history and the user's settings.
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

/// One sample per second; an hour of history.
pub const HISTORY: usize = 3600;

#[derive(Clone, Default, Debug, Serialize, Deserialize)]
pub struct Snapshot {
    pub cpu_name: String,
    /// Percent, 0..=100, matching Task Manager (utility, capped at 100).
    pub cpu: f32,
    pub cores: Vec<f32>,
    /// 0 when the system does not report it.
    pub cpu_ghz: f32,
    pub cpu_temp: Option<f32>,
    /// 0 when the system does not report it.
    pub threads: u32,
    pub process_count: u32,
    pub mem_used: u64,
    pub mem_total: u64,
    /// Committed memory on Windows, swap on macOS.
    pub commit_used: u64,
    pub commit_limit: u64,
    pub gpu: Option<Gpu>,
    pub disks: Vec<Disk>,
    pub volumes: Vec<Volume>,
    pub net_name: String,
    pub net_ip: String,
    pub down_bps: f64,
    pub up_bps: f64,
    /// Bytes since Pulso started.
    pub down_total: u64,
    pub up_total: u64,
    pub ping_ms: Option<f32>,
    /// Grouped by executable name, unsorted.
    pub procs: Vec<Proc>,
    pub uptime_s: u64,
}

#[derive(Clone, Default, Debug, Serialize, Deserialize)]
pub struct Gpu {
    pub name: String,
    pub load: f32,
    pub mem_used: u64,
    /// 0 when it is shared with the system (Apple Silicon).
    pub mem_total: u64,
    pub temp: Option<f32>,
    pub hotspot: Option<f32>,
    pub power_w: Option<f32>,
    pub fan_rpm: Option<f32>,
    pub clock_mhz: Option<f32>,
}

#[derive(Clone, Default, Debug, Serialize, Deserialize)]
pub struct Disk {
    pub index: u32,
    /// Drive letters, e.g. "C: D:".
    pub letters: String,
    pub model: String,
    /// Percent of time busy; NaN when the system does not report it.
    #[serde(deserialize_with = "nan_if_null")]
    pub active: f32,
    pub read_bps: f64,
    pub write_bps: f64,
    pub temp: Option<f32>,
}

#[derive(Clone, Default, Debug, Serialize, Deserialize)]
pub struct Volume {
    pub mount: String,
    pub label: String,
    pub total: u64,
    pub free: u64,
}

#[derive(Clone, Default, Debug, Serialize, Deserialize)]
pub struct Proc {
    pub name: String,
    pub pids: Vec<u32>,
    /// Percent of the whole machine, 0..=100.
    pub cpu: f32,
    pub mem: u64,
    pub gpu: f32,
    pub io_bps: f64,
}

/// JSON writes NaN as null.
fn nan_if_null<'de, D: serde::Deserializer<'de>>(d: D) -> Result<f32, D::Error> {
    Ok(Option::deserialize(d)?.unwrap_or(f32::NAN))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Series {
    Cpu,
    Mem,
    Gpu,
    Down,
    Up,
    Read,
    Write,
}
const SERIES: usize = 7;

/// Missing samples are stored as NaN and drawn as gaps.
#[derive(Default)]
pub struct History {
    data: [VecDeque<f32>; SERIES],
    /// Samples ever pushed; keeps downsampling buckets stable.
    pub pushed: usize,
    pub last_at: Option<std::time::Instant>,
}

impl History {
    pub fn push(&mut self, s: &Snapshot) {
        self.pushed += 1;
        self.last_at = Some(std::time::Instant::now());
        let gpu = s.gpu.as_ref();
        let values = [
            s.cpu,
            if s.mem_total > 0 { s.mem_used as f32 / s.mem_total as f32 * 100.0 } else { f32::NAN },
            gpu.map_or(f32::NAN, |g| g.load),
            s.down_bps as f32,
            s.up_bps as f32,
            s.disks.iter().map(|d| d.read_bps).sum::<f64>() as f32,
            s.disks.iter().map(|d| d.write_bps).sum::<f64>() as f32,
        ];
        for (buf, v) in self.data.iter_mut().zip(values) {
            if buf.len() == HISTORY {
                buf.pop_front();
            }
            buf.push_back(v);
        }
    }

    /// Everything, in a form that survives JSON: missing samples are None.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn export(&self) -> Vec<Vec<Option<f32>>> {
        self.data.iter().map(|b| b.iter().map(|v| v.is_finite().then_some(*v)).collect()).collect()
    }
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn import(data: Vec<Vec<Option<f32>>>) -> Self {
        let mut out = Self { pushed: data.first().map_or(0, Vec::len), ..Default::default() };
        for (to, from) in out.data.iter_mut().zip(data) {
            *to = from.into_iter().map(|v| v.unwrap_or(f32::NAN)).collect();
        }
        out.last_at = Some(std::time::Instant::now());
        out
    }

    /// The last `n` samples, oldest first.
    pub fn last(&self, s: Series, n: usize) -> Vec<f32> {
        let buf = &self.data[s as usize];
        buf.iter().skip(buf.len().saturating_sub(n)).copied().collect()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
pub enum StripSide {
    Left,
    Right,
}

/// What the user wants to see in one place.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
#[serde(default)]
pub struct Show {
    pub cpu: bool,
    pub gpu: bool,
    pub mem: bool,
    pub net: bool,
    pub disk: bool,
    pub temps: bool,
    /// Only in the panel.
    pub procs: bool,
}

impl Default for Show {
    fn default() -> Self {
        Self { cpu: true, gpu: true, mem: true, net: true, disk: true, temps: true, procs: true }
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize, Debug)]
#[serde(default)]
pub struct Settings {
    pub widget: bool,
    pub widget_on_top: bool,
    pub widget_locked: bool,
    pub widget_opacity: f32,
    pub widget_pos: Option<[f32; 2]>,
    pub strip: bool,
    pub strip_side: StripSide,
    /// 0 is the main taskbar; 1, 2… the other screens from left to right.
    pub strip_screen: usize,
    pub strip_show: Show,
    pub widget_show: Show,
    pub panel_show: Show,
    pub ping: bool,
    pub hide_in_fullscreen: bool,
    pub auto_update: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            widget: true,
            widget_on_top: true,
            widget_locked: false,
            widget_opacity: 0.88,
            widget_pos: None,
            strip: true,
            strip_side: StripSide::Left,
            strip_screen: 0,
            // The taskbar has little room.
            strip_show: Show { disk: false, ..Default::default() },
            widget_show: Show { disk: false, ..Default::default() },
            panel_show: Show::default(),
            ping: true,
            hide_in_fullscreen: true,
            auto_update: true,
        }
    }
}

impl Settings {
    /// Portable on Windows: the file lives next to the executable.
    #[cfg(windows)]
    pub fn path() -> Option<PathBuf> {
        Some(std::env::current_exe().ok()?.with_file_name("pulso.json"))
    }
    /// Writing inside a macOS app bundle would break its signature.
    #[cfg(target_os = "macos")]
    pub fn path() -> Option<PathBuf> {
        let dir = PathBuf::from(std::env::var_os("HOME")?).join("Library/Application Support/Pulso");
        std::fs::create_dir_all(&dir).ok()?;
        Some(dir.join("pulso.json"))
    }
    pub fn load() -> Self {
        Self::path()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }
    pub fn save(&self) {
        if let (Some(p), Ok(b)) = (Self::path(), serde_json::to_vec_pretty(self)) {
            let _ = std::fs::write(p, b);
        }
    }
}

pub struct Shared {
    pub snap: Mutex<Snapshot>,
    pub history: Mutex<History>,
    pub settings: Mutex<Settings>,
    pub panel_open: AtomicBool,
    /// Asks an already open panel to come to the front.
    pub focus_panel: AtomicBool,
    /// Receives the edited settings instead of saving them, in a process that does not own the file.
    pub on_edit: OnceLock<OnEdit>,
}

type OnEdit = Box<dyn Fn(&Settings) + Send + Sync>;

impl Shared {
    pub fn new(settings: Settings) -> Self {
        Self {
            snap: Default::default(),
            history: Default::default(),
            settings: Mutex::new(settings),
            panel_open: AtomicBool::new(false),
            focus_panel: AtomicBool::new(false),
            on_edit: OnceLock::new(),
        }
    }
    pub fn open_panel(&self) {
        self.panel_open.store(true, Ordering::Relaxed);
        self.focus_panel.store(true, Ordering::Relaxed);
    }
    pub fn edit(&self, f: impl FnOnce(&mut Settings)) {
        let mut s = self.settings.lock().unwrap();
        let before = s.clone();
        f(&mut s);
        if *s != before {
            match self.on_edit.get() {
                Some(send) => send(&s),
                None => s.save(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_snapshot_and_its_history_survive_json() {
        let disk = Disk { active: f32::NAN, temp: Some(40.0), ..Default::default() };
        let snap = Snapshot { cpu: 12.5, disks: vec![disk], ..Default::default() };
        let back: Snapshot = serde_json::from_slice(&serde_json::to_vec(&snap).unwrap()).unwrap();
        assert!(back.cpu == 12.5 && back.disks[0].active.is_nan() && back.disks[0].temp == Some(40.0));

        let mut h = History::default();
        for _ in 0..3 {
            h.push(&snap);
        }
        let back = History::import(serde_json::from_slice(&serde_json::to_vec(&h.export()).unwrap()).unwrap());
        assert_eq!(back.last(Series::Cpu, 9), [12.5; 3]);
        assert!(back.pushed == 3 && back.last(Series::Gpu, 9).iter().all(|v| v.is_nan()));
    }
}
