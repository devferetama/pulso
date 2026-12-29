//! Background collector for macOS: sysinfo, IOKit and an unprivileged ping. No sudo needed.
use crate::model::*;
use crate::sampling::{Heat, Procs, echo_request, run, sensor_kind};
use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_io_kit::{
    IOIteratorNext, IOObjectRelease, IORegistryEntryCreateCFProperty, IOServiceGetMatchingServices, IOServiceMatching,
    io_object_t,
};
use std::collections::HashMap;
use std::ffi::CStr;
use std::net::{IpAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use sysinfo::{Components, CpuRefreshKind, Disks, MemoryRefreshKind, Networks, System};

const PROC_EVERY: u64 = 2;
const HEAT_EVERY: u64 = 3;
const SLOW_EVERY: u64 = 10;
const PING_EVERY: Duration = Duration::from_secs(5);
const PING_TARGET: [u8; 4] = [1, 1, 1, 1];

/// Starts the sampling thread. `on_sample` runs after each published snapshot.
pub fn spawn(shared: Arc<Shared>, on_sample: impl Fn() + Send + 'static) {
    let ping = spawn_ping(shared.clone());
    std::thread::spawn(move || {
        let mut collector = Collector::new(ping);
        run(&shared, || collector.sample(), on_sample)
    });
}

struct Collector {
    tick: u64,
    sys: Option<System>,
    components: Option<Components>,
    volumes: Vec<Volume>,
    /// Hottest CPU, GPU and disk sensors.
    heat: [Option<f32>; 3],
    disk: Option<(u64, u64, Instant)>,
    net: Net,
    procs: Procs,
    ping: Arc<AtomicU32>,
}

impl Collector {
    fn new(ping: Arc<AtomicU32>) -> Self {
        let mut sys = System::new().ok();
        if let Some(s) = &mut sys {
            s.refresh_cpu_specifics(CpuRefreshKind::everything());
        }
        Self {
            tick: 0,
            sys,
            components: Components::new_with_refreshed_list().ok(),
            volumes: Vec::new(),
            heat: [None; 3],
            disk: None,
            net: Net::default(),
            procs: Procs::new(),
            ping,
        }
    }

    fn sample(&mut self) -> Snapshot {
        let mut snap = Snapshot { uptime_s: System::uptime().unwrap_or(0), ..Default::default() };
        if let Some(sys) = &mut self.sys {
            sys.refresh_cpu_specifics(CpuRefreshKind::everything());
            sys.refresh_memory_specifics(MemoryRefreshKind::everything());
            snap.cpu = sys.global_cpu_usage().clamp(0.0, 100.0);
            snap.cores = sys.cpus().iter().map(|c| c.usage().clamp(0.0, 100.0)).collect();
            if let Some(c) = sys.cpus().first() {
                snap.cpu_name = c.brand().trim().to_owned();
                snap.cpu_ghz = c.frequency() as f32 / 1000.0;
            }
            snap.mem_used = sys.used_memory();
            snap.mem_total = sys.total_memory();
            snap.commit_used = sys.used_swap();
            snap.commit_limit = sys.total_swap();
        }

        if self.tick % HEAT_EVERY == 0 {
            self.read_heat();
        }
        snap.cpu_temp = self.heat[0];
        snap.gpu = gpu().map(|g| Gpu { temp: self.heat[1], ..g });

        if self.tick % SLOW_EVERY == 0 {
            self.volumes = volumes();
        }
        snap.volumes = self.volumes.clone();
        snap.disks = self.disk_rates().into_iter().collect();

        self.net.sample(&mut snap);
        let ping = f32::from_bits(self.ping.load(Ordering::Relaxed));
        snap.ping_ms = (!ping.is_nan()).then_some(ping);

        if self.tick % PROC_EVERY == 0 {
            // macOS does not expose GPU use per process without sudo.
            self.procs.refresh(&HashMap::new());
        }
        snap.procs = self.procs.last.clone();
        snap.process_count = snap.procs.iter().map(|p| p.pids.len() as u32).sum();
        self.tick += 1;
        snap
    }

    fn read_heat(&mut self) {
        let Some(components) = &mut self.components else { return };
        components.refresh(false);
        self.heat = [None; 3];
        for c in components.iter() {
            // Unused sensors report zero or absurd values.
            if let (Some(kind), Some(t)) = (sensor_kind(c.label()), c.temperature())
                && (1.0..130.0).contains(&t)
            {
                let slot = match kind {
                    Heat::Cpu => 0,
                    Heat::Gpu => 1,
                    Heat::Disk => 2,
                };
                self.heat[slot] = Some(self.heat[slot].map_or(t, |old| old.max(t)));
            }
        }
    }

    /// All physical disks as one: macOS reports bytes per driver, not busy time.
    fn disk_rates(&mut self) -> Option<Disk> {
        let (mut read, mut write) = (0u64, 0u64);
        let mut found = false;
        for_each_service(c"IOBlockStorageDriver", |service| {
            if let Some(stats) = dictionary(service, "Statistics") {
                read += number(&stats, "Bytes (Read)").unwrap_or(0) as u64;
                write += number(&stats, "Bytes (Write)").unwrap_or(0) as u64;
                found = true;
            }
        });
        if !found {
            return None;
        }
        let now = Instant::now();
        let mut disk = Disk { model: "Disco".into(), active: f32::NAN, temp: self.heat[2], ..Default::default() };
        if let Some((r, w, at)) = self.disk {
            let secs = now.duration_since(at).as_secs_f64().max(0.001);
            // Ejecting a disk lowers the total; that is not a transfer.
            disk.read_bps = read.saturating_sub(r) as f64 / secs;
            disk.write_bps = write.saturating_sub(w) as f64 / secs;
        }
        self.disk = Some((read, write, now));
        Some(disk)
    }
}

/// Calls `f` for every IOKit service of a class.
fn for_each_service(class: &CStr, mut f: impl FnMut(io_object_t)) {
    // SAFETY: `class` is a valid C string; every returned handle is released exactly once.
    unsafe {
        let Some(matching) = IOServiceMatching(class.as_ptr()) else { return };
        let matching: CFRetained<CFDictionary> = CFRetained::cast_unchecked(matching);
        let mut iterator = 0;
        // Port 0 is the default main port.
        if IOServiceGetMatchingServices(0, Some(matching), &mut iterator) != 0 {
            return;
        }
        loop {
            let service = IOIteratorNext(iterator);
            if service == 0 {
                break;
            }
            f(service);
            IOObjectRelease(service);
        }
        IOObjectRelease(iterator);
    }
}

type Dictionary = CFRetained<CFDictionary<CFString, CFType>>;

fn property(service: io_object_t, key: &str) -> Option<CFRetained<CFType>> {
    // SAFETY: `service` is a live handle and the key is a valid string.
    unsafe { IORegistryEntryCreateCFProperty(service, Some(&CFString::from_str(key)), None, 0) }
}

fn dictionary(service: io_object_t, key: &str) -> Option<Dictionary> {
    let dict = property(service, key)?.downcast::<CFDictionary>().ok()?;
    // SAFETY: IORegistry dictionaries always have string keys and CF values.
    Some(unsafe { CFRetained::cast_unchecked(dict) })
}

fn number(dict: &Dictionary, key: &str) -> Option<i64> {
    dict.get(&CFString::from_str(key))?.downcast_ref::<CFNumber>()?.as_i64()
}

/// The busiest GPU, from the driver's own statistics.
fn gpu() -> Option<Gpu> {
    let mut best: Option<Gpu> = None;
    for_each_service(c"IOAccelerator", |service| {
        let Some(stats) = dictionary(service, "PerformanceStatistics") else { return };
        let load = number(&stats, "Device Utilization %").or_else(|| number(&stats, "GPU Activity(%)"));
        let Some(load) = load else { return };
        let used = number(&stats, "In use system memory").or_else(|| number(&stats, "vramUsedBytes"));
        let name = property(service, "model").and_then(|m| m.downcast_ref::<CFString>().map(|s| s.to_string()));
        let gpu = Gpu {
            name: name.unwrap_or_else(|| "GPU integrada".into()),
            load: (load as f32).clamp(0.0, 100.0),
            mem_used: used.unwrap_or(0).max(0) as u64,
            ..Default::default()
        };
        if best.as_ref().is_none_or(|b| gpu.load > b.load) {
            best = Some(gpu);
        }
    });
    best
}

fn volumes() -> Vec<Volume> {
    let Ok(disks) = Disks::new_with_refreshed_list() else { return Vec::new() };
    let mut out: Vec<Volume> = Vec::new();
    for d in disks.iter() {
        // The system is split in several hidden volumes that share the same space as "/".
        let mount = d.mount_point();
        if mount != "/" && !mount.starts_with("/Volumes") {
            continue;
        }
        // Mounted installers (.dmg) are always full and nothing can be stored in them.
        if d.is_read_only() && mount != "/" {
            continue;
        }
        let name = d.name().to_string_lossy().into_owned();
        let name = if name.is_empty() { mount.display().to_string() } else { name };
        if !out.iter().any(|v| v.mount == name) {
            out.push(Volume { mount: name, label: String::new(), total: d.total_space(), free: d.available_space() });
        }
    }
    out
}

#[derive(Default)]
struct Net {
    list: Option<Networks>,
    /// Interface, its counters and when they were read.
    last: Option<(String, u64, u64, Instant)>,
    down: u64,
    up: u64,
}

/// The address used to reach the Internet. Connecting a UDP socket sends nothing.
fn local_ip() -> Option<IpAddr> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("1.1.1.1:53").ok()?;
    Some(s.local_addr().ok()?.ip())
}

impl Net {
    fn sample(&mut self, snap: &mut Snapshot) {
        match &mut self.list {
            Some(l) => l.refresh(true),
            None => self.list = Networks::new_with_refreshed_list().ok(),
        }
        if let (Some(list), Some(ip)) = (&self.list, local_ip())
            && let Some((name, data)) = list.iter().find(|(_, d)| d.ip_networks().iter().any(|n| n.addr == ip))
        {
            let name = name.to_string_lossy().into_owned();
            let (down, up, now) = (data.total_received(), data.total_transmitted(), Instant::now());
            // Another interface has its own counters: skip one sample instead of showing a false peak.
            if let Some((old, d, u, at)) = &self.last
                && *old == name
            {
                let secs = now.duration_since(*at).as_secs_f64().max(0.001);
                let (d, u) = (down.saturating_sub(*d), up.saturating_sub(*u));
                snap.down_bps = d as f64 / secs;
                snap.up_bps = u as f64 / secs;
                self.down += d;
                self.up += u;
            }
            snap.net_name = name.clone();
            snap.net_ip = ip.to_string();
            self.last = Some((name, down, up, now));
        }
        snap.down_total = self.down;
        snap.up_total = self.up;
    }
}

/// Latest latency as f32 bits; NaN when unknown or turned off.
fn spawn_ping(shared: Arc<Shared>) -> Arc<AtomicU32> {
    let value = Arc::new(AtomicU32::new(f32::NAN.to_bits()));
    let out = value.clone();
    std::thread::spawn(move || {
        let mut seq = 0u16;
        loop {
            let on = shared.settings.lock().is_ok_and(|s| s.ping);
            let ms = if on { ping(seq) } else { None };
            out.store(ms.unwrap_or(f32::NAN).to_bits(), Ordering::Relaxed);
            seq = seq.wrapping_add(1);
            std::thread::sleep(PING_EVERY);
        }
    });
    value
}

/// macOS allows echo requests on datagram sockets without privileges.
fn ping(seq: u16) -> Option<f32> {
    // SAFETY: plain socket calls with buffers and lengths owned by this function.
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM, libc::IPPROTO_ICMP);
        if fd < 0 {
            return None;
        }
        let timeout = libc::timeval { tv_sec: 1, tv_usec: 0 };
        let size = size_of::<libc::timeval>() as libc::socklen_t;
        libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_RCVTIMEO, &timeout as *const _ as *const _, size);
        let mut to: libc::sockaddr_in = std::mem::zeroed();
        to.sin_len = size_of::<libc::sockaddr_in>() as u8;
        to.sin_family = libc::AF_INET as libc::sa_family_t;
        to.sin_addr.s_addr = u32::from_ne_bytes(PING_TARGET);
        let packet = echo_request(std::process::id() as u16, seq);
        let start = Instant::now();
        let len = size_of::<libc::sockaddr_in>() as libc::socklen_t;
        let sent = libc::sendto(fd, packet.as_ptr() as *const _, packet.len(), 0, &to as *const _ as *const _, len);
        let mut result = None;
        while sent > 0 && start.elapsed() < Duration::from_secs(1) {
            let mut buf = [0u8; 128];
            let n = libc::recv(fd, buf.as_mut_ptr() as *mut _, buf.len(), 0);
            if n <= 0 {
                break;
            }
            // The reply comes with its IP header, whose length is in the first byte.
            let icmp = (buf[0] & 0x0f) as usize * 4;
            if n as usize >= icmp + 8 && buf[icmp] == 0 && buf[icmp + 4..icmp + 8] == packet[4..8] {
                result = Some(start.elapsed().as_secs_f32() * 1000.0);
                break;
            }
        }
        libc::close(fd);
        result
    }
}
