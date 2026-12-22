//! `.tex` loading: parse, decode to a Vulkan-uploadable form, cache by name.

use ash::vk;
use std::collections::HashMap;
use std::rc::Rc;
use we_formats::tex::{flags, Format, Texture};
use we_scene::Vfs;

#[derive(Debug)]
pub struct Decoded {
    pub format: vk::Format,
    /// (width, height, bytes) per mip level, largest first.
    pub mips: Vec<(u32, u32, Vec<u8>)>,
    pub flags: u32,
    /// (mip0 width, mip0 height, header width, header height) as used for `g_TextureNResolution`.
    pub resolution: [f32; 4],
    pub tex: (u32, u32),
    pub real: (u32, u32),
    pub animated: bool,
    pub format_id: u32,
    /// Spritesheet layout when the texture carries a frame table: (frames, cols, rows, duration).
    pub sheet: Option<(u32, u32, u32, f32)>,
}

impl Decoded {
    /// A single-level RGBA8 image of `w`x`h` that clamps at its edges.
    pub fn rgba8(w: u32, h: u32, bytes: Vec<u8>) -> Self {
        Self {
            format: vk::Format::R8G8B8A8_UNORM,
            mips: vec![(w, h, bytes)],
            flags: flags::CLAMP_UVS,
            resolution: [w as f32, h as f32, w as f32, h as f32],
            tex: (w, h),
            real: (w, h),
            animated: false,
            format_id: 0,
            sheet: None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct TexInfo {
    pub sheet: Option<(u32, u32, u32, f32)>,
    pub tex: (u32, u32),
    pub real: (u32, u32),
    pub flags: u32,
    pub animated: bool,
    pub format_id: u32,
}

fn format_id(f: Format) -> u32 {
    match f {
        Format::Argb8888 => 0,
        Format::Rgb888 => 1,
        Format::Rgb565 => 2,
        Format::Dxt5 => 4,
        Format::Dxt3 => 6,
        Format::Dxt1 => 7,
        Format::Rg88 => 8,
        Format::R8 => 9,
        Format::Rg1616f => 10,
        Format::R16f => 11,
        Format::Bc7 => 12,
        Format::Rgba1010102 => 13,
        Format::Rgba16161616f => 14,
        Format::Rgb161616f => 15,
    }
}

pub fn decode(t: &Texture) -> Result<Decoded, String> {
    let mips_src = t.images.first().ok_or("texture without images")?;
    let is_video = t.is_video_mp4 || t.flags & flags::VIDEO != 0;
    let embedded = t.free_image_format != -1;
    let (vkfmt, mips) = if is_video {
        // Video textures hold an mp4 payload; only its first frame is shown.
        let m = mips_src.first().ok_or("video texture without data")?;
        let img = video_first_frame(&m.data)?;
        (vk::Format::R8G8B8A8_UNORM, vec![(img.width(), img.height(), img.into_raw())])
    } else if embedded {
        let mut out = vec![];
        for m in mips_src {
            let img = image::load_from_memory(&m.data).map_err(|e| format!("embedded image: {e}"))?.to_rgba8();
            out.push((img.width(), img.height(), img.into_raw()));
        }
        (vk::Format::R8G8B8A8_UNORM, out)
    } else {
        let mut out = vec![];
        let fmt = match t.format {
            Format::Argb8888 => vk::Format::R8G8B8A8_UNORM,
            Format::R8 => vk::Format::R8_UNORM,
            Format::Rg88 => vk::Format::R8G8_UNORM,
            Format::Dxt1 => vk::Format::BC1_RGBA_UNORM_BLOCK,
            Format::Dxt3 => vk::Format::BC2_UNORM_BLOCK,
            Format::Dxt5 => vk::Format::BC3_UNORM_BLOCK,
            Format::Bc7 => vk::Format::BC7_UNORM_BLOCK,
            Format::R16f => vk::Format::R16_SFLOAT,
            Format::Rg1616f => vk::Format::R16G16_SFLOAT,
            Format::Rgba16161616f => vk::Format::R16G16B16A16_SFLOAT,
            Format::Rgb888 => vk::Format::R8G8B8A8_UNORM,
            f => return Err(format!("unsupported texture format {f:?}")),
        };
        for m in mips_src {
            if t.format == Format::Rgb888 {
                let mut rgba = Vec::with_capacity(m.data.len() / 3 * 4);
                for px in m.data.as_chunks::<3>().0 {
                    rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
                }
                out.push((m.width, m.height, rgba));
            } else {
                out.push((m.width, m.height, m.data.clone()));
            }
        }
        (fmt, out)
    };
    let (mw, mh) = (mips[0].0, mips[0].1);
    let sheet = t.frames.first().and_then(|f0| {
        if f0.width <= 0.0 || f0.height <= 0.0 {
            return None;
        }
        let cols = (t.texture_width as f32 / f0.width).round() as u32;
        let rows = (t.texture_height as f32 / f0.height).round() as u32;
        let n = t.frames.len() as u32;
        // a grid that cannot hold every frame is a GIF-style animation, not a spritesheet
        (cols * rows >= n && n > 1).then(|| (n, cols, rows, t.frames.iter().map(|f| f.time).sum()))
    });
    let animated = t.is_animated();
    let resolution = if animated {
        [t.texture_width as f32, t.texture_height as f32, t.width as f32, t.height as f32]
    } else if embedded {
        [mw as f32, mh as f32, t.width as f32, t.height as f32]
    } else {
        [t.texture_width as f32, t.texture_height as f32, t.width as f32, t.height as f32]
    };
    Ok(Decoded {
        format: vkfmt,
        mips,
        flags: t.flags,
        resolution,
        tex: (mw, mh),
        real: (t.width, t.height),
        animated,
        format_id: format_id(t.format),
        sheet,
    })
}

/// First frame of an mp4 payload, decoded with the system `ffmpeg`.
fn video_first_frame(mp4: &[u8]) -> Result<image::RgbaImage, String> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut child = Command::new("ffmpeg")
        .args(["-v", "error", "-i", "pipe:0", "-frames:v", "1", "-f", "image2pipe", "-vcodec", "png", "pipe:1"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("video texture needs ffmpeg in PATH: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("ffmpeg stdin")?;
    let data = mp4.to_vec();
    // feed on a thread: ffmpeg may exit after the first frame and close the pipe early
    let feeder = std::thread::spawn(move || {
        let _ = stdin.write_all(&data);
    });
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    let _ = feeder.join();
    image::load_from_memory(&out.stdout).map(|i| i.to_rgba8()).map_err(|e| format!("ffmpeg produced no frame: {e}"))
}

/// Name -> parsed texture, loaded lazily from the VFS.
pub struct TextureStore<'v> {
    vfs: &'v Vfs,
    cache: HashMap<String, Option<Rc<Decoded>>>,
}

impl<'v> TextureStore<'v> {
    pub fn vfs(&self) -> &'v Vfs {
        self.vfs
    }

    pub fn new(vfs: &'v Vfs) -> Self {
        Self { vfs, cache: HashMap::new() }
    }

    /// Register a generated texture (text objects) under `name`.
    pub fn insert(&mut self, name: &str, d: Decoded) {
        self.cache.insert(name.to_string(), Some(Rc::new(d)));
    }

    pub fn get(&mut self, name: &str) -> Option<Rc<Decoded>> {
        if let Some(c) = self.cache.get(name) {
            return c.clone();
        }
        let loaded = self
            .vfs
            .read_texture(name)
            .ok()
            .and_then(|b| Texture::parse(&b).map_err(|e| log::warn!("texture {name}: {e}")).ok())
            .and_then(|t| decode(&t).map_err(|e| log::warn!("texture {name}: {e}")).ok())
            .map(Rc::new);
        self.cache.insert(name.to_string(), loaded.clone());
        loaded
    }

    pub fn info(&mut self, name: &str) -> Option<TexInfo> {
        let d = self.get(name)?;
        let real = if d.animated { (d.resolution[2] as u32, d.resolution[3] as u32) } else { d.real };
        Some(TexInfo { sheet: d.sheet, tex: d.tex, real, flags: d.flags, animated: d.animated, format_id: d.format_id })
    }
}
