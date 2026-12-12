// Cheip OS: frame timing, one line a second while frames are drawn
// (CHEIP_FRAME_STATS=1). It answers where a slow frame loses its time:
//   flips   how many frames reached the screen 1, 2, 3 or more refreshes
//           after the one before (1 = full rate, 2 = a refresh missed)
//   draw    CPU: the item tree walked, Skia recorded and sent to GL
//   wait    CPU waiting for the screen to take the frame before
//   swap    eglSwapBuffers (Mesa hands the frame to the GPU)
//   present the buffer locked, wrapped and flipped (or queued)
//   touch   touch events in that second; age: from the touch panel's
//           interrupt (kernel time) to the shell reading it; handle: the
//           shell's time on them; to screen: from the touch to the flip of
//           the first frame drawn after it
//   gpu     GPU time per frame (panfrost fdinfo; the driver's profiling
//           switch goes on with this setting)
// A quiet screen (no frame for 300 ms) closes the second early, so the
// numbers describe moving frames only.

use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

pub(crate) fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("CHEIP_FRAME_STATS").is_some();
        if on {
            // engine times in fdinfo count only while profiling is on
            let _ = std::fs::write("/sys/class/drm/renderD128/device/profiling", "1");
        }
        on
    })
}

#[derive(Default)]
struct Acc {
    frames: u32,
    draw: Duration,
    draw_max: Duration,
    wait: Duration,
    wait_max: Duration,
    swap: Duration,
    present: Duration,
    total_max: Duration,
    /// flips 1, 2, 3 and 4..15 refreshes after the one before; a longer
    /// gap is the screen at rest, not a slow frame
    flips: [u32; 4],
    last_flip: Option<Duration>,
    start: Option<Instant>,
    last_frame: Option<Instant>,
    /// GPU engine times (fragment, vertex-tiler) when the second began
    gpu: Option<(u64, u64)>,
    touches: u32,
    age_us: u64,
    age_max_us: u64,
    handle: Duration,
    handle_max: Duration,
    to_screen_us: u64,
    to_screen_max_us: u64,
    to_screen_n: u32,
}

thread_local! {
    static ACC: RefCell<Acc> = RefCell::new(Acc::default());
    static T0: Cell<Option<Instant>> = const { Cell::new(None) };
    static MARK: Cell<Option<Instant>> = const { Cell::new(None) };
    static GPU_FD: Cell<Option<i32>> = const { Cell::new(None) };
    /// the oldest touch (kernel µs) not yet in a frame
    static TOUCH_WAITING: Cell<Option<u64>> = const { Cell::new(None) };
    /// per frame presented and not yet flipped: the touch it answers
    static IN_FLIGHT: RefCell<std::collections::VecDeque<Option<u64>>> = RefCell::new(Default::default());
}

/// Touch events handled: how many, their kernel times (µs, CLOCK_MONOTONIC)
/// against `now_us`, and how long the handling took
pub(crate) fn touches(times_us: &[u64], now_us: u64, handle: Duration) {
    if !enabled() || times_us.is_empty() {
        return;
    }
    if let Some(&first) = times_us.iter().min() {
        TOUCH_WAITING.with(|w| {
            if w.get().is_none() {
                w.set(Some(first));
            }
        });
    }
    ACC.with(|a| {
        let mut a = a.borrow_mut();
        for &t in times_us {
            let age = now_us.saturating_sub(t);
            a.age_us += age;
            a.age_max_us = a.age_max_us.max(age);
        }
        a.touches += times_us.len() as u32;
        a.handle += handle;
        a.handle_max = a.handle_max.max(handle);
    });
}

fn lap() -> Duration {
    let now = Instant::now();
    MARK.with(|m| m.replace(Some(now))).map(|t| now - t).unwrap_or_default()
}

/// A frame starts: the renderer is about to walk the items
pub(crate) fn frame_begin() {
    if !enabled() {
        return;
    }
    let now = Instant::now();
    T0.with(|t| t.set(Some(now)));
    MARK.with(|m| m.set(Some(now)));
    let touch = TOUCH_WAITING.with(|w| w.take());
    IN_FLIGHT.with(|q| {
        let mut q = q.borrow_mut();
        if q.len() > 8 {
            q.clear(); // flips lost (a mode change): start over
        }
        q.push_back(touch);
    });
}

/// Drawing done, the wait for the screen begins
pub(crate) fn wait_begin() {
    if !enabled() {
        return;
    }
    let d = lap();
    LAST_DRAW.with(|l| l.set(d));
    ACC.with(|a| {
        let mut a = a.borrow_mut();
        a.draw += d;
        a.draw_max = a.draw_max.max(d);
    });
}

thread_local! {
    /// this frame's drawing time, for the slow-frame line
    static LAST_DRAW: std::cell::Cell<Duration> = const { std::cell::Cell::new(Duration::ZERO) };
}

/// The screen took the frame before; the swap begins
pub(crate) fn wait_end() {
    if !enabled() {
        return;
    }
    let d = lap();
    ACC.with(|a| {
        let mut a = a.borrow_mut();
        a.wait += d;
        a.wait_max = a.wait_max.max(d);
    });
}

/// eglSwapBuffers returned
pub(crate) fn swapped() {
    if !enabled() {
        return;
    }
    let d = lap();
    ACC.with(|a| a.borrow_mut().swap += d);
}

/// The frame is flipped or queued: the frame is counted
pub(crate) fn presented() {
    if !enabled() {
        return;
    }
    let d = lap();
    let now = Instant::now();
    let total = T0.with(|t| t.take()).map(|t| now - t).unwrap_or_default();
    // Cheip OS: each frame over 20 ms on its own line, to find what stalls
    if total > Duration::from_millis(20) {
        eprintln!("slow-frame: {:.1} ms, draw {:.1} ms", ms(total), ms(LAST_DRAW.with(|l| l.get())));
    }
    ACC.with(|a| {
        let mut a = a.borrow_mut();
        if let Some(last) = a.last_frame
            && now - last > Duration::from_millis(300)
        {
            print(&mut a, last);
        }
        a.present += d;
        a.total_max = a.total_max.max(total);
        a.frames += 1;
        a.last_frame = Some(now);
        match a.start {
            None => {
                a.start = Some(now);
                a.gpu = gpu_now();
            }
            Some(start) if now - start >= Duration::from_secs(1) => {
                let gpu = print(&mut a, now);
                a.start = Some(now);
                a.gpu = gpu;
            }
            Some(_) => {}
        }
    });
}

/// A page flip landed; `at` is the refresh it landed on (CLOCK_MONOTONIC)
pub(crate) fn flip(at: Duration) {
    if !enabled() {
        return;
    }
    let period = 1_000_000.0 / crate::display::panel_refresh_hz().max(1) as f64;
    let touch = IN_FLIGHT.with(|q| q.borrow_mut().pop_front()).flatten();
    ACC.with(|a| {
        let mut a = a.borrow_mut();
        if let Some(t) = touch {
            let lat = (at.as_micros() as u64).saturating_sub(t);
            if lat < 2_000_000 {
                a.to_screen_us += lat;
                a.to_screen_max_us = a.to_screen_max_us.max(lat);
                a.to_screen_n += 1;
            }
        }
        if let Some(last) = a.last_flip.replace(at) {
            let n = (at.saturating_sub(last).as_micros() as f64 / period).round() as u32;
            match n {
                0 | 1 => a.flips[0] += 1,
                2 => a.flips[1] += 1,
                3 => a.flips[2] += 1,
                4..=15 => a.flips[3] += 1,
                _ => {}
            }
        }
    });
}

/// GPU engine time so far (ns) of this process: fragment, vertex-tiler
fn gpu_now() -> Option<(u64, u64)> {
    let read = |fd: i32| -> Option<(u64, u64)> {
        let s = std::fs::read_to_string(format!("/proc/self/fdinfo/{fd}")).ok()?;
        let field = |k: &str| -> Option<u64> {
            s.lines().find_map(|l| l.strip_prefix(k)).and_then(|v| v.trim().split(' ').next()?.parse().ok())
        };
        Some((field("drm-engine-fragment:")?, field("drm-engine-vertex-tiler:").unwrap_or(0)))
    };
    if let Some(v) = GPU_FD.with(|f| f.get()).and_then(read) {
        return Some(v);
    }
    for e in std::fs::read_dir("/proc/self/fd").ok()?.flatten() {
        let Ok(fd) = e.file_name().to_string_lossy().parse::<i32>() else { continue };
        let is_render = std::fs::read_link(e.path())
            .map(|p| p.to_string_lossy().starts_with("/dev/dri/renderD"))
            .unwrap_or(false);
        if is_render && let Some(v) = read(fd) {
            GPU_FD.with(|f| f.set(Some(fd)));
            return Some(v);
        }
    }
    None
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// One line for the frames since `start`, up to `end`; a fresh second after.
/// Returns the GPU engine times read at `end`
fn print(a: &mut Acc, end: Instant) -> Option<(u64, u64)> {
    let gpu_end = gpu_now();
    if let Some(start) = a.start
        && a.frames > 0
    {
        let span = end.saturating_duration_since(start).max(Duration::from_millis(1));
        let n = a.frames as f64;
        let gpu = match (a.gpu, gpu_end) {
            (Some((f0, v0)), Some((f1, v1))) => format!(
                "gpu {:.1}+{:.1} ms/frame (fragment {:.0}% busy)",
                f1.saturating_sub(f0) as f64 / 1e6 / n,
                v1.saturating_sub(v0) as f64 / 1e6 / n,
                f1.saturating_sub(f0) as f64 / 1e7 / span.as_secs_f64()
            ),
            _ => "gpu ?".into(),
        };
        let touch = if a.touches > 0 {
            let tn = a.to_screen_n.max(1) as f64;
            format!(
                " | touch {} ev, age {:.1} (max {:.1}) handle {:.2} (max {:.1}) to screen {:.1} (max {:.1}) ms",
                a.touches,
                a.age_us as f64 / 1e3 / a.touches as f64,
                a.age_max_us as f64 / 1e3,
                ms(a.handle) / a.touches as f64,
                ms(a.handle_max),
                a.to_screen_us as f64 / 1e3 / tn,
                a.to_screen_max_us as f64 / 1e3,
            )
        } else {
            String::new()
        };
        eprintln!(
            "frame-stats: {} frames in {:.2}s, flips 1v {} 2v {} 3v {} 4v+ {} | cpu draw {:.1} (max {:.1}) wait {:.1} (max {:.1}) swap {:.1} present {:.1} ms, longest {:.1} | {}{}",
            a.frames,
            span.as_secs_f64(),
            a.flips[0],
            a.flips[1],
            a.flips[2],
            a.flips[3],
            ms(a.draw) / n,
            ms(a.draw_max),
            ms(a.wait) / n,
            ms(a.wait_max),
            ms(a.swap) / n,
            ms(a.present) / n,
            ms(a.total_max),
            gpu,
            touch
        );
    }
    let last_flip = a.last_flip;
    *a = Acc { last_flip, ..Default::default() };
    gpu_end
}
