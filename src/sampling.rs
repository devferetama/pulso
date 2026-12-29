//! Sampling loop and process list, shared by every system.
use crate::model::*;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use sysinfo::{CpuRefreshKind, ProcessRefreshKind, ProcessesToUpdate, System};

const PERIOD: Duration = Duration::from_secs(1);

/// Duration of the last collection in microseconds, read by examples/probe.rs.
pub static COLLECT_US: AtomicU64 = AtomicU64::new(0);

/// Publishes one snapshot per second, forever.
pub fn run(shared: &Shared, mut sample: impl FnMut() -> Snapshot, on_sample: impl Fn()) -> ! {
    let mut deadline = Instant::now() + PERIOD;
    loop {
        std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
        let start = Instant::now();
        let snap = sample();
        COLLECT_US.store(start.elapsed().as_micros() as u64, Ordering::Relaxed);
        if let Ok(mut h) = shared.history.lock() {
            h.push(&snap);
        }
        if let Ok(mut s) = shared.snap.lock() {
            *s = snap;
        }
        on_sample();
        deadline += PERIOD;
        // On a machine where reading is slow, rest at least four times as long as it took.
        deadline = deadline.max(Instant::now() + start.elapsed() * 4);
        // After a suspend, resume from now instead of replaying missed ticks.
        if deadline < Instant::now() {
            deadline = Instant::now() + PERIOD;
        }
    }
}

pub struct Procs {
    sys: Option<System>,
    cpus: f32,
    seen: HashSet<u32>,
    at: Option<Instant>,
    pub last: Vec<Proc>,
}

impl Procs {
    pub fn new() -> Self {
        let mut sys = System::new().ok();
        // Per-process CPU usage is scaled by the CPU list, which starts empty.
        if let Some(sys) = &mut sys {
            sys.refresh_cpu_list(CpuRefreshKind::nothing());
        }
        let cpus = sys.as_ref().map_or(1, |s| s.cpus().len().max(1)) as f32;
        let mut procs = Self { sys, cpus, seen: HashSet::new(), at: None, last: Vec::new() };
        // Baseline for CPU and I/O deltas.
        procs.refresh(&HashMap::new());
        procs
    }

    pub fn refresh(&mut self, gpu_by_pid: &HashMap<u32, f32>) {
        let kind = ProcessRefreshKind::nothing().with_cpu().with_memory().with_disk_usage().without_tasks();
        let Some(sys) = &mut self.sys else { return };
        sys.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
        let now = Instant::now();
        let secs = self.at.map_or(0.0, |t| now.duration_since(t).as_secs_f64());
        self.at = Some(now);

        let mut groups: HashMap<String, Proc> = HashMap::new();
        let mut seen = HashSet::with_capacity(self.seen.len());
        for (pid, p) in sys.processes() {
            let pid = pid.as_u32();
            if pid == 0 {
                continue;
            }
            seen.insert(pid);
            let name = p.name().to_string_lossy().into_owned();
            let group = groups.entry(name).or_insert_with_key(|n| Proc { name: n.clone(), ..Default::default() });
            group.pids.push(pid);
            group.mem += p.memory();
            group.gpu += gpu_by_pid.get(&pid).copied().unwrap_or(0.0);
            // The first reading of a process covers its whole life, not the interval.
            if self.seen.contains(&pid) && secs > 0.0 {
                group.cpu += p.cpu_usage() / self.cpus;
                let io = p.disk_usage();
                group.io_bps += (io.read_bytes + io.written_bytes) as f64 / secs;
            }
        }
        self.seen = seen;
        self.last = groups
            .into_values()
            .map(|mut g| {
                g.cpu = g.cpu.min(100.0);
                g.gpu = g.gpu.min(100.0);
                g
            })
            .collect();
    }
}

/// What a macOS temperature sensor measures, from its name.
#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Heat {
    Cpu,
    Gpu,
    Disk,
}

#[cfg(any(target_os = "macos", test))]
pub fn sensor_kind(label: &str) -> Option<Heat> {
    let l = label.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| l.contains(w));
    if has(&["nand"]) {
        Some(Heat::Disk)
    } else if has(&["battery", "tcal"]) {
        None
    } else if has(&["gpu"]) {
        Some(Heat::Gpu)
    } else if has(&["tdie", "pacc", "eacc", "cpu"]) {
        Some(Heat::Cpu)
    } else {
        None
    }
}

/// ICMP echo request with its checksum.
#[cfg(any(target_os = "macos", test))]
pub fn echo_request(id: u16, seq: u16) -> [u8; 16] {
    let mut p = [0u8; 16];
    p[0] = 8;
    p[4..6].copy_from_slice(&id.to_be_bytes());
    p[6..8].copy_from_slice(&seq.to_be_bytes());
    let mut sum: u32 = p.chunks(2).map(|c| u16::from_be_bytes([c[0], c[1]]) as u32).sum();
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    p[2..4].copy_from_slice(&(!(sum as u16)).to_be_bytes());
    p
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mac_sensor_names() {
        for (label, kind) in [
            ("PMU tdie3", Some(Heat::Cpu)),
            ("pACC MTR Temp Sensor2", Some(Heat::Cpu)),
            ("CPU Proximity", Some(Heat::Cpu)),
            ("GPU MTR Temp Sensor1", Some(Heat::Gpu)),
            ("NAND CH0 temp", Some(Heat::Disk)),
            ("gas gauge battery", None),
            ("PMU tcal", None),
        ] {
            assert_eq!(sensor_kind(label), kind, "{label}");
        }
    }
    #[test]
    fn echo_checksum_verifies() {
        let p = echo_request(0xbeef, 7);
        let sum: u32 = p.chunks(2).map(|c| u16::from_be_bytes([c[0], c[1]]) as u32).sum();
        assert_eq!((sum & 0xffff) + (sum >> 16), 0xffff);
    }
}
