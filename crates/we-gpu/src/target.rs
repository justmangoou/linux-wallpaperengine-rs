use crate::{barrier, color_layers, color_range, Context, Result};
use ash::vk;
use gpu_allocator::vulkan::{Allocation, AllocationCreateDesc, AllocationScheme};
use gpu_allocator::MemoryLocation;

/// RGBA8 offscreen colour target with a host-visible readback buffer.
pub struct OffscreenTarget<'c> {
    ctx: &'c Context,
    pub width: u32,
    pub height: u32,
    pub image: vk::Image,
    pub view: vk::ImageView,
    image_alloc: Option<Allocation>,
    readback: vk::Buffer,
    readback_alloc: Option<Allocation>,
    pool: vk::CommandPool,
}

impl<'c> OffscreenTarget<'c> {
    pub const FORMAT: vk::Format = vk::Format::R8G8B8A8_UNORM;

    /// An RGBA8 image of `width` x `height` that can be rendered to and read back.
    pub fn new(ctx: &'c Context, width: u32, height: u32) -> Result<Self> {
        let d = &ctx.device;
        unsafe {
            let image = d.create_image(
                &vk::ImageCreateInfo::default()
                    .image_type(vk::ImageType::TYPE_2D)
                    .format(Self::FORMAT)
                    .extent(vk::Extent3D { width, height, depth: 1 })
                    .mip_levels(1)
                    .array_layers(1)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .tiling(vk::ImageTiling::OPTIMAL)
                    .usage(
                        vk::ImageUsageFlags::COLOR_ATTACHMENT
                            | vk::ImageUsageFlags::TRANSFER_SRC
                            | vk::ImageUsageFlags::TRANSFER_DST
                            | vk::ImageUsageFlags::SAMPLED,
                    ),
                None,
            )?;
            let req = d.get_image_memory_requirements(image);
            let mut guard = ctx.allocator.lock().unwrap();
            let alloc = guard.as_mut().unwrap().allocate(&AllocationCreateDesc {
                name: "offscreen-image",
                requirements: req,
                location: MemoryLocation::GpuOnly,
                linear: false,
                allocation_scheme: AllocationScheme::GpuAllocatorManaged,
            })?;
            d.bind_image_memory(image, alloc.memory(), alloc.offset())?;

            let view = d.create_image_view(
                &vk::ImageViewCreateInfo::default()
                    .image(image)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .format(Self::FORMAT)
                    .subresource_range(color_range(1)),
                None,
            )?;

            let size = (width as u64) * (height as u64) * 4;
            let readback = d.create_buffer(&vk::BufferCreateInfo::default().size(size).usage(vk::BufferUsageFlags::TRANSFER_DST), None)?;
            let breq = d.get_buffer_memory_requirements(readback);
            let balloc = guard.as_mut().unwrap().allocate(&AllocationCreateDesc {
                name: "readback",
                requirements: breq,
                location: MemoryLocation::GpuToCpu,
                linear: true,
                allocation_scheme: AllocationScheme::GpuAllocatorManaged,
            })?;
            d.bind_buffer_memory(readback, balloc.memory(), balloc.offset())?;
            drop(guard);

            let pool = d.create_command_pool(
                &vk::CommandPoolCreateInfo::default().queue_family_index(ctx.queue_family).flags(vk::CommandPoolCreateFlags::TRANSIENT),
                None,
            )?;

            Ok(Self { ctx, width, height, image, view, image_alloc: Some(alloc), readback, readback_alloc: Some(balloc), pool })
        }
    }

    /// Record and submit one-shot commands, blocking until they finish.
    pub fn submit_once(&self, record: impl FnOnce(&ash::Device, vk::CommandBuffer)) -> Result<()> {
        crate::cmd::submit_once(self.ctx, self.pool, record)
    }

    /// Fill the target with a solid colour.
    pub fn clear(&self, rgba: [f32; 4]) -> Result<()> {
        self.submit_once(|d, cb| unsafe {
            barrier(d, cb, self.image, vk::ImageLayout::UNDEFINED, vk::ImageLayout::TRANSFER_DST_OPTIMAL, 1);
            d.cmd_clear_color_image(
                cb,
                self.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &vk::ClearColorValue { float32: rgba },
                &[color_range(1)],
            );
            barrier(d, cb, self.image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, 1);
        })
    }

    /// Copy the image to host memory as tightly-packed RGBA8. The image must be in
    /// `TRANSFER_SRC_OPTIMAL` (as `clear` leaves it) or pass `from` to transition.
    pub fn read_rgba(&self, from: vk::ImageLayout) -> Result<Vec<u8>> {
        self.submit_once(|d, cb| unsafe {
            if from != vk::ImageLayout::TRANSFER_SRC_OPTIMAL {
                barrier(d, cb, self.image, from, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, 1);
            }
            d.cmd_copy_image_to_buffer(
                cb,
                self.image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                self.readback,
                &[vk::BufferImageCopy::default().image_subresource(color_layers(0)).image_extent(vk::Extent3D {
                    width: self.width,
                    height: self.height,
                    depth: 1,
                })],
            );
        })?;
        let n = (self.width * self.height * 4) as usize;
        let a = self.readback_alloc.as_ref().unwrap();
        let ptr = a.mapped_ptr().ok_or_else(|| crate::Error::Other("readback not mapped".into()))?;
        Ok(unsafe { std::slice::from_raw_parts(ptr.as_ptr() as *const u8, n) }.to_vec())
    }
}

impl Drop for OffscreenTarget<'_> {
    fn drop(&mut self) {
        let d = &self.ctx.device;
        unsafe {
            let _ = d.device_wait_idle();
            d.destroy_command_pool(self.pool, None);
            d.destroy_buffer(self.readback, None);
            d.destroy_image_view(self.view, None);
            d.destroy_image(self.image, None);
        }
        let mut g = self.ctx.allocator.lock().unwrap();
        if let Some(a) = g.as_mut() {
            if let Some(x) = self.readback_alloc.take() {
                let _ = a.free(x);
            }
            if let Some(x) = self.image_alloc.take() {
                let _ = a.free(x);
            }
        }
    }
}
