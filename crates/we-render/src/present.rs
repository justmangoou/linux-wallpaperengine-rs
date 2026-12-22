//! Final present pass: map the scene buffer onto an output of any size with the upstream
//! scaling rules. The result lives in an RGBA8 offscreen image that callers either read back
//! (screenshots) or blit into a swapchain image (windows / layer surfaces).

use super::*;

pub struct Presenter<'c> {
    ctx: &'c Context,
    prog: ProgramGpu,
    pipeline: vk::Pipeline,
    _pos: Buffer<'c>,
    _tex: Buffer<'c>,
    pos_buf: vk::Buffer,
    tex_buf: vk::Buffer,
    pool: vk::DescriptorPool,
    set: vk::DescriptorSet,
    pub out: we_gpu::OffscreenTarget<'c>,
    pub width: u32,
    pub height: u32,
}

const PRESENT_VS: &[u8] = b"uniform mat4 g_ModelViewProjectionMatrix;\nattribute vec3 a_Position;\nattribute vec2 a_TexCoord;\nvarying vec2 v_TexCoord;\nvoid main() {\n gl_Position = vec4(a_Position, 1.0);\n v_TexCoord = a_TexCoord;\n}\n";
const PRESENT_FS: &[u8] = b"uniform sampler2D g_Texture0;\nvarying vec2 v_TexCoord;\nvoid main() {\n gl_FragColor = vec4(texSample2D(g_Texture0, v_TexCoord).rgb, 1.0);\n}\n";

impl<'c> Renderer<'c> {
    /// What the next presenters show outside the scene (see [`crate::Clamp`]).
    pub fn set_present_clamp(&mut self, clamp: crate::Clamp) {
        self.present_clamp = clamp;
    }

    /// Build a present pass for an output of `width`x`height`.
    pub fn presenter(&mut self, width: u32, height: u32, scaling: Scaling) -> Result<Presenter<'c>> {
        self.presenter_region(width, height, scaling, None)
    }

    /// Like [`Self::presenter`], for one output of a wallpaper spanned over several: the scene is scaled onto a
    /// `canvas` (as set with `set_output`) and this output shows the `offset`/`width`x`height` part of it.
    pub fn presenter_region(
        &mut self,
        width: u32,
        height: u32,
        scaling: Scaling,
        span: Option<((u32, u32), (u32, u32))>,
    ) -> Result<Presenter<'c>> {
        let ctx = self.ctx;
        let d = &ctx.device;
        let mut files = std::collections::HashMap::new();
        files.insert("shaders/we_present.vert".to_string(), PRESENT_VS.to_vec());
        files.insert("shaders/we_present.frag".to_string(), PRESENT_FS.to_vec());
        let prog = self.build_program_src(&we_shader::MapSource(files), "we_present", &BTreeMap::new())?;
        let pipeline = self.pipeline(&prog, Blending::Normal, Culling::Disable, false, false)?;

        let uv = match span {
            None => present_uvs(scaling, width as f32, height as f32, self.plan.width as f32, self.plan.height as f32),
            Some((canvas, offset)) => region_uvs(
                present_uvs(scaling, canvas.0 as f32, canvas.1 as f32, self.plan.width as f32, self.plan.height as f32),
                canvas,
                offset,
                (width, height),
            ),
        };
        let (u0, u1, vt, vb) = (uv[0], uv[1], uv[2], uv[3]);
        let pos = Self::vbuf(ctx, &[-1.0, -1.0, 0.0, 1.0, -1.0, 0.0, -1.0, 1.0, 0.0, -1.0, 1.0, 0.0, 1.0, -1.0, 0.0, 1.0, 1.0, 0.0])?;
        let tex = Self::vbuf(ctx, &[u0, vt, u1, vt, u0, vb, u0, vb, u1, vt, u1, vb])?;
        let out = we_gpu::OffscreenTarget::new(ctx, width, height).map_err(vkerr)?;

        let sizes = [
            vk::DescriptorPoolSize { ty: vk::DescriptorType::COMBINED_IMAGE_SAMPLER, descriptor_count: 1 },
            vk::DescriptorPoolSize { ty: vk::DescriptorType::UNIFORM_BUFFER, descriptor_count: 1 },
        ];
        let pool = unsafe { d.create_descriptor_pool(&vk::DescriptorPoolCreateInfo::default().max_sets(1).pool_sizes(&sizes), None) }
            .map_err(vkerr)?;
        let layouts = [prog.set_layout];
        let set =
            unsafe { d.allocate_descriptor_sets(&vk::DescriptorSetAllocateInfo::default().descriptor_pool(pool).set_layouts(&layouts)) }
                .map_err(vkerr)?[0];
        let sampler = self.samplers.get(ctx, self.present_clamp.tex_flags(), false);
        let scene = &self.fbos[self.scene_fbo];
        let img_info =
            [vk::DescriptorImageInfo { sampler, image_view: scene.view, image_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL }];
        let binding = prog.samplers.first().map(|s| s.binding).ok_or("present shader has no sampler")?;
        unsafe {
            d.update_descriptor_sets(
                &[vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(binding)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(&img_info)],
                &[],
            )
        };
        let (pos_buf, tex_buf) = (pos.buffer, tex.buffer);
        Ok(Presenter { ctx, prog, pipeline, _pos: pos, _tex: tex, pos_buf, tex_buf, pool, set, out, width, height })
    }
}

impl<'c> Presenter<'c> {
    /// Record the present draw. Afterwards `out.image` is in `TRANSFER_SRC_OPTIMAL`.
    pub fn record(&self, r: &Renderer<'c>, cb: vk::CommandBuffer) {
        let d = &self.ctx.device;
        let scene = &r.fbos[r.scene_fbo];
        let out = &self.out;
        unsafe {
            transition(d, cb, scene, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
            barrier(d, cb, out.image, vk::ImageLayout::UNDEFINED, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL, 1);
            begin_draw(d, cb, out.view, (self.width, self.height), vk::AttachmentLoadOp::DONT_CARE, self.pipeline);
            d.cmd_bind_descriptor_sets(cb, vk::PipelineBindPoint::GRAPHICS, self.prog.pipe_layout, 0, &[self.set], &[]);
            d.cmd_bind_vertex_buffers(cb, 0, &[self.pos_buf, self.tex_buf], &[0, 0]);
            d.cmd_draw(cb, 6, 1, 0, 0);
            d.cmd_end_rendering(cb);
            barrier(d, cb, out.image, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, 1);
        }
    }
}

impl Drop for Presenter<'_> {
    fn drop(&mut self) {
        let d = &self.ctx.device;
        unsafe {
            let _ = d.device_wait_idle();
            d.destroy_descriptor_pool(self.pool, None);
            d.destroy_pipeline(self.pipeline, None);
            d.destroy_pipeline_layout(self.prog.pipe_layout, None);
            d.destroy_descriptor_set_layout(self.prog.set_layout, None);
            d.destroy_shader_module(self.prog.vs, None);
            d.destroy_shader_module(self.prog.fs, None);
        }
    }
}
