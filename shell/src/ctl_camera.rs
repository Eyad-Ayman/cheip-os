//! Camera app: libcamera through GStreamer (libcamerasrc). While the app is
//! on screen the camera runs and its frames fill the viewfinder; the shutter
//! saves the newest frame as a JPEG in Pictures/Camera. Off screen (another
//! app, screen off) the pipeline is stopped so the sensor powers down.
use std::cell::RefCell;

use slint::ComponentHandle;

use crate::controller::{self, Shared};
use crate::{AppWindow, Cam, Shell};

#[cfg(feature = "native")]
mod imp {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use gstreamer as gst;
    use gstreamer::prelude::*;
    use gstreamer_app as gst_app;

    /// One RGBA frame: width, height, pixels
    pub type Frame = (u32, u32, Arc<Vec<u8>>);

    /// A frame on its way to the screen: newer ones are dropped meanwhile,
    /// so a slow screen never queues up camera frames
    pub static PENDING: AtomicBool = AtomicBool::new(false);

    pub struct Camera {
        pipeline: gst::Element,
        _watch: Option<gst::bus::BusWatchGuard>,
        pub last: Arc<Mutex<Option<Frame>>>,
    }

    impl Camera {
        /// Starts the camera. `on_frame` runs on the streaming thread for the
        /// frames the screen can take, `on_error` (main loop) if it fails
        pub fn start<F, E>(on_frame: F, on_error: E) -> Result<Self, String>
        where
            F: Fn(Frame) + Send + Sync + 'static,
            E: Fn(String) + 'static,
        {
            if !crate::media::gst_ready() {
                return Err("GStreamer not available".into());
            }
            if gst::ElementFactory::find("libcamerasrc").is_none() {
                return Err("libcamerasrc missing".into());
            }
            // 1600x1200: a 4:3 size the software ISP gives at 30 fps
            let desc = "libcamerasrc ! video/x-raw,width=1600,height=1200 ! videoconvert ! \
                        video/x-raw,format=RGBA ! appsink name=sink max-buffers=2 drop=true sync=false";
            let pipeline = gst::parse::launch(desc).map_err(|e| e.to_string())?;
            let sink = pipeline
                .clone()
                .downcast::<gst::Bin>()
                .ok()
                .and_then(|b| b.by_name("sink"))
                .and_then(|s| s.downcast::<gst_app::AppSink>().ok())
                .ok_or("no appsink")?;
            let last: Arc<Mutex<Option<Frame>>> = Arc::new(Mutex::new(None));
            let keep = last.clone();
            PENDING.store(false, Ordering::Release);
            sink.set_callbacks(
                gst_app::AppSinkCallbacks::builder()
                    .new_sample(move |s| {
                        let sample = s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                        if let Some((w, h, data)) = crate::media::sample_rgba(&sample) {
                            let f: Frame = (w, h, Arc::new(data));
                            *keep.lock().unwrap_or_else(|e| e.into_inner()) = Some(f.clone());
                            if !PENDING.swap(true, Ordering::AcqRel) {
                                on_frame(f);
                            }
                        }
                        Ok(gst::FlowSuccess::Ok)
                    })
                    .build(),
            );
            let watch = pipeline.bus().and_then(|bus| {
                bus.add_watch_local(move |_, msg| {
                    if let gst::MessageView::Error(e) = msg.view() {
                        on_error(e.error().to_string());
                        return gst::glib::ControlFlow::Break;
                    }
                    gst::glib::ControlFlow::Continue
                })
                .ok()
            });
            pipeline.set_state(gst::State::Playing).map_err(|e| e.to_string())?;
            Ok(Camera { pipeline, _watch: watch, last })
        }
    }

    impl Drop for Camera {
        fn drop(&mut self) {
            let _ = self.pipeline.set_state(gst::State::Null);
        }
    }
}

#[cfg(feature = "native")]
thread_local! {
    static CAM: RefCell<Option<imp::Camera>> = const { RefCell::new(None) };
    // set after a failed start, so the check below doesn't retry every tick
    static FAILED: RefCell<bool> = const { RefCell::new(false) };
}
thread_local! {
    static TICK: RefCell<Option<slint::Timer>> = const { RefCell::new(None) };
}

fn on_screen(ui: &AppWindow) -> bool {
    let sh = ui.global::<Shell>();
    sh.get_app_open() && sh.get_app_id().as_str() == "camera" && !sh.get_screen_off()
}

pub fn wire(ui: &AppWindow, _st: &Shared) {
    let live = controller::shared().map(|s| s.borrow().live).unwrap_or(false);
    let cam = ui.global::<Cam>();
    cam.set_available(false);
    if !cfg!(feature = "native") || !live {
        return;
    }
    cam.set_message("Starting the camera…".into());
    cam.on_shoot(|mode| {
        let Some(ui) = controller::ui_handle() else { return };
        if mode != 0 {
            controller::toast(&ui, "Only photos for now");
            return;
        }
        take_photo(&ui);
    });
    // a tap on the picture focuses again
    #[cfg(feature = "native")]
    cam.on_focus(af::begin);
    // look twice a second whether the app is on screen: start or stop the
    // camera with it (the sensor is off while nobody looks)
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(500), || {
        let Some(ui) = controller::ui_handle() else { return };
        let want = on_screen(&ui);
        #[cfg(feature = "native")]
        {
            let running = CAM.with(|c| c.borrow().is_some());
            if want && !running && !FAILED.with(|f| *f.borrow()) {
                start(&ui);
            } else if !want && running {
                stop(&ui);
            }
            if !want {
                // a new try next time the app opens
                FAILED.with(|f| *f.borrow_mut() = false);
            }
        }
    });
    TICK.with(|t| *t.borrow_mut() = Some(timer));
}

#[cfg(feature = "native")]
fn start(ui: &AppWindow) {
    let cam = ui.global::<Cam>();
    cam.set_message("Starting the camera…".into());
    let r = imp::Camera::start(
        |(w, h, data)| {
            let _ = slint::invoke_from_event_loop(move || {
                imp::PENDING.store(false, std::sync::atomic::Ordering::Release);
                let Some(ui) = controller::ui_handle() else { return };
                let cam = ui.global::<Cam>();
                let px = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&data, w, h);
                cam.set_frame(slint::Image::from_rgba8(px));
                if !cam.get_available() {
                    cam.set_available(true);
                    // first picture: focus once on what the camera sees
                    af::begin();
                }
                af::on_frame(&data, w, h);
            });
        },
        |err| {
            eprintln!("cheip-shell: camera: {err}");
            if let Some(ui) = controller::ui_handle() {
                fail(&ui, "The camera stopped");
            }
        },
    );
    match r {
        Ok(c) => CAM.with(|s| *s.borrow_mut() = Some(c)),
        Err(e) => {
            eprintln!("cheip-shell: camera: {e}");
            fail(ui, "Camera not available");
        }
    }
}

#[cfg(feature = "native")]
fn fail(ui: &AppWindow, msg: &str) {
    af::cancel();
    CAM.with(|c| c.borrow_mut().take());
    FAILED.with(|f| *f.borrow_mut() = true);
    let cam = ui.global::<Cam>();
    cam.set_available(false);
    cam.set_message(msg.into());
}

#[cfg(feature = "native")]
fn stop(ui: &AppWindow) {
    af::cancel();
    CAM.with(|c| c.borrow_mut().take());
    let cam = ui.global::<Cam>();
    cam.set_available(false);
    cam.set_message("Starting the camera…".into());
}

/// The newest frame to Pictures/Camera as a JPEG; the thumbnail shows it
#[cfg(feature = "native")]
fn take_photo(ui: &AppWindow) {
    let Some((w, h, data)) = CAM.with(|c| c.borrow().as_ref().and_then(|c| c.last.lock().ok().and_then(|l| l.clone()))) else {
        controller::toast(ui, "The camera is not ready");
        return;
    };
    crate::feedback::vibrate(25);
    let sh = ui.global::<Shell>();
    sh.set_shot_flash(true);
    slint::Timer::single_shot(std::time::Duration::from_millis(160), || {
        if let Some(ui) = controller::ui_handle() {
            ui.global::<Shell>().set_shot_flash(false);
        }
    });
    let dir = crate::files::home().join("Pictures/Camera");
    let path = dir.join(format!("IMG_{}.jpg", chrono::Local::now().format("%Y%m%d_%H%M%S")));
    std::thread::spawn(move || {
        let _ = std::fs::create_dir_all(&dir);
        let rgb: Vec<u8> = data.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
        let ok = image::RgbImage::from_raw(w, h, rgb)
            .map(|img| {
                std::fs::File::create(&path)
                    .map(std::io::BufWriter::new)
                    .ok()
                    .and_then(|mut f| image::codecs::jpeg::JpegEncoder::new_with_quality(&mut f, 92).encode_image(&img).ok())
                    .is_some()
            })
            .unwrap_or(false);
        // a small copy for the last-photo button
        let thumb = (w / 8, h / 8);
        let small: Vec<u8> = (0..thumb.1)
            .flat_map(|y| (0..thumb.0).map(move |x| (x, y)))
            .flat_map(|(x, y)| {
                let o = (((y * 8) * w + x * 8) * 4) as usize;
                [data[o], data[o + 1], data[o + 2], 255]
            })
            .collect();
        let _ = slint::invoke_from_event_loop(move || {
            let (Some(ui), Some(st)) = (controller::ui_handle(), controller::shared()) else { return };
            if !ok {
                controller::toast(&ui, "Couldn't save the photo");
                return;
            }
            let px = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&small, thumb.0, thumb.1);
            let cam = ui.global::<Cam>();
            cam.set_last(slint::Image::from_rgba8(px));
            cam.set_has_last(true);
            crate::ctl_files::index(&ui, &st, true);
        });
    });
}

#[cfg(not(feature = "native"))]
fn take_photo(_ui: &AppWindow) {}

/// Contrast autofocus for the rear camera's voice coil (dw9807): move the
/// lens through its range, score how sharp the middle of each picture is,
/// then go back over the best part in finer steps and stay on the sharpest
#[cfg(feature = "native")]
mod af {
    use std::cell::RefCell;

    /// V4L2_CID_FOCUS_ABSOLUTE and VIDIOC_S_CTRL
    const CID_FOCUS_ABSOLUTE: u32 = 0x009a_090a;
    const VIDIOC_S_CTRL: libc::c_ulong = 0xc008_561c;
    /// the dw9807 lens range
    const MAX_POS: i32 = 1023;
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

    fn move_lens(fd: &std::fs::File, pos: i32) {
        use std::os::fd::AsRawFd;
        let mut c = V4l2Control { id: CID_FOCUS_ABSOLUTE, value: pos.clamp(0, MAX_POS) };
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
