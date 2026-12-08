use std::path::Path;

use windows::core::HSTRING;
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppRGBA, IWICBitmapSource, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom,
    WICDecodeMetadataCacheOnLoad,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

use super::RawImageData;

pub fn is_wic_extra_image_ext(ext: &str) -> bool {
    matches!(
        ext,
        "heic"
            | "heif"
            | "avif"
            | "tiff"
            | "tif"
            | "jxr"
            | "wdp"
            | "dds"
            | "dng"
            | "cr2"
            | "nef"
            | "arw"
            | "orf"
            | "rw2"
    )
}

/// Декодирует расширенные форматы изображений (HEIC, AVIF, RAW, TIFF, JXR, DDS) через системный Windows WIC.
pub fn decode_image_via_wic(
    path: &Path,
    max_w: u32,
    max_h: u32,
) -> Option<(RawImageData, u32, u32, bool)> {
    let raw_str = path.to_string_lossy();
    let clean = raw_str.strip_prefix(r"\\?\").unwrap_or(&raw_str);
    let hpath = HSTRING::from(clean);

    // SAFETY: Standard WIC COM pipeline on STA worker thread.
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let decoder = factory
            .CreateDecoderFromFilename(
                &hpath,
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnLoad,
            )
            .ok()?;

        let frame = decoder.GetFrame(0).ok()?;
        let mut orig_w = 0u32;
        let mut orig_h = 0u32;
        frame.GetSize(&mut orig_w, &mut orig_h).ok()?;
        if orig_w == 0 || orig_h == 0 {
            return None;
        }

        let converter = factory.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat32bppRGBA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;

        let (target_w, target_h) = if orig_w > max_w || orig_h > max_h {
            let aspect = orig_w as f32 / orig_h.max(1) as f32;
            if (max_w as f32 / aspect) <= max_h as f32 {
                (max_w, ((max_w as f32 / aspect).round() as u32).max(1))
            } else {
                (((max_h as f32 * aspect).round() as u32).max(1), max_h)
            }
        } else {
            (orig_w, orig_h)
        };

        let source: IWICBitmapSource = if target_w != orig_w || target_h != orig_h {
            let scaler = factory.CreateBitmapScaler().ok()?;
            scaler
                .Initialize(
                    &converter,
                    target_w,
                    target_h,
                    WICBitmapInterpolationModeFant,
                )
                .ok()?;
            scaler.into()
        } else {
            converter.into()
        };

        let stride = target_w.checked_mul(4)?;
        let buf_len = stride.checked_mul(target_h)? as usize;
        let mut rgba = vec![0u8; buf_len];
        source.CopyPixels(std::ptr::null(), stride, &mut rgba).ok()?;

        let has_alpha = rgba.chunks_exact(4).any(|px| px[3] < 255);
        Some((
            RawImageData {
                rgba,
                width: target_w,
                height: target_h,
                premultiplied: false,
            },
            orig_w,
            orig_h,
            has_alpha,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_wic_extra_extensions() {
        assert!(is_wic_extra_image_ext("heic"));
        assert!(is_wic_extra_image_ext("avif"));
        assert!(is_wic_extra_image_ext("dng"));
        assert!(is_wic_extra_image_ext("cr2"));
        assert!(!is_wic_extra_image_ext("png"));
        assert!(!is_wic_extra_image_ext("mp4"));
    }
}
