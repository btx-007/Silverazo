//! Pictures whose values are not limited to 0..1 (merged scenes): 32-bit float TIFF and OpenEXR, both in
//! linear light. [`crate::load`] keeps refusing them; these functions are for apps that can use them.

use crate::{Format, Metadata};
use anyhow::{bail, Context, Result};
use azo_core::ImageF32;
use half::f16;
use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

/// A float file type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FloatFormat {
    /// 32-bit float TIFF.
    Tiff,
    /// OpenEXR.
    Exr,
}

impl FloatFormat {
    /// `.tif` / `.tiff` or `.exr`.
    pub fn from_path(path: &Path) -> Result<Self> {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        Ok(match ext.as_str() {
            "tif" | "tiff" => FloatFormat::Tiff,
            "exr" => FloatFormat::Exr,
            _ => bail!("unsupported file type '.{ext}' (use .tif or .exr)"),
        })
    }
}

/// True for an EXR file and for a TIFF that stores floating-point samples.
pub fn is_float_file(path: &Path) -> bool {
    match FloatFormat::from_path(path) {
        Ok(FloatFormat::Exr) => true,
        Ok(FloatFormat::Tiff) => tiff_is_float(path).unwrap_or(false),
        Err(_) => false,
    }
}

fn tiff_is_float(path: &Path) -> Result<bool> {
    let f = File::open(path)?;
    let mut d = tiff::decoder::Decoder::new(std::io::BufReader::new(f))?;
    let fmt = d
        .find_tag_unsigned_vec::<u16>(tiff::tags::Tag::SampleFormat)?
        .unwrap_or_default();
    Ok(fmt.first() == Some(&3))
}

/// Opens a float TIFF (16 or 32 bits, grey, RGB or RGBA) or an EXR (first RGB(A) layer) as linear RGB.
/// Values above 1 are kept; anything that is not a number becomes 0.
pub fn load_float(path: &Path) -> Result<(ImageF32, Metadata)> {
    let (mut img, meta) = match FloatFormat::from_path(path)? {
        FloatFormat::Tiff => read_float_tiff(path)?,
        FloatFormat::Exr => (read_exr(path)?, Metadata::default()),
    };
    for p in &mut img.data {
        for v in p.iter_mut() {
            if !v.is_finite() {
                *v = 0.0;
            }
        }
    }
    Ok((img, meta))
}

fn read_float_tiff(path: &Path) -> Result<(ImageF32, Metadata)> {
    use tiff::decoder::{Decoder, DecodingResult, Limits};
    let f = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    let mut d = Decoder::new(std::io::BufReader::new(f))
        .with_context(|| format!("cannot read {}", path.display()))?
        .with_limits(Limits::unlimited());
    let (w, h) = d.dimensions()?;
    let channels = match d.colortype()? {
        tiff::ColorType::Gray(_) => 1,
        tiff::ColorType::RGB(_) => 3,
        tiff::ColorType::RGBA(_) => 4,
        other => bail!("{} has an unsupported layout ({other:?})", path.display()),
    };
    let samples: Vec<f32> = match d.read_image()? {
        DecodingResult::F32(v) => v,
        DecodingResult::F16(v) => v.iter().map(|x| x.to_f32()).collect(),
        DecodingResult::F64(v) => v.iter().map(|&x| x as f32).collect(),
        _ => bail!("{} does not hold floating-point samples", path.display()),
    };
    let n = (w * h) as usize;
    if samples.len() < n * channels {
        bail!("{} is shorter than its size says", path.display());
    }
    let mut img = ImageF32::new(w, h);
    for (i, p) in img.data.iter_mut().enumerate() {
        let s = &samples[i * channels..];
        *p = if channels == 1 {
            [s[0]; 3]
        } else {
            [s[0], s[1], s[2]]
        };
    }
    let meta = Metadata {
        icc: crate::tiff_icc(path),
        exif: None,
    };
    Ok((img, meta))
}

fn read_exr(path: &Path) -> Result<ImageF32> {
    use exr::prelude::*;
    let image = read_first_rgba_layer_from_file(
        path,
        |size, _| (size.0, vec![[0.0f32; 3]; size.0 * size.1]),
        |(w, px): &mut (usize, Vec<[f32; 3]>), pos, (r, g, b, _a): (f32, f32, f32, f32)| {
            px[pos.1 * *w + pos.0] = [r, g, b];
        },
    )
    .with_context(|| format!("cannot read {}", path.display()))?;
    let size = image.layer_data.size;
    let (_, data) = image.layer_data.channel_data.pixels;
    Ok(ImageF32 {
        w: size.0 as u32,
        h: size.1 as u32,
        data,
    })
}

/// Writes linear RGB with values above 1 as a 32-bit float TIFF (`.tif`) or an EXR with 32-bit samples
/// (`.exr`).
pub fn save_float(path: &Path, img: &ImageF32) -> Result<()> {
    match FloatFormat::from_path(path)? {
        FloatFormat::Tiff => {
            let file =
                File::create(path).with_context(|| format!("cannot create {}", path.display()))?;
            let mut out = BufWriter::new(file);
            let mut enc = tiff::encoder::TiffEncoder::new(&mut out)?
                .with_compression(tiff::encoder::Compression::Lzw);
            let data: Vec<f32> = img.data.iter().flatten().copied().collect();
            enc.write_image::<tiff::encoder::colortype::RGB32Float>(img.w, img.h, &data)?;
            use std::io::Write;
            out.flush()?;
        }
        FloatFormat::Exr => {
            let w = img.w as usize;
            exr::prelude::write_rgb_file(path, w, img.h as usize, |x, y| {
                let p = img.data[y * w + x];
                (p[0], p[1], p[2])
            })
            .with_context(|| format!("cannot write {}", path.display()))?;
        }
    }
    Ok(())
}

/// RGB with 16-bit float samples (half precision), for the scene inside "Save and edit later" files.
pub(crate) struct Rgb16Float;

impl tiff::encoder::colortype::ColorType for Rgb16Float {
    type Inner = u16;
    const TIFF_VALUE: tiff::tags::PhotometricInterpretation =
        tiff::tags::PhotometricInterpretation::RGB;
    const BITS_PER_SAMPLE: &'static [u16] = &[16, 16, 16];
    const SAMPLE_FORMAT: &'static [tiff::tags::SampleFormat] = &[
        tiff::tags::SampleFormat::IEEEFP,
        tiff::tags::SampleFormat::IEEEFP,
        tiff::tags::SampleFormat::IEEEFP,
    ];

    fn horizontal_predict(row: &[u16], result: &mut Vec<u16>) {
        result.extend_from_slice(row);
    }
}

/// Half-float bits of every sample (values beyond the half range become its largest value).
pub(crate) fn half_bits(img: &ImageF32) -> Vec<u16> {
    img.data
        .iter()
        .flatten()
        .map(|&v| {
            f16::from_f32(if v.is_finite() {
                v.clamp(-65504.0, 65504.0)
            } else {
                0.0
            })
            .to_bits()
        })
        .collect()
}

/// `Format::Tiff` check shared with the edit-later writer.
pub(crate) fn is_tiff(path: &Path) -> bool {
    Format::from_path(path).ok() == Some(Format::Tiff)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join("azo-io-float-tests");
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    /// Bright scene: values up to 900, below 0.001, one negative.
    fn scene() -> ImageF32 {
        let mut img = ImageF32::new(37, 23);
        for (i, p) in img.data.iter_mut().enumerate() {
            let v = 2f32.powf((i % 37) as f32 / 3.7 - 10.0);
            *p = [v, v * 0.5, 900.0 - v];
        }
        img.data[5] = [-0.01, 0.0, 1.0];
        img
    }

    #[test]
    fn float_tiff_and_exr_keep_every_value() {
        let img = scene();
        for name in ["scene.tif", "scene.exr"] {
            let p = temp(name);
            save_float(&p, &img).unwrap();
            assert!(is_float_file(&p), "{name}");
            let (back, _) = load_float(&p).unwrap();
            assert_eq!((back.w, back.h), (img.w, img.h));
            assert_eq!(back.data, img.data, "{name}");
            // The ordinary loader still refuses them.
            assert!(crate::load(&p).is_err(), "{name}");
        }
    }

    #[test]
    fn ordinary_files_are_not_float() {
        let p = temp("plain.tif");
        crate::save(&p, &ImageF32::new(4, 4), crate::SaveOptions::default()).unwrap();
        assert!(!is_float_file(&p));
        assert!(load_float(&p).is_err());
        assert!(!is_float_file(Path::new("x.jpg")));
    }

    #[test]
    fn edit_later_keeps_the_scene() {
        let p = temp("edit_later_scene.tif");
        let img = scene();
        let processed = ImageF32::new(img.w, img.h);
        crate::save_edit_later_scene(
            &p,
            &processed,
            crate::SaveOptions::default(),
            &Metadata::default(),
            &img,
            crate::DYNAMAZO_TAG,
            r#"{"exposure":20,"name":"Grün"}"#,
        )
        .unwrap();
        // Other programs see the processed picture.
        assert_eq!(crate::load(&p).unwrap().image.w, img.w);
        let e = crate::read_edit_later(&p).unwrap().unwrap();
        assert_eq!((e.app, e.tag), ("Dynamazo", crate::DYNAMAZO_TAG));
        assert_eq!(e.original.bit_depth, 32);
        assert!(e.settings_json.contains("exposure"));
        for (a, b) in e.original.image.data.iter().zip(&img.data) {
            for k in 0..3 {
                // Half precision: about 3 significant digits.
                assert!(
                    (a[k] - b[k]).abs() <= b[k].abs() * 1e-3 + 1e-6,
                    "{a:?} {b:?}"
                );
            }
        }
    }
}
