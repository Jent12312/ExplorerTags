use std::sync::{Arc, OnceLock};

use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg;

use super::RawImageData;

#[derive(Clone, Debug)]
pub struct SvgRenderResult {
    pub image: RawImageData,
    pub orig_width: u32,
    pub orig_height: u32,
}

static FONT_DB: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();

fn shared_font_db() -> Arc<usvg::fontdb::Database> {
    FONT_DB
        .get_or_init(|| {
            let mut db = usvg::fontdb::Database::new();
            db.load_system_fonts();
            Arc::new(db)
        })
        .clone()
}

/// Рендерит SVG в чёткое HiDPI-изображение. Маленькие иконки масштабируются минимум до 512 px.
pub fn render_svg_bytes(svg_bytes: &[u8], max_dim: u32) -> Option<SvgRenderResult> {
    let mut opts = usvg::Options::default();
    opts.fontdb = shared_font_db();

    let tree = usvg::Tree::from_data(svg_bytes, &opts).ok()?;
    let svg_size = tree.size();
    let src_w = svg_size.width().max(1.0);
    let src_h = svg_size.height().max(1.0);
    let max_src = src_w.max(src_h);

    let min_target = 512.0f32;
    let max_target = max_dim.clamp(512, 2048) as f32;
    let scale = if max_src < min_target {
        min_target / max_src
    } else if max_src > max_target {
        max_target / max_src
    } else {
        1.0
    };

    let target_w = ((src_w * scale).round() as u32).clamp(1, 2048);
    let target_h = ((src_h * scale).round() as u32).clamp(1, 2048);

    let mut pixmap = Pixmap::new(target_w, target_h)?;
    let sx = target_w as f32 / src_w;
    let sy = target_h as f32 / src_h;
    resvg::render(&tree, Transform::from_scale(sx, sy), &mut pixmap.as_mut());

    Some(SvgRenderResult {
        image: RawImageData {
            rgba: pixmap.take(),
            width: target_w,
            height: target_h,
            premultiplied: true,
        },
        orig_width: target_w,
        orig_height: target_h,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_render_small_svg_upscales_crisply() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"><circle cx="12" cy="12" r="10" fill="#8b5cf6"/></svg>"##;
        let res = render_svg_bytes(svg, 1600).expect("valid SVG should render");
        assert!(res.orig_width >= 512);
        assert!(res.orig_height >= 512);
        assert!(res.image.premultiplied);
        assert_eq!(
            res.image.rgba.len(),
            (res.orig_width * res.orig_height * 4) as usize
        );
    }

    #[test]
    fn test_render_viewbox_only_svg() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 50"><rect width="100" height="50" fill="#22c55e"/></svg>"##;
        let res = render_svg_bytes(svg, 1600).expect("viewBox SVG should render");
        assert!(res.orig_width >= 512);
        assert!(res.orig_height >= 256);
    }

    #[test]
    fn test_render_invalid_svg_returns_none() {
        let bad = b"<svg><broken";
        assert!(render_svg_bytes(bad, 1600).is_none());
    }
}
