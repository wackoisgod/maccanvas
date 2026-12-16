# GPUI D3D11 renderer for MacCanvas

This is [gpui_renderer_d3d11 0.3.0](https://crates.io/crates/gpui_renderer_d3d11/0.3.0)
from the GPUI project, under the included Apache-2.0 license. Cargo patches
only this crate. Keep the three GPUI versions in the application manifest in
sync when updating it.

MacCanvas adds `src/video.rs`, exports `paint_video` from
`src/gpui_renderer_d3d11.rs`, and extends `src/directx_atlas.rs` to resolve
one video texture per window. The shader code is unchanged.

A scoped image key keeps GPUI's normal paint order, clipping, and scaling.
The decoder and renderer have separate devices. A DXGI keyed mutex protects
a GPU copy into a shader resource owned by the renderer. The cache holds at
most eight imported surfaces, resets on size or device changes, and skips
copies when only the UI or cursor needs repainting. The GPU test in
`src/view/tests.rs` exercises the application path.
