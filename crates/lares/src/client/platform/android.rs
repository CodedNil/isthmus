//! The Android app and its touch controls.
use crate::client::{App, runtime::Runtime};
use android_activity::{
    AndroidApp, InputStatus, MainEvent, PollEvent,
    input::{InputEvent, MotionAction},
};
use isthmus::glam::Vec2;
use ndk::native_window::NativeWindow;
use raw_window_handle::{DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, WindowHandle};
use std::{
    ffi::CString,
    io::{self, Write},
    time::{Duration, Instant},
};
use tracing::error;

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

fn touch(app: &mut App, event: &InputEvent<'_>) {
    let InputEvent::MotionEvent(motion) = event else { return };
    let point = || {
        let pointer = motion.pointer_at_index(0);
        Vec2::new(pointer.x(), pointer.y())
    };
    let now = Instant::now();
    match motion.action() {
        MotionAction::Down => {
            app.pointer_moved(point());
            app.press(now, true);
        }
        MotionAction::Move if motion.pointer_count() == 1 => app.pointer_moved(point()),
        MotionAction::Up => app.release(now, true),
        MotionAction::PointerDown | MotionAction::Cancel => app.release(now, false),
        _ => {}
    }
    app.pointer_left();
}

#[unsafe(no_mangle)]
fn android_main(app: AndroidApp) {
    // The process outlives its activity, so a recreated activity finds logging already set up.
    let _ = tracing_subscriber::fmt()
        .with_target(false)
        .with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .with_writer(Logcat::default)
        .try_init();
    let cache = app.internal_data_path().map(|directory| directory.join("pipelines.bin"));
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
    let mut running = true;
    while running {
        let wait = runtime.as_ref().map_or(Duration::from_millis(100), Runtime::wait);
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
        let active = match &mut runtime {
            Some(active) => active,
            None => match Runtime::new(surface.clone(), size, cache.clone(), None) {
                Ok(started) => runtime.insert(started),
                Err(error) => {
                    error!(%error, "Lares could not start");
                    return;
                }
            },
        };
        active.app.resize(Vec2::from_array(size.map(|pixels| pixels as f32)));
        if let Ok(mut events) = app.input_events_iter() {
            // Input asks for a frame at once, as the desktop app does, rather than at the idle refresh.
            while events.next(|event| {
                touch(&mut active.app, event);
                active.redraw();
                InputStatus::Handled
            }) {}
        }
        if active.wait().is_zero()
            && let Err(error) = active.draw(surface, size, || {})
        {
            error!(%error, "Lares stopped");
            return;
        }
    }
}
