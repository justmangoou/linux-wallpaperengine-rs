//! Vulkan resource helpers: images, samplers, buffers, layout transitions.

use ash::vk;
use gpu_allocator::vulkan::{Allocation, AllocationCreateDesc, AllocationScheme};
use gpu_allocator::MemoryLocation;
use std::cell::Cell;
use std::collections::HashMap;
use we_formats::tex::flags;
use we_gpu::Context;
pub use we_gpu::{barrier, color_layers, color_range};

pub type Result<T> = std::result::Result<T, String>;

pub fn vkerr<E: std::fmt::Debug>(e: E) -> String {
    format!("{e:?}")
}

pub struct GpuImage<'c> {
    ctx: &'c Context,
    pub image: vk::Image,
    pub view: vk::ImageView,
    alloc: Option<Allocation>,
    pub format: vk::Format,
    pub width: u32,
    pub height: u32,
    pub levels: u32,
    pub layout: Cell<vk::ImageLayout>,
    pub sampler: vk::Sampler,
    /// vec4 used for `g_TextureNResolution`.
    pub resolution: [f32; 4],
}

impl Drop for GpuImage<'_> {
    fn drop(&mut self) {
        unsafe {
            self.ctx.device.destroy_image_view(self.view, None);
            self.ctx.device.destroy_image(self.image, None);
        }
        if let (Some(a), Ok(mut g)) = (self.alloc.take(), self.ctx.allocator.lock()) {
            if let Some(al) = g.as_mut() {
                let _ = al.free(a);
            }
        }
    }
}

/// Sampler cache keyed by (linear, wrap mode, mipmapped).
#[derive(Default)]
pub struct Samplers {
    map: HashMap<(bool, u8, bool), vk::Sampler>,
}

impl Samplers {
    pub fn get(&mut self, ctx: &Context, tex_flags: u32, mipmapped: bool) -> vk::Sampler {
        let nearest = tex_flags & flags::NO_INTERPOLATION != 0;
        let wrap = if tex_flags & flags::CLAMP_UVS != 0 {
            0u8
        } else if tex_flags & flags::CLAMP_UVS_BORDER != 0 {
            1
        } else {
            2
        };
        *self.map.entry((nearest, wrap, mipmapped)).or_insert_with(|| {
            let filt = if nearest { vk::Filter::NEAREST } else { vk::Filter::LINEAR };
            let addr = match wrap {
                0 => vk::SamplerAddressMode::CLAMP_TO_EDGE,
                1 => vk::SamplerAddressMode::CLAMP_TO_BORDER,
                _ => vk::SamplerAddressMode::REPEAT,
            };
            let mut info = vk::SamplerCreateInfo::default()
                .mag_filter(filt)
                .min_filter(filt)
                .mipmap_mode(if nearest { vk::SamplerMipmapMode::NEAREST } else { vk::SamplerMipmapMode::LINEAR })
                .address_mode_u(addr)
                .address_mode_v(addr)
                .address_mode_w(addr)
                .border_color(vk::BorderColor::FLOAT_TRANSPARENT_BLACK)
                .min_lod(0.0)
                .max_lod(if mipmapped { vk::LOD_CLAMP_NONE } else { 0.0 });
            if ctx.anisotropy && mipmapped {
                info = info.anisotropy_enable(true).max_anisotropy(8.0);
            }
            unsafe { ctx.device.create_sampler(&info, None).expect("create_sampler") }
        })
    }

    pub fn destroy(&mut self, ctx: &Context) {
        for (_, s) in self.map.drain() {
            unsafe { ctx.device.destroy_sampler(s, None) };
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn create_image<'c>(
    ctx: &'c Context,
    format: vk::Format,
    w: u32,
    h: u32,
    levels: u32,
    usage: vk::ImageUsageFlags,
    sampler: vk::Sampler,
    name: &str,
) -> Result<GpuImage<'c>> {
    let d = &ctx.device;
    unsafe {
        let image = d
            .create_image(
                &vk::ImageCreateInfo::default()
                    .image_type(vk::ImageType::TYPE_2D)
                    .format(format)
                    .extent(vk::Extent3D { width: w, height: h, depth: 1 })
                    .mip_levels(levels)
                    .array_layers(1)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .tiling(vk::ImageTiling::OPTIMAL)
                    .usage(usage)
                    .initial_layout(vk::ImageLayout::UNDEFINED),
                None,
            )
            .map_err(vkerr)?;
        let req = d.get_image_memory_requirements(image);
        let alloc = ctx
            .allocator
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .allocate(&AllocationCreateDesc {
                name,
                requirements: req,
                location: MemoryLocation::GpuOnly,
                linear: false,
                allocation_scheme: AllocationScheme::GpuAllocatorManaged,
            })
            .map_err(vkerr)?;
        d.bind_image_memory(image, alloc.memory(), alloc.offset()).map_err(vkerr)?;
        let view = d
            .create_image_view(
                &vk::ImageViewCreateInfo::default()
                    .image(image)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .format(format)
                    .subresource_range(color_range(levels)),
                None,
            )
            .map_err(vkerr)?;
        Ok(GpuImage {
            ctx,
            image,
            view,
            alloc: Some(alloc),
            format,
            width: w,
            height: h,
            levels,
            layout: Cell::new(vk::ImageLayout::UNDEFINED),
            sampler,
            resolution: [w as f32, h as f32, w as f32, h as f32],
        })
    }
}

pub struct Buffer<'c> {
    ctx: &'c Context,
    pub buffer: vk::Buffer,
    alloc: Option<Allocation>,
    pub size: u64,
}

impl Drop for Buffer<'_> {
    fn drop(&mut self) {
        unsafe { self.ctx.device.destroy_buffer(self.buffer, None) };
        if let (Some(a), Ok(mut g)) = (self.alloc.take(), self.ctx.allocator.lock()) {
            if let Some(al) = g.as_mut() {
                let _ = al.free(a);
            }
        }
    }
}

impl<'c> Buffer<'c> {
    pub fn new(ctx: &'c Context, size: u64, usage: vk::BufferUsageFlags, loc: MemoryLocation, name: &str) -> Result<Self> {
        let d = &ctx.device;
        unsafe {
            let buffer = d.create_buffer(&vk::BufferCreateInfo::default().size(size).usage(usage), None).map_err(vkerr)?;
            let req = d.get_buffer_memory_requirements(buffer);
            let alloc = ctx
                .allocator
                .lock()
                .unwrap()
                .as_mut()
                .unwrap()
                .allocate(&AllocationCreateDesc {
                    name,
                    requirements: req,
                    location: loc,
                    linear: true,
                    allocation_scheme: AllocationScheme::GpuAllocatorManaged,
                })
                .map_err(vkerr)?;
            d.bind_buffer_memory(buffer, alloc.memory(), alloc.offset()).map_err(vkerr)?;
            Ok(Self { ctx, buffer, alloc: Some(alloc), size })
        }
    }

    /// The whole host-visible mapping (CPU-to-GPU buffers only).
    ///
    /// The mapping is plain host memory written only by the (single-threaded) renderer between
    /// frames, never while the GPU reads it (every frame waits on its fence), so handing out a
    /// mutable slice from `&self` cannot alias.
    #[allow(clippy::mut_from_ref)]
    pub fn mapped_f32(&self) -> &mut [f32] {
        let p = self.alloc.as_ref().and_then(|a| a.mapped_ptr()).expect("buffer not mapped");
        unsafe { std::slice::from_raw_parts_mut(p.as_ptr() as *mut f32, self.size as usize / 4) }
    }

    pub fn write(&self, offset: usize, data: &[u8]) {
        let p = self.alloc.as_ref().and_then(|a| a.mapped_ptr()).expect("buffer not mapped");
        assert!(offset + data.len() <= self.size as usize, "buffer overflow");
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), (p.as_ptr() as *mut u8).add(offset), data.len()) };
    }
}

/// Conservative single-image layout transition (sync2, all-commands).
pub fn transition(d: &ash::Device, cb: vk::CommandBuffer, img: &GpuImage, new: vk::ImageLayout) {
    let old = img.layout.get();
    if old == new {
        return;
    }
    barrier(d, cb, img.image, old, new, img.levels);
    img.layout.set(new);
}

/// Run `f` in a one-shot command buffer on the graphics queue and wait for it.
pub fn one_shot(ctx: &Context, f: impl FnOnce(vk::CommandBuffer)) -> Result<()> {
    let d = &ctx.device;
    let pool = unsafe {
        d.create_command_pool(
            &vk::CommandPoolCreateInfo::default().queue_family_index(ctx.queue_family).flags(vk::CommandPoolCreateFlags::TRANSIENT),
            None,
        )
        .map_err(vkerr)?
    };
    let r = we_gpu::submit_once(ctx, pool, |_, cb| f(cb));
    unsafe { d.destroy_command_pool(pool, None) };
    r.map_err(vkerr)
}

/// Upload a decoded texture (all mips) into a sampled image.
pub fn upload_texture<'c>(ctx: &'c Context, samplers: &mut Samplers, d: &crate::textures::Decoded, name: &str) -> Result<GpuImage<'c>> {
    let levels = d.mips.len() as u32;
    let sampler = samplers.get(ctx, d.flags, levels > 1);
    let (w, h, _) = d.mips[0];
    let mut img =
        create_image(ctx, d.format, w, h, levels, vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST, sampler, name)?;
    img.resolution = d.resolution;
    let total: usize = d.mips.iter().map(|m| m.2.len()).sum();
    let staging = Buffer::new(ctx, total as u64, vk::BufferUsageFlags::TRANSFER_SRC, MemoryLocation::CpuToGpu, "staging")?;
    let mut regions = vec![];
    let mut off = 0usize;
    for (i, (mw, mh, bytes)) in d.mips.iter().enumerate() {
        staging.write(off, bytes);
        regions.push(
            vk::BufferImageCopy::default().buffer_offset(off as u64).image_subresource(color_layers(i as u32)).image_extent(vk::Extent3D {
                width: *mw,
                height: *mh,
                depth: 1,
            }),
        );
        off += bytes.len();
    }
    one_shot(ctx, |cb| unsafe {
        barrier(&ctx.device, cb, img.image, vk::ImageLayout::UNDEFINED, vk::ImageLayout::TRANSFER_DST_OPTIMAL, levels);
        ctx.device.cmd_copy_buffer_to_image(cb, staging.buffer, img.image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &regions);
        barrier(&ctx.device, cb, img.image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL, levels);
    })?;
    img.layout.set(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
    Ok(img)
}

/// Overwrite mip 0 of an RGBA8 sampled image (same size) with new pixels.
pub fn update_texture(ctx: &Context, img: &GpuImage, bytes: &[u8]) -> Result<()> {
    let staging = Buffer::new(ctx, bytes.len() as u64, vk::BufferUsageFlags::TRANSFER_SRC, MemoryLocation::CpuToGpu, "text-staging")?;
    staging.write(0, bytes);
    copy_staging_to_texture(ctx, img, &staging)
}

/// Copy the pixels in `staging` (an RGBA8 image of the texture's size) into mip 0 of `img` and wait for it, so the
/// staging buffer can be written again right after.
pub fn copy_staging_to_texture(ctx: &Context, img: &GpuImage, staging: &Buffer) -> Result<()> {
    let region = vk::BufferImageCopy::default().image_subresource(color_layers(0)).image_extent(vk::Extent3D {
        width: img.width,
        height: img.height,
        depth: 1,
    });
    let (shader_read, transfer_dst) = (vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
    one_shot(ctx, |cb| unsafe {
        barrier(&ctx.device, cb, img.image, shader_read, transfer_dst, img.levels);
        ctx.device.cmd_copy_buffer_to_image(cb, staging.buffer, img.image, transfer_dst, &[region]);
        barrier(&ctx.device, cb, img.image, transfer_dst, shader_read, img.levels);
    })?;
    img.layout.set(shader_read);
    Ok(())
}

/// Begin dynamic rendering into the whole of `view` (`width`x`height`), bind `pipeline` and set viewport and scissor.
/// The caller draws and ends the rendering; `load_op` CLEAR clears to transparent black.
pub fn begin_draw(
    d: &ash::Device,
    cb: vk::CommandBuffer,
    view: vk::ImageView,
    (width, height): (u32, u32),
    load_op: vk::AttachmentLoadOp,
    pipeline: vk::Pipeline,
) {
    let attachment = [vk::RenderingAttachmentInfo::default()
        .image_view(view)
        .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
        .load_op(load_op)
        .clear_value(vk::ClearValue { color: vk::ClearColorValue { float32: [0.0; 4] } })
        .store_op(vk::AttachmentStoreOp::STORE)];
    let area = vk::Rect2D { offset: vk::Offset2D::default(), extent: vk::Extent2D { width, height } };
    let viewport = vk::Viewport { x: 0.0, y: 0.0, width: width as f32, height: height as f32, min_depth: 0.0, max_depth: 1.0 };
    unsafe {
        d.cmd_begin_rendering(cb, &vk::RenderingInfo::default().render_area(area).layer_count(1).color_attachments(&attachment));
        d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::GRAPHICS, pipeline);
        d.cmd_set_viewport(cb, 0, &[viewport]);
        d.cmd_set_scissor(cb, 0, &[area]);
    }
}
