//! Runs the collector for a few seconds and prints what it sees and what it costs.
//! `cargo run --example probe -- [seconds]`
#[allow(dead_code)]
#[path = "../src/guard.rs"]
mod guard;
#[cfg_attr(windows, path = "../src/metrics/windows.rs")]
#[cfg_attr(target_os = "macos", path = "../src/metrics/macos.rs")]
mod metrics;
#[allow(dead_code)]
#[path = "../src/model.rs"]
mod model;
#[path = "../src/sampling.rs"]
mod sampling;

use model::*;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
fn cpu_time_ms() -> f64 {
    let mut u: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut u) };
    let ms = |t: libc::timeval| t.tv_sec as f64 * 1000.0 + t.tv_usec as f64 / 1000.0;
    ms(u.ru_utime) + ms(u.ru_stime)
}

#[cfg(windows)]
fn cpu_time_ms() -> f64 {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let (mut c, mut e, mut k, mut u) =
        (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    if unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) }.is_err() {
        return f64::NAN;
    }
    let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as f64 / 10_000.0;
    t(k) + t(u)
}

fn main() {
    let secs: u64 = std::env::args().nth(1).and_then(|a| a.parse().ok()).unwrap_or(6);
    let shared = Arc::new(Shared::new(Settings::default()));
    let (tx, rx) = mpsc::channel();
    let start = Instant::now();
    metrics::spawn(shared.clone(), move || {
        let _ = tx.send(sampling::COLLECT_US.load(Ordering::Relaxed));
    });

    let mut times = Vec::new();
    let mut base = None;
    for n in 0..secs {
        let Ok(us) = rx.recv_timeout(Duration::from_secs(10)) else { break };
        let at = start.elapsed().as_secs_f64();
        times.push(us as f64 / 1000.0);
        // Steady state starts after the first sample (initialisation excluded).
        base.get_or_insert_with(|| (cpu_time_ms(), Instant::now()));
        let s = shared.snap.lock().unwrap();
        println!(
            "#{n} t={at:.3}s collect={:.2}ms cpu={:.1}% {:.2}GHz gpu={:.1}% down={:.0} up={:.0} ping={:?}",
            us as f64 / 1000.0,
            s.cpu,
            s.cpu_ghz,
            s.gpu.as_ref().map_or(f32::NAN, |g| g.load),
            s.down_bps,
            s.up_bps,
            s.ping_ms
        );
    }

    if let Some((cpu0, t0)) = base {
        let (cpu, wall) = (cpu_time_ms() - cpu0, t0.elapsed().as_secs_f64() * 1000.0);
        let logical = std::thread::available_parallelism().map_or(1, |n| n.get());
        println!(
            "\nsteady: {cpu:.0} ms CPU in {wall:.0} ms = {:.2}% of one core = {:.3}% of the machine ({logical} threads)",
            cpu / wall * 100.0,
            cpu / wall * 100.0 / logical as f64
        );
        println!("total process CPU incl. init: {:.0} ms", cpu_time_ms());
    }
    let avg = times.iter().sum::<f64>() / times.len().max(1) as f64;
    println!(
        "collection time: avg {avg:.2} ms, max {:.2} ms over {} samples",
        times.iter().fold(0.0f64, |a, &b| a.max(b)),
        times.len()
    );

    let mut s = shared.snap.lock().unwrap().clone();
    let procs = std::mem::take(&mut s.procs);
    println!("\n{s:#?}");
    let zero = procs.iter().filter(|p| p.mem == 0).map(|p| p.name.as_str()).collect::<Vec<_>>();
    println!("\nprocess groups: {}, without memory data: {} {:?}", procs.len(), zero.len(), zero);
    for (title, key) in [("cpu", 0), ("mem", 1)] {
        let mut top: Vec<&Proc> = procs.iter().collect();
        top.sort_by(|a, b| if key == 0 { b.cpu.total_cmp(&a.cpu) } else { b.mem.cmp(&a.mem) });
        println!("\ntop 5 by {title}:");
        for p in top.iter().take(5) {
            println!(
                "  {:<32} x{:<3} cpu={:.2}% mem={:.0}MB gpu={:.1}% io={:.0}B/s",
                p.name,
                p.pids.len(),
                p.cpu,
                p.mem as f64 / 1048576.0,
                p.gpu,
                p.io_bps
            );
        }
    }
    println!("\nhistory len: {}", shared.history.lock().unwrap().last(Series::Cpu, 3600).len());
}
