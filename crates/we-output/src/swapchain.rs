//! Vulkan swapchain over a Wayland surface. Frames are produced elsewhere (an RGBA8 image) and
//! blitted into the acquired swapchain image, so the render pipelines stay independent of the
//! swapchain's pixel format.

use anyhow::{anyhow, Result};
use ash::{khr, vk};
use std::ffi::c_void;
use we_gpu::{barrier, color_layers, Context};

/// A swapchain on a Wayland surface. It is rebuilt when the surface size changes.
pub struct Swapchain<'c> {
    ctx: &'c Context,
    surface_fn: khr::surface::Instance,
    swap_fn: khr::swapchain::Device,
    surface: vk::SurfaceKHR,
    swapchain: vk::SwapchainKHR,
    images: Vec<vk::Image>,
    render_done: Vec<vk::Semaphore>,
    acquire: vk::Semaphore,
    pool: vk::CommandPool,
    cb: vk::CommandBuffer,
    fence: vk::Fence,
    in_flight: bool,
    pub extent: vk::Extent2D,
    pub format: vk::Format,
}

impl<'c> Swapchain<'c> {
    /// `display` / `surface` are the raw `wl_display*` / `wl_surface*`.
    pub fn new(ctx: &'c Context, display: *mut c_void, surface: *mut c_void, size: (u32, u32)) -> Result<Self> {
        let wl = khr::wayland_surface::Instance::new(&ctx.entry, &ctx.instance);
        let surface_fn = khr::surface::Instance::new(&ctx.entry, &ctx.instance);
        let swap_fn = khr::swapchain::Device::new(&ctx.instance, &ctx.device);
        let surface =
            unsafe { wl.create_wayland_surface(&vk::WaylandSurfaceCreateInfoKHR::default().display(display).surface(surface), None)? };
        let supported = unsafe { surface_fn.get_physical_device_surface_support(ctx.physical, ctx.queue_family, surface)? };
        if !supported {
            return Err(anyhow!("queue family {} cannot present to this surface", ctx.queue_family));
        }
        let d = &ctx.device;
        let pool = unsafe {
            d.create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .queue_family_index(ctx.queue_family)
                    .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
                None,
            )?
        };
        let cb = unsafe {
            d.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default().command_pool(pool).level(vk::CommandBufferLevel::PRIMARY).command_buffer_count(1),
            )?[0]
        };
        let fence = unsafe { d.create_fence(&vk::FenceCreateInfo::default(), None)? };
        let acquire = unsafe { d.create_semaphore(&vk::SemaphoreCreateInfo::default(), None)? };
        let mut s = Self {
            ctx,
            surface_fn,
            swap_fn,
            surface,
            swapchain: vk::SwapchainKHR::null(),
            images: vec![],
            render_done: vec![],
            acquire,
            pool,
            cb,
            fence,
            in_flight: false,
            extent: vk::Extent2D { width: size.0, height: size.1 },
            format: vk::Format::UNDEFINED,
        };
        s.recreate(size)?;
        Ok(s)
    }

    /// (Re)build the swapchain for `size`.
    pub fn recreate(&mut self, size: (u32, u32)) -> Result<()> {
        let ctx = self.ctx;
        self.wait()?;
        unsafe { ctx.device.device_wait_idle()? };
        let caps = unsafe { self.surface_fn.get_physical_device_surface_capabilities(ctx.physical, self.surface)? };
        let formats = unsafe { self.surface_fn.get_physical_device_surface_formats(ctx.physical, self.surface)? };
        let chosen = formats
            .iter()
            .find(|f| f.format == vk::Format::B8G8R8A8_UNORM || f.format == vk::Format::R8G8B8A8_UNORM)
            .or(formats.first())
            .ok_or_else(|| anyhow!("surface reports no formats"))?;
        let extent = if caps.current_extent.width != u32::MAX {
            caps.current_extent
        } else {
            vk::Extent2D {
                width: size.0.clamp(caps.min_image_extent.width, caps.max_image_extent.width.max(1)),
                height: size.1.clamp(caps.min_image_extent.height, caps.max_image_extent.height.max(1)),
            }
        };
        let mut count = caps.min_image_count + 1;
        if caps.max_image_count > 0 {
            count = count.min(caps.max_image_count);
        }
        let alpha = if caps.supported_composite_alpha.contains(vk::CompositeAlphaFlagsKHR::OPAQUE) {
            vk::CompositeAlphaFlagsKHR::OPAQUE
        } else {
            vk::CompositeAlphaFlagsKHR::INHERIT
        };
        let old = self.swapchain;
        let sc = unsafe {
            self.swap_fn.create_swapchain(
                &vk::SwapchainCreateInfoKHR::default()
                    .surface(self.surface)
                    .min_image_count(count)
                    .image_format(chosen.format)
                    .image_color_space(chosen.color_space)
                    .image_extent(extent)
                    .image_array_layers(1)
                    .image_usage(vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::COLOR_ATTACHMENT)
                    .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
                    .pre_transform(vk::SurfaceTransformFlagsKHR::IDENTITY)
                    .composite_alpha(alpha)
                    .present_mode(vk::PresentModeKHR::FIFO)
                    .clipped(true)
                    .old_swapchain(old),
                None,
            )?
        };
        if old != vk::SwapchainKHR::null() {
            unsafe { self.swap_fn.destroy_swapchain(old, None) };
        }
        for s in self.render_done.drain(..) {
            unsafe { ctx.device.destroy_semaphore(s, None) };
        }
        self.swapchain = sc;
        self.images = unsafe { self.swap_fn.get_swapchain_images(sc)? };
        for _ in &self.images {
            self.render_done.push(unsafe { ctx.device.create_semaphore(&vk::SemaphoreCreateInfo::default(), None)? });
        }
        self.extent = extent;
        self.format = chosen.format;
        log::info!("swapchain {}x{} {:?} x{}", extent.width, extent.height, chosen.format, self.images.len());
        Ok(())
    }

    fn wait(&mut self) -> Result<()> {
        if self.in_flight {
            unsafe { self.ctx.device.wait_for_fences(&[self.fence], true, u64::MAX)? };
            self.in_flight = false;
        }
        Ok(())
    }

    /// Block until the previous frame's GPU work finished (call before touching resources it used).
    pub fn wait_prev(&mut self) -> Result<()> {
        self.wait()
    }

    /// Acquire an image, let `record` fill it (it arrives in `TRANSFER_DST_OPTIMAL` and must be
    /// left there), then submit and present. Returns `false` when the swapchain was stale and the
    /// frame was skipped (the caller should retry after `recreate`).
    pub fn present(&mut self, record: impl FnOnce(&ash::Device, vk::CommandBuffer, vk::Image, vk::Extent2D)) -> Result<bool> {
        let ctx = self.ctx;
        let d = &ctx.device;
        self.wait()?;
        let (idx, suboptimal) = match unsafe { self.swap_fn.acquire_next_image(self.swapchain, u64::MAX, self.acquire, vk::Fence::null()) }
        {
            Ok(r) => r,
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        let image = self.images[idx as usize];
        unsafe {
            d.reset_fences(&[self.fence])?;
            d.reset_command_buffer(self.cb, vk::CommandBufferResetFlags::empty())?;
            d.begin_command_buffer(self.cb, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT))?;
        }
        barrier(d, self.cb, image, vk::ImageLayout::UNDEFINED, vk::ImageLayout::TRANSFER_DST_OPTIMAL, 1);
        record(d, self.cb, image, self.extent);
        barrier(d, self.cb, image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::ImageLayout::PRESENT_SRC_KHR, 1);
        let (waits, signals, cbs) = ([self.acquire], [self.render_done[idx as usize]], [self.cb]);
        let stages = [vk::PipelineStageFlags::ALL_COMMANDS];
        unsafe {
            d.end_command_buffer(self.cb)?;
            d.queue_submit(
                ctx.queue,
                &[vk::SubmitInfo::default()
                    .wait_semaphores(&waits)
                    .wait_dst_stage_mask(&stages)
                    .command_buffers(&cbs)
                    .signal_semaphores(&signals)],
                self.fence,
            )?;
        }
        self.in_flight = true;
        let (sc, ids) = ([self.swapchain], [idx]);
        let r = unsafe {
            self.swap_fn
                .queue_present(ctx.queue, &vk::PresentInfoKHR::default().wait_semaphores(&signals).swapchains(&sc).image_indices(&ids))
        };
        match r {
            Ok(false) if !suboptimal => Ok(true),
            Ok(_) | Err(vk::Result::ERROR_OUT_OF_DATE_KHR) | Err(vk::Result::SUBOPTIMAL_KHR) => {
                // image was presented (or is about to be dropped); rebuild before the next frame
                self.recreate((self.extent.width, self.extent.height))?;
                Ok(true)
            }
            Err(e) => Err(e.into()),
        }
    }
}

/// 1:1 copy of an RGBA8 image into a swapchain image (format conversion is done by the blit).
pub fn blit(d: &ash::Device, cb: vk::CommandBuffer, src: vk::Image, src_size: (u32, u32), dst: vk::Image, dst_size: vk::Extent2D) {
    let sub = color_layers(0);
    let region = vk::ImageBlit::default()
        .src_subresource(sub)
        .src_offsets([vk::Offset3D::default(), vk::Offset3D { x: src_size.0 as i32, y: src_size.1 as i32, z: 1 }])
        .dst_subresource(sub)
        .dst_offsets([vk::Offset3D::default(), vk::Offset3D { x: dst_size.width as i32, y: dst_size.height as i32, z: 1 }]);
    unsafe {
        d.cmd_blit_image(
            cb,
            src,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            dst,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            &[region],
            vk::Filter::NEAREST,
        )
    };
}

impl Drop for Swapchain<'_> {
    fn drop(&mut self) {
        let d = &self.ctx.device;
        unsafe {
            let _ = d.device_wait_idle();
            for s in self.render_done.drain(..) {
                d.destroy_semaphore(s, None);
            }
            d.destroy_semaphore(self.acquire, None);
            d.destroy_fence(self.fence, None);
            d.destroy_command_pool(self.pool, None);
            self.swap_fn.destroy_swapchain(self.swapchain, None);
            self.surface_fn.destroy_surface(self.surface, None);
        }
    }
}
