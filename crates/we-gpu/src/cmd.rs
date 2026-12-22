//! Command-buffer helpers shared by the offscreen target, the swapchain and the renderer.

use crate::{Context, Result};
use ash::vk;

/// The colour aspect of mips `0..levels`, layer 0.
pub fn color_range(levels: u32) -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        base_mip_level: 0,
        level_count: levels,
        base_array_layer: 0,
        layer_count: 1,
    }
}

/// The colour aspect of one mip level, layer 0.
pub fn color_layers(mip: u32) -> vk::ImageSubresourceLayers {
    vk::ImageSubresourceLayers { aspect_mask: vk::ImageAspectFlags::COLOR, mip_level: mip, base_array_layer: 0, layer_count: 1 }
}

/// Conservative full barrier between two layouts (sync2, all commands) over mips `0..levels`.
pub fn barrier(d: &ash::Device, cb: vk::CommandBuffer, image: vk::Image, old: vk::ImageLayout, new: vk::ImageLayout, levels: u32) {
    let b = [vk::ImageMemoryBarrier2::default()
        .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
        .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
        .dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
        .dst_access_mask(vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE)
        .old_layout(old)
        .new_layout(new)
        .image(image)
        .subresource_range(color_range(levels))];
    unsafe { d.cmd_pipeline_barrier2(cb, &vk::DependencyInfo::default().image_memory_barriers(&b)) };
}

/// Allocate a command buffer from `pool`, record into it, submit on the graphics queue and wait.
pub fn submit_once(ctx: &Context, pool: vk::CommandPool, record: impl FnOnce(&ash::Device, vk::CommandBuffer)) -> Result<()> {
    let d = &ctx.device;
    unsafe {
        let cb = d.allocate_command_buffers(
            &vk::CommandBufferAllocateInfo::default().command_pool(pool).level(vk::CommandBufferLevel::PRIMARY).command_buffer_count(1),
        )?[0];
        d.begin_command_buffer(cb, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT))?;
        record(d, cb);
        d.end_command_buffer(cb)?;
        let fence = d.create_fence(&vk::FenceCreateInfo::default(), None)?;
        let cbs = [cb];
        let r = d
            .queue_submit(ctx.queue, &[vk::SubmitInfo::default().command_buffers(&cbs)], fence)
            .and_then(|_| d.wait_for_fences(&[fence], true, u64::MAX));
        d.destroy_fence(fence, None);
        d.free_command_buffers(pool, &cbs);
        Ok(r?)
    }
}
