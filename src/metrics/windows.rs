//! Background collector: PDH, DXGI, ADL, storage IOCTLs, IP Helper and sysinfo.
//! No administrator rights and no child processes.
use crate::model::*;
use crate::sampling::{Procs, run};
use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::net::{Ipv4Addr, UdpSocket};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Wdk::Graphics::Direct3D::*;
use windows::Win32::Foundation::{CloseHandle, FreeLibrary, HANDLE, HMODULE, LUID};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1};
use windows::Win32::NetworkManagement::IpHelper::*;
use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR, SOCKADDR_IN};
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::*;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::Win32::System::Memory::{
    FILE_MAP_READ, MEMORY_BASIC_INFORMATION, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, VirtualQuery,
};
use windows::Win32::System::Performance::*;
use windows::Win32::System::ProcessStatus::{GetPerformanceInfo, PERFORMANCE_INFORMATION};
use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::core::{PCWSTR, s, w};

/// PDH_FMT_NOCAP100, not exported by the crate; turbo goes past 100 %.
const NOCAP100: u32 = 0x8000;
const PERIOD: Duration = Duration::from_secs(1);
const PROC_EVERY: u64 = 2;
const SLOW_EVERY: u64 = 10;
const PING_EVERY: Duration = Duration::from_secs(5);
const PING_TARGET: Ipv4Addr = Ipv4Addr::new(1, 1, 1, 1);

/// The panel's process, and its GPU load in percent as f32 bits.
pub static PANEL_PID: AtomicU32 = AtomicU32::new(0);
pub static PANEL_GPU: AtomicU32 = AtomicU32::new(0);

/// Starts the sampling thread. `on_sample` runs after each published snapshot.
pub fn spawn(shared: Arc<Shared>, on_sample: impl Fn() + Send + 'static) {
    let ping = spawn_ping(shared.clone());
    std::thread::spawn(move || {
        crate::guard::keep_responsive();
        let mut collector = Collector::new(ping);
        run(&shared, || collector.sample(), on_sample)
    });
}

struct Collector {
    tick: u64,
    cpu_name: String,
    base_mhz: u32,
    pdh: Option<Pdh>,
    gpu: Option<GpuInfo>,
    storage: Arc<Mutex<Storage>>,
    net: Net,
    procs: Procs,
    ping: Arc<AtomicU32>,
}

impl Collector {
    fn new(ping: Arc<AtomicU32>) -> Self {
        let (cpu_name, base_mhz) = cpu_identity();
        Self {
            tick: 0,
            cpu_name,
            base_mhz,
            pdh: Pdh::new(),
            gpu: GpuInfo::detect(),
            storage: spawn_storage(),
            net: Net::default(),
            procs: Procs::new(),
            ping,
        }
    }

    fn sample(&mut self) -> Snapshot {
        let mut snap = Snapshot { cpu_name: self.cpu_name.clone(), ..Default::default() };

        let mut engines: HashMap<String, f32> = HashMap::new();
        let mut gpu_by_pid: HashMap<u32, f32> = HashMap::new();
        let mut gpu_mem = 0u64;
        if let Some(pdh) = &mut self.pdh {
            pdh.collect();
            let mut cores: Vec<((u32, u32), f32)> = Vec::new();
            pdh.each(pdh.utility, |name, v| {
                let v = v.clamp(0.0, 100.0) as f32;
                if name == "_Total" {
                    snap.cpu = v;
                } else if let Some((g, n)) = name.split_once(',')
                    && let (Ok(g), Ok(n)) = (g.parse(), n.parse())
                {
                    cores.push(((g, n), v));
                }
            });
            cores.sort_by_key(|c| c.0);
            snap.cores = cores.into_iter().map(|c| c.1).collect();
            let base = self.base_mhz as f64;
            pdh.each(pdh.performance, |_, v| snap.cpu_ghz = (base * v / 100.0 / 1000.0) as f32);

            let mut disks: Vec<Disk> = Vec::new();
            pdh.each(pdh.idle, |name, v| {
                if let Some(d) = disk_entry(&mut disks, name) {
                    d.active = (100.0 - v).clamp(0.0, 100.0) as f32;
                }
            });
            pdh.each(pdh.read, |name, v| {
                if let Some(d) = disk_entry(&mut disks, name) {
                    d.read_bps = v.max(0.0);
                }
            });
            pdh.each(pdh.write, |name, v| {
                if let Some(d) = disk_entry(&mut disks, name) {
                    d.write_bps = v.max(0.0);
                }
            });
            disks.sort_by_key(|d| d.index);
            snap.disks = disks;

            let luid = self.gpu.as_ref().map(|g| g.luid.as_str());
            pdh.each(pdh.gpu_engine, |name, v| {
                // "pid_1234_luid_0x.._0x.._phys_0_eng_0_engtype_3D"
                let Some((pid, engine)) = name.strip_prefix("pid_").and_then(|r| r.split_once('_')) else {
                    return;
                };
                if v <= 0.0 {
                    return;
                }
                if let Ok(pid) = pid.parse() {
                    *gpu_by_pid.entry(pid).or_default() += v as f32;
                }
                if luid.is_some_and(|l| engine.starts_with(l)) {
                    *engines.entry(engine.to_owned()).or_default() += v as f32;
                }
            });
            let load = |pid: u32| gpu_by_pid.get(&pid).copied().unwrap_or(0.0);
            crate::guard::set_own_gpu(load(std::process::id()));
            PANEL_GPU.store(load(PANEL_PID.load(Ordering::Relaxed)).to_bits(), Ordering::Relaxed);
            pdh.each(pdh.gpu_mem, |name, v| {
                if luid.is_some_and(|l| name.starts_with(l)) {
                    gpu_mem += v.max(0.0) as u64;
                }
            });
        }

        snap.gpu = self.gpu.as_ref().map(|info| {
            let mut gpu = Gpu {
                name: info.name.clone(),
                load: engines.values().copied().fold(0.0, f32::max).min(100.0),
                mem_used: gpu_mem,
                mem_total: info.mem_total,
                ..Default::default()
            };
            if let Some(adl) = &info.adl {
                adl.read(&mut gpu);
            }
            // Any other brand, or an AMD card without that library.
            if gpu.temp.is_none() {
                (gpu.temp, gpu.fan_rpm) = wddm_sensors(info.adapter);
            }
            gpu
        });

        if let Ok(mut storage) = self.storage.lock() {
            storage.wanted = snap.disks.iter().map(|d| d.index).collect();
            for d in &mut snap.disks {
                if let Some((model, temp)) = storage.disks.get(&d.index) {
                    d.model = model.clone();
                    d.temp = *temp;
                }
            }
            snap.volumes = storage.volumes.clone();
        }

        snap.cpu_temp = cpu_temp();
        memory(&mut snap);
        snap.uptime_s = unsafe { GetTickCount64() } / 1000;
        self.net.sample(&mut snap);

        let ping = f32::from_bits(self.ping.load(Ordering::Relaxed));
        snap.ping_ms = ping.is_finite().then_some(ping);

        if self.tick.is_multiple_of(PROC_EVERY) {
            self.procs.refresh(&gpu_by_pid);
        }
        snap.procs = self.procs.last.clone();

        self.tick += 1;
        snap
    }
}

// ---------------------------------------------------------------- PDH

struct Pdh {
    query: PDH_HQUERY,
    utility: Option<PDH_HCOUNTER>,
    performance: Option<PDH_HCOUNTER>,
    idle: Option<PDH_HCOUNTER>,
    read: Option<PDH_HCOUNTER>,
    write: Option<PDH_HCOUNTER>,
    gpu_engine: Option<PDH_HCOUNTER>,
    gpu_mem: Option<PDH_HCOUNTER>,
    /// Reused across reads; the item type guarantees alignment.
    buf: Vec<PDH_FMT_COUNTERVALUE_ITEM_W>,
}

impl Pdh {
    fn new() -> Option<Self> {
        let mut query = PDH_HQUERY::default();
        if unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut query) } != 0 {
            return None;
        }
        let add = |path: PCWSTR| {
            let mut counter = PDH_HCOUNTER::default();
            (unsafe { PdhAddEnglishCounterW(query, path, 0, &mut counter) } == 0).then_some(counter)
        };
        let pdh = Self {
            query,
            utility: add(w!(r"\Processor Information(*)\% Processor Utility")),
            performance: add(w!(r"\Processor Information(_Total)\% Processor Performance")),
            idle: add(w!(r"\PhysicalDisk(*)\% Idle Time")),
            read: add(w!(r"\PhysicalDisk(*)\Disk Read Bytes/sec")),
            write: add(w!(r"\PhysicalDisk(*)\Disk Write Bytes/sec")),
            gpu_engine: add(w!(r"\GPU Engine(*)\Utilization Percentage")),
            gpu_mem: add(w!(r"\GPU Adapter Memory(*)\Dedicated Usage")),
            buf: Vec::new(),
        };
        // Rate counters need a previous sample.
        pdh.collect();
        Some(pdh)
    }

    fn collect(&self) {
        unsafe { PdhCollectQueryData(self.query) };
    }

    /// Calls `f(instance, value)` for every instance with valid data.
    fn each(&mut self, counter: Option<PDH_HCOUNTER>, mut f: impl FnMut(&str, f64)) {
        let Some(counter) = counter else { return };
        let format = PDH_FMT(PDH_FMT_DOUBLE.0 | NOCAP100);
        let item = size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>();
        let mut name = String::new();
        // Retry because the instance list can grow between calls.
        for _ in 0..4 {
            let mut bytes = (self.buf.len() * item) as u32;
            let mut count = 0u32;
            let ptr = (!self.buf.is_empty()).then_some(self.buf.as_mut_ptr());
            let status = unsafe { PdhGetFormattedCounterArrayW(counter, format, &mut bytes, &mut count, ptr) };
            if status == PDH_MORE_DATA {
                let len = (bytes as usize).div_ceil(item) + 16;
                self.buf.resize(len, Default::default());
                continue;
            }
            if status != 0 {
                return;
            }
            for it in self.buf.iter().take(count as usize) {
                let status = it.FmtValue.CStatus;
                if status != PDH_CSTATUS_VALID_DATA && status != PDH_CSTATUS_NEW_DATA {
                    continue;
                }
                name.clear();
                // SAFETY: szName points into `buf`, filled by the call above.
                let wide = unsafe { it.szName.as_wide() };
                name.extend(char::decode_utf16(wide.iter().copied()).map(|c| c.unwrap_or('?')));
                f(&name, unsafe { it.FmtValue.Anonymous.doubleValue });
            }
            return;
        }
    }
}

impl Drop for Pdh {
    fn drop(&mut self) {
        unsafe { PdhCloseQuery(self.query) };
    }
}

/// Finds or creates the disk for an instance such as "0 C: D:"; skips "_Total".
fn disk_entry<'a>(disks: &'a mut Vec<Disk>, instance: &str) -> Option<&'a mut Disk> {
    let (index, letters) = instance.split_once(' ').unwrap_or((instance, ""));
    let index: u32 = index.parse().ok()?;
    let pos = disks.iter().position(|d| d.index == index).unwrap_or_else(|| {
        disks.push(Disk { index, letters: letters.to_owned(), ..Default::default() });
        disks.len() - 1
    });
    disks.get_mut(pos)
}

// ---------------------------------------------------------------- CPU, memory

fn wide_str(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

fn cpu_identity() -> (String, u32) {
    let key = w!(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0");
    let mut name = [0u16; 128];
    let mut size = size_of_val(&name) as u32;
    let _ = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key,
            w!("ProcessorNameString"),
            RRF_RT_REG_SZ,
            None,
            Some(name.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    let mut mhz = 0u32;
    let mut size = size_of::<u32>() as u32;
    let _ = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key,
            w!("~MHz"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut mhz).cast()),
            Some(&mut size),
        )
    };
    (wide_str(&name).trim().to_owned(), mhz)
}

/// Runs `f` on a block of memory that another program shares by name.
fn shared_memory<T>(name: PCWSTR, f: impl FnOnce(&[u8]) -> Option<T>) -> Option<T> {
    unsafe {
        let map = OpenFileMappingW(FILE_MAP_READ.0, false, name).ok()?;
        let view = MapViewOfFile(map, FILE_MAP_READ, 0, 0, 0);
        let mut out = None;
        if !view.Value.is_null() {
            let mut info = MEMORY_BASIC_INFORMATION::default();
            if VirtualQuery(Some(view.Value), &mut info, size_of_val(&info)) != 0 {
                // A copy, because the other program keeps writing. SAFETY: the region is mapped and that long.
                let mut copy = vec![0u8; info.RegionSize.min(1 << 16)];
                std::ptr::copy_nonoverlapping(view.Value.cast(), copy.as_mut_ptr(), copy.len());
                out = f(&copy);
            }
            let _ = UnmapViewOfFile(view);
        }
        let _ = CloseHandle(map);
        out
    }
}

/// Windows only gives this to kernel drivers, and Pulso does not install any. Two common programs
/// that have one share what they read while they are open.
fn cpu_temp() -> Option<f32> {
    shared_memory(w!("CoreTempMappingObjectEx"), core_temp)
        .or_else(|| shared_memory(w!("AIDA64_SensorValues"), aida))
        .filter(|t| (1.0..150.0).contains(t))
}

/// The hottest core, from the structure published at alcpu.com/CoreTemp/developers.html:
/// load[256], tjmax[128], cores, processors, temp[256] … fahrenheit, delta to tjmax.
fn core_temp(b: &[u8]) -> Option<f32> {
    let word = |at: usize| b.get(at..at + 4)?.try_into().ok().map(u32::from_le_bytes);
    let (cores, chips) = (word(1536)?, word(1540)?);
    let (fahrenheit, delta) = (*b.get(2684)? != 0, *b.get(2685)? != 0);
    let total = cores.checked_mul(chips).filter(|n| (1..=256).contains(n))?;
    (0..total)
        .filter_map(|i| {
            let t = f32::from_bits(word(1544 + i as usize * 4)?);
            let t = if delta { word(1024 + (i / cores) as usize * 4)? as f32 - t } else { t };
            Some(if fahrenheit { (t - 32.0) / 1.8 } else { t }).filter(|t| t.is_finite())
        })
        .reduce(f32::max)
}

/// `<temp><id>TCPUPKG</id><label>CPU Package</label><value>45</value></temp>` and so on, ending in 0.
fn aida(b: &[u8]) -> Option<f32> {
    let text = String::from_utf8_lossy(b.split(|c| *c == 0).next()?);
    let field = |item: &str, name: &str| {
        let from = item.split_once(&format!("<{name}>"))?.1;
        Some(from.split_once("</")?.0.trim().to_owned())
    };
    let temps: Vec<(String, f32)> = text
        .split("<temp>")
        .skip(1)
        .filter_map(|item| Some((field(item, "id")?, field(item, "value")?.replace(',', ".").parse().ok()?)))
        .collect();
    ["TCPUPKG", "TCPU"].iter().find_map(|id| temps.iter().find(|t| t.0 == *id).map(|t| t.1))
}

fn memory(snap: &mut Snapshot) {
    let mut pi = PERFORMANCE_INFORMATION::default();
    if unsafe { GetPerformanceInfo(&mut pi, size_of::<PERFORMANCE_INFORMATION>() as u32) }.is_err() {
        return;
    }
    let page = pi.PageSize as u64;
    snap.mem_total = pi.PhysicalTotal as u64 * page;
    snap.mem_used = pi.PhysicalTotal.saturating_sub(pi.PhysicalAvailable) as u64 * page;
    snap.commit_used = pi.CommitTotal as u64 * page;
    snap.commit_limit = pi.CommitLimit as u64 * page;
    snap.threads = pi.ThreadCount;
    snap.process_count = pi.ProcessCount;
}

// ---------------------------------------------------------------- GPU

struct GpuInfo {
    name: String,
    mem_total: u64,
    /// Prefix used by the GPU performance counter instances.
    luid: String,
    adapter: LUID,
    adl: Option<Adl>,
}

/// Temperature and fan speed as the display driver reports them to Windows (what Task Manager
/// shows). Works with every brand, but many integrated GPUs report nothing.
fn wddm_sensors(luid: LUID) -> (Option<f32>, Option<f32>) {
    let mut open = D3DKMT_OPENADAPTERFROMLUID { AdapterLuid: luid, ..Default::default() };
    if unsafe { D3DKMTOpenAdapterFromLuid(&mut open) }.is_err() {
        return (None, None);
    }
    let mut data = D3DKMT_ADAPTER_PERFDATA::default();
    let mut query = D3DKMT_QUERYADAPTERINFO {
        hAdapter: open.hAdapter,
        Type: KMTQAITYPE_ADAPTERPERFDATA,
        pPrivateDriverData: (&raw mut data).cast(),
        PrivateDriverDataSize: size_of::<D3DKMT_ADAPTER_PERFDATA>() as u32,
    };
    // SAFETY: `data` outlives the call and its size is the one declared.
    let status = unsafe { D3DKMTQueryAdapterInfo(&mut query) };
    let _ = unsafe { D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER { hAdapter: open.hAdapter }) };
    if status.is_err() {
        return (None, None);
    }
    // Tenths of a degree; 0 means not reported.
    let temp = data.Temperature as f32 / 10.0;
    let temp = (temp > 0.0 && temp < 150.0).then_some(temp);
    (temp, (data.FanRPM > 0).then_some(data.FanRPM as f32))
}

impl GpuInfo {
    /// The hardware adapter with the most dedicated memory.
    fn detect() -> Option<Self> {
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.ok()?;
        let mut best: Option<(u32, GpuInfo)> = None;
        for i in 0.. {
            let Ok(adapter) = (unsafe { factory.EnumAdapters1(i) }) else { break };
            let Ok(d) = (unsafe { adapter.GetDesc1() }) else { continue };
            if d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            let mem = d.DedicatedVideoMemory as u64;
            if best.as_ref().is_none_or(|(_, b)| mem > b.mem_total) {
                let info = GpuInfo {
                    name: wide_str(&d.Description).trim().to_owned(),
                    mem_total: mem,
                    luid: format!("luid_0x{:08X}_0x{:08X}", d.AdapterLuid.HighPart, d.AdapterLuid.LowPart),
                    adapter: d.AdapterLuid,
                    adl: None,
                };
                best = Some((d.VendorId, info));
            }
        }
        let (vendor, mut info) = best?;
        if vendor == 0x1002 {
            info.adl = Adl::load();
        }
        Some(info)
    }
}

// AMD Display Library. Layouts and indices from GPUOpen adl_structures.h / adl_defines.h.
const ADL_PMLOG_MAX_SENSORS: usize = 256;
const ADL_PMLOG_CLK_GFXCLK: usize = 1;
const ADL_PMLOG_TEMPERATURE_EDGE: usize = 8;
const ADL_PMLOG_FAN_RPM: usize = 14;
const ADL_PMLOG_INFO_ACTIVITY_GFX: usize = 19;
const ADL_PMLOG_ASIC_POWER: usize = 23;
const ADL_PMLOG_TEMPERATURE_HOTSPOT: usize = 27;
const ADL_PMLOG_BOARD_POWER: usize = 73;

#[repr(C)]
#[derive(Clone, Copy)]
struct AdlSensor {
    supported: i32,
    value: i32,
}

#[repr(C)]
struct AdlPmLog {
    size: i32,
    sensors: [AdlSensor; ADL_PMLOG_MAX_SENSORS],
}

impl AdlPmLog {
    fn get(&self, i: usize) -> Option<f32> {
        let s = self.sensors[i];
        (s.supported != 0).then_some(s.value as f32)
    }
}

type AdlContext = *mut c_void;
type AdlAlloc = unsafe extern "system" fn(i32) -> *mut c_void;
type AdlCreate = unsafe extern "system" fn(AdlAlloc, i32, *mut AdlContext) -> i32;
type AdlDestroy = unsafe extern "system" fn(AdlContext) -> i32;
type AdlCount = unsafe extern "system" fn(AdlContext, *mut i32) -> i32;
type AdlQuery = unsafe extern "system" fn(AdlContext, i32, *mut AdlPmLog) -> i32;

/// ADL only calls this for functions that return buffers; none of the ones used here do.
unsafe extern "system" fn adl_alloc(size: i32) -> *mut c_void {
    unsafe extern "C" {
        fn malloc(size: usize) -> *mut c_void;
    }
    unsafe { malloc(size.max(0) as usize) }
}

struct Adl {
    module: HMODULE,
    context: AdlContext,
    destroy: AdlDestroy,
    query: AdlQuery,
    adapter: i32,
}

impl Adl {
    fn load() -> Option<Self> {
        let module = unsafe { LoadLibraryExW(w!("atiadlxx.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }.ok()?;
        let adl = Self::init(module);
        if adl.is_none() {
            let _ = unsafe { FreeLibrary(module) };
        }
        adl
    }

    fn init(module: HMODULE) -> Option<Self> {
        // SAFETY: each symbol is transmuted to its documented ADL2 signature.
        let (create, destroy, count, query) = unsafe {
            (
                std::mem::transmute::<unsafe extern "system" fn() -> isize, AdlCreate>(GetProcAddress(
                    module,
                    s!("ADL2_Main_Control_Create"),
                )?),
                std::mem::transmute::<unsafe extern "system" fn() -> isize, AdlDestroy>(GetProcAddress(
                    module,
                    s!("ADL2_Main_Control_Destroy"),
                )?),
                std::mem::transmute::<unsafe extern "system" fn() -> isize, AdlCount>(GetProcAddress(
                    module,
                    s!("ADL2_Adapter_NumberOfAdapters_Get"),
                )?),
                std::mem::transmute::<unsafe extern "system" fn() -> isize, AdlQuery>(GetProcAddress(
                    module,
                    s!("ADL2_New_QueryPMLogData_Get"),
                )?),
            )
        };
        let mut context: AdlContext = std::ptr::null_mut();
        if unsafe { create(adl_alloc, 1, &mut context) } != 0 {
            return None;
        }
        let mut n = 0;
        let mut best: Option<(usize, i32)> = None;
        if unsafe { count(context, &mut n) } == 0 {
            // There is one index per display output, and integrated GPUs show up too:
            // keep the first adapter that exposes the most sensors.
            for i in 0..n {
                let mut log: AdlPmLog = unsafe { zeroed() };
                if unsafe { query(context, i, &mut log) } != 0 {
                    continue;
                }
                let supported = log.sensors.iter().filter(|s| s.supported != 0).count();
                if supported > 0 && best.is_none_or(|(b, _)| supported > b) {
                    best = Some((supported, i));
                }
            }
        }
        match best {
            Some((_, adapter)) => Some(Self { module, context, destroy, query, adapter }),
            None => {
                unsafe { destroy(context) };
                None
            }
        }
    }

    fn read(&self, gpu: &mut Gpu) {
        let mut log: AdlPmLog = unsafe { zeroed() };
        if unsafe { (self.query)(self.context, self.adapter, &mut log) } != 0 {
            return;
        }
        gpu.temp = log.get(ADL_PMLOG_TEMPERATURE_EDGE);
        gpu.hotspot = log.get(ADL_PMLOG_TEMPERATURE_HOTSPOT);
        gpu.power_w = log.get(ADL_PMLOG_BOARD_POWER).or_else(|| log.get(ADL_PMLOG_ASIC_POWER));
        gpu.fan_rpm = log.get(ADL_PMLOG_FAN_RPM);
        gpu.clock_mhz = log.get(ADL_PMLOG_CLK_GFXCLK);
        if let Some(load) = log.get(ADL_PMLOG_INFO_ACTIVITY_GFX) {
            gpu.load = load.clamp(0.0, 100.0);
        }
    }
}

impl Drop for Adl {
    fn drop(&mut self) {
        unsafe {
            (self.destroy)(self.context);
            let _ = FreeLibrary(self.module);
        }
    }
}

// ---------------------------------------------------------------- Disks, volumes

/// What the storage thread knows, plus the disks the sampler has seen.
#[derive(Default)]
struct Storage {
    wanted: Vec<u32>,
    /// Model and temperature by physical drive index.
    disks: HashMap<u32, (String, Option<f32>)>,
    volumes: Vec<Volume>,
}

/// Drive queries can block for seconds (a sleeping or busy disk), so they run
/// apart from the sampler. The lock is never held during a query.
fn spawn_storage() -> Arc<Mutex<Storage>> {
    let shared = Arc::new(Mutex::new(Storage::default()));
    let out = shared.clone();
    std::thread::spawn(move || {
        let mut known: HashMap<u32, (String, Option<f32>)> = HashMap::new();
        let mut tick = 0u64;
        loop {
            let slow = tick.is_multiple_of(SLOW_EVERY);
            if slow {
                let volumes = volumes();
                if let Ok(mut s) = out.lock() {
                    s.volumes = volumes;
                }
            }
            let wanted = out.lock().map(|s| s.wanted.clone()).unwrap_or_default();
            for index in wanted {
                let new = !known.contains_key(&index);
                if new || slow {
                    let entry = known.entry(index).or_default();
                    query_disk(index, new, entry);
                    if let Ok(mut s) = out.lock() {
                        s.disks.insert(index, entry.clone());
                    }
                }
            }
            tick += 1;
            std::thread::sleep(PERIOD);
        }
    });
    shared
}

/// Fills the model (once) and refreshes the temperature; works with zero access rights.
fn query_disk(index: u32, need_model: bool, entry: &mut (String, Option<f32>)) {
    let path: Vec<u16> = format!(r"\\.\PhysicalDrive{index}").encode_utf16().chain([0]).collect();
    let opened = unsafe {
        CreateFileW(
            PCWSTR(path.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    };
    let Ok(handle) = opened else {
        entry.1 = None;
        return;
    };
    let mut buf = [0u64; 128];
    if need_model
        && let Some(len) = storage_query(handle, StorageDeviceProperty, &mut buf)
        && len >= size_of::<STORAGE_DEVICE_DESCRIPTOR>()
    {
        // SAFETY: the buffer is 8-byte aligned and holds the descriptor.
        let desc = unsafe { &*buf.as_ptr().cast::<STORAGE_DEVICE_DESCRIPTOR>() };
        let bytes: Vec<u8> = buf.iter().flat_map(|v| v.to_ne_bytes()).take(len).collect();
        let text = |offset: u32| {
            let tail = bytes.get(offset as usize..).filter(|_| offset != 0).unwrap_or_default();
            String::from_utf8_lossy(tail.split(|&b| b == 0).next().unwrap_or_default()).trim().to_owned()
        };
        let (vendor, product) = (text(desc.VendorIdOffset), text(desc.ProductIdOffset));
        entry.0 = format!("{vendor} {product}").trim().to_owned();
    }
    buf.fill(0);
    entry.1 = storage_query(handle, StorageDeviceTemperatureProperty, &mut buf)
        .filter(|&len| len >= size_of::<STORAGE_TEMPERATURE_DATA_DESCRIPTOR>())
        .and_then(|_| {
            // SAFETY: as above; TemperatureInfo[0] is part of the fixed struct.
            let d = unsafe { &*buf.as_ptr().cast::<STORAGE_TEMPERATURE_DATA_DESCRIPTOR>() };
            let t = d.TemperatureInfo[0].Temperature;
            (d.InfoCount > 0 && t > 0 && t < 150).then_some(t as f32)
        });
    let _ = unsafe { CloseHandle(handle) };
}

fn storage_query(handle: HANDLE, property: STORAGE_PROPERTY_ID, out: &mut [u64]) -> Option<usize> {
    let query = STORAGE_PROPERTY_QUERY { PropertyId: property, QueryType: PropertyStandardQuery, ..Default::default() };
    let mut returned = 0u32;
    unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some((&raw const query).cast()),
            size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            Some(out.as_mut_ptr().cast()),
            size_of_val(out) as u32,
            Some(&mut returned),
            None,
        )
    }
    .ok()?;
    Some(returned as usize)
}

fn volumes() -> Vec<Volume> {
    const DRIVE_FIXED: u32 = 3;
    let mut names = [0u16; 512];
    let len = unsafe { GetLogicalDriveStringsW(Some(&mut names)) } as usize;
    let mut out = Vec::new();
    for root in names[..len.min(names.len())].split(|&c| c == 0).filter(|r| !r.is_empty()) {
        let z: Vec<u16> = root.iter().copied().chain([0]).collect();
        let path = PCWSTR(z.as_ptr());
        if unsafe { GetDriveTypeW(path) } != DRIVE_FIXED {
            continue;
        }
        let (mut total, mut free) = (0u64, 0u64);
        if unsafe { GetDiskFreeSpaceExW(path, None, Some(&mut total), Some(&mut free)) }.is_err() {
            continue;
        }
        let mut label = [0u16; 261];
        let _ = unsafe { GetVolumeInformationW(path, Some(&mut label), None, None, None, None) };
        let mount = String::from_utf16_lossy(root).trim_end_matches('\\').to_owned();
        out.push(Volume { mount, label: wide_str(&label), total, free });
    }
    out
}

// ---------------------------------------------------------------- Network

#[derive(Default)]
struct Net {
    /// Interface index, bytes in, bytes out and when they were read.
    prev: Option<(u32, u64, u64, Instant)>,
    down_total: u64,
    up_total: u64,
}

fn default_interface() -> Option<u32> {
    let mut addr = SOCKADDR_IN { sin_family: AF_INET, ..Default::default() };
    addr.sin_addr.S_un.S_addr = u32::from_ne_bytes(PING_TARGET.octets());
    let mut index = 0u32;
    let status = unsafe { GetBestInterfaceEx((&raw const addr).cast::<SOCKADDR>(), &mut index) };
    (status == 0).then_some(index)
}

/// Connecting a UDP socket sends nothing; it only selects the source address.
fn local_ip() -> Option<String> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((PING_TARGET, 53)).ok()?;
    Some(socket.local_addr().ok()?.ip().to_string())
}

impl Net {
    fn sample(&mut self, snap: &mut Snapshot) {
        snap.down_total = self.down_total;
        snap.up_total = self.up_total;
        let Some(index) = default_interface() else {
            self.prev = None;
            return;
        };
        // One row only: GetIfTable2 copies every interface and costs far more.
        let mut row = MIB_IF_ROW2 { InterfaceIndex: index, ..Default::default() };
        if unsafe { GetIfEntry2(&mut row) }.0 != 0 {
            self.prev = None;
            return;
        }
        let (alias, rx, tx) = (wide_str(&row.Alias), row.InOctets, row.OutOctets);
        let now = Instant::now();
        // A different interface only sets a new baseline, so it cannot spike.
        if let Some((i, old_rx, old_tx, at)) = self.prev
            && i == index
        {
            let secs = now.duration_since(at).as_secs_f64();
            let (down, up) = (rx.saturating_sub(old_rx), tx.saturating_sub(old_tx));
            if secs > 0.0 {
                snap.down_bps = down as f64 / secs;
                snap.up_bps = up as f64 / secs;
            }
            self.down_total += down;
            self.up_total += up;
        }
        self.prev = Some((index, rx, tx, now));
        snap.down_total = self.down_total;
        snap.up_total = self.up_total;
        snap.net_name = alias;
        snap.net_ip = local_ip().unwrap_or_default();
    }
}

/// Latest round trip in ms as f32 bits; NaN when off or failed.
fn spawn_ping(shared: Arc<Shared>) -> Arc<AtomicU32> {
    let result = Arc::new(AtomicU32::new(f32::NAN.to_bits()));
    let out = result.clone();
    std::thread::spawn(move || {
        let Ok(icmp) = (unsafe { IcmpCreateFile() }) else { return };
        let mut was_on = false;
        let mut next = Instant::now();
        loop {
            let on = shared.settings.lock().is_ok_and(|s| s.ping);
            if !on {
                out.store(f32::NAN.to_bits(), Ordering::Relaxed);
            } else if !was_on || Instant::now() >= next {
                next = Instant::now() + PING_EVERY;
                out.store(ping_once(icmp).unwrap_or(f32::NAN).to_bits(), Ordering::Relaxed);
            }
            was_on = on;
            std::thread::sleep(PERIOD);
        }
    });
    result
}

fn ping_once(icmp: HANDLE) -> Option<f32> {
    let data = [0u8; 32];
    // Room for one reply, the echoed data and an ICMP error, 8-byte aligned.
    let mut reply = [0u64; 32];
    let count = unsafe {
        IcmpSendEcho(
            icmp,
            u32::from_ne_bytes(PING_TARGET.octets()),
            data.as_ptr().cast(),
            data.len() as u16,
            None,
            reply.as_mut_ptr().cast(),
            size_of_val(&reply) as u32,
            1000,
        )
    };
    // SAFETY: the buffer is larger than ICMP_ECHO_REPLY and aligned for it.
    let echo = unsafe { &*reply.as_ptr().cast::<ICMP_ECHO_REPLY>() };
    (count > 0 && echo.Status == 0).then_some(echo.RoundTripTime as f32)
}

// ---------------------------------------------------------------- Processes

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_temperature_from_other_programs() {
        let mut b = vec![0u8; 2688];
        let mut put = |at: usize, v: u32| b[at..at + 4].copy_from_slice(&v.to_le_bytes());
        put(1024, 100);
        put(1536, 2);
        put(1540, 1);
        put(1544, 61.0f32.to_bits());
        put(1548, 58.0f32.to_bits());
        assert_eq!(core_temp(&b), Some(61.0));
        b[2685] = 1;
        assert_eq!(core_temp(&b), Some(42.0));
        assert_eq!(core_temp(&b[..2000]), None);
        assert_eq!(core_temp(&[0; 2688]), None);

        let text = b"<sys><id>SCPUUTI</id><label>CPU</label><value>7</value></sys>\
            <temp><id>TCPU</id><label>CPU</label><value>41</value></temp>\
            <temp><id>TCPUPKG</id><label>CPU Package</label><value>47</value></temp>\0<temp>";
        assert_eq!(aida(text), Some(47.0));
        assert_eq!(aida(b"<temp><id>TGPU1</id><value>50</val"), None);
        assert_eq!(aida(b""), None);
    }

    /// Needs an AMD card: `cargo test -- --ignored --nocapture wddm`
    #[test]
    #[ignore]
    fn wddm_matches_adl() {
        let info = GpuInfo::detect().unwrap();
        let mut gpu = Gpu::default();
        info.adl.as_ref().unwrap().read(&mut gpu);
        let (temp, fan) = wddm_sensors(info.adapter);
        println!("ADL {:?} °C {:?} rpm, WDDM {temp:?} °C {fan:?} rpm", gpu.temp, gpu.fan_rpm);
        assert!((temp.unwrap() - gpu.temp.unwrap()).abs() <= 3.0);
    }
}
