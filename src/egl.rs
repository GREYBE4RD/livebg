use crate::{
    cli::{rectangles, Fit},
    dynlib::{self, Result},
};
use glow::HasContext;
use libloading::Library;
use std::{
    ffi::{c_char, c_int, c_void, CString},
    ptr,
};
type P = *mut c_void;
type I = c_int;
type B = u32;
const NIL: P = ptr::null_mut();
const EGL_NONE: I = 0x3038;
const EGL_PLATFORM_WAYLAND: u32 = 0x31D8;
pub type GetProc = unsafe extern "C" fn(*const c_char) -> P;

macro_rules! api {
    ($name:ident { $($field:ident : $ty:ty = $sym:literal),* $(,)? }) => {
        struct $name { _lib: Library, $( $field: $ty, )* }
        impl $name {
            unsafe fn load(lib: Library) -> Result<Self> {
                Ok(Self { $( $field: dynlib::sym(&lib,concat!($sym,"\0").as_bytes())?, )* _lib: lib })
            }
        }
    }
}
api!(EglApi {
    platform_display: unsafe extern "C" fn(u32,P,*const isize)->P = "eglGetPlatformDisplay",
    initialize: unsafe extern "C" fn(P,*mut I,*mut I)->B = "eglInitialize",
    bind_api: unsafe extern "C" fn(u32)->B = "eglBindAPI",
    choose_config: unsafe extern "C" fn(P,*const I,*mut P,I,*mut I)->B = "eglChooseConfig",
    create_context: unsafe extern "C" fn(P,P,P,*const I)->P = "eglCreateContext",
    create_window: unsafe extern "C" fn(P,P,P,*const I)->P = "eglCreateWindowSurface",
    make_current: unsafe extern "C" fn(P,P,P,P)->B = "eglMakeCurrent",
    swap_interval: unsafe extern "C" fn(P,I)->B = "eglSwapInterval",
    swap: unsafe extern "C" fn(P,P)->B = "eglSwapBuffers",
    destroy_surface: unsafe extern "C" fn(P,P)->B = "eglDestroySurface",
    destroy_context: unsafe extern "C" fn(P,P)->B = "eglDestroyContext",
    terminate: unsafe extern "C" fn(P)->B = "eglTerminate",
    error: unsafe extern "C" fn()->I = "eglGetError",
    get_proc: GetProc = "eglGetProcAddress",
});
api!(WaylandEgl {
    create: unsafe extern "C" fn(P,I,I)->P = "wl_egl_window_create",
    resize: unsafe extern "C" fn(P,I,I,I,I) = "wl_egl_window_resize",
    destroy: unsafe extern "C" fn(P) = "wl_egl_window_destroy",
});

pub struct Window {
    native: P,
    egl: P,
    pub size: (I, I),
}
pub struct Frame {
    fbo: glow::Framebuffer,
    texture: glow::Texture,
    pub size: (I, I),
}
impl Frame {
    pub fn id(&self) -> I {
        self.fbo.0.get() as I
    }
}

pub struct Egl {
    api: EglApi,
    wl: WaylandEgl,
    display: P,
    config: P,
    context: P,
    pub gl: Option<glow::Context>,
}
impl Egl {
    pub fn new(native_display: P) -> Result<Self> {
        Self::new_platform(EGL_PLATFORM_WAYLAND, native_display)
    }
    #[cfg(test)]
    pub fn headless() -> Result<Self> {
        Self::new_platform(0x31DD, NIL) // EGL_PLATFORM_SURFACELESS_MESA
    }
    fn new_platform(platform: u32, native_display: P) -> Result<Self> {
        unsafe {
            let api = EglApi::load(dynlib::open(&["libEGL.so.1"])?)?;
            let wl = WaylandEgl::load(dynlib::open(&["libwayland-egl.so.1"])?)?;
            let display = (api.platform_display)(platform, native_display, ptr::null());
            if display.is_null() {
                return Err("Cannot get EGL Wayland display".into());
            }
            let mut e = Self {
                api,
                wl,
                display,
                config: NIL,
                context: NIL,
                gl: None,
            };
            e.check(
                (e.api.initialize)(display, ptr::null_mut(), ptr::null_mut()),
                "eglInitialize",
            )?;
            e.check((e.api.bind_api)(0x30A0), "eglBindAPI(OpenGL ES)")?;
            let attrs = [
                0x3033,
                if platform == EGL_PLATFORM_WAYLAND {
                    0x0004
                } else {
                    0x0001
                },
                0x3040,
                0x0040,
                0x3024,
                8,
                0x3023,
                8,
                0x3022,
                8,
                0x3021,
                0,
                0x3032, // EGL_SAMPLE_BUFFERS
                0,
                EGL_NONE,
            ];
            let mut count = 0;
            let ok = (e.api.choose_config)(display, attrs.as_ptr(), &mut e.config, 1, &mut count);
            e.check(ok, "eglChooseConfig")?;
            if count == 0 {
                return Err("No EGL config with GLES 3 support".into());
            }
            e.context =
                (e.api.create_context)(display, e.config, NIL, [0x3098, 3, EGL_NONE].as_ptr());
            if e.context.is_null() {
                return Err(e.error("eglCreateContext"));
            }
            // EGL 1.5 supports a surfaceless context for rendering into our
            // FBO. Wayland-only configurations need not support pbuffers.
            e.offscreen()?;
            let get_proc = e.api.get_proc;
            let gl = glow::Context::from_loader_function(|name| {
                let n = CString::new(name).expect("GL function name");
                get_proc(n.as_ptr()).cast()
            });
            eprintln!("OpenGL: {}", gl.get_parameter_string(glow::RENDERER));
            e.gl = Some(gl);
            Ok(e)
        }
    }
    fn error(&self, op: &str) -> Box<dyn std::error::Error> {
        format!("{op}: EGL error 0x{:x}", unsafe { (self.api.error)() }).into()
    }
    fn check(&self, ok: B, op: &str) -> Result<()> {
        if ok == 0 {
            Err(self.error(op))
        } else {
            Ok(())
        }
    }
    pub fn gl(&self) -> &glow::Context {
        self.gl.as_ref().expect("EGL initialized")
    }
    pub fn resolver(&self) -> GetProc {
        self.api.get_proc
    }
    pub fn offscreen(&self) -> Result<()> {
        unsafe {
            self.check(
                (self.api.make_current)(self.display, NIL, NIL, self.context),
                "eglMakeCurrent(offscreen)",
            )
        }
    }
    pub fn window(&self, surface: P, size: (I, I)) -> Result<Window> {
        unsafe {
            let native = (self.wl.create)(surface, size.0, size.1);
            if native.is_null() {
                return Err("wl_egl_window_create failed".into());
            }
            let egl =
                (self.api.create_window)(self.display, self.config, native, [EGL_NONE].as_ptr());
            if egl.is_null() {
                (self.wl.destroy)(native);
                return Err(self.error("eglCreateWindowSurface"));
            }
            let w = Window { native, egl, size };
            if let Err(err) = self.check(
                (self.api.make_current)(self.display, egl, egl, self.context),
                "eglMakeCurrent(new window)",
            ) {
                self.destroy_window(w);
                return Err(err);
            }
            // Frame callbacks gate presentation. An EGL driver may clamp this
            // to a higher interval; that is still correct, but may block.
            let _ = (self.api.swap_interval)(self.display, 0);
            if let Err(err) = self.offscreen() {
                self.destroy_window(w);
                return Err(err);
            }
            Ok(w)
        }
    }
    pub fn resize(&self, w: &mut Window, size: (I, I)) {
        if w.size != size {
            unsafe { (self.wl.resize)(w.native, size.0, size.1, 0, 0) };
            w.size = size;
        }
    }
    pub fn destroy_window(&self, w: Window) {
        unsafe {
            let _ = self.offscreen();
            (self.api.destroy_surface)(self.display, w.egl);
            (self.wl.destroy)(w.native);
        }
    }
    pub fn frame(&self, size: (I, I)) -> Result<Frame> {
        self.offscreen()?;
        let gl = self.gl();
        unsafe {
            let texture = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as I,
                size.0,
                size.1,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MIN_FILTER,
                glow::LINEAR as I,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MAG_FILTER,
                glow::LINEAR as I,
            );
            gl.bind_texture(glow::TEXTURE_2D, None);
            let fbo = match gl.create_framebuffer() {
                Ok(f) => f,
                Err(e) => {
                    gl.delete_texture(texture);
                    return Err(e.into());
                }
            };
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(texture),
                0,
            );
            let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            if status != glow::FRAMEBUFFER_COMPLETE {
                gl.delete_framebuffer(fbo);
                gl.delete_texture(texture);
                return Err(format!("Incomplete framebuffer 0x{status:x}").into());
            }
            Ok(Frame { fbo, texture, size })
        }
    }
    #[cfg(test)]
    pub fn sample(&self, frame: &Frame) -> Vec<u8> {
        let gl = self.gl();
        let mut pixels = vec![0u8; (frame.size.0 * frame.size.1 * 4) as usize];
        unsafe {
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(frame.fbo));
            gl.read_pixels(
                0,
                0,
                frame.size.0,
                frame.size.1,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut pixels)),
            );
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
        }
        pixels
    }
    pub fn delete_frame(&self, f: Frame) {
        unsafe {
            let gl = self.gl();
            gl.delete_framebuffer(f.fbo);
            gl.delete_texture(f.texture);
        }
    }
    pub fn draw(&self, w: &Window, frame: Option<&Frame>, fit: Fit) -> Result<()> {
        unsafe {
            self.check(
                (self.api.make_current)(self.display, w.egl, w.egl, self.context),
                "eglMakeCurrent(window)",
            )?;
            let gl = self.gl();
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.disable(glow::SCISSOR_TEST);
            if frame.is_none() || fit == Fit::Contain {
                gl.clear_color(0., 0., 0., 1.);
                gl.clear(glow::COLOR_BUFFER_BIT);
            }
            if let Some(f) = frame {
                let (s, d) = rectangles(f.size, w.size, fit);
                gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(f.fbo));
                gl.blit_framebuffer(
                    s[0],
                    s[1],
                    s[2],
                    s[3],
                    d[0],
                    d[1],
                    d[2],
                    d[3],
                    glow::COLOR_BUFFER_BIT,
                    glow::LINEAR,
                );
                gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
            }
            self.check((self.api.swap)(self.display, w.egl), "eglSwapBuffers")?;
            self.offscreen()
        }
    }
}
impl Drop for Egl {
    fn drop(&mut self) {
        unsafe {
            self.gl.take();
            (self.api.make_current)(self.display, NIL, NIL, NIL);
            if !self.context.is_null() {
                (self.api.destroy_context)(self.display, self.context);
            }
            (self.api.terminate)(self.display);
        }
    }
}
