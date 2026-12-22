# Changelog

## v1.1.0

- Corrected vertical video orientation.
- Added optional `--ping-pong` forward/reverse looping.
- Added tests for loop direction and video orientation using actual rendered pixels.
- Initial public repository setup with automated builds and SHA-256 release checksums.

## v1.0.0

- Initial Rust wallpaper engine for Wayland layer-shell compositors.
- One libmpv decoder shared across monitors.
- GPU framebuffer rendering and per-output scaling.
- Hardware decoding, automatic looping and visibility-based pausing.
- Output hotplug, resize handling and clean shutdown.
