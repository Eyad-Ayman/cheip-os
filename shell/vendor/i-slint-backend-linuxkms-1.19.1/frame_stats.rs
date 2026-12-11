// Cheip OS: frame timing, one line a second while frames are drawn
// (CHEIP_FRAME_STATS=1). It answers where a slow frame loses its time:
//   flips   how many frames reached the screen 1, 2, 3 or more refreshes
//           after the one before (1 = full rate, 2 = a refresh missed)
//   draw    CPU: the item tree walked, Skia recorded and sent to GL
//   wait    CPU waiting for the screen to take the frame before
//   swap    eglSwapBuffers (Mesa hands the frame to the GPU)
//   present the buffer locked, wrapped and flipped (or queued)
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
}

thread_local! {
    static ACC: RefCell<Acc> = RefCell::new(Acc::default());
    static T0: Cell<Option<Instant>> = const { Cell::new(None) };
    static MARK: Cell<Option<Instant>> = const { Cell::new(None) };
    static GPU_FD: Cell<Option<i32>> = const { Cell::new(None) };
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
}

/// Drawing done, the wait for the screen begins
pub(crate) fn wait_begin() {
    if !enabled() {
        return;
    }
    let d = lap();
    ACC.with(|a| {
        let mut a = a.borrow_mut();
        a.draw += d;
        a.draw_max = a.draw_max.max(d);
    });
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
    ACC.with(|a| {
        let mut a = a.borrow_mut();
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
        eprintln!(
            "frame-stats: {} frames in {:.2}s, flips 1v {} 2v {} 3v {} 4v+ {} | cpu draw {:.1} (max {:.1}) wait {:.1} (max {:.1}) swap {:.1} present {:.1} ms, longest {:.1} | {}",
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
            gpu
        );
    }
    let last_flip = a.last_flip;
    *a = Acc { last_flip, ..Default::default() };
    gpu_end
}
