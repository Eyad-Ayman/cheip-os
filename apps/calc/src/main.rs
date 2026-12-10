//! Cheip Calculator, the first Cheip app that runs as its own program: a
//! package from the Store (installed, removed and updated on its own). The
//! shell shows its window like the browser's; the colours follow the shell's
//! theme through $XDG_RUNTIME_DIR/cheip-theme.txt.

slint::include_modules!();

#[path = "../../../shell/src/calc.rs"]
mod calc;
#[allow(dead_code)]
#[path = "../../../shell/src/evdev_lite.rs"]
mod evdev_lite;
#[macro_use]
#[path = "../../../shell/src/theme_file.rs"]
mod theme_file;

mod theme {
    use crate::Theme;
    crate::theme_io!(Theme);
}

use std::cell::RefCell;
use std::rc::Rc;

fn load_theme(ui: &CalcWindow) -> Option<std::time::SystemTime> {
    let p = theme_file::path();
    let t = std::fs::metadata(&p).and_then(|m| m.modified()).ok()?;
    if let Ok(text) = std::fs::read_to_string(&p) {
        theme::import(&ui.global::<Theme>(), &text);
    }
    Some(t)
}

/// A short soft tick on every key, like the built-in calculator: the motor
/// stays open in one thread
fn haptic() -> std::sync::mpsc::Sender<u16> {
    let (tx, rx) = std::sync::mpsc::channel::<u16>();
    std::thread::spawn(move || {
        let mut motor = evdev_lite::enumerate().into_iter().find(|d| d.has_rumble());
        while let Ok(mut ms) = rx.recv() {
            while let Ok(m) = rx.try_recv() {
                ms = m;
            }
            if let Some(d) = motor.as_mut() {
                if !d.rumble(ms) {
                    motor = None;
                }
            }
        }
    });
    tx
}

fn main() -> Result<(), slint::PlatformError> {
    // the shell's compositor finds the window by this id (set before the
    // window exists)
    // GPU first; CHEIP_APP_CPU=1 or a GL that does not start: CPU
    let t0 = std::time::Instant::now();
    let gpu = std::env::var_os("CHEIP_APP_CPU").is_none()
        && slint::BackendSelector::new().renderer_name("femtovg".into()).select().is_ok();
    if !gpu {
        slint::BackendSelector::new().renderer_name("software".into()).select()?;
    }
    eprintln!("cheip-calc: {} renderer, backend ready in {} ms", if gpu { "GPU" } else { "CPU" }, t0.elapsed().as_millis());
    if let Err(e) = slint::set_xdg_app_id("org.cheipos.calc") {
        eprintln!("cheip-calc: app id: {e}");
    }
    let ui = CalcWindow::new()?;
    let seen = RefCell::new(load_theme(&ui));
    // the style changed in Settings: follow it (one small stat a second)
    let follow = slint::Timer::default();
    let w = ui.as_weak();
    follow.start(slint::TimerMode::Repeated, std::time::Duration::from_secs(1), move || {
        let Some(ui) = w.upgrade() else { return };
        let now = std::fs::metadata(theme_file::path()).and_then(|m| m.modified()).ok();
        if now.is_some() && now != *seen.borrow() {
            *seen.borrow_mut() = load_theme(&ui);
        }
    });
    let c = Rc::new(RefCell::new(calc::Calc::default()));
    let w = ui.as_weak();
    let buzz = haptic();
    ui.global::<Calc>().on_key(move |k| {
        let _ = buzz.send(7);
        let Some(ui) = w.upgrade() else { return };
        let mut c = c.borrow_mut();
        c.key(&k);
        let g = ui.global::<Calc>();
        g.set_expr(c.expr.clone().into());
        g.set_result(c.result.clone().into());
    });
    ui.run()
}
