//! MacCanvas extension to GPUI 0.3.0. Use GPUI's normal sprite ordering,
//! clipping and opacity with a D3D11 video texture instead of a pixel upload.
use std::{cell::RefCell, sync::Arc};

use anyhow::{Context, Result, ensure};
use gpui::{
    AtlasKey, AtlasTextureId, AtlasTextureKind, AtlasTile, Bounds, Corners, DevicePixels, ImageId,
    Pixels, RenderImage, TileId, Window, point, size,
};
use windows::{
    Win32::Graphics::{
        Direct3D11::{
            D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, ID3D11Device, ID3D11DeviceContext,
            ID3D11ShaderResourceView, ID3D11Texture2D,
        },
        Dxgi::{Common::DXGI_FORMAT_R8G8B8A8_UNORM, IDXGIKeyedMutex, IDXGIResource},
    },
    core::Interface,
};

pub(super) const VIDEO_ID: AtlasTextureId = AtlasTextureId {
    index: u32::MAX,
    kind: AtlasTextureKind::Polychrome,
};

// Window::paint_image calls its atlas synchronously. Restrict interception to
// the supplied image id and this paint call, even if painting unwinds.
thread_local! {
    static SOURCE: RefCell<Option<(ImageId, u64, ID3D11Texture2D)>> = const { RefCell::new(None) };
}

pub fn paint_video(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    corners: Corners<Pixels>,
    token: Arc<RenderImage>,
    serial: u64,
    texture: ID3D11Texture2D,
) -> Result<()> {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            SOURCE.take();
        }
    }
    SOURCE.set(Some((token.id, serial, texture)));
    let _reset = Reset;
    window.paint_image(bounds, bounds, corners, token, 0, false)
}

pub(super) fn painting_texture(key: &AtlasKey) -> Option<(u64, ID3D11Texture2D)> {
    let AtlasKey::Image(params) = key else {
        return None;
    };
    SOURCE.with_borrow(|slot| {
        let (id, serial, texture) = slot.as_ref()?;
        (*id == params.image_id).then(|| (*serial, texture.clone()))
    })
}

struct SharedTexture {
    source: ID3D11Texture2D,
    opened: ID3D11Texture2D,
    mutex: IDXGIKeyedMutex,
}

#[derive(Default)]
pub(super) struct VideoTexture {
    imports: Vec<SharedTexture>,
    output: Option<ID3D11Texture2D>,
    pub(super) view: Option<ID3D11ShaderResourceView>,
    dimensions: (u32, u32),
    last: Option<(u64, AtlasTile)>,
}

impl VideoTexture {
    pub(super) fn update(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        source: &ID3D11Texture2D,
        serial: u64,
    ) -> Result<AtlasTile> {
        // Cursor and UI repaints can reuse the previous GPU copy. The producer
        // recycles texture handles, so only a frame serial identifies new pixels.
        if let Some((id, tile)) = &self.last
            && *id == serial
        {
            return Ok(tile.clone());
        }
        self.last = None;
        // SAFETY: descriptors come from a live D3D11 resource. Only matching,
        // single-mip RGBA textures are copied on the renderer's device.
        unsafe {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            source.GetDesc(&mut desc);
            ensure!(
                desc.Format == DXGI_FORMAT_R8G8B8A8_UNORM
                    && desc.ArraySize == 1
                    && desc.MipLevels == 1
                    && desc.SampleDesc.Count == 1,
                "unsupported video surface"
            );
            if self.dimensions != (desc.Width, desc.Height) {
                self.imports.clear();
                desc.MiscFlags = 0;
                desc.BindFlags = D3D11_BIND_SHADER_RESOURCE.0 as u32;
                let mut output = None;
                device.CreateTexture2D(&desc, None, Some(&mut output))?;
                let mut view = None;
                device.CreateShaderResourceView(
                    output.as_ref().context("missing video surface")?,
                    None,
                    Some(&mut view),
                )?;
                self.output = output;
                self.view = view;
                self.dimensions = (desc.Width, desc.Height);
            }
            let imported = match self.imports.iter().find(|t| t.source == *source) {
                Some(imported) => imported,
                None => {
                    if self.imports.len() >= 8 {
                        self.imports.clear();
                    }
                    let handle = source.cast::<IDXGIResource>()?.GetSharedHandle()?;
                    let mut opened: Option<ID3D11Texture2D> = None;
                    device.OpenSharedResource(handle, &mut opened)?;
                    let opened = opened.context("missing shared decoder texture")?;
                    self.imports.push(SharedTexture {
                        source: source.clone(),
                        mutex: opened.cast()?,
                        opened,
                    });
                    self.imports.last().unwrap()
                }
            };
            let output = self.output.as_ref().context("missing video texture")?;
            // WAIT_TIMEOUT and WAIT_ABANDONED are positive HRESULTs. Only S_OK
            // grants ownership. Use a short wait to keep the UI responsive.
            let mutex = &imported.mutex;
            let result = (mutex.vtable().AcquireSync)(mutex.as_raw(), 0, 16);
            ensure!(result.0 == 0, "video texture lock failed: {result:?}");
            context.CopyResource(output, &imported.opened);
            mutex.ReleaseSync(0)?;
            let tile = AtlasTile {
                texture_id: VIDEO_ID,
                tile_id: TileId(0),
                padding: 0,
                bounds: Bounds::new(
                    point(DevicePixels(0), DevicePixels(0)),
                    size(
                        DevicePixels(desc.Width as i32),
                        DevicePixels(desc.Height as i32),
                    ),
                ),
            };
            self.last = Some((serial, tile.clone()));
            Ok(tile)
        }
    }
}
