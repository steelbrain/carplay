//! The home screen's painter on Android: egui meshes drawn with OpenGL ES through
//! [`egui_glow`], on the GL thread of the app's `GLSurfaceView`.
//!
//! The view owns the EGL context and makes it current on its GL thread; this module only
//! loads the GL ES functions (from `libGLESv2.so`, else `eglGetProcAddress`) and keeps the
//! egui_glow painter. Everything here must run on that thread while the context is current.
//! When Android takes the context away (the activity pauses), its GL objects go with it: drop
//! the painter without [`GlPainter::destroy`] and make a new one in the next
//! `onSurfaceCreated`. egui must then send its textures again (a new `egui::Context` does).
//!
//! All `unsafe` code of the Android app's native side is in this module (and the JNI
//! entry points' `#[no_mangle]`); each block carries a `// SAFETY:` comment.

use std::ffi::{CStr, c_char, c_void};
use std::sync::Arc;

use carplay_ui::egui::{ClippedPrimitive, Color32, TexturesDelta};
use egui_glow::glow;

/// Why the painter could not be made.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct GlError(String);

#[link(name = "EGL")]
unsafe extern "C" {
    fn eglGetProcAddress(procname: *const c_char) -> *const c_void;
}

/// The egui_glow painter for the GL context current on this thread.
pub struct GlPainter {
    painter: egui_glow::Painter,
}

impl std::fmt::Debug for GlPainter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GlPainter")
            .field("max_texture_side", &self.painter.max_texture_side())
            .finish_non_exhaustive()
    }
}

impl GlPainter {
    /// Loads GL ES and compiles egui's shaders. Call it on the GL thread with the context
    /// current (`GLSurfaceView.Renderer.onSurfaceCreated`).
    pub fn new() -> Result<Self, GlError> {
        let gles = open_gles();
        // SAFETY: the loader returns, for each GL ES function name glow asks for, that
        // function's address in libGLESv2 (or EGL's, for extensions), or null when the driver
        // has none, which glow treats as missing instead of calling. The functions are called
        // only on this thread while the GLSurfaceView's context is current (this type's
        // documented contract), which is what the GL ES ABI requires of callers.
        let gl =
            unsafe { glow::Context::from_loader_function_cstr(|name| proc_address(gles, name)) };
        let painter = egui_glow::Painter::new(Arc::new(gl), "", None, false)
            .map_err(|err| GlError(err.to_string()))?;
        Ok(Self { painter })
    }

    /// The largest texture side the GPU takes, for `egui::RawInput::max_texture_side`.
    pub fn max_texture_side(&self) -> usize {
        self.painter.max_texture_side()
    }

    /// Clears the surface to `clear` and paints one egui frame over it: `size_px` is the
    /// surface in pixels, `pixels_per_point` the frame's scale. Uploads and frees the
    /// textures in `textures` first and last.
    pub fn paint(
        &mut self,
        size_px: [u32; 2],
        pixels_per_point: f32,
        clear: Color32,
        primitives: &[ClippedPrimitive],
        textures: &mut TexturesDelta,
    ) {
        self.painter.clear(size_px, clear.to_normalized_gamma_f32());
        self.painter
            .paint_and_update_textures(size_px, pixels_per_point, primitives, textures);
    }

    /// Deletes the painter's GL objects (the context must still be current).
    pub fn destroy(mut self) {
        self.painter.destroy();
    }
}

/// A handle to libGLESv2, or null. Never closed, so the addresses taken from it stay valid.
fn open_gles() -> *mut c_void {
    // SAFETY: dlopen gets a NUL-terminated library name and valid flags; it returns a handle
    // or null. The GLSurfaceView's EGL has loaded this system library already, so this only
    // takes another reference to it, which is never released.
    unsafe { libc::dlopen(c"libGLESv2.so".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) }
}

/// The address of the GL ES function `name`, or null.
fn proc_address(gles: *mut c_void, name: &CStr) -> *const c_void {
    if !gles.is_null() {
        // SAFETY: `gles` is a live handle from dlopen (never closed) and `name` is
        // NUL-terminated; dlsym only reads it and returns an address or null.
        let found = unsafe { libc::dlsym(gles, name.as_ptr()) };
        if !found.is_null() {
            return found.cast_const();
        }
    }
    // SAFETY: eglGetProcAddress reads the NUL-terminated `name` and returns an address or
    // null; it keeps no reference to it.
    unsafe { eglGetProcAddress(name.as_ptr()) }
}
