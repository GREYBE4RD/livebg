use crate::{
    dynlib::{self, Result},
    egl::{Frame, GetProc},
};
use libloading::Library;
use std::{
    ffi::{c_char, c_int, c_void, CStr, CString},
    os::unix::ffi::OsStrExt,
    path::Path,
    ptr,
};
type P = *mut c_void;
type I = c_int;
type Callback = Option<unsafe extern "C" fn(P)>;
#[repr(C)]
struct Param {
    kind: I,
    data: P,
}
fn param<T>(kind: I, data: &mut T) -> Param {
    Param {
        kind,
        data: (data as *mut T).cast(),
    }
}
fn end() -> Param {
    Param {
        kind: 0,
        data: ptr::null_mut(),
    }
}
#[repr(C)]
struct Init {
    resolver: unsafe extern "C" fn(P, *const c_char) -> P,
    context: P,
}
#[repr(C)]
struct Fbo {
    id: I,
    w: I,
    h: I,
    format: I,
}
#[repr(C)]
struct Event {
    id: I,
    error: I,
    user: u64,
    data: P,
}
#[repr(C)]
struct Property {
    name: *const c_char,
    format: I,
    data: P,
}
#[repr(C)]
struct EndFile {
    reason: I,
    error: I,
}
#[repr(C)]
struct Log {
    prefix: *const c_char,
    level: *const c_char,
    text: *const c_char,
    log_level: I,
}

macro_rules! api {
    ($($field:ident:$ty:ty=$name:literal),* $(,)?) => {
        struct Api{_lib:Library,$($field:$ty,)*}
        impl Api{unsafe fn load(lib:Library)->Result<Self>{Ok(Self{$($field:dynlib::sym(&lib,concat!($name,"\0").as_bytes())?,)*_lib:lib})}}
    }
}
api!(
    create:unsafe extern "C" fn()->P="mpv_create",
    initialize:unsafe extern "C" fn(P)->I="mpv_initialize",
    set_option:unsafe extern "C" fn(P,*const c_char,*const c_char)->I="mpv_set_option_string",
    error_string:unsafe extern "C" fn(I)->*const c_char="mpv_error_string",
    destroy:unsafe extern "C" fn(P)="mpv_terminate_destroy",
    wakeup:unsafe extern "C" fn(P,Callback,P)="mpv_set_wakeup_callback",
    wait:unsafe extern "C" fn(P,f64)->*const Event="mpv_wait_event",
    command:unsafe extern "C" fn(P,u64,*const *const c_char)->I="mpv_command_async",
    set_property:unsafe extern "C" fn(P,u64,*const c_char,I,P)->I="mpv_set_property_async",
    observe:unsafe extern "C" fn(P,u64,*const c_char,I)->I="mpv_observe_property",
    log:unsafe extern "C" fn(P,*const c_char)->I="mpv_request_log_messages",
    render_create:unsafe extern "C" fn(*mut P,P,*mut Param)->I="mpv_render_context_create",
    render_free:unsafe extern "C" fn(P)="mpv_render_context_free",
    render_callback:unsafe extern "C" fn(P,Callback,P)="mpv_render_context_set_update_callback",
    update:unsafe extern "C" fn(P)->u64="mpv_render_context_update",
    render:unsafe extern "C" fn(P,*mut Param)->I="mpv_render_context_render",
    report_swap:unsafe extern "C" fn(P)="mpv_render_context_report_swap",
);
unsafe extern "C" fn wake(data: P) {
    // eventfd is nonblocking. Its saturation is harmless: a wake is pending.
    let one: u64 = 1;
    libc::write(data as isize as I, (&one as *const u64).cast(), 8);
}
unsafe extern "C" fn resolve(data: P, name: *const c_char) -> P {
    // data points to the stable boxed EGL resolver for the context lifetime.
    (*(data as *const GetProc))(name)
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Direction {
    Forward,
    Backward,
}
impl Direction {
    fn reverse(self) -> Self {
        match self {
            Self::Forward => Self::Backward,
            Self::Backward => Self::Forward,
        }
    }
    fn property(self) -> &'static CStr {
        match self {
            Self::Forward => c"forward",
            Self::Backward => c"backward",
        }
    }
}
#[derive(Debug)]
struct PingPong {
    direction: Direction,
    eof_latched: bool,
}
impl PingPong {
    fn new() -> Self {
        Self {
            direction: Direction::Forward,
            eof_latched: false,
        }
    }
    fn on_eof(&mut self, eof: bool) -> Option<Direction> {
        if !eof {
            self.eof_latched = false;
            return None;
        }
        if self.eof_latched {
            return None;
        }
        self.eof_latched = true;
        self.direction = self.direction.reverse();
        Some(self.direction)
    }
}

pub struct Mpv {
    api: Api,
    handle: P,
    render: P,
    _resolver: Box<GetProc>,
    pub video_size: (I, I),
    ping_pong: Option<PingPong>,
}
impl Mpv {
    pub fn new(
        resolver: GetProc,
        display: P,
        event_fd: I,
        hwdec: &str,
        ping_pong: bool,
    ) -> Result<Self> {
        unsafe {
            let api = Api::load(dynlib::open(&["libmpv.so.2", "libmpv.so"])?)?;
            let handle = (api.create)();
            if handle.is_null() {
                return Err("mpv_create failed".into());
            }
            let mut m = Self {
                api,
                handle,
                render: ptr::null_mut(),
                _resolver: Box::new(resolver),
                video_size: (0, 0),
                ping_pong: ping_pong.then(PingPong::new),
            };
            for (key, value) in [
                ("config", "no"),
                ("load-scripts", "no"),
                ("osc", "no"),
                ("ytdl", "no"),
                ("terminal", "no"),
                ("input-default-bindings", "no"),
                ("vo", "libmpv"),
                ("aid", "no"),
                ("sid", "no"),
                ("audio-display", "no"),
                ("loop-file", if ping_pong { "no" } else { "inf" }),
                ("hwdec", hwdec),
                ("scale", "bilinear"),
                ("dscale", "bilinear"),
                ("correct-downscaling", "no"),
                ("cscale", "bilinear"),
                ("video-timing-offset", "0"),
            ] {
                let k = CString::new(key)?;
                let v = CString::new(value)?;
                m.check((m.api.set_option)(handle, k.as_ptr(), v.as_ptr()), key)?;
            }
            if ping_pong {
                // Keep the current file loaded at either endpoint. Do not
                // pause the core on EOF, so visibility-based pause is independent.
                for (key, value) in [(c"keep-open", c"yes"), (c"keep-open-pause", c"no")] {
                    m.check(
                        (m.api.set_option)(handle, key.as_ptr(), value.as_ptr()),
                        "ping-pong setup",
                    )?;
                }
            }
            m.check((m.api.initialize)(handle), "mpv_initialize")?;
            // Start observing before playback; no synchronous core calls during rendering.
            m.check(
                (m.api.observe)(handle, 1, c"dwidth".as_ptr(), 4),
                "observe dwidth",
            )?;
            m.check(
                (m.api.observe)(handle, 2, c"dheight".as_ptr(), 4),
                "observe dheight",
            )?;
            m.check(
                (m.api.observe)(handle, 3, c"hwdec-current".as_ptr(), 1),
                "observe hwdec",
            )?;
            if ping_pong {
                m.check(
                    (m.api.observe)(handle, 4, c"eof-reached".as_ptr(), 3),
                    "observe eof-reached",
                )?;
            }
            m.check((m.api.log)(handle, c"warn".as_ptr()), "request logs")?;
            let fd = event_fd as isize as P;
            (m.api.wakeup)(handle, Some(wake), fd);
            let mut init = Init {
                resolver: resolve,
                context: (&*m._resolver as *const GetProc).cast_mut().cast(),
            };
            let mut advanced = 1;
            let mut params = [
                Param {
                    kind: 1,
                    data: c"opengl".as_ptr().cast_mut().cast(),
                },
                param(2, &mut init),
                param(10, &mut advanced),
                Param {
                    kind: if display.is_null() { 0 } else { 9 },
                    data: display,
                },
                end(),
            ];
            let code = (m.api.render_create)(&mut m.render, handle, params.as_mut_ptr());
            m.check(code, "mpv_render_context_create")?;
            (m.api.render_callback)(m.render, Some(wake), fd);
            Ok(m)
        }
    }
    pub fn load(&self, path: &Path) -> Result<()> {
        let path = CString::new(path.as_os_str().as_bytes())?;
        let args = [
            c"loadfile".as_ptr(),
            path.as_ptr(),
            c"replace".as_ptr(),
            ptr::null(),
        ];
        self.check(
            unsafe { (self.api.command)(self.handle, 10, args.as_ptr()) },
            "loadfile",
        )
    }
    fn check(&self, code: I, operation: &str) -> Result<()> {
        if code >= 0 {
            Ok(())
        } else {
            Err(format!("{operation}: {}", self.error(code)).into())
        }
    }
    fn error(&self, code: I) -> String {
        unsafe {
            CStr::from_ptr((self.api.error_string)(code))
                .to_string_lossy()
                .into_owned()
        }
    }
    pub fn pause(&self, pause: bool) -> Result<()> {
        let mut value = I::from(pause);
        self.check(
            unsafe {
                (self.api.set_property)(
                    self.handle,
                    11,
                    c"pause".as_ptr(),
                    3,
                    (&mut value as *mut I).cast(),
                )
            },
            "pause",
        )
    }
    fn set_direction(&self, direction: Direction) -> Result<()> {
        // MPV_FORMAT_STRING takes a pointer to the string pointer. The
        // asynchronous API copies the value before returning.
        let mut value = direction.property().as_ptr();
        self.check(
            unsafe {
                (self.api.set_property)(
                    self.handle,
                    12,
                    c"play-direction".as_ptr(),
                    1,
                    (&mut value as *mut *const c_char).cast(),
                )
            },
            "play-direction",
        )
    }
    pub fn events(&mut self) -> Result<()> {
        unsafe {
            loop {
                let e = &*(self.api.wait)(self.handle, 0.0);
                match e.id {
                    0 => break,
                    1 => return Err("mpv stopped".into()),
                    2 if !e.data.is_null() => {
                        let l = &*(e.data as *const Log);
                        eprint!("mpv: {}", CStr::from_ptr(l.text).to_string_lossy());
                    }
                    4 | 5 if e.error < 0 => {
                        return Err(format!(
                            "mpv async request {}: {}",
                            e.user,
                            self.error(e.error)
                        )
                        .into())
                    }
                    7 if !e.data.is_null() => {
                        let end = &*(e.data as *const EndFile);
                        if end.reason == 4 {
                            return Err(
                                format!("Playback failed: {}", self.error(end.error)).into()
                            );
                        }
                        // Normally EOF is handled by libmpv's infinite loop.
                        // Ping-pong keeps the file open, so unloading at EOF
                        // is unexpected and should not silently freeze.
                        if end.reason == 0 && self.ping_pong.is_some() {
                            return Err(
                                "Ping-pong could not keep the file open; try normal looping".into(),
                            );
                        }
                    }
                    22 if !e.data.is_null() => {
                        let p = &*(e.data as *const Property);
                        match (e.user, p.format) {
                            (1 | 2, 4) if !p.data.is_null() => {
                                let v = (*(p.data as *const i64)).clamp(0, i32::MAX as i64) as I;
                                if e.user == 1 {
                                    self.video_size.0 = v;
                                } else {
                                    self.video_size.1 = v;
                                }
                            }
                            (3, 1) if !p.data.is_null() => {
                                let s = *(p.data as *const *const c_char);
                                if !s.is_null() {
                                    eprintln!(
                                        "Hardware decoding: {}",
                                        CStr::from_ptr(s).to_string_lossy()
                                    );
                                }
                            }
                            (4, 3) if !p.data.is_null() => {
                                let eof = *(p.data as *const I) != 0;
                                if let Some(direction) =
                                    self.ping_pong.as_mut().and_then(|p| p.on_eof(eof))
                                {
                                    self.set_direction(direction)?;
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }
    pub fn update(&self) -> bool {
        unsafe { (self.api.update)(self.render) & 1 != 0 }
    }
    pub fn render(&self, frame: Option<&Frame>) -> Result<()> {
        unsafe {
            let mut skip = I::from(frame.is_none());
            let mut fbo = frame
                .map(|f| Fbo {
                    id: f.id(),
                    w: f.size.0,
                    h: f.size.1,
                    format: glow::RGBA8 as I,
                })
                .unwrap_or(Fbo {
                    id: 0,
                    w: 1,
                    h: 1,
                    format: 0,
                });
            // The shared FBO is presented with GL blits. Apply the vertical
            // correction once here, before the same frame reaches each output.
            let mut flip_y = 1;
            let mut params = [
                param(3, &mut fbo),
                param(4, &mut flip_y),
                param(13, &mut skip),
                end(),
            ];
            let code = (self.api.render)(self.render, params.as_mut_ptr());
            self.check(code, "mpv_render_context_render")
        }
    }
    pub fn swapped(&self) {
        unsafe { (self.api.report_swap)(self.render) }
    }
}
impl Drop for Mpv {
    fn drop(&mut self) {
        unsafe {
            if !self.render.is_null() {
                (self.api.render_callback)(self.render, None, ptr::null_mut());
                (self.api.render_free)(self.render);
            }
            (self.api.wakeup)(self.handle, None, ptr::null_mut());
            (self.api.destroy)(self.handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ping_pong_alternates_only_on_eof_edge() {
        let mut p = PingPong::new();
        assert_eq!(p.on_eof(false), None);
        assert_eq!(p.on_eof(true), Some(Direction::Backward));
        assert_eq!(p.on_eof(true), None);
        assert_eq!(p.on_eof(false), None);
        assert_eq!(p.on_eof(true), Some(Direction::Forward));
        assert_eq!(p.on_eof(false), None);
        assert_eq!(p.on_eof(true), Some(Direction::Backward));
    }
}
