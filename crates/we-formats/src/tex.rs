//! `.tex` texture container (TEXV0005 / TEXI0001 / TEXB000x / TEXS000x).

use crate::{Error, Reader, Result};

/// Pixel format of a texture payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Argb8888,
    Rgb888,
    Rgb565,
    Dxt5,
    Dxt3,
    Dxt1,
    Rg88,
    R8,
    Rg1616f,
    R16f,
    Bc7,
    Rgba1010102,
    Rgba16161616f,
    Rgb161616f,
}

impl Format {
    fn from_u32(v: u32) -> Result<Self> {
        Ok(match v {
            0 => Self::Argb8888,
            1 => Self::Rgb888,
            2 => Self::Rgb565,
            4 => Self::Dxt5,
            6 => Self::Dxt3,
            7 => Self::Dxt1,
            8 => Self::Rg88,
            9 => Self::R8,
            10 => Self::Rg1616f,
            11 => Self::R16f,
            12 => Self::Bc7,
            13 => Self::Rgba1010102,
            14 => Self::Rgba16161616f,
            15 => Self::Rgb161616f,
            _ => return Err(Error::Format(format!("unknown texture format {v}"))),
        })
    }
}

pub mod flags {
    pub const NO_INTERPOLATION: u32 = 1;
    pub const CLAMP_UVS: u32 = 2;
    pub const IS_GIF: u32 = 4;
    pub const CLAMP_UVS_BORDER: u32 = 8;
    pub const VIDEO: u32 = 32;
    pub const ALPHA_CHANNEL_PRIORITY: u32 = 524_288;
}

#[derive(Debug, Clone)]
pub struct Mipmap {
    pub width: u32,
    pub height: u32,
    /// Decompressed payload: raw pixels/blocks for `free_image_format == -1`,
    /// otherwise an encoded image (PNG/JPEG/...) or an MP4 stream.
    pub data: Vec<u8>,
}

/// One frame of an animated texture or spritesheet.
#[derive(Debug, Clone)]
pub struct Frame {
    pub index: u32,
    pub time: f32,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// A parsed `.tex` file.
#[derive(Debug, Clone)]
pub struct Texture {
    pub container: u32, // 1..=4 from TEXB000N
    pub format: Format,
    pub flags: u32,
    pub texture_width: u32,
    pub texture_height: u32,
    pub width: u32,
    pub height: u32,
    /// FreeImage format id of embedded payload, -1 if raw pixels.
    pub free_image_format: i32,
    pub is_video_mp4: bool,
    /// Indexed as `images[image][mip]`.
    pub images: Vec<Vec<Mipmap>>,
    pub frames: Vec<Frame>,
}

impl Texture {
    /// Whether the texture is a GIF-style animation.
    pub fn is_animated(&self) -> bool {
        self.flags & flags::IS_GIF != 0
    }

    /// Parse the contents of a `.tex` file. LZ4-compressed mipmaps are decompressed.
    pub fn parse(data: &[u8]) -> Result<Self> {
        let mut r = Reader::new(data);

        expect_magic(&mut r, *b"TEXV0005")?;
        expect_magic(&mut r, *b"TEXI0001")?;
        let format = Format::from_u32(r.u32()?)?;
        let flags = r.u32()?;
        let texture_width = r.u32()?;
        let texture_height = r.u32()?;
        let width = r.u32()?;
        let height = r.u32()?;
        let _ = r.u32()?;

        let magic = r.take(9)?;
        let image_count = r.u32()?;
        let (mut fif, mut is_mp4) = (-1i32, false);
        let mut container;
        match &magic[..8] {
            b"TEXB0004" => {
                container = 4;
                fif = r.i32()?;
                is_mp4 = r.u32()? == 1;
                if fif == -1 && is_mp4 {
                    fif = 35; // FIF_MP4, upstream-private id
                }
                if fif != 35 {
                    container = 3;
                }
            }
            b"TEXB0003" => {
                container = 3;
                fif = r.i32()?;
            }
            b"TEXB0002" => container = 2,
            b"TEXB0001" => container = 1,
            m => return Err(Error::Format(format!("unknown container {:?}", String::from_utf8_lossy(m)))),
        }

        let mut images = Vec::with_capacity(image_count.min(4096) as usize);
        for _ in 0..image_count {
            let mips = r.u32()?;
            let mut v = Vec::with_capacity(mips.min(64) as usize);
            for _ in 0..mips {
                v.push(parse_mip(&mut r, container)?);
            }
            images.push(v);
        }

        let mut tex = Texture {
            container,
            format,
            flags,
            texture_width,
            texture_height,
            width,
            height,
            free_image_format: fif,
            is_video_mp4: is_mp4,
            images,
            frames: vec![],
        };

        if tex.is_animated() {
            tex.frames = parse_frames(&mut r)?;
        }
        Ok(tex)
    }
}

fn expect_magic(r: &mut Reader, want: [u8; 8]) -> Result<()> {
    let got = r.take(9)?;
    if got[..8] != want {
        return Err(Error::Format(format!("expected {}, got {:?}", String::from_utf8_lossy(&want), String::from_utf8_lossy(got))));
    }
    Ok(())
}

fn parse_mip(r: &mut Reader, container: u32) -> Result<Mipmap> {
    if container == 4 {
        let _ = r.u32()?;
        let _ = r.u32()?;
        let _json = r.cstring()?;
        let _ = r.u32()?;
    }
    let width = r.u32()?;
    let height = r.u32()?;

    let (mut compression, mut uncompressed) = (0u32, 0i32);
    if (2..=4).contains(&container) {
        compression = r.u32()?;
        uncompressed = r.i32()?;
    }
    let size = r.i32()?;
    if size < 0 {
        return Err(Error::Format("negative mipmap size".into()));
    }
    if compression == 0 {
        uncompressed = size;
    }
    let raw = r.take(size as usize)?;
    let data = if compression == 1 { lz4_flex::block::decompress(raw, uncompressed as usize)? } else { raw.to_vec() };
    Ok(Mipmap { width, height, data })
}

fn parse_frames(r: &mut Reader) -> Result<Vec<Frame>> {
    let magic = r.take(9)?;
    let version = match &magic[..8] {
        b"TEXS0001" => 1,
        b"TEXS0002" => 2,
        b"TEXS0003" => 3,
        m => return Err(Error::Format(format!("unknown animation block {:?}", String::from_utf8_lossy(m)))),
    };
    let count = r.u32()?;
    if version == 3 {
        let _gif_w = r.u32()?;
        let _gif_h = r.u32()?;
    }
    let mut frames = Vec::with_capacity(count.min(65536) as usize);
    for _ in 0..count {
        frames.push(if version == 1 {
            let index = r.u32()?;
            let time = r.f32()?;
            let x = r.u32()? as f32;
            let y = r.u32()? as f32;
            let width = r.u32()? as f32;
            let _ = r.u32()?;
            let _ = r.u32()?;
            let height = r.u32()? as f32;
            Frame { index, time, x, y, width, height }
        } else {
            let index = r.u32()?;
            let time = r.f32()?;
            let x = r.f32()?;
            let y = r.f32()?;
            let width = r.f32()?;
            let _w2 = r.f32()?;
            let _h2 = r.f32()?;
            let height = r.f32()?;
            Frame { index, time, x, y, width, height }
        });
    }
    Ok(frames)
}
