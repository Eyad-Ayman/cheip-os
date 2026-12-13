//! Camera app: the preview runs while the app is open and the screen on,
//! the shutter takes a photo or starts and stops a video, the buttons flip
//! between front and rear and step through the rear lenses.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::camera::{self, CamInfo, Preview, Rec, Still};
use crate::controller::ui_handle;
use crate::{AppWindow, Cam, Shell};
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer};

/// A photo is being taken: the preview stays off until the frame is in
static CAPTURING: AtomicBool = AtomicBool::new(false);
/// A frame is on its way to the interface: newer ones wait their turn
static PENDING: AtomicBool = AtomicBool::new(false);
/// The microphone works in recordings (off after one failed)
static REC_AUDIO: AtomicBool = AtomicBool::new(true);

#[derive(Default)]
struct St {
    cams: Vec<CamInfo>,
    idx: usize,
    /// The rear lens to go back to from the front camera
    rear: usize,
    preview: Option<Preview>,
    /// Screen rotation the preview was started for
    ui_rot: u32,
    retry_at: Option<Instant>,
    rec_path: Option<PathBuf>,
    rec_audio: bool,
}

thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
    static TIMER: RefCell<Option<slint::Timer>> = const { RefCell::new(None) };
}

fn image(w: u32, h: u32, data: &[u8]) -> Image {
    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(data, w, h))
}

fn on_frame(w: u32, h: u32, data: Vec<u8>) {
    if PENDING.swap(true, Ordering::AcqRel) {
        return;
    }
    let _ = slint::invoke_from_event_loop(move || {
        PENDING.store(false, Ordering::Release);
        if let Some(ui) = ui_handle() {
            let c = ui.global::<Cam>();
            c.set_frame(image(w, h, &data));
            // the rear lens of the Galaxy Tab A moves (a dw9807 voice coil):
            // focus once on the first picture, then follow each frame
            let rear = ST.with(|s| { let s = s.borrow(); s.cams.get(s.idx).map(|c| !c.front).unwrap_or(false) });
            if rear && !c.get_live() {
                af::begin();
            }
            if rear {
                af::on_frame(&data, w, h);
            }
            c.set_live(true);
        }
    });
}

/// Clockwise degrees for photos and videos: the sensor's turn, less the
/// screen's when the phone is held on its side
fn total_rot(cam: &CamInfo, ui_rot: u32) -> u32 {
    (cam.rotation + 360 - ui_rot % 360) % 360
}

fn push_labels(ui: &AppWindow, s: &St) {
    let c = ui.global::<Cam>();
    let Some(cam) = s.cams.get(s.idx) else { return };
    let mp = cam.mp();
    c.set_label(if mp > 0 { format!("{mp} MP · 4:3").into() } else { "4:3".into() });
    c.set_front(cam.front);
    let rears = s.cams.iter().filter(|c| !c.front).count();
    c.set_lens(if !cam.front && rears > 1 { cam.lens_label().into() } else { "".into() });
    // every lens on the side in use, as pills over the picture
    let side: Vec<usize> = (0..s.cams.len()).filter(|&i| s.cams[i].front == cam.front).collect();
    let labels: Vec<slint::SharedString> = side.iter().map(|&i| s.cams[i].lens_label().into()).collect();
    c.set_lens_cur(side.iter().position(|&i| i == s.idx).unwrap_or(0) as i32);
    c.set_lenses(slint::ModelRc::new(slint::VecModel::from(labels)));
    c.set_can_flip(s.cams.iter().any(|c| c.front) && rears > 0);
    c.set_has_flash(!cam.front && camera::torch_led().is_some());
}

fn stop_preview(s: &mut St) {
    af::cancel();
    if let Some(p) = s.preview.take() {
        p.finish();
    }
}

/// Leaving the app or switching camera: a recording ends and is kept
fn stop_all(ui: &AppWindow, s: &mut St) {
    if s.preview.as_ref().is_some_and(|p| p.recording) {
        stop_recording(ui, s);
    }
    stop_preview(s);
    camera::set_torch(false);
    ui.global::<Cam>().set_live(false);
}

fn start_preview(ui: &AppWindow, s: &mut St) {
    let Some(cam) = s.cams.get(s.idx).cloned() else { return };
    // Settings > Apps > Camera: the camera itself can be turned off
    if !crate::perms::allowed("camera", "cam") {
        ui.global::<Cam>().set_message(crate::i18n::tr("The camera is turned off for this app in Settings > Apps").into());
        s.retry_at = Some(Instant::now() + Duration::from_secs(3));
        return;
    }
    s.ui_rot = crate::ctl_rotate::current();
    let rot = total_rot(&cam, s.ui_rot);
    ui.global::<Cam>().set_turn(rot as i32);
    match Preview::start(&cam, rot, cam.front, None, on_frame) {
        Ok(p) => {
            s.preview = Some(p);
            s.retry_at = None;
            let c = ui.global::<Cam>();
            c.set_message("".into());
            if c.get_flash() == 2 && !cam.front {
                camera::set_torch(true);
            }
        }
        Err(e) => {
            eprintln!("camera: {e}");
            ui.global::<Cam>().set_message(format!("Camera not ready: {e}").into());
            s.retry_at = Some(Instant::now() + Duration::from_secs(3));
        }
    }
}

fn start_recording(ui: &AppWindow, s: &mut St) {
    let Some(cam) = s.cams.get(s.idx).cloned() else { return };
    stop_preview(s);
    let path = camera::new_path("Videos", "VID", "mp4");
    s.ui_rot = crate::ctl_rotate::current();
    let rot = total_rot(&cam, s.ui_rot);
    let audio = REC_AUDIO.load(Ordering::Relaxed) && crate::perms::allowed("camera", "mic");
    let rec = Rec { path: &path, rot, audio };
    ui.global::<Cam>().set_turn(rot as i32);
    match Preview::start(&cam, rot, cam.front, Some(rec), on_frame) {
        Ok(p) => {
            eprintln!("camera: recording {} (audio {audio})", path.display());
            s.preview = Some(p);
            s.rec_path = Some(path);
            s.rec_audio = audio;
            let c = ui.global::<Cam>();
            c.set_recording(true);
            c.set_rec_time("0:00".into());
        }
        Err(e) => {
            eprintln!("camera: recording did not start: {e}");
            let _ = std::fs::remove_file(&path);
            if audio {
                // most likely the microphone: try again without it
                REC_AUDIO.store(false, Ordering::Relaxed);
                start_recording(ui, s);
            } else {
                ui.global::<Cam>().set_message(crate::i18n::tr("Video recording is not available").into());
            }
        }
    }
}

fn stop_recording(ui: &AppWindow, s: &mut St) {
    let Some(p) = s.preview.take() else { return };
    let c = ui.global::<Cam>();
    c.set_recording(false);
    // the last preview frame stands for the video in the thumbnail, turned
    // as the screen showed it (the preview frames come unturned)
    let turn = c.get_turn();
    let thumb = c.get_frame().to_rgba8().and_then(|b| image::RgbaImage::from_raw(b.width(), b.height(), b.as_bytes().to_vec())).map(|i| {
        let t = image::DynamicImage::ImageRgba8(i).thumbnail(160, 160);
        let t = match turn { 90 => t.rotate90(), 180 => t.rotate180(), 270 => t.rotate270(), _ => t };
        t.to_rgba8()
    });
    match thumb {
        Some(t) => c.set_last(image(t.width(), t.height(), t.as_raw())),
        None => c.set_last(c.get_frame()),
    }
    c.set_has_last(true);
    let path = s.rec_path.take();
    // closing the file takes a moment: off the interface thread, and the
    // preview waits until the camera is free again
    CAPTURING.store(true, Ordering::Release);
    std::thread::spawn(move || {
        p.finish();
        if let Some(path) = path {
            eprintln!("camera: saved {}", path.display());
        }
        CAPTURING.store(false, Ordering::Release);
    });
}

fn take_photo(ui: &AppWindow, s: &mut St) {
    let Some(cam) = s.cams.get(s.idx).cloned() else { return };
    let c = ui.global::<Cam>();
    if c.get_busy() {
        return;
    }
    c.set_busy(true);
    CAPTURING.store(true, Ordering::Release);
    stop_preview(s);
    let rot = total_rot(&cam, crate::ctl_rotate::current());
    let wide = c.get_aspect() == 1;
    let flash = c.get_flash() == 1 && !cam.front;
    let torch = c.get_flash() == 2 && !cam.front;
    std::thread::spawn(move || {
        if flash {
            camera::set_torch(true);
        }
        let got = Still::grab(&cam, 8);
        if flash {
            camera::set_torch(false);
        }
        // the camera is free: the preview comes back while the photo is saved
        CAPTURING.store(false, Ordering::Release);
        let res = got.and_then(|(w, h, data)| {
            let path = camera::new_path("Pictures", "IMG", "jpg");
            let (w, h, data) = if wide { camera::crop_16_9(w, h, data) } else { (w, h, data) };
            camera::save_jpeg(w, h, data, rot, &path).map(|thumb| (path, thumb))
        });
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = ui_handle() else { return };
            let c = ui.global::<Cam>();
            c.set_busy(false);
            match res {
                Ok((path, (tw, th, td))) => {
                    eprintln!("camera: saved {}", path.display());
                    c.set_last(image(tw, th, &td));
                    c.set_has_last(true);
                }
                Err(e) => {
                    eprintln!("camera: photo failed: {e}");
                    c.set_message(crate::i18n::tr("The photo could not be taken").into());
                }
            }
            if torch {
                camera::set_torch(true);
            }
        });
    });
}

fn pref_i(key: &str) -> i32 {
    crate::controller::shared().and_then(|st| st.try_borrow().ok().and_then(|s| s.store.data.prefs.get(key).and_then(|v| v.parse().ok()))).unwrap_or(0)
}

fn set_pref_i(key: &str, v: i32) {
    if let Some(st) = crate::controller::shared() {
        if let Ok(mut st) = st.try_borrow_mut() {
            st.store.data.prefs.insert(key.into(), v.to_string());
            st.store.save();
        }
    }
}

thread_local! {
    static COUNT: RefCell<Option<slint::Timer>> = const { RefCell::new(None) };
}

/// The self-timer stops (a second tap on the shutter, leaving the app)
fn stop_countdown(ui: &AppWindow) {
    COUNT.with(|c| c.borrow_mut().take());
    ui.global::<Cam>().set_counting(0);
}

/// The self-timer: the seconds over the picture, then the photo
fn start_countdown(ui: &AppWindow, secs: i32) {
    ui.global::<Cam>().set_counting(secs);
    let t = slint::Timer::default();
    t.start(slint::TimerMode::Repeated, Duration::from_secs(1), || {
        let Some(ui) = ui_handle() else { return };
        let c = ui.global::<Cam>();
        let sh = ui.global::<Shell>();
        if !(sh.get_app_open() && sh.get_app_id() == "camera") {
            stop_countdown(&ui);
            return;
        }
        let left = c.get_counting() - 1;
        if left > 0 {
            c.set_counting(left);
            ui.global::<Shell>().invoke_haptic();
            return;
        }
        stop_countdown(&ui);
        ST.with(|st| take_photo(&ui, &mut st.borrow_mut()));
    });
    COUNT.with(|c| *c.borrow_mut() = Some(t));
}

/// Every 250 ms on the interface thread
fn tick() {
    let Some(ui) = ui_handle() else { return };
    let sh = ui.global::<Shell>();
    let c = ui.global::<Cam>();
    let want = c.get_available() && sh.get_app_open() && sh.get_app_id() == "camera" && !sh.get_screen_off();
    ST.with(|st| {
        let mut s = st.borrow_mut();
        if !want {
            if s.preview.is_some() || c.get_live() {
                stop_all(&ui, &mut s);
            }
            if c.get_review() && !sh.get_app_open() {
                c.set_review(false);
            }
            return;
        }
        if c.get_level() {
            // read by a thread of its own: each read sleeps in the driver
            match crate::ctl_rotate::roll_deg_cached() {
                Some(r) => {
                    // a little smoothing: the sensor is read four times a second
                    c.set_roll(if c.get_roll_ok() { c.get_roll() * 0.4 + r * 0.6 } else { r });
                    c.set_roll_ok(true);
                }
                None => c.set_roll_ok(false),
            }
        }
        let running = s.preview.as_ref().map(|p| (p.error(), p.recording, p.elapsed()));
        if let Some((err, recording, elapsed)) = running {
            if let Some(e) = err {
                eprintln!("camera: {e}");
                let early = recording && s.rec_audio && elapsed < Duration::from_secs(3);
                if early {
                    // the microphone failed: the same video again without sound
                    REC_AUDIO.store(false, Ordering::Relaxed);
                    let path = s.rec_path.take();
                    s.preview.take();
                    if let Some(path) = path {
                        let _ = std::fs::remove_file(path);
                    }
                    start_recording(&ui, &mut s);
                } else {
                    if recording {
                        stop_recording(&ui, &mut s);
                    }
                    stop_preview(&mut s);
                    c.set_message(crate::i18n::tr("Camera stopped").into());
                    s.retry_at = Some(Instant::now() + Duration::from_secs(3));
                }
                return;
            }
            if recording {
                let t = elapsed.as_secs();
                c.set_rec_time(format!("{}:{:02}", t / 60, t % 60).into());
            } else if crate::ctl_rotate::current() != s.ui_rot {
                // the phone turned: the picture turns with it
                stop_preview(&mut s);
            }
            return;
        }
        if CAPTURING.load(Ordering::Acquire) || s.retry_at.is_some_and(|t| Instant::now() < t) {
            return;
        }
        start_preview(&ui, &mut s);
    });
}

fn switch_to(ui: &AppWindow, idx: usize) {
    ST.with(|st| {
        let mut s = st.borrow_mut();
        if idx == s.idx || idx >= s.cams.len() || s.preview.as_ref().is_some_and(|p| p.recording) {
            return;
        }
        stop_preview(&mut s);
        camera::set_torch(false);
        s.idx = idx;
        if !s.cams[idx].front {
            s.rear = idx;
        }
        s.retry_at = None;
        ui.global::<Cam>().set_live(false);
        push_labels(ui, &s);
    });
}

/// `live`: on the phone (not the demo)
pub fn wire(ui: &AppWindow, live: bool) {
    let cams = if live { camera::list() } else { Vec::new() };
    for c in &cams {
        eprintln!("camera: {} {} {} rot {} max {:?}", c.id, c.model, if c.front { "front" } else { "rear" }, c.rotation, c.max);
    }
    let c = ui.global::<Cam>();
    c.set_available(!cams.is_empty());
    // a tap on the picture focuses again
    c.on_focus(af::begin);
    ST.with(|st| {
        let mut s = st.borrow_mut();
        s.cams = cams;
        push_labels(ui, &s);
    });
    if let Some(p) = camera::latest() {
        // the thumbnail of the newest photo, small, off the interface thread
        std::thread::spawn(move || {
            let Ok(img) = image::open(&p) else { return };
            let t = img.thumbnail(160, 160).to_rgba8();
            let (w, h) = (t.width(), t.height());
            let data = t.into_raw();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui_handle() {
                    let c = ui.global::<Cam>();
                    c.set_last(image(w, h, &data));
                    c.set_has_last(true);
                }
            });
        });
    }

    c.on_shutter(|| {
        let Some(ui) = ui_handle() else { return };
        ST.with(|st| {
            let mut s = st.borrow_mut();
            if ui.global::<Cam>().get_mode() == 1 {
                if s.preview.as_ref().is_some_and(|p| p.recording) {
                    stop_recording(&ui, &mut s);
                } else if !CAPTURING.load(Ordering::Acquire) {
                    start_recording(&ui, &mut s);
                }
            } else {
                let c = ui.global::<Cam>();
                if c.get_counting() > 0 {
                    stop_countdown(&ui);
                } else if c.get_timer() > 0 && !c.get_busy() {
                    start_countdown(&ui, c.get_timer());
                } else {
                    take_photo(&ui, &mut s);
                }
            }
        });
    });
    c.set_timer(match pref_i("cam_timer") { 3 => 3, 10 => 10, _ => 0 });
    c.set_aspect(pref_i("cam_aspect").clamp(0, 1));
    c.set_grid(pref_i("cam_grid") == 1);
    c.set_level(pref_i("cam_level") == 1);
    c.on_timer_next(|| {
        let Some(ui) = ui_handle() else { return };
        let c = ui.global::<Cam>();
        let t = match c.get_timer() { 0 => 3, 3 => 10, _ => 0 };
        c.set_timer(t);
        set_pref_i("cam_timer", t);
    });
    c.on_aspect_next(|| {
        let Some(ui) = ui_handle() else { return };
        let c = ui.global::<Cam>();
        let a = 1 - c.get_aspect().clamp(0, 1);
        c.set_aspect(a);
        set_pref_i("cam_aspect", a);
    });
    c.on_grid_toggle(|| {
        let Some(ui) = ui_handle() else { return };
        let c = ui.global::<Cam>();
        let g = !c.get_grid();
        c.set_grid(g);
        set_pref_i("cam_grid", g as i32);
    });
    c.on_pick_lens(|i| {
        let Some(ui) = ui_handle() else { return };
        let next = ST.with(|st| {
            let s = st.borrow();
            let front = s.cams.get(s.idx)?.front;
            (0..s.cams.len()).filter(|&k| s.cams[k].front == front).nth(i.max(0) as usize)
        });
        if let Some(k) = next {
            switch_to(&ui, k);
        }
    });
    c.on_flip(|| {
        let Some(ui) = ui_handle() else { return };
        let next = ST.with(|st| {
            let s = st.borrow();
            let cur = s.cams.get(s.idx)?;
            if cur.front {
                Some(s.rear)
            } else {
                s.cams.iter().position(|c| c.front)
            }
        });
        if let Some(i) = next {
            switch_to(&ui, i);
        }
    });
    c.on_next_lens(|| {
        let Some(ui) = ui_handle() else { return };
        let next = ST.with(|st| {
            let s = st.borrow();
            let rears: Vec<usize> = (0..s.cams.len()).filter(|&i| !s.cams[i].front).collect();
            let at = rears.iter().position(|&i| i == s.idx)?;
            Some(rears[(at + 1) % rears.len()])
        });
        if let Some(i) = next {
            switch_to(&ui, i);
        }
    });
    c.on_flash_mode(|| {
        let Some(ui) = ui_handle() else { return };
        let c = ui.global::<Cam>();
        let m = (c.get_flash() + 1) % 3;
        c.set_flash(m);
        let running = ST.with(|st| st.borrow().preview.is_some());
        camera::set_torch(m == 2 && running && !c.get_front());
    });
    c.on_set_mode(|m| {
        let Some(ui) = ui_handle() else { return };
        let c = ui.global::<Cam>();
        if !c.get_recording() && !c.get_busy() {
            c.set_mode(m);
        }
    });
    c.on_open_last(|| {
        let Some(p) = camera::latest() else { return };
        let title = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        std::thread::spawn(move || {
            let is_video = p.extension().is_some_and(|e| e == "mp4");
            let img = if is_video {
                let dst = crate::media::thumb_path(&p);
                crate::media::video_thumb(&p, &dst, 720).and_then(|_| image::open(&dst).ok())
            } else {
                image::open(&p).ok()
            };
            let pic = img.map(|i| i.thumbnail(1080, 1920).to_rgba8()).map(|t| (t.width(), t.height(), t.into_raw()));
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = ui_handle() else { return };
                let c = ui.global::<Cam>();
                if let Some((w, h, d)) = pic {
                    c.set_review_image(image(w, h, &d));
                }
                c.set_review_title(if is_video { format!("{title} · in Videos").into() } else { format!("{title} · in Pictures").into() });
                c.set_review(true);
            });
        });
    });
    c.on_close_review(|| {
        if let Some(ui) = ui_handle() {
            ui.global::<Cam>().set_review(false);
        }
    });

    if live {
        let t = slint::Timer::default();
        t.start(slint::TimerMode::Repeated, Duration::from_millis(250), tick);
        TIMER.with(|x| *x.borrow_mut() = Some(t));
    }
}

/// Contrast autofocus for the rear camera's voice coil (dw9807): move the
/// lens through its range, score how sharp the middle of each picture is,
/// then go back over the best part in finer steps and stay on the sharpest
#[cfg(feature = "native")]
mod af {
    use std::cell::RefCell;

    /// V4L2_CID_FOCUS_ABSOLUTE and VIDIOC_S_CTRL
    const CID_FOCUS_ABSOLUTE: u32 = 0x009a_090a;
    const VIDIOC_S_CTRL: libc::c_ulong = 0xc008_561c;
    /// the part of the dw9807 range the sweep uses: the coil goes to 1023,
    /// but the lens hits its end stop up there (an audible click), and the
    /// closest focus on this tablet is near 520
    const MAX_POS: i32 = 800;
    /// the largest single move: a bigger jump makes the lens knock
    const STEP: i32 = 24;
    /// frames thrown away after a move, while the lens settles and the
    /// frames already on their way still show the old position
    const SETTLE: u32 = 3;

    #[repr(C)]
    struct V4l2Control {
        id: u32,
        value: i32,
    }

    struct Sweep {
        fd: std::fs::File,
        steps: Vec<i32>,
        scores: Vec<u64>,
        at: usize,
        wait: u32,
        fine: bool,
    }

    thread_local! {
        static AF: RefCell<Option<Sweep>> = const { RefCell::new(None) };
        /// where the lens was last sent (it rests at 0 when the coil powers up)
        static POS: std::cell::Cell<i32> = const { std::cell::Cell::new(0) };
    }

    /// The lens subdevice, found by its driver name
    fn open_lens() -> Option<std::fs::File> {
        let dir = std::fs::read_dir("/sys/class/video4linux").ok()?;
        for e in dir.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if !name.starts_with("v4l-subdev") {
                continue;
            }
            let label = std::fs::read_to_string(e.path().join("name")).unwrap_or_default();
            if label.starts_with("dw9807") {
                return std::fs::OpenOptions::new().read(true).write(true).open(format!("/dev/{name}")).ok();
            }
        }
        None
    }

    /// Glide the lens to `pos` in small steps, so it never knocks
    fn move_lens(fd: &std::fs::File, pos: i32) {
        let pos = pos.clamp(0, MAX_POS);
        let mut cur = POS.with(|p| p.get());
        while cur != pos {
            cur += (pos - cur).clamp(-STEP, STEP);
            set_lens(fd, cur);
            if cur != pos {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }
        set_lens(fd, pos);
        POS.with(|p| p.set(pos));
    }

    fn set_lens(fd: &std::fs::File, pos: i32) {
        use std::os::fd::AsRawFd;
        let mut c = V4l2Control { id: CID_FOCUS_ABSOLUTE, value: pos };
        // the coil refuses a new position while it is still moving: try again
        for _ in 0..5 {
            // SAFETY: a valid fd and a v4l2_control the size the ioctl expects
            if unsafe { libc::ioctl(fd.as_raw_fd(), VIDIOC_S_CTRL as _, &mut c) } == 0 {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// Start (or restart) a focus sweep over the whole range
    pub fn begin() {
        let Some(fd) = open_lens() else { return };
        let steps: Vec<i32> = (0..=12).map(|i| i * MAX_POS / 12).collect();
        move_lens(&fd, steps[0]);
        AF.with(|a| *a.borrow_mut() = Some(Sweep { fd, steps, scores: Vec::new(), at: 0, wait: SETTLE + 2, fine: false }));
    }

    /// Sharpness of the middle third: summed green differences two pixels
    /// apart, on every fourth row
    fn score(data: &[u8], w: u32, h: u32) -> u64 {
        let (w, h) = (w as usize, h as usize);
        let mut s = 0u64;
        for y in (h / 3..2 * h / 3).step_by(4) {
            let row = &data[y * w * 4..(y + 1) * w * 4];
            for x in (w / 3..2 * w / 3 - 2).step_by(2) {
                let a = row[x * 4 + 1] as i32;
                let b = row[(x + 2) * 4 + 1] as i32;
                s += (a - b).unsigned_abs() as u64;
            }
        }
        s
    }

    pub fn on_frame(data: &[u8], w: u32, h: u32) {
        AF.with(|a| {
            let mut a = a.borrow_mut();
            let Some(sw) = a.as_mut() else { return };
            if sw.wait > 0 {
                sw.wait -= 1;
                return;
            }
            sw.scores.push(score(data, w, h));
            sw.at += 1;
            if sw.at < sw.steps.len() {
                move_lens(&sw.fd, sw.steps[sw.at]);
                sw.wait = SETTLE;
                return;
            }
            let best = sw.scores.iter().enumerate().max_by_key(|(_, s)| **s).map(|(i, _)| sw.steps[i]).unwrap_or(0);
            if sw.fine {
                move_lens(&sw.fd, best);
                *a = None;
                return;
            }
            // a finer pass around the best coarse step
            let span = MAX_POS / 12;
            sw.steps = (-4..=4).map(|i| (best + i * span / 4).clamp(0, MAX_POS)).collect();
            sw.steps.dedup();
            sw.scores.clear();
            sw.at = 0;
            sw.fine = true;
            move_lens(&sw.fd, sw.steps[0]);
            sw.wait = SETTLE + 1;
        });
    }

    /// Camera off: no sweep left half way
    pub fn cancel() {
        AF.with(|a| a.borrow_mut().take());
    }
}
