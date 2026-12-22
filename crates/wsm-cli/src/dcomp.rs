//! Hardware-accelerated D3D11 + DXGI Flip-Sequential + DirectComposition presenter for
//! zero-flicker, per-pixel premultiplied-alpha seamless macOS windows on Windows 10/11.
//!
//! Inspired by `mxhm11cr/WSM`'s `RootlessCompositor`:
//! - Single `ID3D11Device` + `IDCompositionDevice` shared by the main app window,
//!   floating hover macOS menu bar strip, and non-activating dropdown menu popups.
//! - `DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL` + `DXGI_ALPHA_MODE_PREMULTIPLIED` + `Present1`
//!   dirty-rect submission for sub-millisecond incremental updates.
//! - Geometric premultiplied-alpha corner clipping so macOS rounded corners blend smoothly
//!   onto the Windows desktop with zero wallpaper bleed-through.

use windows::Win32::Foundation::{HWND, RECT};
use windows_numerics::Matrix3x2;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice,
    ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::DirectComposition::{
    DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR,
    DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, DCompositionCreateDevice,
    IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_PRESENT, DXGI_PRESENT_PARAMETERS,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT,
    IDXGIDevice, IDXGIFactory2, IDXGISwapChain1,
};
use windows::core::Interface;

/// Shared Direct3D 11 + DirectComposition device used across all windows in a viewer process.
pub struct DCompDevice {
    pub d3d_device: ID3D11Device,
    pub d3d_context: ID3D11DeviceContext,
    pub dxgi_factory: IDXGIFactory2,
    pub dcomp_device: IDCompositionDevice,
}

impl DCompDevice {
    /// Initialize hardware D3D11 + DXGI + DirectComposition.
    /// Returns `None` if hardware acceleration is unavailable (caller falls back to GDI).
    pub fn new() -> Option<Self> {
        unsafe {
            let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                windows::Win32::Foundation::HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .ok()?;

            let d3d_device = device?;
            let d3d_context = context?;

            if let Ok(mt) = d3d_device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }

            let dxgi_device: IDXGIDevice = d3d_device.cast().ok()?;
            let dxgi_factory: IDXGIFactory2 = dxgi_device
                .GetAdapter()
                .ok()
                .and_then(|a| a.GetParent::<IDXGIFactory2>().ok())
                .or_else(|| CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok())?;

            let dcomp_device: IDCompositionDevice =
                DCompositionCreateDevice(&dxgi_device).ok()?;

            Some(Self {
                d3d_device,
                d3d_context,
                dxgi_factory,
                dcomp_device,
            })
        }
    }

    pub fn create_surface(&self, hwnd: HWND, w: u32, h: u32) -> Option<DCompSurface> {
        let mut surf = DCompSurface {
            hwnd,
            swap_chain: None,
            target: None,
            root: None,
            visual: None,
            backdrop: None,
            backdrop_size: (0, 0),
            surface_w: 0,
            surface_h: 0,
            frames_presented: 0,
            prev_frame: Vec::new(),
        };
        if surf.ensure_swapchain(self, w.max(1), h.max(1)) {
            Some(surf)
        } else {
            None
        }
    }
}

/// Per-HWND DirectComposition swap chain + visual with row-diff dirty-rect `Present1`.
pub struct DCompSurface {
    hwnd: HWND,
    swap_chain: Option<IDXGISwapChain1>,
    target: Option<IDCompositionTarget>,
    /// Content-less root so an optional backdrop can sit behind the content visual.
    root: Option<IDCompositionVisual>,
    visual: Option<IDCompositionVisual>,
    /// Opaque black backdrop (visual + 2x2 swap chain) that fills letterbox bars, which would
    /// otherwise be fully transparent on a `WS_EX_NOREDIRECTIONBITMAP` window.
    backdrop: Option<(IDCompositionVisual, IDXGISwapChain1)>,
    backdrop_size: (u32, u32),
    surface_w: u32,
    surface_h: u32,
    frames_presented: u64,
    prev_frame: Vec<u8>,
}

impl DCompSurface {
    pub fn ensure_swapchain(&mut self, dev: &DCompDevice, w: u32, h: u32) -> bool {
        let w = w.max(1);
        let h = h.max(1);
        if self.swap_chain.is_some() && self.surface_w == w && self.surface_h == h {
            return true;
        }
        unsafe {
            if let Some(sc) = &self.swap_chain {
                if sc
                    .ResizeBuffers(2, w, h, DXGI_FORMAT_B8G8R8A8_UNORM, Default::default())
                    .is_ok()
                {
                    self.surface_w = w;
                    self.surface_h = h;
                    self.frames_presented = 0;
                    self.prev_frame.clear();
                    return true;
                }
                self.swap_chain = None;
            }

            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w,
                Height: h,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: windows::Win32::Graphics::Dxgi::DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: 0,
            };

            let Ok(sc) = dev.dxgi_factory.CreateSwapChainForComposition(
                &dev.d3d_device,
                &desc,
                None,
            ) else {
                return false;
            };

            if self.target.is_none() {
                let Ok(t) = dev.dcomp_device.CreateTargetForHwnd(self.hwnd, true) else {
                    return false;
                };
                self.target = Some(t);
            }
            if self.visual.is_none() {
                let Ok(v) = dev.dcomp_device.CreateVisual() else {
                    return false;
                };
                let Ok(root) = dev.dcomp_device.CreateVisual() else {
                    return false;
                };
                if root.AddVisual(&v, true, None::<&IDCompositionVisual>).is_err() {
                    return false;
                }
                let Some(t) = &self.target else {
                    return false;
                };
                if t.SetRoot(&root).is_err() {
                    return false;
                }
                self.root = Some(root);
                self.visual = Some(v);
            }

            if let Some(v) = &self.visual {
                if v.SetContent(&sc).is_err() {
                    return false;
                }
                let _ = v.SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR);
                let _ = dev.dcomp_device.Commit();
            }

            self.swap_chain = Some(sc);
            self.surface_w = w;
            self.surface_h = h;
            self.frames_presented = 0;
            self.prev_frame.clear();
            true
        }
    }

    /// Position and scale the swap chain visual inside its HWND (1:1 during normal/resize,
    /// bilinear GPU scale when maximized to a higher-DPI monitor, right-anchored during left-edge drag).
    pub fn set_layout(
        &self,
        dev: &DCompDevice,
        offset_x: f32,
        offset_y: f32,
        scale_x: f32,
        scale_y: f32,
    ) {
        if let Some(v) = &self.visual {
            // Whole pixels only for an exact enlargement (2x on a 4K display). At 1x Windows may
            // still scale the window to its monitor, where whole pixels look jagged; without
            // that, both modes draw the same.
            let near_int = scale_x > 1.5 && (scale_x - scale_x.round()).abs() < 0.02
                && (scale_y - scale_y.round()).abs() < 0.02
                && (scale_x - scale_y).abs() < 0.02;
            let mode = if near_int {
                DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR
            } else {
                DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR
            };
            let matrix = Matrix3x2 {
                M11: scale_x,
                M12: 0.0,
                M21: 0.0,
                M22: scale_y,
                M31: offset_x,
                M32: offset_y,
            };
            unsafe {
                let _ = v.SetBitmapInterpolationMode(mode);
                let _ = v.SetTransform2(&matrix);
                let _ = dev.dcomp_device.Commit();
            }
        }
    }

    /// Show an opaque black backdrop covering `size` (the full client area) behind the content,
    /// or remove it with `None`. Used by the full desktop viewer so letterbox bars are solid
    /// instead of see-through.
    pub fn set_backdrop(&mut self, dev: &DCompDevice, size: Option<(u32, u32)>) {
        let (Some(root), Some(content)) = (&self.root, &self.visual) else {
            return;
        };
        unsafe {
            let Some((w, h)) = size else {
                if let Some((bv, _)) = self.backdrop.take() {
                    let _ = root.RemoveVisual(&bv);
                    let _ = dev.dcomp_device.Commit();
                }
                self.backdrop_size = (0, 0);
                return;
            };
            let (w, h) = (w.max(1), h.max(1));
            if self.backdrop.is_none() {
                let desc = DXGI_SWAP_CHAIN_DESC1 {
                    Width: 2,
                    Height: 2,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    Stereo: false.into(),
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                    BufferCount: 2,
                    Scaling: windows::Win32::Graphics::Dxgi::DXGI_SCALING_STRETCH,
                    SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                    AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                    Flags: 0,
                };
                let Ok(sc) =
                    dev.dxgi_factory
                        .CreateSwapChainForComposition(&dev.d3d_device, &desc, None)
                else {
                    return;
                };
                let Ok(backbuffer) = sc.GetBuffer::<ID3D11Texture2D>(0) else {
                    return;
                };
                // Opaque black, premultiplied BGRA
                let px: [u8; 16] = [0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255];
                dev.d3d_context.UpdateSubresource(
                    &backbuffer,
                    0,
                    None,
                    px.as_ptr() as *const _,
                    8,
                    0,
                );
                if sc.Present(0, DXGI_PRESENT(0)).is_err() {
                    return;
                }
                let Ok(bv) = dev.dcomp_device.CreateVisual() else {
                    return;
                };
                if bv.SetContent(&sc).is_err() {
                    return;
                }
                let _ = bv.SetBitmapInterpolationMode(
                    DCOMPOSITION_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                );
                // insertAbove = false: place the backdrop behind the content visual
                if root.AddVisual(&bv, false, content).is_err() {
                    return;
                }
                self.backdrop = Some((bv, sc));
                self.backdrop_size = (0, 0);
            }
            if self.backdrop_size != (w, h)
                && let Some((bv, _)) = &self.backdrop
            {
                let matrix = Matrix3x2 {
                    M11: w as f32 / 2.0,
                    M12: 0.0,
                    M21: 0.0,
                    M22: h as f32 / 2.0,
                    M31: 0.0,
                    M32: 0.0,
                };
                let _ = bv.SetTransform2(&matrix);
                let _ = dev.dcomp_device.Commit();
                self.backdrop_size = (w, h);
            }
        }
    }

    /// Upload premultiplied BGRA pixels to the DXGI backbuffer using row-diff dirty-rect `Present1`
    /// when only a sub-band changed, or full `Present` on first frame / resize.
    // Mirrors the DirectComposition upload + transform parameters one to one.
    #[allow(clippy::too_many_arguments)]
    pub fn present_bgra(
        &mut self,
        dev: &DCompDevice,
        w: u32,
        h: u32,
        bgra: &[u8],
        offset_x: f32,
        offset_y: f32,
        scale_x: f32,
        scale_y: f32,
    ) -> bool {
        let stride = (w as usize) * 4;
        let need = stride * (h as usize);
        if w == 0 || h == 0 || bgra.len() < need {
            return false;
        }
        if !self.ensure_swapchain(dev, w, h) {
            return false;
        }
        let Some(sc) = &self.swap_chain else {
            return false;
        };

        // Row-diff against previous presented frame so a blinking caret or hover state only
        // uploads and presents the dirty vertical band via Present1!
        let mut y0 = 0usize;
        let mut y1 = (h as usize).saturating_sub(1);
        let full = self.frames_presented == 0 || self.prev_frame.len() != need;
        if !full {
            while y0 < h as usize
                && self.prev_frame[y0 * stride..(y0 + 1) * stride]
                    == bgra[y0 * stride..(y0 + 1) * stride]
            {
                y0 += 1;
            }
            if y0 == h as usize {
                // Frame pixels identical: still update transform in case window resized/moved
                self.set_layout(dev, offset_x, offset_y, scale_x, scale_y);
                return true;
            }
            while y1 > y0
                && self.prev_frame[y1 * stride..(y1 + 1) * stride]
                    == bgra[y1 * stride..(y1 + 1) * stride]
            {
                y1 -= 1;
            }
        }

        unsafe {
            let Ok(backbuffer) = sc.GetBuffer::<ID3D11Texture2D>(0) else {
                return false;
            };

            let ok = if !full {
                let dirty_h = (y1 - y0 + 1) as u32;
                let box_rect = D3D11_BOX {
                    left: 0,
                    top: y0 as u32,
                    front: 0,
                    right: w,
                    bottom: y0 as u32 + dirty_h,
                    back: 1,
                };
                let src_ptr = bgra.as_ptr().add(y0 * stride);
                dev.d3d_context.UpdateSubresource(
                    &backbuffer,
                    0,
                    Some(&box_rect),
                    src_ptr as *const _,
                    stride as u32,
                    0,
                );
                let mut dirty_rect = RECT {
                    left: 0,
                    top: y0 as i32,
                    right: w as i32,
                    bottom: (y0 as u32 + dirty_h) as i32,
                };
                let params = DXGI_PRESENT_PARAMETERS {
                    DirtyRectsCount: 1,
                    pDirtyRects: &mut dirty_rect,
                    pScrollRect: std::ptr::null_mut(),
                    pScrollOffset: std::ptr::null_mut(),
                };
                sc.Present1(0, DXGI_PRESENT(0), &params).is_ok()
            } else {
                let box_rect = D3D11_BOX {
                    left: 0,
                    top: 0,
                    front: 0,
                    right: w,
                    bottom: h,
                    back: 1,
                };
                dev.d3d_context.UpdateSubresource(
                    &backbuffer,
                    0,
                    Some(&box_rect),
                    bgra.as_ptr() as *const _,
                    stride as u32,
                    0,
                );
                sc.Present(0, DXGI_PRESENT(0)).is_ok()
            };

            if ok {
                self.set_layout(dev, offset_x, offset_y, scale_x, scale_y);
                self.frames_presented += 1;
                if self.prev_frame.len() != need {
                    self.prev_frame.resize(need, 0);
                }
                if full {
                    self.prev_frame.copy_from_slice(&bgra[..need]);
                } else {
                    self.prev_frame[y0 * stride..(y1 + 1) * stride]
                        .copy_from_slice(&bgra[y0 * stride..(y1 + 1) * stride]);
                }
            }
            ok
        }
    }
}

/// Set opaque alpha (255) on BGRA pixels and clip all four corners geometrically with smooth
/// premultiplied anti-aliasing (matching `mxhm11cr/WSM`'s `round_window_pixels`).
pub fn apply_opaque_and_round_corners(pixels: &mut [u8], width: usize, height: usize, radius: f64) {
    if width == 0 || height == 0 || pixels.len() < width * height * 4 {
        return;
    }
    // QEMU VNC sends X=0 in BGRX; DirectComposition premultiplied alpha needs A=255 for opaque pixels.
    for px in pixels[..width * height * 4].as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    let radius = radius.clamp(0.0, (width.min(height) as f64) / 2.0);
    if radius < 1.0 {
        return;
    }
    let extent = radius.ceil() as usize;
    for y in 0..extent {
        for x in 0..extent {
            let dx = radius - (x as f64) - 0.5;
            let dy = radius - (y as f64) - 0.5;
            let coverage = (radius + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
            if coverage >= 1.0 {
                continue;
            }
            let xs = [x, width - 1 - x];
            let ys = [y, height - 1 - y];
            for yy in ys {
                for xx in xs {
                    let off = (yy * width + xx) * 4;
                    for c in 0..4 {
                        pixels[off + c] = ((pixels[off + c] as f64) * coverage + 0.5) as u8;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounds_corners_with_premultiplied_alpha() {
        let (w, h) = (64, 64);
        let mut px = vec![0u8; w * h * 4];
        for p in px.as_chunks_mut::<4>().0 {
            p[0] = 200;
            p[1] = 200;
            p[2] = 200;
            p[3] = 0; // BGRX zero alpha from VNC
        }
        apply_opaque_and_round_corners(&mut px, w, h, 12.0);
        // Corner pixel (0,0) is transparent
        assert_eq!(px[3], 0);
        assert_eq!(px[0], 0);
        // Center pixel is fully opaque
        let center = ((32 * w) + 32) * 4;
        assert_eq!(px[center + 3], 255);
        assert_eq!(px[center], 200);
    }
}
