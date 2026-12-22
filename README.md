# livebg

Minimal animated wallpaper engine for Sway and other Wayland compositors with wlr-layer-shell support, written in Rust.

## Features

- One libmpv player and decoder shared across all selected monitors.
- Hardware-accelerated video decoding, with software decoding as a fallback.
- One shared GPU framebuffer, with independent scaling and cropping for each output.
- Automatic looping and optional ping-pong playback.
- Event-driven rendering with no periodic polling.
- Automatic pause when all compositor frame callbacks stop.
- Output hotplug and resize handling.
- No GUI toolkit, audio playback, configuration daemon or separate video player process.

## Installation

### Arch Linux

Install runtime dependencies:

```bash
sudo pacman -S --needed mpv wayland mesa
```

### Prebuilt binary

Download the Linux x86-64 archive from [Releases](https://github.com/GREYBE4RD/livebg/releases) when available, extract it and install the executable:

```bash
install -Dm755 livebg ~/.local/bin/livebg
```

Each release includes a SHA-256 checksum. Verify it in the directory containing the archive before extracting:

```bash
sha256sum -c livebg-linux-x86_64-v1.1.0.tar.gz.sha256
```

Use the checksum file matching your downloaded version.

### Build from source

Requires Rust 1.86 or later, Cargo and a C compiler/linker (e.g. Arch's `base-devel`). libmpv, EGL and wayland-egl are loaded at runtime. No mpv or EGL development headers are required.

```bash
git clone https://github.com/GREYBE4RD/livebg.git && cd livebg && cargo build --release --locked && install -Dm755 target/release/livebg ~/.local/bin/livebg
```

## Usage

Loop a video on all outputs:

```bash
livebg -i ~/Pictures/wallpaper.mp4
```

List output names and select specific monitors:

```bash
livebg --list-outputs
```

```bash
livebg -i ~/Pictures/wallpaper.mp4 -o DP-1 -o HDMI-A-1
```

Alternate between forward and reverse playback:

```bash
livebg -i ~/Pictures/wallpaper.mp4 --ping-pong
```

Normal forward looping is the default. Ping-pong uses libmpv's native reverse playback, which is experimental and may use more resources or stutter with some codecs.

| Option | Description |
| --- | --- |
| `-i FILE` | Local video file |
| `-o OUTPUT` | Select an output by name; repeat for multiple outputs |
| `--fit cover\|contain\|stretch` | Fill and crop (default), fit with black bars, or stretch |
| `--hwdec MODE` | mpv hardware decoding mode (default: `auto-safe`); use `no` for software decoding |
| `--ping-pong` | Alternate forward and reverse playback |
| `--no-auto-pause` | Disable visibility-based playback pausing |
| `--list-outputs` | List Wayland outputs |
| `--help` | Show help |
| `--version` | Show version |

Stop with Ctrl+C, or stop a background instance:

```bash
pkill -TERM -x livebg
```

## Start with Sway

Test from a terminal first. Remove or comment out Sway `output ... bg ...` commands that launch swaybg on the same monitors, so the background surfaces do not overlap.

Add to your Sway configuration:

```text
exec ~/.local/bin/livebg -i ~/Pictures/wallpaper.mp4
```

Use `exec` rather than `exec_always` to avoid duplicate instances on configuration reload. Adjust the path and options as required.

## Resource usage and limitations

livebg decodes a single video and renders it into a shared OpenGL ES 3 framebuffer. Each output receives a GPU blit when its Wayland frame callback permits another frame. Different videos on different monitors are not supported.

If all selected outputs stop receiving frame callbacks, playback pauses after one second and resumes when a callback returns. This is a compositor-dependent visibility heuristic, not a direct monitor power-state query. If playback fails to resume after a fullscreen or monitor power change, try `--no-auto-pause`.

Actual CPU, GPU and memory use depends on the video, decoder, output resolution and compositor. To compare against mpvpaper, use the same video and hardware decoding mode on one and two outputs. Measure CPU and memory while livebg runs:

```bash
ps -C livebg -o pid,%cpu,rss,etime,args
```

A formal hardware performance comparison has not yet been completed.

## Tests

Run the standard tests:

```bash
cargo test --locked
```

Run the optional real libmpv / software EGL integration tests (requires libmpv and Mesa; the fixture is included):

```bash
LIBGL_ALWAYS_SOFTWARE=1 LIVEBG_TEST_VIDEO="$PWD/tests/fixtures/ping-pong.mp4" cargo test --locked software_egl_ -- --ignored --test-threads=1
```

The tests cover command parsing, crop/scale, shared framebuffer sizing, pause/resume transitions, loop direction, real video rendering, vertical orientation and forward/reverse playback. Physical monitor hotplug, hardware reverse decoding and compositor-specific pause behaviour still require further testing.

## Changelog

See [CHANGELOG.md](CHANGELOG.md) for the release history.

## Licence

[GNU General Public License v3.0](LICENSE).

## API references

- [libmpv render API](https://github.com/mpv-player/mpv/blob/master/include/mpv/render.h)
- [libmpv OpenGL API](https://github.com/mpv-player/mpv/blob/master/include/mpv/render_gl.h)
- [Wayland client API](https://docs.rs/wayland-client/latest/wayland_client/)
- [wlr-layer-shell protocol](https://docs.rs/wayland-protocols-wlr/latest/wayland_protocols_wlr/layer_shell/v1/client/)
