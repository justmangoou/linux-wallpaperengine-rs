//! GPU side of particle rendering: vertex building, pipelines and draw recording.

use super::*;
use crate::particles::{model_matrix, Link, ParticlePlan};
use crate::rope::{self, RopeParams, RopePoint, TrailParams, Trails, ROPE_FLOATS};
use crate::uniforms::U;
use glam::camera::rh::{proj::opengl, view::look_at_mat4};
use glam::{Vec3, Vec4};
use we_particles::{Drive, RendererKind, SpriteSheet, System};
use we_scene::Value;

pub(crate) struct PreparedParticle<'c> {
    pub plan: usize,
    pub system: System,
    pub prog: Rc<ProgramGpu>,
    pub pipeline: vk::Pipeline,
    pub sources: Vec<SamplerSource<'c>>,
    pub vbuf: Buffer<'c>,
    pub ibuf: Buffer<'c>,
    pub instances: u32,
    pub last_time: f32,
    pub reads_scene: bool,
    /// Resolution vector of the particle texture (slot 0).
    pub tex0_res: Option<[f32; 4]>,
    /// For a child system: index (in `Renderer::particles`) of the parent, how it is driven, event probability.
    pub parent: Option<(usize, Link, f32)>,
    /// Rope renderer: how the ribbon is built (`instances` then counts indices instead of particles).
    pub rope: Option<RopeParams>,
    /// `ropetrail`: the particles' histories, and how far the next snapshot is (0..1).
    pub trails: Trails,
    pub trail_offset: f32,
}

/// Most particles a system keeps alive, whatever the scene's count override asks for.
const MAX_PARTICLES: usize = 20_000;
/// The camera of a perspective particle system looks at the origin from this far away, with this field of view.
const PERSPECTIVE_EYE_Z: f32 = 1000.0;
const PERSPECTIVE_FOV_DEGREES: f32 = 50.0;

impl<'c> Renderer<'c> {
    /// The rope renderer settings of a particle plan (`None`: it draws sprites).
    fn rope_params(pp: &ParticlePlan) -> Option<RopeParams> {
        let RendererKind::Rope { subdivision, uv_scale, uv_scrolling, uv_smoothing, trail, segments, length } = pp.def.renderer else {
            return None;
        };
        Some(RopeParams {
            subdivision: subdivision as usize,
            uv_scale,
            uv_scrolling,
            uv_smoothing,
            uniform_lifetimes: pp.def.uniform_lifetimes(),
            trail: trail.then(|| TrailParams { segments: segments as usize, interval: length / segments as f32 }),
        })
    }

    /// The shader combos of a particle plan, with the ones the textures imply.
    fn particle_combos(pp: &ParticlePlan, vfs: &Vfs, store: &mut TextureStore) -> BTreeMap<String, i32> {
        let mut combos = pp.combos.clone();
        if std::env::var_os("WE_DEBUG_NO_REFRACT").is_some() {
            combos.remove("REFRACT");
        }
        if let Some(format @ (TEX_FORMAT_RG88 | TEX_FORMAT_R8)) = pp.textures.get(&0).and_then(|n| store.info(n)).map(|t| t.format_id) {
            combos.insert("TEX0FORMAT".into(), format as i32);
        }
        for (slot, c) in we_shader::sampler_combos(&VfsShaders(vfs), &pp.shader) {
            if !combos.keys().any(|k| k.eq_ignore_ascii_case(&c)) && pp.textures.contains_key(&(slot as i32)) {
                combos.insert(c, 1);
            }
        }
        combos
    }

    /// What every sampler of a particle draw reads, and whether one of them reads the scene.
    fn particle_sources(
        &mut self,
        store: &mut TextureStore,
        caches: &mut Caches<'c>,
        pp: &ParticlePlan,
        prog: &ProgramGpu,
    ) -> (Vec<SamplerSource<'c>>, bool) {
        let mut reads_scene = false;
        let mut sources = vec![];
        for sampler in &prog.samplers {
            let name = pp.textures.get(&(sampler.slot as i32)).cloned().or_else(|| sampler.default_texture.clone()).unwrap_or_default();
            let source = if name == "_rt_FullFrameBuffer" || name == "_rt_MipMappedFrameBuffer" {
                reads_scene = true;
                Some(Src::Fbo(self.snapshot))
            } else if name.starts_with("_rt_") || name.starts_with("_alias_") {
                self.fbo_names.get(&fbo_key("g", &name)).copied().map(Src::Fbo)
            } else if name.is_empty() {
                None
            } else {
                self.file_texture(store, &mut caches.textures, &name).map(Src::File)
            };
            sources.push(SamplerSource { binding: sampler.binding, slot: sampler.slot, source: source.unwrap_or(Src::White) });
        }
        (sources, reads_scene)
    }

    /// The vertex and index buffers of a particle system with room for `max` particles.
    fn particle_buffers(&self, rope: Option<&RopeParams>, max: usize) -> Result<(Buffer<'c>, Buffer<'c>)> {
        let (vertex_bytes, indices): (usize, Vec<u32>) = match rope {
            Some(r) => {
                let quads = r.quads(max).max(1);
                let indices = (0..quads as u32).flat_map(|q| [0, 1, 2, 2, 3, 0].map(|i| q * 4 + i)).collect();
                (quads * 4 * ROPE_FLOATS * 4, indices)
            }
            // one quad, drawn once per particle (the vertex shader derives the corner from gl_VertexIndex)
            None => (max * SPRITE_FLOATS * 4, vec![0, 1, 2, 2, 3, 0]),
        };
        let vertices = Buffer::new(
            self.ctx,
            vertex_bytes as u64,
            vk::BufferUsageFlags::VERTEX_BUFFER,
            gpu_allocator::MemoryLocation::CpuToGpu,
            "particle-vertices",
        )?;
        let index_buffer = Buffer::new(
            self.ctx,
            (indices.len() * 4) as u64,
            vk::BufferUsageFlags::INDEX_BUFFER,
            gpu_allocator::MemoryLocation::CpuToGpu,
            "particle-indices",
        )?;
        index_buffer.write(0, &indices.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>());
        Ok((vertices, index_buffer))
    }

    /// Build GPU state for every particle plan. Particles with unsupported renderers or shaders
    /// that fail to compile are skipped with a warning.
    pub(crate) fn prepare_particles(&mut self, vfs: &Vfs, store: &mut TextureStore, caches: &mut Caches<'c>) -> Result<()> {
        let plan = self.plan.clone();
        // plan index -> index in `self.particles`, for the children to find their parent
        let mut prepared_of: HashMap<usize, usize> = HashMap::new();
        for (plan_index, pp) in plan.particles.iter().enumerate() {
            // a child needs its parent: if the parent was skipped (unsupported renderer, shader error), so is the child
            let parent = match pp.link {
                Some((parent_plan, kind, prob)) => match prepared_of.get(&parent_plan) {
                    Some(&k) => Some((k, kind, prob)),
                    None => continue,
                },
                None => None,
            };
            let rope = Self::rope_params(pp);
            let combos = Self::particle_combos(pp, vfs, store);
            let prog = match self.program(vfs, &mut caches.programs, &pp.shader, &combos) {
                Ok(p) => p,
                Err(e) => {
                    log::warn!("particle {} ({}): {e}", pp.id, pp.name);
                    self.stats.particles_skipped.push(format!("{} {}: {}", pp.id, pp.name, e.lines().next().unwrap_or("")));
                    continue;
                }
            };
            let layout = if rope.is_some() { VLayout::ParticleRope } else { VLayout::ParticleSprite };
            let pipeline = self.pipeline_with(&prog, pp.blending, we_scene::Culling::Disable, false, layout, false)?;
            self.pipelines.push(pipeline);
            let (sources, reads_scene) = self.particle_sources(store, caches, pp, &prog);

            let max = ((pp.def.max_count as f32 * pp.overrides.count.max(0.0)).round() as usize).clamp(1, MAX_PARTICLES);
            let (vbuf, ibuf) = self.particle_buffers(rope.as_ref(), max)?;

            let sheet = pp.sheet.map(|(frames, duration, _, _)| SpriteSheet { frames, duration });
            let screen = glam::Vec2::new(self.plan.width as f32, self.plan.height as f32);
            let system = if parent.is_some() {
                System::new_child(pp.def.clone(), pp.overrides, pp.origin, screen, sheet, pp.seed)
            } else {
                System::new(pp.def.clone(), pp.overrides, pp.origin, screen, sheet, pp.seed)
            };
            if let Some((k, kind, _)) = parent {
                let ps = &mut self.particles[k].system;
                ps.track_events(kind == Link::Spawn, kind == Link::Death);
            }
            prepared_of.insert(plan_index, self.particles.len());
            self.particles.push(PreparedParticle {
                plan: plan_index,
                system,
                prog,
                pipeline,
                sources,
                vbuf,
                ibuf,
                instances: 0,
                last_time: 0.0,
                reads_scene,
                tex0_res: pp.textures.values().next().and_then(|n| store.get(n)).map(|d| d.resolution),
                parent,
                rope,
                trails: Trails::default(),
                trail_offset: 0.0,
            });
            self.stats.particles_rendered += 1;
        }
        Ok(())
    }

    /// Advance the simulation of particle system `k` to `time` and rebuild its vertex buffer.
    fn update_particles(&mut self, k: usize, time: f32) {
        let pp = &self.plan.particles[self.particles[k].plan];
        let sheet_frames = pp.sheet.map(|s| s.0).unwrap_or(0);
        let randomframe = pp.def.animation_mode == "randomframe";
        // what the parent did since it was last updated (parents precede their children in draw order)
        let drive = self.particles[k].parent.map(|(pk, kind, prob)| {
            let ps = &self.particles[pk].system;
            match kind {
                Link::Spawn => (kind, ps.spawned.clone(), vec![], prob),
                Link::Death => (kind, ps.died.clone(), vec![], prob),
                Link::Follow => (kind, vec![], ps.positions(), prob),
            }
        });
        let pt = &mut self.particles[k];
        let mut remaining = (time - pt.last_time).clamp(0.0, 60.0);
        pt.last_time = time;
        // the events of the previous frame have been consumed by now
        pt.system.clear_events();
        while remaining > 1e-6 {
            // a normal frame (<= 50 ms) is a single step; long catch-ups run in 1/30 s steps
            let dt = if remaining <= 0.05 { remaining } else { remaining.min(1.0 / 30.0) };
            match &drive {
                Some((Link::Follow, _, at, _)) => pt.system.emit_external(Drive::Follow(at), dt),
                Some((_, ev, _, prob)) => pt.system.emit_external(Drive::Events(ev, *prob), dt),
                None => {}
            }
            pt.system.update(dt, None);
            if let Some(t) = pt.rope.as_ref().and_then(|r| r.trail) {
                // snapshots are taken per simulation step, so a long catch-up still leaves a proper history
                let live = pt.system.particles.iter().filter(|p| p.position.is_finite()).map(|p| (p.uid, p.position));
                pt.trail_offset = pt.trails.advance(dt, t, live);
            }
            remaining -= dt;
        }
        match pt.rope.as_ref().map(|rope| rope.trail.is_some()) {
            Some(true) => Self::build_trail_vertices(pt, time),
            Some(false) => Self::build_rope_vertices(pt, time),
            None => Self::build_sprite_vertices(pt, sheet_frames, randomframe),
        }
    }

    /// `ropetrail`: a ribbon of history for every particle.
    fn build_trail_vertices(pt: &mut PreparedParticle<'c>, time: f32) {
        let rope = pt.rope.as_ref().expect("a rope system");
        let trail = rope.trail.expect("a trail");
        let live = pt.system.particles.iter().filter(|p| p.position.is_finite() && p.size.is_finite());
        let out = pt.vbuf.mapped_f32();
        let room = out.len() / ROPE_FLOATS / 4;
        let (mut quads, mut points) = (0usize, vec![]);
        for p in live {
            if quads + trail.segments * rope.subdivision.max(1) > room {
                break;
            }
            let now = RopePoint { pos: p.position, size: p.size, color: Vec4::new(p.color.x, p.color.y, p.color.z, p.alpha) };
            pt.trails.points(p.uid, now, &mut points);
            quads += rope::build(&points, rope, time, &mut out[quads * 4 * ROPE_FLOATS..]);
        }
        pt.instances = (quads * 6) as u32;
    }

    /// `rope`: one ribbon through all live particles.
    fn build_rope_vertices(pt: &mut PreparedParticle<'c>, time: f32) {
        let rope = pt.rope.as_ref().expect("a rope system");
        let points: Vec<RopePoint> = pt
            .system
            .particles
            .iter()
            .filter(|p| p.position.is_finite() && p.size.is_finite())
            .map(|p| RopePoint { pos: p.position, size: p.size, color: Vec4::new(p.color.x, p.color.y, p.color.z, p.alpha) })
            .collect();
        let out = pt.vbuf.mapped_f32();
        let room = out.len() / (4 * ROPE_FLOATS);
        let points = &points[..points.len().min(room / rope.subdivision.max(1) + 1)];
        let quads = rope::build(points, rope, time, out);
        pt.instances = (quads * 6) as u32;
    }

    /// `sprite`: one record per live particle, written straight into the mapped vertex buffer.
    fn build_sprite_vertices(pt: &mut PreparedParticle<'c>, sheet_frames: u32, randomframe: bool) {
        let out = pt.vbuf.mapped_f32();
        let capacity = out.len() / SPRITE_FLOATS;
        let mut n = 0usize;
        for p in pt.system.particles.iter() {
            if n >= capacity {
                break;
            }
            if !p.position.is_finite() || !p.size.is_finite() || p.size <= 0.0 || p.size > 10_000.0 || p.alpha <= 0.0 {
                continue;
            }
            let mut life = p.life_pos();
            if sheet_frames > 0 && p.frame >= 0.0 {
                life = if randomframe { (p.frame + 0.5) / sheet_frames as f32 } else { p.frame / sheet_frames as f32 };
            }
            out[n * SPRITE_FLOATS..(n + 1) * SPRITE_FLOATS].copy_from_slice(&[
                p.position.x,
                p.position.y,
                p.position.z,
                p.rotation.z,
                p.size,
                p.color.x,
                p.color.y,
                p.color.z,
                p.alpha,
                p.velocity.x,
                p.velocity.y,
                p.velocity.z,
                life,
                p.rotation.x,
                p.rotation.y,
            ]);
            n += 1;
        }
        pt.instances = n as u32;
    }

    /// `g_RenderVar0` and `g_RenderVar1`: what the particle vertex shaders read about the renderer and the sprite sheet.
    fn render_vars(&self, k: usize, pp: &ParticlePlan) -> (Vec4, Vec4) {
        let (trail_len, trail_max, trail_min) = match pp.def.renderer {
            RendererKind::SpriteTrail { length, max_length, min_length } => (length, max_length, min_length),
            // ropetrail: segment count, -, how far the next snapshot is; the maximum count goes in .w below
            RendererKind::Rope { trail: true, segments, .. } => (segments as f32, 0.0, self.particles[k].trail_offset),
            _ => (0.0, 0.0, 0.0),
        };
        let trail_w = match pp.def.renderer {
            RendererKind::Rope { trail: true, segments, .. } => segments as f32,
            _ => 0.0,
        };
        let tex0 = self.particles[k].tex0_res;
        let ratio = tex0.map(|r| if r[0] > 0.0 { r[1] / r[0] } else { 1.0 }).unwrap_or(1.0);
        let render_var0 = Vec4::new(trail_len, trail_max, trail_min, trail_w);
        match pp.sheet {
            Some((frames, _, cols, rows)) => {
                let (fw, fh) = (1.0 / cols as f32, 1.0 / rows as f32);
                let atlas = tex0.unwrap_or([1.0; 4]);
                let r = if atlas[0] > 0.0 { (atlas[1] * fh) / (atlas[0] * fw) } else { 1.0 };
                (render_var0, Vec4::new(fw, fh, frames as f32, r))
            }
            None => (render_var0, Vec4::new(0.0, 0.0, 0.0, ratio)),
        }
    }

    /// Record the draw of particle system `k` into the scene buffer.
    pub(crate) fn record_particle(&mut self, cb: vk::CommandBuffer, k: usize, time: f32) -> Result<()> {
        let plan = self.plan.clone();
        let pp: &ParticlePlan = &plan.particles[self.particles[k].plan];
        if !pp.visible.resolve(&self.props).as_bool() {
            return Ok(());
        }
        let t0 = std::time::Instant::now();
        self.update_particles(k, time);
        if self.timing {
            log::info!(
                "  particle {} update {:.3} ms ({} live)",
                pp.id,
                t0.elapsed().as_secs_f64() * 1e3,
                self.particles[k].system.particles.len()
            );
        }
        if self.particles[k].instances == 0 {
            return Ok(());
        }
        let d = &self.ctx.device;
        let (prog, pipeline, sources, reads_scene) = {
            let p = &self.particles[k];
            (p.prog.clone(), p.pipeline, p.sources.clone(), p.reads_scene)
        };

        if reads_scene {
            self.copy_scene_to_snapshot(cb);
        }
        for sampler in &sources {
            transition(d, cb, self.src_image(&sampler.source), vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
        }
        let scene_id = self.scene_fbo;
        transition(d, cb, &self.fbos[scene_id], vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);

        // the scene's orthographic camera, or the particle system's own perspective one
        let model = Mat4::from_translation(self.parallax.particle_offset(pp.parallax_depth)) * model_matrix(pp);
        let view_projection = if pp.perspective {
            let (w, h) = (self.plan.width as f32, self.plan.height as f32);
            opengl::perspective(PERSPECTIVE_FOV_DEGREES.to_radians(), w / h, 0.01, 10_000.0)
                * look_at_mat4(Vec3::new(0.0, 0.0, PERSPECTIVE_EYE_Z), Vec3::ZERO, Vec3::Y)
        } else {
            self.plan.view_projection
        };
        let (render_var0, render_var1) = self.render_vars(k, pp);
        let v3 = |v: Vec3| U::V(Value::Vec3(v.to_array()));
        let v4 = |v: Vec4| U::V(Value::Vec4(v.to_array()));
        let extra = vec![
            ("g_ViewProjectionMatrix", U::M4(view_projection)),
            ("g_ModelMatrixInverse", U::M4(model.inverse())),
            ("g_OrientationUp", v3(Vec3::Y)),
            ("g_OrientationRight", v3(Vec3::X)),
            ("g_OrientationForward", v3(Vec3::Z)),
            ("g_ViewUp", v3(Vec3::Y)),
            ("g_ViewRight", v3(Vec3::X)),
            ("g_ViewForward", v3(-Vec3::Z)),
            ("g_EyePosition", v3(Vec3::new(0.0, 0.0, PERSPECTIVE_EYE_Z))),
            ("g_RenderVar0", v4(render_var0)),
            ("g_RenderVar1", v4(render_var1)),
        ];

        let frame = Frame {
            audio: self.bands,
            time,
            ambient: self.plan.ambient,
            skylight: self.plan.skylight,
            brightness: 1.0,
            alpha: 1.0,
            color: [1.0; 3],
            mvp: view_projection * model,
            model,
            scene_size: Vec2::new(self.plan.width as f32, self.plan.height as f32),
            tex_res: self.texture_resolutions(&sources),
            extra,
        };
        let set = self.make_set(&prog, &pp.constants, &frame, &sources)?;

        let scene = &self.fbos[scene_id];
        let pt = &self.particles[k];
        begin_draw(d, cb, scene.view, (scene.width, scene.height), vk::AttachmentLoadOp::LOAD, pipeline);
        unsafe {
            d.cmd_bind_descriptor_sets(cb, vk::PipelineBindPoint::GRAPHICS, prog.pipe_layout, 0, &[set], &[]);
            d.cmd_bind_vertex_buffers(cb, 0, &[pt.vbuf.buffer], &[0]);
            d.cmd_bind_index_buffer(cb, pt.ibuf.buffer, 0, vk::IndexType::UINT32);
            if pt.rope.is_some() {
                d.cmd_draw_indexed(cb, pt.instances, 1, 0, 0, 0);
            } else {
                d.cmd_draw_indexed(cb, 6, pt.instances, 0, 0, 0);
            }
            d.cmd_end_rendering(cb);
        }
        self.stats.passes += 1;
        Ok(())
    }
}
