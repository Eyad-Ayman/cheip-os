//! TV remote. The shell knows nothing about the infrared hardware or the TV
//! codes: a device that has a blaster ships a helper that holds both.
//!
//!   helper list                  the TVs, one per line (yours first)
//!   helper sets <tv>             its code sets: number, name, mark (ok, bad or empty), tab separated
//!   helper send <tv> <key> [set] key: power volup voldown mute chup chdown
//!                                (error message on stderr); no set: the one marked ok
//!   helper mark <tv> <set> ok|bad|clear
//!   helper custom add <name> <protocol> <address> <power> [five more keys, "-" for none]
//!   helper custom del <name>
use crate::controller::{model, ui_handle, Shared};
use crate::*;
use slint::{ComponentHandle, Model, SharedString};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

const HELPER: &str = "/usr/libexec/cheip/cheip-ir";

/// A code is on its way: presses in the meantime are dropped, not queued
static BUSY: AtomicBool = AtomicBool::new(false);

pub fn available() -> bool {
    Path::new(HELPER).exists()
}

const KEYS: [&str; 6] = ["power", "volup", "voldown", "mute", "chup", "chdown"];

/// Runs the helper, gives back its error line ("" when it worked) and what it printed
fn run(args: &[&str]) -> (String, String) {
    match Command::new(HELPER).args(args).output() {
        Ok(o) if o.status.success() => (String::new(), String::from_utf8_lossy(&o.stdout).into()),
        Ok(o) => (String::from_utf8_lossy(&o.stderr).trim().lines().last().unwrap_or("Could not do that").to_string(), String::new()),
        Err(_) => ("Could not do that".into(), String::new()),
    }
}

/// The code sets of the TV and their marks, shown on the test screen
fn load_sets(tv: String) {
    std::thread::spawn(move || {
        let (_, out) = run(&["sets", tv.as_str()]);
        let mut sets = vec![];
        let mut marks = vec![];
        for line in out.lines() {
            let mut f = line.split('\t');
            let _ = f.next();
            sets.push(SharedString::from(f.next().unwrap_or("")));
            marks.push(SharedString::from(f.next().unwrap_or("")));
        }
        let custom = tv != "" && sets.len() == 1 && sets[0].as_str() == "Yours";
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = ui_handle() {
                let r = ui.global::<Remote>();
                r.set_sets(model(sets));
                r.set_marks(model(marks));
                r.set_custom(custom);
            }
        });
    });
}

fn send(brand: String, key: String, set: Option<usize>) {
    if BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(move || {
        let index = set.map(|i| i.to_string());
        let mut args = vec!["send", brand.as_str(), key.as_str()];
        if let Some(i) = &index {
            args.push(i);
        }
        let status = match Command::new(HELPER).args(&args).output() {
            Ok(o) if o.status.success() => String::new(),
            Ok(o) => String::from_utf8_lossy(&o.stderr).trim().lines().last().unwrap_or("Could not send").to_string(),
            Err(_) => "Could not send".into(),
        };
        BUSY.store(false, Ordering::SeqCst);
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = ui_handle() {
                ui.global::<Remote>().set_status(status.into());
            }
        });
    });
}

pub fn wire(ui: &AppWindow, st: &Shared) {
    if !available() {
        return;
    }
    let remote = ui.global::<Remote>();

    load_brands(st.borrow().store.data.prefs.get("remote_brand").cloned().unwrap_or_default());

    let state = st.clone();
    let weak = ui.as_weak();
    remote.on_pick(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        let r = ui.global::<Remote>();
        let Some(name) = r.get_brands().row_data(i as usize) else { return };
        r.set_brand_name(name.clone());
        load_sets(name.to_string());
        let mut s = state.borrow_mut();
        s.store.data.prefs.insert("remote_brand".into(), name.to_string());
        s.store.save();
    });
    let weak = ui.as_weak();
    remote.on_send(move |key| {
        let Some(ui) = weak.upgrade() else { return };
        let remote = ui.global::<Remote>();
        if let Some(brand) = remote.get_brands().row_data(remote.get_brand() as usize) {
            send(brand.to_string(), key.to_string(), None);
        }
    });
    let weak = ui.as_weak();
    remote.on_open_test(move || {
        let Some(ui) = weak.upgrade() else { return };
        let r = ui.global::<Remote>();
        if let Some(brand) = r.get_brands().row_data(r.get_brand() as usize) {
            load_sets(brand.to_string());
        }
        r.set_status("".into());
        r.set_testing(true);
    });
    let weak = ui.as_weak();
    remote.on_test(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        let r = ui.global::<Remote>();
        let key = KEYS.get(r.get_test_key() as usize).unwrap_or(&"power");
        if let Some(brand) = r.get_brands().row_data(r.get_brand() as usize) {
            send(brand.to_string(), key.to_string(), Some(i as usize));
        }
    });
    let weak = ui.as_weak();
    remote.on_mark(move |i, verdict| {
        let Some(ui) = weak.upgrade() else { return };
        let r = ui.global::<Remote>();
        let Some(brand) = r.get_brands().row_data(r.get_brand() as usize) else { return };
        std::thread::spawn(move || {
            let (err, _) = run(&["mark", brand.as_str(), i.to_string().as_str(), verdict.as_str()]);
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui_handle() {
                    ui.global::<Remote>().set_status(err.into());
                }
            });
            load_sets(brand.to_string());
        });
    });
    remote.on_add_custom(move |name, proto, addr, p, v1, v2, mu, c1, c2| {
        let keys = [p, v1, v2, mu, c1, c2];
        let name = name.trim().to_string();
        let proto = proto.to_string();
        let addr = addr.trim().to_string();
        let keys: Vec<String> = keys.iter().map(|k| if k.trim().is_empty() { "-".into() } else { k.trim().to_string() }).collect();
        std::thread::spawn(move || {
            let mut args: Vec<&str> = vec!["custom", "add", name.as_str(), proto.as_str(), addr.as_str()];
            args.extend(keys.iter().map(|k| k.as_str()));
            let (err, _) = run(&args);
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = ui_handle() else { return };
                let r = ui.global::<Remote>();
                r.set_status(err.clone().into());
                if err.is_empty() {
                    r.set_adding(false);
                    load_brands(name);
                }
            });
        });
    });
    let weak = ui.as_weak();
    remote.on_delete_custom(move || {
        let Some(ui) = weak.upgrade() else { return };
        let r = ui.global::<Remote>();
        let Some(brand) = r.get_brands().row_data(r.get_brand() as usize) else { return };
        r.set_testing(false);
        std::thread::spawn(move || {
            let _ = run(&["custom", "del", brand.as_str()]);
            load_brands(String::new());
        });
    });
}

/// The TVs, with `wanted` chosen if it is there
fn load_brands(wanted: String) {
    std::thread::spawn(move || {
        let (_, out) = run(&["list"]);
        let names: Vec<String> = out.lines().map(String::from).collect();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = ui_handle() else { return };
            let remote = ui.global::<Remote>();
            let current = names.iter().position(|n| *n == wanted).unwrap_or(0);
            let name = names.get(current).cloned().unwrap_or_default();
            remote.set_brands(model(names.into_iter().map(SharedString::from).collect()));
            remote.set_brand(current as i32);
            remote.set_brand_name(name.clone().into());
            load_sets(name);
        });
    });
}
