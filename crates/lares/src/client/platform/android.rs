//! The Android app and its touch controls.
use super::ServerSetup;
use crate::client::{App, runtime::Runtime};
use android_activity::{
    AndroidApp, InputStatus, MainEvent, PollEvent,
    input::{InputEvent, KeyAction, KeyMapChar, Keycode, MotionAction},
};
use isthmus::glam::Vec2;
use ndk::native_window::NativeWindow;
use raw_window_handle::{DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, WindowHandle};
use std::{
    error::Error,
    ffi::CString,
    io::{self, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::runtime::Builder;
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
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.extend_from_slice(buf);
        Ok(buf.len())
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
        drop(self.flush());
    }
}

fn touch(app: &mut App, event: &InputEvent<'_>, pixels_per_unit: f32) {
    let InputEvent::MotionEvent(motion) = event else { return };
    let point = || {
        let pointer = motion.pointer_at_index(0);
        Vec2::new(pointer.x(), pointer.y()) / pixels_per_unit
    };
    let now = Instant::now();
    match motion.action() {
        MotionAction::Down => {
            app.pointer_moved(point());
            app.press(now, true);
        }
        MotionAction::Move if motion.pointer_count() == 1 => app.pointer_moved(point()),
        MotionAction::Up => {
            app.cancel_distant_slider(point());
            app.release(now, true);
        }
        MotionAction::PointerDown | MotionAction::Cancel => app.release(now, false),
        _ => {}
    }
    app.pointer_left();
}

#[unsafe(no_mangle)]
#[expect(clippy::needless_pass_by_value, reason = "android-activity calls this entry point with an owned AndroidApp")]
extern "Rust" fn android_main(app: AndroidApp) {
    // The process outlives its activity, so a recreated activity finds logging already set up.
    drop(
        tracing_subscriber::fmt()
            .with_target(false)
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .with_writer(Logcat::default)
            .try_init(),
    );
    let directory = app.internal_data_path();
    let cache = directory.as_ref().map(|directory| directory.join("pipelines.bin"));
    let mut setup = ServerSetup::new(directory.as_deref());
    let background = match Builder::new_multi_thread().worker_threads(1).enable_all().build() {
        Ok(background) => background,
        Err(error) => {
            error!(%error, "could not start the network runtime");
            return;
        }
    };
    let _background = background.enter();
    let mut window: Option<Window> = None;
    let mut runtime: Option<Runtime> = None;
    let resumed = Arc::new(AtomicBool::new(false));
    let mut attached = false;
    let density = || app.config().density().unwrap_or(160) as f32 / 160.0;
    let mut scale = density();
    let mut focused = true;
    let mut resumed_at = None;
    let mut first_submission = None;
    let mut running = true;
    while running {
        // A resumed activity may have no surface yet. A stale frame deadline
        // must not spin the looper during window creation or task transitions.
        let wait = (focused && window.is_some() && resumed.load(Ordering::Relaxed))
            .then(|| runtime.as_ref().map_or(Duration::ZERO, Runtime::wait));
        app.poll_events(wait, |event| match event {
            PollEvent::Wake => {
                if let Some(active) = &mut runtime {
                    active.redraw();
                }
            }
            PollEvent::Main(MainEvent::Resume { .. }) => {
                resumed_at = Some(Instant::now());
                first_submission = None;
                resumed.store(true, Ordering::Relaxed);
                if let Some(active) = &mut runtime {
                    active.reconfigure();
                }
            }
            PollEvent::Main(MainEvent::ConfigChanged { .. }) => scale = density(),
            PollEvent::Main(MainEvent::LostFocus) => focused = false,
            PollEvent::Main(MainEvent::GainedFocus) => {
                focused = true;
                if let Some(active) = &mut runtime {
                    active.redraw();
                }
            }
            PollEvent::Main(MainEvent::Pause) => resumed.store(false, Ordering::Relaxed),
            PollEvent::Main(MainEvent::InitWindow { .. }) => {
                window = app.native_window().map(Window);
            }
            PollEvent::Main(MainEvent::TerminateWindow { .. }) => {
                if attached && let Some(runtime) = &mut runtime {
                    let start = Instant::now();
                    runtime.detach_window();
                    tracing::info!(elapsed = ?start.elapsed(), "Released Android window");
                }
                attached = false;
                window = None;
            }
            PollEvent::Main(MainEvent::Destroy) => running = false,
            _ => {}
        });
        if !running || !focused || !resumed.load(Ordering::Relaxed) {
            continue;
        }
        let Some(surface) = &window else { continue };
        let size = [surface.0.width().max(1) as u32, surface.0.height().max(1) as u32];
        let active = match &mut runtime {
            Some(active) => {
                if !attached && let Err(error) = active.attach_window(surface.clone(), size) {
                    error!(%error, "Lares could not restore its window");
                    return;
                }
                active
            }
            None => match Runtime::with_connection(surface.clone(), size, cache.clone(), setup.subscribe()) {
                Ok(started) => {
                    let wake = app.create_waker();
                    let resumed = Arc::clone(&resumed);
                    let mut presence = started.presence_updates();
                    tokio::spawn(async move {
                        while presence.changed().await.is_ok() {
                            if resumed.load(Ordering::Relaxed) {
                                wake.wake();
                            }
                        }
                    });
                    runtime.insert(started)
                }
                Err(error) => {
                    error!(%error, "Lares could not start");
                    return;
                }
            },
        };
        attached = true;
        // Keep overlays and hit testing in the same logical space. The swapchain
        // stays at native resolution, including text and the final composite.
        let physical = Vec2::from_array(size.map(|pixels| pixels as f32));
        let pixels_per_unit = (scale / 1.45).min(physical.min_element() / 480.0).max(1.0);
        let viewport = physical / pixels_per_unit;
        active.app.scene.touch_scale = scale / pixels_per_unit;
        active.app.resize(viewport);
        if setup.sync(active.connection()) {
            active.redraw();
        }
        if let Ok(mut events) = app.input_events_iter() {
            // Input asks for a frame at once, as the desktop app does, rather than at the idle refresh.
            while events.next(|event| {
                if setup.is_open() {
                    match event {
                        InputEvent::MotionEvent(motion) if motion.action() == MotionAction::Up => {
                            let point = motion.pointer_at_index(0);
                            setup.tap(viewport, Vec2::new(point.x(), point.y()) / pixels_per_unit, active.connection());
                        }
                        InputEvent::KeyEvent(key) if key.action() == KeyAction::Down => match key.key_code() {
                            Keycode::Enter => setup.submit(active.connection()),
                            Keycode::Del => setup.edit('\u{8}'),
                            Keycode::Back => return InputStatus::Unhandled,
                            code => {
                                if let Ok(map) = app.device_key_character_map(key.device_id())
                                    && let Ok(KeyMapChar::Unicode(character)) = map.get(code, key.meta_state())
                                {
                                    setup.edit(character);
                                }
                            }
                        },
                        _ => {}
                    }
                } else if matches!(event, InputEvent::MotionEvent(_)) {
                    touch(&mut active.app, event, pixels_per_unit);
                } else {
                    return InputStatus::Unhandled;
                }
                active.redraw();
                InputStatus::Handled
            }) {}
        }
        active.send_commands();
        if !active.ready_to_draw() {
            continue;
        }
        if let Some(start) = first_submission.take() {
            tracing::info!(elapsed = ?Instant::now().duration_since(start), "First plan GPU work complete after resume");
        }
        let result: Result<(), Box<dyn Error>> = if setup.is_open() {
            active.draw_setup(size, &setup).map_err(Into::into)
        } else {
            active.startup().map_err(Into::into).and_then(|ready| {
                if ready && active.draw(surface, size, || {})? && resumed_at.is_some() {
                    first_submission = resumed_at.take();
                    active.redraw();
                }
                Ok(())
            })
        };
        if let Err(error) = result {
            error!(%error, "Lares stopped");
            return;
        }
    }
}
