//! View drafts kept on the GPU ([`RenderRequest::to_texture`]): the finish pass's output repacked
//! into the view texture of the stage cache, with only the checks' words and the scope grid read
//! back.

use super::*;

impl GpuStages {
    /// The texture of the last view draft rendered for display ([`RenderRequest::to_texture`]).
    pub fn view_texture(&self) -> Option<wgpu::Texture> {
        self.view.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The view texture for a `w × h` draft: the last one when it has that size.
    fn view_target(&self, gpu: &Gpu, w: usize, h: usize) -> wgpu::Texture {
        let mut view = self.view.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = view.as_ref().filter(|t| (t.width() as usize, t.height() as usize) == (w, h)) {
            return t.clone();
        }
        let t = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("develop view"),
            size: wgpu::Extent3d { width: w as u32, height: h as u32, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            // the sRGB-encoded bytes an uploaded egui image holds; egui-wgpu samples native
            // textures as already gamma-encoded, so an `*Srgb` format would decode them twice
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        *view = Some(t.clone());
        t
    }
}

impl Cx<'_> {
    /// Copy `b`, rows of `stride` RGBA8 pixels, into all of `tex` (recorded).
    pub fn copy_to_texture(&mut self, b: &Buf, stride: usize, tex: &wgpu::Texture) {
        let enc = self.enc.get_or_insert_with(|| self.gpu.encoder());
        enc.copy_buffer_to_texture(
            wgpu::TexelCopyBufferInfo {
                buffer: b.raw(),
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(stride as u32 * 4), rows_per_image: None },
            },
            tex.as_image_copy(),
            tex.size(),
        );
    }
}

/// The cache whose view texture takes the finished picture, when `req` wants it left on the GPU
/// and nothing on the host needs its pixels.
pub(super) fn view_stages<'a>(stages: Option<&'a GpuStages>, req: &RenderRequest) -> Option<&'a GpuStages> {
    use lightcraft_pipeline::{OutputDepth, Overlay};
    stages.filter(|_| req.to_texture && req.depth == OutputDepth::U8 && req.overlay == Overlay::None)
}

/// Put the view draft `out` (`w × h` RGBA8, then the scope grid) into the view texture of
/// `stages`. Only the unwritten-pixel count and the scope grid are read back, with the checks the
/// readback path makes.
pub(super) fn present(cx: &mut Cx<'_>, out: &Buf, w: usize, h: usize, req: &RenderRequest, stages: &GpuStages) -> Option<Rendered> {
    let n = w * h;
    let stride = w.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize / 4);
    let rows = cx.gpu.buffer(stride * h);
    let grid = 3 * ScopeGrid::new(w, h).len();
    // the unwritten count, then the scope grid's encoded RGB floats
    let counts = cx.zeroed(1 + grid);
    cx.run("present_view", &[w as u32, h as u32, stride as u32], &[Some(out), Some(&counts), Some(&rows)], groups2(w, h, [16, 16]));
    let scope = cx.slice(out, n, grid);
    cx.copy_into(&scope, &counts, 1);
    let words: Vec<u32> = cx.read(&counts, 1 + grid);
    if crate::ctx::failed() {
        return None;
    }
    let unwritten = words[0];
    if unwritten > 0 {
        fail(FailKind::Fatal, format!("the GPU returned an incomplete image ({unwritten} of {n} pixels unwritten)"));
        return None;
    }
    let (histogram, vectorscope) = li_raster::scope::scopes(&scope_samples(&words[1..]), req.space);
    if n >= 4096 && [&histogram.r, &histogram.g, &histogram.b].iter().all(|c| c.first() == Some(&histogram.total)) {
        fail(FailKind::Blank, "the GPU result is entirely black; rendering it on the CPU to be sure".into());
        return None;
    }
    // copied only once checked: the texture may be the one on screen
    let target = stages.view_target(cx.gpu, w, h);
    cx.copy_to_texture(&rows, stride, &target);
    cx.flush();
    Some(Rendered { image: Rgba8 { width: w, height: h, data: Vec::new() }, histogram, vectorscope, deep: None })
}
