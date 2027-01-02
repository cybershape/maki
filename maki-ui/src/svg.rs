use std::iter::successors;
use std::sync::LazyLock;

use color_eyre::eyre::{Result, WrapErr, ensure, eyre};
use image::{DynamicImage, RgbaImage};
use maki_config::MermaidTheme;
use mermaid_svg::Theme;
use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg::fontdb::{Database, Family, Query};
use resvg::usvg::{
    FontdbResolver, Group, ImageHrefResolver, Node, Options, Paint, Pattern, Resolvers, Tree,
};

use crate::image::{MAX_IMAGE_PIXELS, fit_area};

pub(crate) const MAX_SVG_BYTES: usize = 512 * 1024;
const MAX_DEPTH: u32 = 64;
const USVG_SUBROOT_LAYERS: usize = 2;
const MAX_TILE_SIDE: u32 = 4096;
const MAX_TILE_PIXELS: usize = 4_000_000;
pub(crate) const TILE_LIMIT: &str = "Pattern tile exceeds size limit";
const PATTERN_LIMIT: &str = "Patterns exceed total pixel limit";
const PATTERN_CONTEXT: &str = "Unsupported pattern in a tile, mask, clip or filter";
pub(crate) const INVALID_SVG: &str = "Invalid SVG markup";
pub(crate) const SVG_SIZE_LIMIT: &str = "SVG exceeds 512 KiB";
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

fn tile_pixels(pattern: &Pattern, transform: Transform) -> Result<usize> {
    let (sx, sy) = transform.pre_concat(pattern.transform()).get_scale();
    let rect = pattern.rect();
    let width = (rect.width() * sx).round() as u32;
    let height = (rect.height() * sy).round() as u32;
    ensure!(
        (1..=MAX_TILE_SIDE).contains(&width) && (1..=MAX_TILE_SIDE).contains(&height),
        TILE_LIMIT
    );
    let pixels = width as usize * height as usize;
    ensure!(pixels <= MAX_TILE_PIXELS, TILE_LIMIT);
    Ok(pixels)
}

fn check_patterns(
    group: &Group,
    transform: Option<Transform>,
    remaining: &mut usize,
) -> Result<()> {
    for node in group.children() {
        match node {
            Node::Group(child) => {
                let transform = transform
                    .filter(|_| child.filters().is_empty())
                    .map(|ts| ts.pre_concat(child.transform()));
                check_patterns(child, transform, remaining)?;
                let mut result = Ok(());
                node.subroots(|root| {
                    if result.is_ok() {
                        result = check_patterns(root, None, remaining);
                    }
                });
                result?;
                for mask in successors(child.mask(), |m| m.mask()).skip(USVG_SUBROOT_LAYERS) {
                    check_patterns(mask.root(), None, remaining)?;
                }
                for clip in
                    successors(child.clip_path(), |c| c.clip_path()).skip(USVG_SUBROOT_LAYERS)
                {
                    check_patterns(clip.root(), None, remaining)?;
                }
            }
            Node::Text(text) => {
                let child = text.flattened();
                check_patterns(
                    child,
                    transform.map(|ts| ts.pre_concat(child.transform())),
                    remaining,
                )?;
            }
            Node::Path(path) if path.is_visible() => {
                let bounds = path.data().bounds();
                let fill = path
                    .fill()
                    .filter(|_| bounds.width() > 0.0 && bounds.height() > 0.0);
                let paints = [fill.map(|f| f.paint()), path.stroke().map(|s| s.paint())];
                for paint in paints {
                    let Some(Paint::Pattern(pattern)) = paint else {
                        continue;
                    };
                    let ts = transform.ok_or_else(|| eyre!(PATTERN_CONTEXT))?;
                    let pixels = tile_pixels(pattern, ts)?;
                    *remaining = remaining
                        .checked_sub(pixels)
                        .ok_or_else(|| eyre!(PATTERN_LIMIT))?;
                    check_patterns(pattern.root(), None, remaining)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

pub(crate) fn rasterize(source: &str, max_width: u32, max_height: u32) -> Result<DynamicImage> {
    ensure!(source.len() <= MAX_SVG_BYTES, SVG_SIZE_LIMIT);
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
    let tree = Tree::from_str(source, &options, &resolvers).wrap_err(INVALID_SVG)?;
    ensure!(!tree.root().children().is_empty(), "Empty SVG");
    let size = tree.size();
    let mut scale = (max_width as f32 / size.width()).min(max_height as f32 / size.height());
    ensure!(scale.is_finite() && scale > 0.0, "Invalid SVG scale");
    let target_width = (size.width() * scale).round().max(1.0) as u32;
    let target_height = (size.height() * scale).round().max(1.0) as u32;
    let (width, height) = fit_area(target_width, target_height, MAX_IMAGE_PIXELS as u32);
    if (width, height) != (target_width, target_height) {
        scale = (width as f32 / size.width()).min(height as f32 / size.height());
    }
    let transform = Transform::from_scale(scale, scale);
    let mut remaining = MAX_IMAGE_PIXELS;
    check_patterns(tree.root(), Some(transform), &mut remaining)?;
    let mut pixels = Pixmap::new(width, height).ok_or_else(|| eyre!("Invalid SVG dimensions"))?;
    resvg::render(&tree, transform, &mut pixels.as_mut());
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
    use super::{
        MermaidTheme, PATTERN_CONTEXT, PATTERN_LIMIT, TILE_LIMIT, rasterize, render_mermaid,
    };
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
    #[test_case(r#"<svg xmlns="http://www.w3.org/2000/svg"><image href="data:image/svg+xml,%3Csvg%3E%3C/svg%3E" width="10" height="10"/></svg>"#; "embedded_image")]
    #[test_case(r#"<svg xmlns="http://www.w3.org/2000/svg"><image href="local.png" width="10" height="10"/></svg>"#; "external_image")]
    fn svg_without_drawable_content_falls_back(source: &str) {
        assert!(rasterize(source, 40, 20).is_err());
    }

    #[test_case("userSpaceOnUse", "24", ""; "grid")]
    #[test_case("objectBoundingBox", "0.5", ""; "relative_grid")]
    #[test_case("userSpaceOnUse", "12", "scale(2)"; "scaled_grid")]
    fn svg_repeats_grid(units: &str, side: &str, transform: &str) {
        let source = format!(
            r##"<svg width="48" height="48">
            <defs>
                <pattern id="grid" width="{side}" height="{side}" patternUnits="{units}" patternTransform="{transform}">
                    <path d="M24 0H0V24" fill="none" stroke="white" stroke-width="2"/>
                </pattern>
                <filter id="glow"><feGaussianBlur stdDeviation="1"/></filter>
            </defs>
            <rect width="48" height="48" fill="url(#grid)"/>
            <circle cx="36" cy="36" r="2" filter="url(#glow)"/>
        </svg>"##
        );
        let image = rasterize(&source, 48, 48).unwrap();
        for (x, y) in [(0, 8), (24, 8), (8, 24)] {
            assert!(image.get_pixel(x, y).0[3] > 0);
        }
        assert_eq!(image.get_pixel(8, 8).0[3], 0);
    }

    #[test_case("4097", "1", "", "", 10; "side")]
    #[test_case("2001", "2000", "", "", 10; "area")]
    #[test_case("2049", "1", "scale(2)", "", 10; "pattern_transform")]
    #[test_case("2049", "1", "", "scale(2)", 10; "parent_transform")]
    #[test_case("2049", "1", "", "", 20; "preview_scale")]
    fn svg_rejects_oversized_pattern_stroke(
        width: &str,
        height: &str,
        tile: &str,
        group: &str,
        size: u32,
    ) {
        let source = format!(
            r##"<svg width="10" height="10">
            <pattern id="p" patternUnits="userSpaceOnUse" width="{width}" height="{height}" patternTransform="{tile}">
                <rect width="1" height="1"/>
            </pattern>
            <g transform="{group}"><path d="M0 0L5 5" stroke="url(#p)"/></g>
        </svg>"##
        );
        assert_eq!(
            rasterize(&source, size, size).unwrap_err().to_string(),
            TILE_LIMIT
        );
    }

    #[test_case(r##"<filter id="f"><feGaussianBlur stdDeviation="1"/></filter><rect width="10" height="10" filter="url(#f)" fill="url(#p)"/>"##; "filtered_fill")]
    #[test_case(r##"<mask id="m"><rect width="10" height="10" fill="url(#p)"/></mask><rect width="10" height="10" mask="url(#m)"/>"##; "mask_fill")]
    #[test_case(r##"<mask id="a"><rect width="10" height="10" fill="url(#p)"/></mask><mask id="b" mask="url(#a)"><rect width="10" height="10"/></mask><mask id="c" mask="url(#b)"><rect width="10" height="10"/></mask><rect width="10" height="10" mask="url(#c)"/>"##; "chained_mask_fill")]
    fn svg_rejects_patterns_in_effects(content: &str) {
        let source = format!(
            r#"<svg width="10" height="10">
            <pattern id="p" width="1" height="1"><rect width="5" height="5"/></pattern>
            {content}
        </svg>"#
        );
        assert_eq!(
            rasterize(&source, 10, 10).unwrap_err().to_string(),
            PATTERN_CONTEXT
        );
    }

    #[test]
    fn svg_renders_pattern_stroke_at_side_limit() {
        let source = r##"<svg width="16" height="8">
            <pattern id="p" patternUnits="userSpaceOnUse" width="8" height="4096">
                <rect width="4" height="8" fill="red"/>
            </pattern>
            <path d="M0 4H16" stroke="url(#p)" stroke-width="4"/>
        </svg>"##;
        let image = rasterize(source, 16, 8).unwrap();
        assert_eq!(image.get_pixel(2, 4).0, [255, 0, 0, 255]);
        assert_eq!(image.get_pixel(6, 4).0[3], 0);
        assert_eq!(image.get_pixel(10, 4).0, [255, 0, 0, 255]);
    }

    #[test]
    fn svg_counts_each_pattern_fill_and_stroke() {
        let source = r##"<svg width="10" height="10">
            <pattern id="p" patternUnits="userSpaceOnUse" width="2000" height="2000">
                <rect width="1" height="1"/>
            </pattern>
            <rect width="5" height="5" fill="url(#p)" stroke="url(#p)"/>
            <rect width="10" height="10" fill="url(#p)"/>
        </svg>"##;
        assert_eq!(
            rasterize(source, 10, 10).unwrap_err().to_string(),
            PATTERN_LIMIT
        );
    }

    #[test]
    fn svg_rejects_nested_patterns() {
        let source = r##"<svg width="10" height="10">
            <pattern id="inner" width="1" height="1"><rect width="1" height="1"/></pattern>
            <pattern id="outer" width="1" height="1"><rect width="5" height="5" fill="url(#inner)"/></pattern>
            <rect width="10" height="10" fill="url(#outer)"/>
        </svg>"##;
        assert_eq!(
            rasterize(source, 10, 10).unwrap_err().to_string(),
            PATTERN_CONTEXT
        );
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
