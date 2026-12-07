use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawWindowHandle, WaylandWindowHandle, WindowHandle,
};
use std::ptr::NonNull;
use wayland_backend::client::Backend;
use wayland_client::{Proxy as _, protocol::wl_surface::WlSurface};

/// Owns a Wayland surface and keeps its display alive while Vulkan presents to it.
pub struct WaylandWindow {
    backend: Backend,
    pub wl: WlSurface,
}

impl WaylandWindow {
    /// Takes ownership of a surface created on a live Wayland connection.
    pub fn new(wl: WlSurface) -> Self {
        let backend = wl.backend().upgrade().expect("the Wayland surface needs a live connection");
        Self { backend, wl }
    }
}

impl HasDisplayHandle for WaylandWindow {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        self.backend.display_handle()
    }
}

impl HasWindowHandle for WaylandWindow {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let pointer = NonNull::new(self.wl.id().as_ptr().cast()).ok_or(HandleError::Unavailable)?;
        // SAFETY: the owned surface and display outlive the borrowed handle.
        Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Wayland(WaylandWindowHandle::new(pointer))) })
    }
}

impl Drop for WaylandWindow {
    fn drop(&mut self) {
        self.wl.destroy();
    }
}

/// Implements a Wayland event handler without repeating the dispatch trait signature.
///
/// With no data type, the handler receives unit userdata. To use typed userdata, insert
/// `DataType, data,` before the closure-like bindings.
#[macro_export]
macro_rules! wayland_dispatch {
    ($app:ty, $proxy:ty, |$state:ident, $object:ident, $event:ident, $queue:ident| $body:block) => {
        $crate::wayland_dispatch!($app, $proxy, (), _data, |$state, $object, $event, $queue| $body);
    };
    ($app:ty, $proxy:ty, $data_type:ty, $data:ident,
        |$state:ident, $object:ident, $event:ident, $queue:ident| $body:block) => {
        impl $crate::__private::wayland_client::Dispatch<$proxy, $data_type> for $app {
            fn event(
                $state: &mut Self,
                $object: &$proxy,
                $event: <$proxy as $crate::__private::wayland_client::Proxy>::Event,
                $data: &$data_type,
                _connection: &$crate::__private::wayland_client::Connection,
                $queue: &$crate::__private::wayland_client::QueueHandle<Self>,
            ) $body
        }
    };
}
