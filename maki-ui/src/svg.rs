use std::sync::LazyLock;

use color_eyre::eyre::{Result, ensure, eyre};
use image::{DynamicImage, RgbaImage};
use maki_config::MermaidTheme;
use mermaid_svg::Theme;
use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg::fontdb::{Database, Family, Query};
use resvg::usvg::{FontdbResolver, ImageHrefResolver, Options, Resolvers, Tree};

use crate::image::{MAX_IMAGE_PIXELS, fit_area};

pub(crate) const MAX_SVG_BYTES: usize = 512 * 1024;
const MAX_DEPTH: u32 = 64;
static FONTS: LazyLock<FontdbResolver> = LazyLock::new(|| {
    FontdbResolver::new(|| {
        let mut db = Database::new();
        db.load_system_fonts();
        let fallback = Query {
            families: &[
                Family::Serif,
                Family::SansSerif,
                Family::Name("DejaVu Sans"),
                Family::Name("Noto Sans"),
                Family::Name("Liberation Sans"),
            ],
            ..Query::default()
        };
        let face = db
            .query(&fallback)
            .and_then(|id| db.face(id))
            .or_else(|| db.faces().next());
        if let Some((name, _)) = face.and_then(|face| face.families.first()) {
            db.set_serif_family(name.clone());
        }
        db
    })
});

pub(crate) fn rasterize(source: &str, max_width: u32, max_height: u32) -> Result<DynamicImage> {
    ensure!(source.len() <= MAX_SVG_BYTES, "SVG exceeds size limit");
    let options = Options {
        max_depth: MAX_DEPTH,
        ..Options::default()
    };
    let resolvers = Resolvers {
        font: &*FONTS,
        image_href: ImageHrefResolver {
            resolve_data: Box::new(|_, _, _, _| None),
            resolve_string: Box::new(|_, _, _| None),
        },
    };
    let tree = Tree::from_str(source, &options, &resolvers)?;
    ensure!(!tree.root().children().is_empty(), "Empty SVG");
    ensure!(
        tree.patterns().is_empty(),
        "SVG pattern tiles are unsupported"
    );
    let size = tree.size();
    let mut scale = (max_width as f32 / size.width()).min(max_height as f32 / size.height());
    ensure!(scale.is_finite() && scale > 0.0, "Invalid SVG scale");
    let target_width = (size.width() * scale).round().max(1.0) as u32;
    let target_height = (size.height() * scale).round().max(1.0) as u32;
    let (width, height) = fit_area(target_width, target_height, MAX_IMAGE_PIXELS as u32);
    if (width, height) != (target_width, target_height) {
        scale = (width as f32 / size.width()).min(height as f32 / size.height());
    }
    let mut pixels = Pixmap::new(width, height).ok_or_else(|| eyre!("Invalid SVG dimensions"))?;
    resvg::render(
        &tree,
        Transform::from_scale(scale, scale),
        &mut pixels.as_mut(),
    );
    let data = pixels.take_demultiplied();
    Ok(DynamicImage::ImageRgba8(
        RgbaImage::from_raw(width, height, data)
            .ok_or_else(|| eyre!("Invalid SVG pixel buffer"))?,
    ))
}

pub(crate) fn render_mermaid(source: &str, theme: MermaidTheme) -> Result<String> {
    let theme = match theme {
        MermaidTheme::Default => Theme::default_theme(),
        MermaidTheme::Base => Theme::base(),
        MermaidTheme::Dark => Theme::dark(),
        MermaidTheme::Forest => Theme::forest(),
        MermaidTheme::Neutral => Theme::neutral(),
    };
    Ok(mermaid_svg::render_with(source, &theme)?)
}

#[cfg(test)]
mod tests {
    use super::{MermaidTheme, rasterize, render_mermaid};
    use image::GenericImageView;
    use test_case::test_case;

    const RECT: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 4 2"><rect width="4" height="2" fill="red" opacity="0.5"/></svg>"#;

    #[test_case(40, 60, (40, 20); "width_limited")]
    #[test_case(100, 10, (20, 10); "height_limited")]
    fn svg_scales_and_preserves_alpha(width: u32, height: u32, expected: (u32, u32)) {
        let image = rasterize(RECT, width, height).unwrap();
        assert_eq!(image.dimensions(), expected);
        assert_eq!(image.get_pixel(1, 1).0, [255, 0, 0, 128]);
    }

    #[test]
    fn svg_accepts_inline_markup_without_namespace() {
        let source = r#"<svg viewBox="0 0 4 2"><rect width="4" height="2"/></svg>"#;
        assert_eq!(rasterize(source, 40, 20).unwrap().dimensions(), (40, 20));
    }

    #[test_case("<svg>"; "malformed")]
    #[test_case(r##"<svg viewBox="0 0 4 2"><pattern id="tile" width="8" height="8" patternUnits="userSpaceOnUse"><rect width="4" height="2"/></pattern><rect width="4" height="2" fill="url(#tile)"/></svg>"##; "independent_tile_size")]
    #[test_case(r#"<svg xmlns="http://www.w3.org/2000/svg"><image href="data:image/svg+xml,%3Csvg%3E%3C/svg%3E" width="10" height="10"/></svg>"#; "embedded_image")]
    #[test_case(r#"<svg xmlns="http://www.w3.org/2000/svg"><image href="local.png" width="10" height="10"/></svg>"#; "external_image")]
    fn svg_without_drawable_content_falls_back(source: &str) {
        assert!(rasterize(source, 40, 20).is_err());
    }

    #[test]
    fn svg_limits_output_pixels() {
        let image = rasterize(RECT, 8192, 4096).unwrap();
        assert_eq!(image.dimensions(), (4000, 2000));
        assert_eq!(image.get_pixel(3999, 1999).0, [255, 0, 0, 128]);
    }

    const FLOWCHART: &str = "graph TD\nA[Start] --> B{Decision}\nB -->|Yes| C[End]\nB -->|No| A";

    #[test_case(MermaidTheme::Default; "default")]
    #[test_case(MermaidTheme::Dark; "dark")]
    #[test_case(MermaidTheme::Forest; "forest")]
    fn mermaid_render_rasterizes(theme: MermaidTheme) {
        let svg = render_mermaid(FLOWCHART, theme).unwrap();
        assert!(svg.starts_with("<svg"));
        let image = rasterize(&svg, 400, 300).unwrap();
        assert!(image.width() > 0 && image.height() > 0);
    }

    #[test]
    fn mermaid_theme_changes_output() {
        let default = render_mermaid(FLOWCHART, MermaidTheme::Default).unwrap();
        let dark = render_mermaid(FLOWCHART, MermaidTheme::Dark).unwrap();
        assert_ne!(default, dark);
    }

    #[test]
    fn mermaid_invalid_source_errors() {
        assert!(render_mermaid("not a diagram", MermaidTheme::Default).is_err());
    }

    #[test_case("sequenceDiagram\nA->>B: hi\nB-->>A: ok"; "sequence")]
    #[test_case("pie title T\n\"a\": 1\n\"b\": 2"; "pie")]
    #[test_case("stateDiagram-v2\n[*] --> A\nA --> [*]"; "state")]
    #[test_case("classDiagram\nAnimal <|-- Dog"; "class")]
    fn mermaid_diagram_kinds_rasterize(source: &str) {
        let svg = render_mermaid(source, MermaidTheme::Default).unwrap();
        assert!(rasterize(&svg, 400, 300).is_ok());
    }
}
