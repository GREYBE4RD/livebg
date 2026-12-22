mod cli;
mod dynlib;
mod egl;
mod mpv;
mod wayland;

use cli::{Fit, Mode, Options};
use dynlib::Result;
use egl::{Egl, Frame, Window};
use glow::HasContext;
use mpv::Mpv;
use std::{
    collections::BTreeMap,
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    time::{Duration, Instant},
};
use wayland::State;
use wayland_client::{backend::WaylandError, Connection, Proxy, QueueHandle};
const PAUSE_DELAY: Duration = Duration::from_secs(1);

fn fd_result(fd: i32) -> io::Result<OwnedFd> {
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}
fn wake_fd() -> io::Result<OwnedFd> {
    fd_result(unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) })
}
fn signals() -> io::Result<OwnedFd> {
    unsafe {
        let mut mask = std::mem::zeroed();
        libc::sigemptyset(&mut mask);
        libc::sigaddset(&mut mask, libc::SIGINT);
        libc::sigaddset(&mut mask, libc::SIGTERM);
        let err = libc::pthread_sigmask(libc::SIG_BLOCK, &mask, std::ptr::null_mut());
        if err != 0 {
            return Err(io::Error::from_raw_os_error(err));
        }
        fd_result(libc::signalfd(
            -1,
            &mask,
            libc::SFD_NONBLOCK | libc::SFD_CLOEXEC,
        ))
    }
}
fn drain(fd: &OwnedFd) {
    let mut n = 0u64;
    // An eventfd read clears all accumulated wakeups at once.
    unsafe {
        libc::read(fd.as_raw_fd(), (&mut n as *mut u64).cast(), 8);
    }
}

#[derive(Default)]
struct PauseGate {
    stalled: Option<Instant>,
    paused: bool,
}
impl PauseGate {
    // A negative timeout means wait indefinitely. Only arm a single deadline
    // while every mapped surface awaits a compositor frame callback.
    fn observe(&mut self, ready: bool, now: Instant) -> (Option<bool>, i32) {
        if ready {
            self.stalled = None;
            let change = self.paused.then_some(false);
            self.paused = false;
            return (change, -1);
        }
        let start = *self.stalled.get_or_insert(now);
        let elapsed = now.saturating_duration_since(start);
        if elapsed >= PAUSE_DELAY {
            let change = (!self.paused).then_some(true);
            self.paused = true;
            (change, -1)
        } else {
            (
                None,
                (PAUSE_DELAY.saturating_sub(elapsed).as_millis() + 1) as i32,
            )
        }
    }
}

struct Engine {
    // Keep the EGL context alive until the player and all native windows are freed.
    mpv: Option<Mpv>,
    egl: Egl,
    windows: BTreeMap<u32, Window>,
    frame: Option<Frame>,
    generation: u64,
    max_texture: i32,
    pause_gate: PauseGate,
}
impl Engine {
    fn new(display: *mut std::ffi::c_void, wake: &OwnedFd, opt: &Options) -> Result<Self> {
        let egl = Egl::new(display)?;
        let max_texture = unsafe { egl.gl().get_parameter_i32(glow::MAX_TEXTURE_SIZE) };
        let mpv = Mpv::new(
            egl.resolver(),
            display,
            wake.as_raw_fd(),
            &opt.hwdec,
            opt.ping_pong,
        )?;
        Ok(Self {
            mpv: Some(mpv),
            egl,
            windows: BTreeMap::new(),
            frame: None,
            generation: 0,
            max_texture,
            pause_gate: PauseGate::default(),
        })
    }
    fn player(&self) -> &Mpv {
        self.mpv.as_ref().expect("player initialized")
    }
    fn sync_windows(
        &mut self,
        state: &mut State,
        opt: &Options,
        qh: &QueueHandle<State>,
    ) -> Result<()> {
        let dead: Vec<_> = self
            .windows
            .keys()
            .copied()
            .filter(|id| state.outputs.get(id).is_none_or(|o| o.removed || o.closed))
            .collect();
        for id in dead {
            if let Some(w) = self.windows.remove(&id) {
                self.egl.destroy_window(w);
            }
        }
        state.remove_closed();
        state.setup_surfaces(opt, qh);
        for (&id, o) in &mut state.outputs {
            let Some(s) = &mut o.surface else {
                continue;
            };
            let Some(size) = s.pixels(o.scale)? else {
                continue;
            };
            if let Some(w) = self.windows.get_mut(&id) {
                if w.size != size {
                    self.egl.resize(w, size);
                    s.dirty = true;
                }
            } else {
                let native: *mut std::ffi::c_void = s.wl.id().as_ptr().cast();
                if native.is_null() {
                    return Err("Wayland surface has no native pointer".into());
                }
                let w = self.egl.window(native, size)?;
                self.windows.insert(id, w);
            }
        }
        Ok(())
    }
    fn ready(&self, state: &State) -> bool {
        self.windows.keys().any(|id| {
            state
                .outputs
                .get(id)
                .and_then(|o| o.surface.as_ref())
                .is_some_and(|s| s.ready)
        })
    }
    fn auto_pause(&mut self, state: &State, enabled: bool) -> Result<i32> {
        if !enabled {
            return Ok(-1);
        }
        let (change, timeout) = self.pause_gate.observe(self.ready(state), Instant::now());
        if let Some(paused) = change {
            self.player().pause(paused)?;
        }
        Ok(timeout)
    }
    fn tick(&mut self, state: &mut State, opt: &Options, qh: &QueueHandle<State>) -> Result<i32> {
        self.sync_windows(state, opt, qh)?;
        self.egl.offscreen()?;
        self.mpv.as_mut().unwrap().events()?;
        // A delivered callback proves at least one output is responsive. Reset
        // the hidden deadline before any new draw makes it pending again.
        if self.ready(state) {
            let _ = self.auto_pause(state, opt.auto_pause)?;
        }
        // Must call update even while paused or when every surface is hidden.
        let updated = self.player().update();
        if updated {
            let source = self.player().video_size;
            if self.ready(state) {
                // dwidth/dheight may not yet have arrived during initial playback.
                let source = if source.0 > 0 && source.1 > 0 {
                    source
                } else {
                    self.windows
                        .values()
                        .next()
                        .map(|w| w.size)
                        .unwrap_or((1920, 1080))
                };
                let size = render_size(
                    source,
                    self.windows.values().map(|w| w.size),
                    opt.fit,
                    self.max_texture,
                );
                if self.frame.as_ref().map(|f| f.size) != Some(size) {
                    if let Some(f) = self.frame.take() {
                        self.egl.delete_frame(f);
                    }
                    self.frame = Some(self.egl.frame(size)?);
                }
                self.player().render(self.frame.as_ref())?;
                self.generation = self.generation.wrapping_add(1);
            } else {
                // Consume timing/update without doing a GPU render for a hidden surface.
                self.player().render(None)?;
            }
        }
        for (&id, w) in &self.windows {
            let Some(s) = state.outputs.get_mut(&id).and_then(|o| o.surface.as_mut()) else {
                continue;
            };
            if !s.ready && !s.dirty {
                continue;
            }
            if !s.dirty && s.presented == Some(self.generation) {
                continue;
            }
            s.frame_requested(qh, id);
            self.egl.draw(w, self.frame.as_ref(), opt.fit)?;
            s.dirty = false;
            s.presented = Some(self.generation);
        }
        if updated {
            self.player().swapped();
        }
        self.auto_pause(state, opt.auto_pause)
    }
}
impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.egl.offscreen();
        // Free mpv on the GL thread before destroying the context or display.
        self.mpv.take();
        if let Some(f) = self.frame.take() {
            self.egl.delete_frame(f);
        }
        for (_, w) in std::mem::take(&mut self.windows) {
            self.egl.destroy_window(w);
        }
    }
}

/// Size the single shared texture for the largest chosen output, without
/// upscaling the source. The final crop/scale is handled by the GPU blit.
fn render_size(
    src: (i32, i32),
    outputs: impl Iterator<Item = (i32, i32)>,
    fit: Fit,
    max: i32,
) -> (i32, i32) {
    let (w, h) = (src.0.max(1) as f64, src.1.max(1) as f64);
    let mut scale = 0.0f64;
    for (ow, oh) in outputs {
        let (x, y) = (ow as f64 / w, oh as f64 / h);
        scale = scale.max(if fit == Fit::Contain {
            x.min(y)
        } else {
            x.max(y)
        });
    }
    let cap = max.max(1) as f64;
    scale = scale.min(1.0).min(cap / w).min(cap / h);
    (
        ((w * scale).round() as i32).clamp(1, max.max(1)),
        ((h * scale).round() as i32).clamp(1, max.max(1)),
    )
}

fn run(opt: Options) -> Result<()> {
    let path = if opt.list {
        None
    } else {
        let path = opt
            .input
            .as_ref()
            .expect("validated input")
            .canonicalize()?;
        if !path.is_file() {
            return Err("Input must be a local regular file".into());
        }
        Some(path)
    };
    // Block termination signals before EGL or mpv can create threads.
    let signal = signals()?;
    let wake = wake_fd()?;
    let conn = Connection::connect_to_env()?;
    let mut queue = conn.new_event_queue::<State>();
    let qh = queue.handle();
    let mut state = State::default();
    let _registry = conn.display().get_registry(&qh, ());
    queue.roundtrip(&mut state)?;
    queue.roundtrip(&mut state)?; // output name/scale/done events
    if opt.list {
        for o in state.outputs.values().filter(|o| !o.removed) {
            println!(
                "{}",
                o.name.as_deref().unwrap_or("(unnamed Wayland output)")
            );
        }
        return Ok(());
    }
    state.validate(&opt)?;
    // Create the surfaces before playback; the first poll waits for configures.
    state.setup_surfaces(&opt, &qh);
    let display = conn.backend().display_ptr().cast();
    let mut engine = Engine::new(display, &wake, &opt)?;
    engine.player().load(path.as_ref().unwrap())?;

    loop {
        queue.dispatch_pending(&mut state)?;
        drain(&wake);
        let timeout = engine.tick(&mut state, &opt, &qh)?;
        // Flush pending Wayland requests. If the socket's send buffer is full,
        // also poll for writability rather than spinning or losing requests.
        let writable = match queue.flush() {
            Ok(()) => false,
            Err(WaylandError::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => true,
            Err(e) => return Err(e.into()),
        };
        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        let mut fds = [
            libc::pollfd {
                fd: guard.connection_fd().as_raw_fd(),
                events: libc::POLLIN | if writable { libc::POLLOUT } else { 0 },
                revents: 0,
            },
            libc::pollfd {
                fd: wake.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: signal.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let result = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
        if result < 0 {
            drop(guard);
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e.into());
        }
        if fds[2].revents & libc::POLLIN != 0 {
            drop(guard);
            break;
        }
        if fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            drop(guard);
            return Err("Wayland connection closed".into());
        }
        if fds[0].revents & libc::POLLIN != 0 {
            match guard.read() {
                Ok(_) => {}
                Err(WaylandError::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e.into()),
            }
        } else {
            drop(guard);
        }
    }
    drop(engine);
    for o in state.outputs.values_mut() {
        if let Some(s) = o.surface.take() {
            s.destroy();
        }
    }
    let _ = conn.flush();
    Ok(())
}

fn main() {
    let mode = match Options::parse(std::env::args_os().skip(1)) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("livebg: {e}\nUse --help for usage.");
            std::process::exit(2);
        }
    };
    match mode {
        Mode::Help => print!("{}", cli::HELP),
        Mode::Version => println!("livebg {}", env!("CARGO_PKG_VERSION")),
        Mode::Run(opt) => {
            if let Err(e) = run(opt) {
                eprintln!("livebg: {e}");
                std::process::exit(1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hidden_pause_and_resume() {
        let mut g = PauseGate::default();
        let t = Instant::now();
        assert_eq!(g.observe(false, t), (None, 1001));
        assert_eq!(
            g.observe(false, t + Duration::from_millis(500)),
            (None, 501)
        );
        assert_eq!(
            g.observe(false, t + Duration::from_secs(1)),
            (Some(true), -1)
        );
        assert_eq!(g.observe(false, t + Duration::from_secs(3)), (None, -1));
        assert_eq!(
            g.observe(true, t + Duration::from_secs(4)),
            (Some(false), -1)
        );
    }
    #[test]
    fn responsive_callback_resets_pause_deadline() {
        let mut g = PauseGate::default();
        let t = Instant::now();
        g.observe(false, t);
        assert_eq!(g.observe(true, t + Duration::from_millis(900)), (None, -1));
        assert_eq!(
            g.observe(false, t + Duration::from_millis(900)),
            (None, 1001)
        );
        assert_eq!(
            g.observe(false, t + Duration::from_millis(1100)),
            (None, 801)
        );
    }
    #[test]
    fn downscale() {
        assert_eq!(
            render_size((3840, 2160), [(1920, 1080)].into_iter(), Fit::Cover, 16384),
            (1920, 1080)
        );
    }
    #[test]
    fn shared_largest() {
        assert_eq!(
            render_size(
                (3840, 2160),
                [(1920, 1080), (2560, 1440)].into_iter(),
                Fit::Cover,
                16384
            ),
            (2560, 1440)
        );
    }
    #[test]
    fn no_upscale() {
        assert_eq!(
            render_size((640, 480), [(1920, 1080)].into_iter(), Fit::Cover, 16384),
            (640, 480)
        );
    }
    #[test]
    fn limit() {
        assert_eq!(
            render_size((8000, 4000), [(8000, 4000)].into_iter(), Fit::Stretch, 4096),
            (4096, 2048)
        );
    }
}

#[cfg(test)]
mod playback_test {
    use super::*;
    #[test]
    #[ignore = "requires libmpv, Mesa software EGL and LIVEBG_TEST_VIDEO (a 1-3 second animated clip)"]
    fn software_egl_playback_and_loop() {
        let path =
            std::path::PathBuf::from(std::env::var_os("LIVEBG_TEST_VIDEO").expect("test video"));
        let wake = wake_fd().unwrap();
        let egl = Egl::headless().unwrap();
        let mut player = Mpv::new(
            egl.resolver(),
            std::ptr::null_mut(),
            wake.as_raw_fd(),
            "no",
            false,
        )
        .unwrap();
        let frame = egl.frame((160, 90)).unwrap();
        player.load(&path).unwrap();
        let end = Instant::now() + Duration::from_secs(7);
        let mut samples = Vec::new();
        while Instant::now() < end {
            drain(&wake);
            player.events().unwrap();
            if player.update() {
                player.render(Some(&frame)).unwrap();
                player.swapped();
                let pixels = egl.sample(&frame);
                if pixels
                    .chunks_exact(4)
                    .any(|p| p[0] > 20 || p[1] > 20 || p[2] > 20)
                {
                    samples.push((Instant::now(), pixels));
                }
            }
            let mut pfd = libc::pollfd {
                fd: wake.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            unsafe {
                libc::poll(&mut pfd, 1, 100);
            }
        }
        assert!(
            samples.len() > 30,
            "not enough rendered frames: {}",
            samples.len()
        );
        assert!(samples.first().unwrap().0.elapsed() > Duration::from_secs(4));
        assert!(
            samples.last().unwrap().0.elapsed() < Duration::from_millis(500),
            "playback did not continue past first loop"
        );
        assert!(
            samples.windows(2).any(|pair| pair[0].1 != pair[1].1),
            "video frames did not change"
        );
        drop(player);
        egl.delete_frame(frame);
    }
}

#[cfg(test)]
mod ping_pong_test {
    use super::*;

    #[test]
    #[ignore = "requires libmpv and Mesa software EGL"]
    fn software_egl_ping_pong_orientation() {
        // A two-second H.264 fixture: red top, blue bottom, centre intensity
        // increases each frame. Verify actual rendered pixels, not only events.
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ping-pong.mp4");
        let wake = wake_fd().unwrap();
        let egl = Egl::headless().unwrap();
        let mut player = Mpv::new(
            egl.resolver(),
            std::ptr::null_mut(),
            wake.as_raw_fd(),
            "no",
            true,
        )
        .unwrap();
        let frame = egl.frame((160, 90)).unwrap();
        player.load(&path).unwrap();
        let start = Instant::now();
        let end = start + Duration::from_secs(6);
        let mut samples = Vec::new();
        while Instant::now() < end {
            drain(&wake);
            player.events().unwrap();
            if player.update() {
                player.render(Some(&frame)).unwrap();
                player.swapped();
                let pixels = egl.sample(&frame);
                let pixel = |x: usize, y: usize| &pixels[(y * 160 + x) * 4..(y * 160 + x) * 4 + 4];
                let bottom = pixel(80, 10);
                let top = pixel(80, 80);
                if top[0].max(top[2]) > 80 && bottom[0].max(bottom[2]) > 80 {
                    // OpenGL readback starts at the bottom of the framebuffer.
                    assert!(
                        top[0] > 150 && top[2] < 70 && bottom[2] > 150 && bottom[0] < 70,
                        "inverted framebuffer: top={top:?}, bottom={bottom:?}"
                    );
                    samples.push((start.elapsed(), pixel(80, 45)[1] as i16));
                }
            }
            let mut pfd = libc::pollfd {
                fd: wake.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            unsafe {
                libc::poll(&mut pfd, 1, 100);
            }
        }
        // Need sustained actual forward, reverse, then forward frame sequences.
        // A normal looping clip may jump from high to low brightness, but
        // cannot produce a sustained descending run of distinct frames.
        let mut stage = 0;
        let mut run = 0;
        for pair in samples.windows(2) {
            let delta = pair[1].1 - pair[0].1;
            if delta == 0 {
                continue;
            }
            let sign = if stage == 1 { -1 } else { 1 };
            if delta * sign >= 2 && delta.abs() < 30 {
                run += 1;
                if run >= 8 {
                    stage += 1;
                    run = 0;
                    if stage == 3 {
                        break;
                    }
                }
            } else {
                run = 0;
            }
        }
        eprintln!(
            "Ping-pong samples: {}, detected stages: {}",
            samples.len(),
            stage
        );
        assert_eq!(
            stage, 3,
            "Did not observe forward/reverse/forward frames: {samples:?}"
        );
        drop(player);
        egl.delete_frame(frame);
    }
}
