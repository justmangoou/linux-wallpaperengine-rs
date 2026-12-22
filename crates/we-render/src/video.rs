//! Video wallpapers: the video becomes a scene with one image object that covers it, textured with `_video`, a texture
//! the renderer overwrites with every decoded frame. Present scaling, user properties and the rest of the pipeline then
//! work as for any scene.

use crate::gpu::{copy_staging_to_texture, Buffer, GpuImage};
use crate::textures::Decoded;
use crate::RenderOptions;
use ash::vk;
use gpu_allocator::MemoryLocation;
use std::rc::Rc;
use we_gpu::Context;
use we_scene::{Content, Vfs, Wallpaper};
use we_video::{Info, Player};

/// Name of the texture the frames go to.
pub const TEXTURE: &str = "_video";

pub struct Source {
    pub path: std::path::PathBuf,
    pub info: Info,
}

/// The scene of a video wallpaper (the video's own size is the scene's).
pub fn scene_wallpaper(vfs: &Vfs, w: &Wallpaper, info: Info) -> Result<Wallpaper, String> {
    let (vw, vh) = (info.width, info.height);
    vfs.insert_memory(
        "scene.json",
        serde_json::json!({
            "camera": {"center": "0 0 -1", "eye": "0 0 0", "up": "0 1 0"},
            "general": {
                "clearcolor": "0 0 0", "clearenabled": true, "cameraparallax": false,
                "orthogonalprojection": {"width": vw, "height": vh},
            },
            "objects": [{
                "id": 1, "name": "video", "image": "models/_video.json", "visible": true, "alpha": 1.0, "brightness": 1.0,
                "color": "1 1 1", "origin": format!("{} {} 0", vw as f32 / 2.0, vh as f32 / 2.0),
                "size": format!("{vw} {vh}"), "scale": "1 1 1", "angles": "0 0 0", "alignment": "center",
            }],
        })
        .to_string()
        .into_bytes(),
    );
    vfs.insert_memory("models/_video.json", br#"{"material":"materials/_video.json"}"#.to_vec());
    vfs.insert_memory(
        "materials/_video.json",
        serde_json::json!({"passes": [{
            "shader": "genericimage2", "blending": "normal", "cullmode": "nocull", "depthtest": "disabled",
            "depthwrite": "disabled", "textures": [TEXTURE],
        }]})
        .to_string()
        .into_bytes(),
    );
    let scene = we_scene::parse_scene(vfs, "scene.json", &w.properties).map_err(|e| e.to_string())?;
    Ok(Wallpaper { content: Content::Scene(Box::new(scene)), ..w.clone() })
}

/// The size frames are decoded at: what the output needs (cover scaling), never more than the video has.
pub fn target_size(info: Info, opts: &RenderOptions) -> (u32, u32) {
    let scale = opts.scale_for(info.width, info.height);
    let scaled = |v: u32| we_video::even((v as f32 * scale).round() as u32);
    (scaled(info.width), scaled(info.height))
}

/// How long to wait for the first frame: ffmpeg has to start, open the file and decode.
const FIRST_FRAME_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// A playing video wallpaper: the decoder, the texture its frames go to and the staging buffer they pass through.
pub struct VideoLayer<'c> {
    pub player: Player,
    texture: Rc<GpuImage<'c>>,
    staging: Buffer<'c>,
}

impl<'c> VideoLayer<'c> {
    /// Start decoding `source` into `texture` (created at [`target_size`]) and show the first frame at once instead of
    /// a black one.
    pub fn open(ctx: &'c Context, source: &Source, opts: &RenderOptions, texture: Rc<GpuImage<'c>>) -> Result<Self, String> {
        let (width, height) = target_size(source.info, opts);
        let player = Player::open(&source.path, width, height, Some(opts.hwdec.as_deref().unwrap_or("auto")))?;
        if (player.width, player.height) != (texture.width, texture.height) {
            return Err(format!(
                "the video texture is {}x{} but frames are {}x{}",
                texture.width, texture.height, player.width, player.height
            ));
        }
        let bytes = u64::from(texture.width) * u64::from(texture.height) * 4;
        let staging = Buffer::new(ctx, bytes, vk::BufferUsageFlags::TRANSFER_SRC, MemoryLocation::CpuToGpu, "video-staging")?;
        let layer = Self { player, texture, staging };
        if layer.player.wait_new_frame(FIRST_FRAME_TIMEOUT) {
            layer.upload_new_frame(ctx)?;
        } else {
            log::warn!("the video produced no frame yet");
        }
        Ok(layer)
    }

    /// Copy the newest decoded frame into the texture, if the decoder produced one since the last call.
    pub fn upload_new_frame(&self, ctx: &Context) -> Result<(), String> {
        if self.player.with_new_frame(|frame| self.staging.write(0, frame)).is_some() {
            copy_staging_to_texture(ctx, &self.texture, &self.staging)?;
        }
        Ok(())
    }
}

/// A black frame of `w`x`h`, the texture before the first decoded frame arrives.
pub fn blank(w: u32, h: u32) -> Decoded {
    Decoded::rgba8(w, h, [0, 0, 0, 255].repeat((w * h) as usize))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_follows_the_output() {
        let info = Info { width: 3840, height: 2160, fps: 30.0 };
        let o = |w, h, s| RenderOptions { output_size: (w, h), render_scale: s, ..Default::default() };
        assert_eq!(target_size(info, &o(1920, 1080, 0.0)), (1920, 1080));
        assert_eq!(target_size(info, &o(7680, 4320, 0.0)), (3840, 2160));
        assert_eq!(target_size(info, &o(100, 100, 0.0)), (960, 540));
        assert_eq!(target_size(info, &o(1920, 1080, 0.5)), (1920, 1080));
    }

    #[test]
    fn video_scene_parses() {
        let vfs = Vfs::new();
        let w = Wallpaper {
            title: String::new(),
            kind: "video".into(),
            workshop_id: "0".into(),
            properties: Default::default(),
            supports_audio_processing: false,
            content: Content::Video("a.mp4".into()),
        };
        let s = scene_wallpaper(&vfs, &w, Info { width: 1280, height: 720, fps: 30.0 }).unwrap();
        let Content::Scene(sc) = s.content else { panic!("not a scene") };
        assert_eq!((sc.camera.width, sc.camera.height, sc.objects.len()), (1280, 720, 1));
    }
}
