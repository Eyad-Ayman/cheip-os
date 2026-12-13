use cheip_shell::controller;
use cheip_shell::store::Store;
use cheip_shell::AppWindow;
use slint::ComponentHandle;

fn main() -> Result<(), slint::PlatformError> {
    // Sul telefono il backend arriva da SLINT_BACKEND (linuxkms-femtovg o linuxkms-software),
    // impostato dal servizio di avvio in base alla presenza della GPU.
    // The shell's code never goes out of RAM: with Android running the phone
    // swaps hard, and a swapped-out shell answered touches after seconds
    // (02/12: 108 MB resident down to 16 MB)
    #[cfg(all(feature = "native", target_os = "linux"))]
    unsafe {
        // MCL_ONFAULT = 4: lock pages as they are used, no prefault
        if libc::mlockall(libc::MCL_CURRENT | libc::MCL_FUTURE | 4) != 0 {
            eprintln!("cheip-shell: mlockall failed, the shell may be swapped out");
        }
        // The key of the saved passwords lives in this process once the
        // phone is unlocked: another program of the same user must not be
        // able to read our memory (ptrace, /proc/<pid>/mem) or get a dump
        libc::prctl(libc::PR_SET_DUMPABLE, 0);
        // except Mesa's shader compiler (LLVM, 20 MB): used when shaders are
        // built at the start, then never, and it stayed locked in RAM (05/12)
        std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_secs(60));
            let maps = std::fs::read_to_string("/proc/self/maps").unwrap_or_default();
            let mut freed = 0usize;
            for l in maps.lines() {
                if !l.contains("libLLVM") {
                    continue;
                }
                let Some((a, b)) = l.split_whitespace().next().and_then(|r| r.split_once('-')) else { continue };
                let (Ok(a), Ok(b)) = (usize::from_str_radix(a, 16), usize::from_str_radix(b, 16)) else { continue };
                if libc::munlock(a as *const libc::c_void, b - a) == 0 {
                    freed += b - a;
                }
            }
            eprintln!("cheip-shell: {} MB of LLVM unlocked", freed >> 20);
        });
    }
    cheip_shell::controller::display_size_env();
    let ui = AppWindow::new()?;
    // Which renderer really runs: SLINT_BACKEND asks, the GPU adapter answers
    // in CHEIP_RENDERER (it falls back to the CPU when the GPU path fails)
    let backend = std::env::var("SLINT_BACKEND").unwrap_or_default();
    let on_cpu = backend.contains("software") || std::env::var("CHEIP_RENDERER").map(|r| r == "software").unwrap_or(false);
    eprintln!("cheip-shell: backend {backend}, renderer {}", if on_cpu { "CPU" } else { "GPU" });
    if on_cpu {
        // Software rendering: instant transitions, flat shadows
        ui.global::<cheip_shell::Theme>().set_lite(true);
    } else if backend.contains("femtovg") || backend.contains("skia") {
        // GPU: animations stay, blurred shadows go (see Theme.flat)
        ui.global::<cheip_shell::Theme>().set_flat(true);
    }
    // test switches for frame timing runs (see Sys.icon-cache)
    if let Some(n) = std::env::var("CHEIP_ANIM_EXP").ok().and_then(|v| v.parse::<i32>().ok()) {
        ui.global::<cheip_shell::Shell>().set_anim_exp(n);
    }
    if std::env::var("CHEIP_ICON_CACHE").is_ok_and(|v| v == "0") {
        ui.global::<cheip_shell::Sys>().set_icon_cache(false);
    }
    if std::env::var_os("CHEIP_NO_WALLPAPER").is_some() {
        ui.global::<cheip_shell::Sys>().set_no_wallpaper(true);
    }
    if std::env::var_os("CHEIP_BENCH").is_some() {
        bench(&ui);
    }
    // The whole shell stays locked in RAM, heap included. 0.6.26 unlocked the
    // heap after the start to save memory: it went to the swap (17 MB
    // resident, 05/12) and every touch and frame waited for it to come back
    let store = Store::open(Store::data_dir());
    let _state = controller::wire(&ui, store, chrono::Local::now().naive_local(), true);
    let _timers = controller::start_timers(&ui, &_state);
    // Tasti volume e accensione dal kernel
    cheip_shell::keys::listen(|k| {
        let _ = slint::invoke_from_event_loop(move || controller::on_key(k));
    });
    // the keys are known now: "Device buttons only" only with Back and Home
    ui.global::<cheip_shell::Sys>().set_has_nav_keys(cheip_shell::keys::has_nav_keys());
    ui.run()
}

/// CHEIP_BENCH=1: a speed test with no touch at all, the same every time.
/// 15 s after the start (the shell opens on the lock screen): 8 s of the
/// lock screen following a finger up and down (it moves and fades), then
/// unlock, and 8 s of the controls panel pulled down and up over the home.
/// "bench: ..." lines in the log mark each part (CHEIP_FRAME_STATS=1 gives
/// the timings in between)
fn bench(ui: &cheip_shell::AppWindow) {
    use cheip_shell::Shell;
    let weak = ui.as_weak();
    let start = std::time::Instant::now() + std::time::Duration::from_secs(15);
    let stage = std::cell::Cell::new(0u8);
    let timer = Box::leak(Box::new(slint::Timer::default()));
    timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(8), move || {
        let Some(ui) = weak.upgrade() else { return };
        let now = std::time::Instant::now();
        if now < start {
            return;
        }
        let t = (now - start).as_secs_f32();
        let wave = |t: f32| 0.5 * (1.0 - (t * std::f32::consts::TAU).cos());
        let shell = ui.global::<Shell>();
        let mark = |n: u8, text: &str| {
            if stage.get() < n {
                stage.set(n);
                eprintln!("bench: {text}");
            }
        };
        if t < 8.0 {
            mark(1, "lock start");
            shell.set_bench_drag(-210.0 * wave(t));
        } else if t < 11.0 {
            mark(2, "lock end");
            shell.set_bench_drag(0.0);
            if stage.get() == 2 {
                stage.set(3);
                shell.invoke_unlock();
            }
        } else if t < 19.0 {
            mark(4, "home start");
            shell.set_controls_drag(350.0 * wave(t - 11.0));
        } else {
            shell.set_controls_drag(0.0);
            mark(5, "home end");
            mark(6, "done");
        }
    });
}
