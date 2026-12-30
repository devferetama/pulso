//! Keeps Pulso itself cheap: paced drawing, limits enforced by the system, and a watchdog that
//! first drops to a light mode and then closes the app if it still uses too much.
use crate::model::{Settings, Shared};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Memory that closes the app when held, and the hard limit the system enforces.
const MEMORY_MAX: u64 = 500 << 20;
#[cfg(windows)]
const MEMORY_HARD: u64 = 900 << 20;
const CHECK_EVERY: Duration = Duration::from_secs(2);
/// Consecutive bad checks before going light, and then before closing.
const STRIKES_LIGHT: u32 = 5;
const STRIKES_CLOSE: u32 = 8;

static LIGHT: AtomicBool = AtomicBool::new(false);
/// GPU load of this process in percent, as f32 bits; written by the collector.
static OWN_GPU: AtomicU32 = AtomicU32::new(0);
/// The previous run ended with a problem.
static LAST_CLOSED: AtomicBool = AtomicBool::new(false);
/// This process only shows the panel.
static IS_PANEL: AtomicBool = AtomicBool::new(false);
/// Frames drawn by all the windows.
static FRAMES: AtomicU32 = AtomicU32::new(0);
/// The latest checks, for the report.
static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());
static SHARED: OnceLock<Arc<Shared>> = OnceLock::new();
/// Argument that makes a new copy only show the problem report.
pub const NOTICE_ARG: &str = "--aviso";

pub fn light() -> bool {
    LIGHT.load(Ordering::Relaxed)
}

pub fn last_closed() -> bool {
    LAST_CLOSED.load(Ordering::Relaxed)
}

#[cfg(windows)]
pub fn set_own_gpu(load: f32) {
    OWN_GPU.store(load.to_bits(), Ordering::Relaxed);
}

/// The panel cannot read this by itself: its state comes from the background process.
#[cfg(windows)]
pub fn follow(light: bool, last_closed: bool) {
    LAST_CLOSED.store(last_closed, Ordering::Relaxed);
    if light {
        LIGHT.store(true, Ordering::Relaxed);
    }
}

/// The process runs below normal priority, so on a saturated PC it would get no turns at all. The
/// two threads that read and draw the meters use little, and get back the normal priority.
#[cfg(windows)]
pub fn keep_responsive() {
    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
}

/// Shortest time between two frames of a window.
pub fn frame_time() -> Duration {
    Duration::from_millis(if light() { 100 } else { 16 })
}

pub fn count_frame() {
    FRAMES.fetch_add(1, Ordering::Relaxed);
}

/// One per window. Sleeps so a window never draws faster than its cap, whatever asks for it:
/// egui repaints on every mouse move, and vertical sync can be off in the driver.
#[derive(Default)]
pub struct Pace(Option<Instant>);

impl Pace {
    pub fn wait(&mut self) {
        if let Some(rest) = self.0.and_then(|t| frame_time().checked_sub(t.elapsed())) {
            std::thread::sleep(rest);
        }
        self.0 = Some(Instant::now());
        count_frame();
    }
}

/// CPU this process may use, in cores: one, or a quarter of a small machine.
fn cpu_cap(cores: f32) -> f32 {
    (cores / 4.0).min(1.0)
}

#[derive(PartialEq, Debug)]
enum Verdict {
    Fine,
    GoLight,
    Close(String),
}

#[derive(Default)]
struct Judge {
    strikes: u32,
    memory_strikes: u32,
    light: bool,
}

impl Judge {
    /// `cpu` is the share of the cap in use (0 to 1); `gpu` is in percent.
    fn check(&mut self, cpu: f32, gpu: f32, memory: u64) -> Verdict {
        self.memory_strikes = if memory > MEMORY_MAX { self.memory_strikes + 1 } else { 0 };
        if self.memory_strikes >= STRIKES_LIGHT {
            return Verdict::Close(format!("usaba {} MB de memoria", memory >> 20));
        }
        let (max_cpu, max_gpu) = if self.light { (0.6, 40.0) } else { (0.4, 30.0) };
        self.strikes = if cpu > max_cpu || gpu > max_gpu { self.strikes + 1 } else { 0 };
        if !self.light && self.strikes >= STRIKES_LIGHT {
            self.light = true;
            self.strikes = 0;
            return Verdict::GoLight;
        }
        if self.light && self.strikes >= STRIKES_CLOSE {
            return Verdict::Close(if cpu > max_cpu {
                "usaba demasiado procesador".into()
            } else {
                "usaba demasiada tarjeta gráfica".into()
            });
        }
        Verdict::Fine
    }
}

fn report_path() -> Option<PathBuf> {
    Settings::path().map(|p| p.with_file_name("pulso-error.txt"))
}

/// Saves what is needed to find the cause and shows it from a new process, since this one is
/// about to end. Nothing is sent anywhere: the user decides whether to share it.
pub fn report(why: &str) {
    static ONCE: AtomicBool = AtomicBool::new(false);
    if ONCE.swap(true, Ordering::Relaxed) {
        return;
    }
    let mut text = format!(
        "{} {} se cerró: {why}\nSistema: {}\nHilos: {}\n",
        if IS_PANEL.load(Ordering::Relaxed) { "El panel de Pulso" } else { "Pulso" },
        env!("CARGO_PKG_VERSION"),
        sysinfo::System::long_os_version().unwrap_or_default(),
        std::thread::available_parallelism().map_or(0, |n| n.get()),
    );
    // Only try_lock: the thread that failed may hold any of these.
    if let Some(shared) = SHARED.get() {
        if let Ok(s) = shared.snap.try_lock() {
            let gpu = s.gpu.as_ref().map_or("no detectada", |g| g.name.as_str());
            text += &format!("Procesador: {}\nGráfica: {gpu}\nProcesos: {}\n", s.cpu_name, s.process_count);
        }
        if let Ok(s) = shared.settings.try_lock() {
            text += &format!("Widget: {}, barra: {}\n", s.widget, s.strip);
        }
        text += &format!("Panel abierto: {}\n", shared.panel_open.load(Ordering::Relaxed));
    }
    if let Ok(log) = LOG.try_lock() {
        text += &format!("Últimas mediciones de Pulso, cada {} s:\n{}\n", CHECK_EVERY.as_secs(), log.join("\n"));
    }
    let Some(path) = report_path() else { return };
    if std::fs::write(path, text).is_ok()
        && let Ok(exe) = std::env::current_exe()
    {
        let _ = std::process::Command::new(exe).arg(NOTICE_ARG).stdin(Stdio::null()).stdout(Stdio::null()).spawn();
    }
}

/// Runs in the new process: shows the saved report and copies it if the user wants to.
pub fn show_notice() {
    if let Some(text) = report_path().and_then(|p| std::fs::read_to_string(p).ok()) {
        let first = text.lines().next().unwrap_or_default();
        #[cfg(feature = "prueba")]
        if std::env::var_os("PULSO_SIN_FOCO").is_some() {
            // Automatic tests: no message box over whatever the user is doing.
            let _ = std::fs::write(report_path().unwrap().with_file_name("aviso-visto.txt"), first);
            return;
        }
        os::notice(
            &format!(
                "{first}.\n\nPulso se cerró para no afectar tu equipo. No se envió nada.\n\n\
             ¿Copiar el detalle para mandárselo a quien te pasó Pulso?"
            ),
            &text,
        );
    }
}

/// After a failure, the next run starts light and says so. The report is kept under another name.
pub fn recover() {
    if let Some(path) = report_path()
        && std::fs::rename(&path, path.with_file_name("pulso-error-anterior.txt")).is_ok()
    {
        LAST_CLOSED.store(true, Ordering::Relaxed);
        LIGHT.store(true, Ordering::Relaxed);
    }
}

/// `close` asks the app to quit in order; it is ended anyway if it does not.
pub fn start(shared: Arc<Shared>, panel_only: bool, close: impl Fn() + Send + 'static) {
    let _ = SHARED.set(shared);
    IS_PANEL.store(panel_only, Ordering::Relaxed);
    if !panel_only {
        recover();
    }
    std::panic::set_hook(Box::new(|info| {
        // Only the file name: the full path would include the folders of the build machine.
        let at = info.location().map(|l| {
            let file = l.file().rsplit(['/', '\\']).next().unwrap_or_default();
            format!(" ({file}:{})", l.line())
        });
        let what = info.payload_as_str().unwrap_or("error interno");
        report(&format!("{what}{}", at.unwrap_or_default()));
        // Aborting would leave the process frozen on screen while the system writes its own report.
        os::end();
    }));
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get()) as f32;
    let cap = cpu_cap(cores);
    os::limit(cap / cores);
    std::thread::spawn(move || {
        let mut judge = Judge { light: light(), ..Default::default() };
        let (mut cpu, mut at) = (os::cpu_time(), Instant::now());
        loop {
            std::thread::sleep(CHECK_EVERY);
            let now = os::cpu_time();
            let secs = at.elapsed().as_secs_f32();
            let used = now.saturating_sub(cpu).as_secs_f32() / secs / cap;
            (cpu, at) = (now, Instant::now());
            let (gpu, memory) = (f32::from_bits(OWN_GPU.load(Ordering::Relaxed)), os::memory());
            if let Ok(mut log) = LOG.lock() {
                if log.len() == 30 {
                    log.remove(0);
                }
                log.push(format!(
                    "CPU {:.0}% del tope, GPU {gpu:.0}%, {} MB, {:.0} cuadros/s, lectura {} ms{}",
                    used * 100.0,
                    memory >> 20,
                    FRAMES.swap(0, Ordering::Relaxed) as f32 / secs,
                    crate::sampling::COLLECT_US.load(Ordering::Relaxed) / 1000,
                    if light() { ", liviano" } else { "" },
                ));
            }
            match judge.check(used, gpu, memory) {
                Verdict::Fine => {}
                Verdict::GoLight => LIGHT.store(true, Ordering::Relaxed),
                Verdict::Close(why) => {
                    report(&why);
                    close();
                    std::thread::sleep(Duration::from_secs(2));
                    std::process::exit(1);
                }
            }
        }
    });
}

#[cfg(windows)]
mod os {
    use std::mem::size_of;
    use std::time::Duration;
    use windows::Win32::Foundation::{FILETIME, HANDLE};
    use windows::Win32::System::DataExchange::*;
    use windows::Win32::System::Diagnostics::Debug::{EXCEPTION_POINTERS, SetUnhandledExceptionFilter};
    use windows::Win32::System::JobObjects::*;
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    use windows::Win32::System::ProcessStatus::*;
    use windows::Win32::System::Threading::*;
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::{HSTRING, w};

    /// Crashes outside Rust, such as in a graphics driver.
    unsafe extern "system" fn crashed(info: *const EXCEPTION_POINTERS) -> i32 {
        // SAFETY: Windows passes valid pointers to this filter.
        let code = unsafe { info.as_ref().and_then(|i| i.ExceptionRecord.as_ref()) }.map_or(0, |r| r.ExceptionCode.0);
        super::report(&format!("falla 0x{code:08X} del sistema o de un controlador"));
        1 // End now, instead of staying frozen on screen while Windows writes its own report.
    }

    pub fn end() {
        let _ = unsafe { TerminateProcess(GetCurrentProcess(), 101) };
    }

    pub fn notice(message: &str, detail: &str) {
        let flags = MB_YESNO | MB_ICONWARNING | MB_SETFOREGROUND;
        if unsafe { MessageBoxW(None, &HSTRING::from(message), w!("Pulso se cerró"), flags) } == IDYES {
            copy(detail);
        }
    }

    fn copy(text: &str) {
        const CF_UNICODETEXT: u32 = 13;
        let wide: Vec<u16> = text.replace('\n', "\r\n").encode_utf16().chain([0]).collect();
        unsafe {
            if OpenClipboard(None).is_err() {
                return;
            }
            let _ = EmptyClipboard();
            if let Ok(memory) = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2) {
                let to = GlobalLock(memory).cast::<u16>();
                if !to.is_null() {
                    // SAFETY: the block was allocated with this exact size; the clipboard then owns it.
                    std::ptr::copy_nonoverlapping(wide.as_ptr(), to, wide.len());
                    let _ = GlobalUnlock(memory);
                    let _ = SetClipboardData(CF_UNICODETEXT, Some(HANDLE(memory.0)));
                }
            }
            let _ = CloseClipboard();
        }
    }

    /// `share` is the fraction of the whole processor. Each limit is optional: a job this process
    /// already belongs to may forbid it, and the watchdog still works.
    pub fn limit(share: f32) {
        unsafe {
            SetUnhandledExceptionFilter(Some(crashed));
            let _ = SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS);
            // The panel, and a copy started by an update, are already inside the job of the process
            // that launched them. Another job would take its share from that one's, not from the machine.
            let mut current = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION::default();
            let size = size_of_val(&current) as u32;
            let info = (&raw mut current).cast();
            if QueryInformationJobObject(None, JobObjectCpuRateControlInformation, info, size, None).is_ok()
                && current.ControlFlags.contains(JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP)
            {
                return;
            }
            let Ok(job) = CreateJobObjectW(None, None) else { return };
            let mut rate = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION {
                ControlFlags: JOB_OBJECT_CPU_RATE_CONTROL_ENABLE | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
                ..Default::default()
            };
            rate.Anonymous.CpuRate = ((share * 10_000.0) as u32).clamp(1, 10_000);
            let _ = SetInformationJobObject(
                job,
                JobObjectCpuRateControlInformation,
                (&raw const rate).cast(),
                size_of_val(&rate) as u32,
            );
            let mut memory = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
                ProcessMemoryLimit: super::MEMORY_HARD as usize,
                ..Default::default()
            };
            memory.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_PROCESS_MEMORY;
            let _ = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const memory).cast(),
                size_of_val(&memory) as u32,
            );
            // The handle stays open on purpose: the job lives as long as the process.
            let _ = AssignProcessToJobObject(job, GetCurrentProcess());
        }
    }

    pub fn cpu_time() -> Duration {
        let [mut created, mut ended, mut kernel, mut user] = [FILETIME::default(); 4];
        let _ = unsafe { GetProcessTimes(GetCurrentProcess(), &mut created, &mut ended, &mut kernel, &mut user) };
        let ticks = |t: FILETIME| (t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64;
        Duration::from_nanos((ticks(kernel) + ticks(user)) * 100)
    }

    pub fn memory() -> u64 {
        let mut m = PROCESS_MEMORY_COUNTERS_EX::default();
        let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        // SAFETY: the function accepts the extended struct when `size` says so.
        let _ = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut m).cast(), size) };
        m.PrivateUsage as u64
    }
}

#[cfg(target_os = "macos")]
mod os {
    use std::time::Duration;

    pub fn end() {
        // SAFETY: ends the process at once, without running anything else.
        unsafe { libc::_exit(101) };
    }

    pub fn notice(message: &str, detail: &str) {
        // The texts go as arguments, so nothing in them can run as script.
        let script = [
            "on run a",
            "display dialog (item 1 of a) with title \"Pulso\" buttons {\"No\", \"Copiar\"} default button 2",
            "if button returned of result is \"Copiar\" then set the clipboard to (item 2 of a)",
            "end run",
        ];
        let mut cmd = std::process::Command::new("/usr/bin/osascript");
        for line in script {
            cmd.args(["-e", line]);
        }
        let _ = cmd.args([message, detail]).status();
    }

    pub fn limit(_: f32) {
        unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 5) };
    }

    fn usage() -> libc::rusage {
        // SAFETY: rusage is plain data and the call fills it.
        unsafe {
            let mut u: libc::rusage = std::mem::zeroed();
            libc::getrusage(libc::RUSAGE_SELF, &mut u);
            u
        }
    }

    pub fn cpu_time() -> Duration {
        let u = usage();
        let time = |t: libc::timeval| Duration::from_secs(t.tv_sec as u64) + Duration::from_micros(t.tv_usec as u64);
        time(u.ru_utime) + time(u.ru_stime)
    }

    /// The peak, in bytes: macOS has no simple call for the current value.
    pub fn memory() -> u64 {
        usage().ru_maxrss as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sustained_load_goes_light_and_then_closes() {
        let mut j = Judge::default();
        for _ in 1..STRIKES_LIGHT {
            assert_eq!(j.check(1.0, 0.0, 0), Verdict::Fine);
        }
        assert_eq!(j.check(1.0, 0.0, 0), Verdict::GoLight);
        for _ in 1..STRIKES_CLOSE {
            assert_eq!(j.check(1.0, 0.0, 0), Verdict::Fine);
        }
        assert!(matches!(j.check(1.0, 0.0, 0), Verdict::Close(_)));
    }

    #[test]
    fn short_peaks_are_forgiven() {
        let mut j = Judge::default();
        for i in 0..200 {
            let busy = i % 4 != 0;
            assert_eq!(j.check(if busy { 1.0 } else { 0.05 }, 0.0, 0), Verdict::Fine);
        }
    }

    #[test]
    fn memory_and_gpu_also_close() {
        let mut j = Judge::default();
        assert!((0..STRIKES_LIGHT).any(|_| matches!(j.check(0.0, 0.0, MEMORY_MAX + 1), Verdict::Close(_))));
        let mut j = Judge { light: true, ..Default::default() };
        assert!((0..STRIKES_CLOSE).any(|_| matches!(j.check(0.0, 90.0, 0), Verdict::Close(_))));
    }

    #[test]
    fn the_cap_shrinks_on_small_machines() {
        assert_eq!((cpu_cap(2.0), cpu_cap(4.0), cpu_cap(20.0)), (0.5, 1.0, 1.0));
    }
}
