//! The Android app: a native activity whose window Lares draws into, panned with one finger and zoomed by pinching.
use super::runtime::Runtime;
use android_activity::{
    AndroidApp, InputStatus, MainEvent, PollEvent,
    input::{InputEvent, MotionAction},
};
use isthmus::glam::Vec2;
use ndk::native_window::NativeWindow;
use raw_window_handle::{DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, WindowHandle};
use std::{
    ffi::CString,
    fs,
    io::{self, Read, Write},
    path::Path,
    time::{Duration, Instant},
};
use tracing::{error, info};

/// The activity's window, with the display handle Vulkan's Android surface expects.
#[derive(Clone)]
struct Window(NativeWindow);

impl HasWindowHandle for Window {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        self.0.window_handle()
    }
}

impl HasDisplayHandle for Window {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        Ok(DisplayHandle::android())
    }
}

/// Writes each log line to logcat under the `lares` tag.
#[derive(Default)]
struct Logcat(Vec<u8>);

impl Write for Logcat {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let line = String::from_utf8_lossy(&self.0).trim_end().replace('\0', " ");
        self.0.clear();
        if let Ok(text) = CString::new(line) {
            // SAFETY: both strings are NUL-terminated and live through the call.
            unsafe {
                ndk_sys::__android_log_write(
                    ndk_sys::android_LogPriority::ANDROID_LOG_INFO.0 as i32,
                    c"lares".as_ptr(),
                    text.as_ptr(),
                );
            }
        }
        Ok(())
    }
}

impl Drop for Logcat {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

/// Copies the baked lighting out of the APK into app storage, where it can be read in one go, unless it is there.
fn unpack_lighting(app: &AndroidApp, directory: &Path) -> io::Result<()> {
    let target = directory.join("lighting.bin");
    let Some(mut asset) = app.asset_manager().open(c"lighting.bin") else {
        info!("no baked lighting in the APK; it will be baked on the phone");
        return Ok(());
    };
    if fs::metadata(&target).is_ok_and(|metadata| metadata.len() == asset.length() as u64) {
        return Ok(());
    }
    let started = Instant::now();
    let mut bytes = Vec::with_capacity(asset.length());
    asset.read_to_end(&mut bytes)?;
    fs::create_dir_all(directory)?;
    fs::write(&target, &bytes)?;
    info!("unpacked {} MB of baked lighting in {:?}", bytes.len() / 1_000_000, started.elapsed());
    Ok(())
}

/// Touch state: one finger pans, two pinch to zoom.
#[derive(Default)]
struct Touch {
    /// The distance between two fingers when pinching.
    spread: Option<f32>,
}

impl Touch {
    fn handle(&mut self, runtime: &mut Runtime, event: &InputEvent<'_>, viewport: Vec2) {
        let InputEvent::MotionEvent(motion) = event else { return };
        let point = |index: usize| {
            let pointer = motion.pointer_at_index(index);
            Vec2::new(pointer.x(), pointer.y())
        };
        let app = &mut runtime.app;
        match motion.action() {
            MotionAction::Down => {
                app.pointer_moved(point(0), viewport);
                app.pointer_pressed();
            }
            MotionAction::PointerDown => {
                app.pointer_released();
                if motion.pointer_count() >= 2 {
                    self.spread = Some(point(0).distance(point(1)));
                }
            }
            MotionAction::Move => {
                if motion.pointer_count() >= 2 {
                    let spread = point(0).distance(point(1));
                    if let Some(previous) = self.spread.replace(spread)
                        && spread > 1.0
                    {
                        // Spreading the fingers brings the camera closer, in proportion.
                        app.scrolled((previous / spread).ln() / 0.12);
                    }
                } else {
                    app.pointer_moved(point(0), viewport);
                }
            }
            MotionAction::PointerUp => {
                self.spread = None;
                // The remaining finger carries on panning from where it is.
                let lifted = motion.pointer_index();
                let remaining = usize::from(lifted == 0);
                if motion.pointer_count() > remaining {
                    app.pointer_moved(point(remaining), viewport);
                    app.pointer_pressed();
                }
            }
            MotionAction::Up | MotionAction::Cancel => {
                self.spread = None;
                app.pointer_released();
            }
            _ => {}
        }
    }
}

#[unsafe(no_mangle)]
fn android_main(app: AndroidApp) {
    // The process outlives its activity, so a recreated activity finds logging already set up.
    let _ = tracing_subscriber::fmt().with_target(false).with_ansi(false).with_writer(Logcat::default).try_init();
    if let Some(directory) = app.internal_data_path() {
        if let Err(error) = unpack_lighting(&app, &directory) {
            error!(%error, "could not unpack baked lighting");
        }
        // SAFETY: no other thread is running yet to read the environment concurrently.
        unsafe {
            std::env::set_var("LARES_BAKED", &directory);
            std::env::set_var("ISTHMUS_PIPELINE_CACHE", directory.join("pipelines.bin"));
        }
    }
    let background = match tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build() {
        Ok(background) => background,
        Err(error) => {
            error!(%error, "could not start the network runtime");
            return;
        }
    };
    let _background = background.enter();
    let mut window: Option<Window> = None;
    let mut runtime: Option<Runtime> = None;
    let mut touch = Touch::default();
    let mut running = true;
    while running {
        let wait = runtime
            .as_ref()
            .map_or(Duration::from_millis(100), |runtime| runtime.next_frame.saturating_duration_since(Instant::now()));
        app.poll_events(Some(wait), |event| match event {
            PollEvent::Main(MainEvent::InitWindow { .. }) => {
                window = app.native_window().map(Window);
            }
            PollEvent::Main(MainEvent::TerminateWindow { .. }) => {
                runtime = None;
                window = None;
            }
            PollEvent::Main(MainEvent::Destroy) => running = false,
            _ => {}
        });
        let Some(surface) = &window else { continue };
        let size = [surface.0.width().max(1) as u32, surface.0.height().max(1) as u32];
        if runtime.is_none() {
            match Runtime::new(surface.clone(), size) {
                Ok(started) => runtime = Some(started),
                Err(error) => {
                    error!(%error, "Lares could not start");
                    return;
                }
            }
        }
        let Some(active) = &mut runtime else { continue };
        let viewport = Vec2::new(size[0] as f32, size[1] as f32);
        if let Ok(mut events) = app.input_events_iter() {
            // Input asks for a frame at once, as the desktop app does, rather than at the idle refresh.
            while events.next(|event| {
                touch.handle(active, event, viewport);
                active.next_frame = Instant::now();
                InputStatus::Handled
            }) {}
        }
        if Instant::now() >= active.next_frame
            && let Err(error) = active.draw(surface, size)
        {
            error!(%error, "Lares stopped");
            return;
        }
    }
}
