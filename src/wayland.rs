use crate::{cli::Options, dynlib::Result};
use std::collections::BTreeMap;
use wayland_client::{
    delegate_noop,
    protocol::{wl_callback, wl_compositor, wl_output, wl_region, wl_registry, wl_surface},
    Connection, Dispatch, Proxy, QueueHandle,
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::{self, Layer, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{self, Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1},
};

pub struct Surface {
    pub wl: wl_surface::WlSurface,
    layer: ZwlrLayerSurfaceV1,
    pub size: Option<(i32, i32)>,
    pub ready: bool,
    pub dirty: bool,
    pub presented: Option<u64>,
}
impl Surface {
    pub fn pixels(&self, scale: i32) -> Result<Option<(i32, i32)>> {
        self.size
            .map(|(w, h)| {
                let w = w.checked_mul(scale).ok_or("Output width overflow")?;
                let h = h.checked_mul(scale).ok_or("Output height overflow")?;
                if w <= 0 || h <= 0 {
                    return Err("Invalid output size".into());
                }
                Ok((w, h))
            })
            .transpose()
    }
    pub fn frame_requested(&mut self, qh: &QueueHandle<State>, id: u32) {
        if self.ready {
            self.wl.frame(qh, id);
            self.ready = false;
        }
    }
    pub fn destroy(self) {
        self.layer.destroy();
        self.wl.destroy();
    }
}
pub struct Output {
    pub proxy: wl_output::WlOutput,
    pub name: Option<String>,
    pub scale: i32,
    pub known: bool,
    pub removed: bool,
    pub closed: bool,
    pub surface: Option<Surface>,
}
#[derive(Default)]
pub struct State {
    pub compositor: Option<wl_compositor::WlCompositor>,
    pub shell: Option<ZwlrLayerShellV1>,
    pub outputs: BTreeMap<u32, Output>,
}
impl State {
    pub fn validate(&self, opt: &Options) -> Result<()> {
        if self.compositor.is_none() {
            return Err("Wayland compositor has no wl_compositor".into());
        }
        if self.shell.is_none() {
            return Err("Compositor does not support wlr-layer-shell (Sway does)".into());
        }
        for name in &opt.outputs {
            if !self
                .outputs
                .values()
                .any(|o| o.name.as_ref() == Some(name) && !o.removed)
            {
                return Err(format!("Output {name} not found. Use --list-outputs.").into());
            }
        }
        Ok(())
    }
    pub fn setup_surfaces(&mut self, opt: &Options, qh: &QueueHandle<Self>) {
        let (Some(comp), Some(shell)) = (&self.compositor, &self.shell) else {
            return;
        };
        for (&id, o) in &mut self.outputs {
            if o.removed || o.closed || !o.known || o.surface.is_some() {
                continue;
            }
            if !opt.outputs.is_empty() && !o.name.as_ref().is_some_and(|n| opt.outputs.contains(n))
            {
                continue;
            }
            let wl = comp.create_surface(qh, id);
            let layer = shell.get_layer_surface(
                &wl,
                Some(&o.proxy),
                Layer::Background,
                "livebg".into(),
                qh,
                id,
            );
            layer.set_anchor(Anchor::Top | Anchor::Bottom | Anchor::Left | Anchor::Right);
            layer.set_size(0, 0);
            layer.set_exclusive_zone(-1);
            layer.set_keyboard_interactivity(KeyboardInteractivity::None);
            let region = comp.create_region(qh, ());
            wl.set_input_region(Some(&region));
            region.destroy();
            if wl.version() >= 3 {
                wl.set_buffer_scale(o.scale);
            }
            wl.commit(); // Initial empty commit, before EGL attaches any buffer.
            o.surface = Some(Surface {
                wl,
                layer,
                size: None,
                ready: true,
                dirty: true,
                presented: None,
            });
            eprintln!("Output: {}", o.name.as_deref().unwrap_or("(unnamed)"));
        }
    }
    // The caller must destroy EGL windows before calling this.
    pub fn remove_closed(&mut self) {
        for o in self.outputs.values_mut() {
            if o.removed || o.closed {
                if let Some(s) = o.surface.take() {
                    s.destroy();
                }
            }
        }
        self.outputs.retain(|_, o| {
            if o.removed {
                if o.proxy.version() >= 3 {
                    o.proxy.release();
                }
                false
            } else {
                true
            }
        });
    }
}
impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        s: &mut Self,
        reg: &wl_registry::WlRegistry,
        e: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match e {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match interface.as_str() {
                "wl_compositor" if s.compositor.is_none() => {
                    s.compositor = Some(reg.bind(name, version.min(4), qh, ()))
                }
                "zwlr_layer_shell_v1" if s.shell.is_none() => {
                    s.shell = Some(reg.bind(name, version.min(4), qh, ()))
                }
                "wl_output" => {
                    let proxy =
                        reg.bind::<wl_output::WlOutput, _, _>(name, version.min(4), qh, name);
                    s.outputs.insert(
                        name,
                        Output {
                            proxy,
                            name: None,
                            scale: 1,
                            known: version < 2,
                            removed: false,
                            closed: false,
                            surface: None,
                        },
                    );
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                if let Some(o) = s.outputs.get_mut(&name) {
                    o.removed = true;
                }
            }
            _ => {}
        }
    }
}
impl Dispatch<wl_output::WlOutput, u32> for State {
    fn event(
        s: &mut Self,
        _: &wl_output::WlOutput,
        e: wl_output::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(o) = s.outputs.get_mut(id) else {
            return;
        };
        match e {
            wl_output::Event::Name { name } => o.name = Some(name),
            wl_output::Event::Done => o.known = true,
            wl_output::Event::Scale { factor } => {
                let scale = factor.max(1);
                if o.scale != scale {
                    o.scale = scale;
                    if let Some(s) = &mut o.surface {
                        if s.wl.version() >= 3 {
                            s.wl.set_buffer_scale(scale);
                        }
                        s.dirty = true;
                    }
                }
            }
            _ => {}
        }
    }
}
impl Dispatch<ZwlrLayerSurfaceV1, u32> for State {
    fn event(
        s: &mut Self,
        layer: &ZwlrLayerSurfaceV1,
        e: zwlr_layer_surface_v1::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(o) = s.outputs.get_mut(id) else {
            return;
        };
        match e {
            zwlr_layer_surface_v1::Event::Configure {
                serial,
                width,
                height,
            } => {
                layer.ack_configure(serial);
                if let Some(s) = &mut o.surface {
                    if width > 0
                        && height > 0
                        && width <= i32::MAX as u32
                        && height <= i32::MAX as u32
                    {
                        let size = (width as i32, height as i32);
                        if s.size != Some(size) {
                            s.size = Some(size);
                            s.dirty = true;
                        }
                    }
                }
            }
            zwlr_layer_surface_v1::Event::Closed => o.closed = true,
            _ => {}
        }
    }
}
impl Dispatch<wl_callback::WlCallback, u32> for State {
    fn event(
        s: &mut Self,
        _: &wl_callback::WlCallback,
        e: wl_callback::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = e {
            if let Some(sf) = s.outputs.get_mut(id).and_then(|o| o.surface.as_mut()) {
                sf.ready = true;
            }
        }
    }
}
delegate_noop!(State: ignore wl_compositor::WlCompositor);
impl Dispatch<wl_surface::WlSurface, u32> for State {
    fn event(
        _: &mut Self,
        _: &wl_surface::WlSurface,
        _: wl_surface::Event,
        _: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
delegate_noop!(State: ignore wl_region::WlRegion);
delegate_noop!(State: ignore zwlr_layer_shell_v1::ZwlrLayerShellV1);
