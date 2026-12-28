//! Vanilla-compatible image metadata used by Object / Plant placement.
//!
//! Semantic source: `ImageMetadataDatabase`
//! and `Assets` (`FramesSpecification`).
//! This module intentionally handles the metadata operations that can affect
//! occupied tile spaces; visual-only directives are ignored exactly like
//! Vanilla's `ImageMetadataDatabase::filterProcessing`.

use crate::{
    assets::{AssetDatabase, AssetReference},
    game::TilePos,
};
use anyhow::{bail, Context, Result};
use flate2::read::ZlibDecoder;
use serde_json::Value as JsonValue;
use std::io::Read;

const TILE_PIXELS: i32 = 8;

/// Starbound image operations accept both `=` and `;` as token separators
/// (`String::splitAny("=;")` in `imageOperationFromString`).  A large amount
/// of stock content, including Plant hue directives, uses `=`.  Keeping this
/// parser centralized prevents placement metadata from accidentally treating
/// visual-only operations such as `hueshift=...` as unknown geometry changes.
fn directive_parts(directive: &str) -> Vec<&str> {
    directive.split(|ch| ch == '=' || ch == ';').collect()
}

fn directive_operation(directive: &str) -> String {
    directive_parts(directive)
        .first()
        .copied()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

#[derive(Debug, Clone, Copy)]
struct RectU {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

#[derive(Debug)]
pub(crate) struct DecodedPng {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) rgba: Vec<u8>,
}

impl DecodedPng {
    fn alpha(&self, x: u32, y: u32) -> u8 {
        // Star::Image uses lower-left image coordinates while PNG scanlines are
        // top-down. Plant authority already relies on the same conversion.
        let png_row = self.height - 1 - y;
        self.rgba[((png_row as usize) * self.width as usize + x as usize) * 4 + 3]
    }
}

/// Resolve the post-frame image size used by Vanilla placement code.
/// Colour-only processing directives do not affect dimensions; geometry
/// directives are applied through the same filtered metadata path as
/// `imageSpaces`.
pub fn image_size(assets: &AssetDatabase, path: &str) -> Result<[u32; 2]> {
    // Vanilla `ImageMetadataDatabase::calculateImageSize` intentionally avoids
    // decoding image pixels.  This callback is used heavily by procedural item
    // builders, so preserve that cheap metadata path rather than routing it
    // through `imageSpaces` / full PNG inflate.
    let filtered = filter_processing(path)?;
    let reference = AssetReference::parse(&filtered)?;

    let mut size = if let Some(frame) = reference.sub_path.as_deref() {
        let rect = frame_rect(assets, &reference.base_path, frame)
            .with_context(|| format!("resolve image frame '{frame}' for {}", reference.base_path))?;
        [rect.width, rect.height]
    } else {
        png_dimensions(&assets.read(&reference.base_path)?)?
    };

    for directive in &reference.directives {
        let parts = directive_parts(directive);
        let op = parts.first().copied().unwrap_or_default().trim().to_ascii_lowercase();
        match op.as_str() {
            // These operations alter pixels but never the image extent in
            // Vanilla's OperationSizeAdjust visitor.
            "" | "hueshift" | "saturation" | "brightness" | "fade" | "scanlines"
            | "setcolor" | "replace" | "addmask" | "submask" | "alphamask"
            | "blendmult" | "blendscreen" | "blend" | "multiply"
            | "flipx" | "flipy" | "flipxy" => {}

            "border" | "outline" => {
                let pixels = parts.get(1)
                    .context("border/outline image directive requires pixel width")?
                    .parse::<u32>()
                    .with_context(|| format!("parse border width in '{directive}'"))?;
                let extra = pixels.checked_mul(2).context("image border size overflow")?;
                size[0] = size[0].checked_add(extra).context("image width overflow")?;
                size[1] = size[1].checked_add(extra).context("image height overflow")?;
            }

            "scale" | "scalenearest" | "scalebilinear" | "scalebicubic" => {
                let sx = parts.get(1)
                    .context("scale image directive requires a scale")?
                    .parse::<f32>()
                    .with_context(|| format!("parse x scale in '{directive}'"))?;
                let sy = match parts.get(2) {
                    Some(value) => value.parse::<f32>()
                        .with_context(|| format!("parse y scale in '{directive}'"))?,
                    None => sx,
                };
                size = [
                    rounded_image_extent(size[0], sx, directive)?,
                    rounded_image_extent(size[1], sy, directive)?,
                ];
            }

            "crop" => {
                let values = parts.iter().skip(1)
                    .map(|value| value.parse::<f32>())
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .with_context(|| format!("parse crop image directive '{directive}'"))?;
                if values.len() != 4 || values.iter().any(|value| !value.is_finite()) {
                    bail!("invalid crop image directive '{directive}'");
                }
                // `CropImageOperation` stores an integer RectI after lexical
                // conversion.  Float to int conversion truncates toward zero.
                let [x_min, y_min, x_max, y_max] = [
                    values[0] as i32,
                    values[1] as i32,
                    values[2] as i32,
                    values[3] as i32,
                ];
                if x_max <= x_min || y_max <= y_min || x_min < 0 || y_min < 0
                    || x_max as u32 > size[0] || y_max as u32 > size[1]
                {
                    bail!("crop image directive is outside image bounds: '{directive}'");
                }
                size = [(x_max - x_min) as u32, (y_max - y_min) as u32];
            }

            other => bail!("unsupported imageSize directive '{other}' in '{directive}'"),
        }
    }

    Ok(size)
}

fn rounded_image_extent(original: u32, scale: f32, directive: &str) -> Result<u32> {
    if !scale.is_finite() || scale < 0.0 {
        bail!("invalid image scale in '{directive}'");
    }
    let scaled = (original as f32 * scale).round();
    if !scaled.is_finite() || scaled < 0.0 || scaled > u32::MAX as f32 {
        bail!("scaled image extent is outside u32 in '{directive}'");
    }
    Ok(scaled as u32)
}

fn png_dimensions(bytes: &[u8]) -> Result<[u32; 2]> {
    const SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if bytes.get(..8) != Some(SIG) { bail!("image asset is not PNG"); }
    if bytes.len() < 33 || bytes.get(12..16) != Some(&b"IHDR"[..]) {
        bail!("PNG is missing its leading IHDR chunk");
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
    let height = u32::from_be_bytes(bytes[20..24].try_into().unwrap());
    if width == 0 || height == 0 { bail!("PNG has zero dimensions"); }
    Ok([width, height])
}

/// Direct semantic port of `ImageMetadataDatabase::imageSpaces` for the image
/// operations required by stock Object `spaceScan` definitions.
pub fn image_spaces(
    assets: &AssetDatabase,
    path: &str,
    position_pixels: [f32; 2],
    fill_limit: f32,
    flip: bool,
) -> Result<Vec<TilePos>> {
    if !position_pixels[0].is_finite() || !position_pixels[1].is_finite() {
        bail!("imageSpaces position must be finite");
    }
    let image = load_processed_image(assets, path, 0)?;

    let image_width = image.width as i32;
    let image_height = image.height as i32;
    let min_x = (position_pixels[0] / TILE_PIXELS as f32).floor() as i32;
    let min_y = (position_pixels[1] / TILE_PIXELS as f32).floor() as i32;
    let max_x = ((image_width as f32 + position_pixels[0]) / TILE_PIXELS as f32).ceil() as i32;
    let max_y = ((image_height as f32 + position_pixels[1]) / TILE_PIXELS as f32).ceil() as i32;
    let mut spaces = Vec::new();

    for y_space in min_y..max_y {
        for x_space in min_x..max_x {
            let mut filled = 0u32;
            for y in 0..TILE_PIXELS {
                let y_pixel = (y_space * TILE_PIXELS + y) as f32 - position_pixels[1];
                let y_pixel = y_pixel.round() as i32;
                if y_pixel < 0 || y_pixel >= image_height { continue; }
                for x in 0..TILE_PIXELS {
                    let x_pixel = (x_space * TILE_PIXELS + x) as f32 - position_pixels[0];
                    let mut x_pixel = x_pixel.round() as i32;
                    if flip { x_pixel = image_width - 1 - x_pixel; }
                    if x_pixel < 0 || x_pixel >= image_width { continue; }
                    if image.alpha(x_pixel as u32, y_pixel as u32) > 0 { filled += 1; }
                }
            }
            let ratio = filled as f32 / (TILE_PIXELS * TILE_PIXELS) as f32;
            if ratio >= fill_limit { spaces.push(TilePos::new(x_space, y_space)); }
        }
    }
    Ok(spaces)
}

/// `ImageMetadataDatabase::nonEmptyRegion`: the bounds of the pixels that are
/// not fully transparent, or the null rectangle.
pub fn non_empty_region(assets: &AssetDatabase, path: &str) -> Result<[u32; 4]> {
    let image = load_processed_image(assets, path, 0)?;
    let mut region = [u32::MAX, u32::MAX, 0, 0];
    for y in 0..image.height {
        for x in 0..image.width {
            if image.alpha(x, y) > 0 {
                region = [region[0].min(x), region[1].min(y), region[2].max(x + 1), region[3].max(y + 1)];
            }
        }
    }
    Ok(region)
}

/// `ObjectDatabase::parseOrientations` resolves unresolved image tags to the
/// literal `default` before asking the metadata database for spaces.
pub fn replace_unresolved_tags_with_default(path: &str) -> String {
    let mut output = String::with_capacity(path.len());
    let mut chars = path.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '<' {
            let mut found_end = false;
            while let Some(next) = chars.next() {
                if next == '>' { found_end = true; break; }
            }
            if found_end { output.push_str("default"); }
            else { output.push('<'); }
        } else {
            output.push(ch);
        }
    }
    output
}

fn filter_processing(path: &str) -> Result<String> {
    let mut reference = AssetReference::parse(path)?;
    reference.directives.retain(|directive| {
        let op = directive_operation(directive);
        !matches!(op.as_str(), "hueshift" | "saturation" | "brightness" | "fade" | "scanlines" | "setcolor")
    });
    Ok(reference.join())
}

fn frame_rect(assets: &AssetDatabase, image_path: &str, frame: &str) -> Result<RectU> {
    let frame_config = best_frames_config(assets, image_path)?
        .with_context(|| format!("no .frames specification found for '{image_path}'"))?;
    let aliases = frame_config.get("aliases").and_then(JsonValue::as_object);
    let mut name = frame.to_owned();
    if let Some(aliases) = aliases {
        for _ in 0..=aliases.len() {
            let Some(next) = aliases.get(&name).and_then(JsonValue::as_str) else { break; };
            name = next.to_owned();
        }
    }
    if let Some(list) = frame_config.get("frameList").and_then(JsonValue::as_object) {
        if let Some(rect) = list.get(&name) { return json_rect(rect); }
    }
    if let Some(grid) = frame_config.get("frameGrid").and_then(JsonValue::as_object) {
        let begin = json_vec2_u32(grid.get("begin"), [0, 0], "frameGrid.begin")?;
        let size = json_vec2_u32(grid.get("size"), [0, 0], "frameGrid.size")?;
        let dimensions = json_vec2_u32(grid.get("dimensions"), [0, 0], "frameGrid.dimensions")?;
        if size[0] == 0 || size[1] == 0 || dimensions[0] == 0 || dimensions[1] == 0 {
            bail!("invalid zero-sized frameGrid for '{image_path}'");
        }
        if let Some(names) = grid.get("names").and_then(JsonValue::as_array) {
            for (y, row) in names.iter().enumerate() {
                let Some(row) = row.as_array() else { continue; };
                for (x, value) in row.iter().enumerate() {
                    if value.as_str() == Some(name.as_str()) {
                        return Ok(RectU { x: begin[0] + x as u32 * size[0], y: begin[1] + y as u32 * size[1], width: size[0], height: size[1] });
                    }
                }
            }
        } else if let Ok(index) = name.parse::<u32>() {
            let x = index % dimensions[0];
            let y = index / dimensions[0];
            if y < dimensions[1] {
                return Ok(RectU { x: begin[0] + x * size[0], y: begin[1] + y * size[1], width: size[0], height: size[1] });
            }
        }
    }
    bail!("frame '{frame}' is not present in the associated .frames specification")
}

fn best_frames_config(assets: &AssetDatabase, image_path: &str) -> Result<Option<std::sync::Arc<JsonValue>>> {
    let directory_end = image_path.rfind('/').map(|i| i + 1).unwrap_or(0);
    let directory = &image_path[..directory_end];
    let file = &image_path[directory_end..];
    let prefix = file.rsplit_once('.').map(|(prefix, _)| prefix).unwrap_or(file);
    let mut search = directory.to_owned();
    loop {
        let specific = format!("{search}{prefix}.frames");
        if assets.asset_exists(&specific) { return assets.read_json(&specific).map(Some); }
        let default = format!("{search}default.frames");
        if assets.asset_exists(&default) { return assets.read_json(&default).map(Some); }
        let trimmed = search.trim_end_matches('/');
        let Some(index) = trimmed.rfind('/') else { break; };
        if index == 0 { break; }
        search.truncate(index + 1);
    }
    Ok(None)
}

fn json_rect(value: &JsonValue) -> Result<RectU> {
    let values = value.as_array().context("frame rect must be an array")?;
    if values.len() != 4 { bail!("frame rect must have four integers"); }
    let mut n = [0i64; 4];
    for (i, value) in values.iter().enumerate() { n[i] = value.as_i64().context("frame rect entry must be integer")?; }
    if n[0] < 0 || n[1] < 0 || n[2] <= n[0] || n[3] <= n[1] { bail!("invalid frame rect"); }
    Ok(RectU { x: n[0] as u32, y: n[1] as u32, width: (n[2] - n[0]) as u32, height: (n[3] - n[1]) as u32 })
}

fn json_vec2_u32(value: Option<&JsonValue>, default: [u32; 2], field: &str) -> Result<[u32; 2]> {
    let Some(value) = value else { return Ok(default); };
    let values = value.as_array().with_context(|| format!("{field} must be [x,y]"))?;
    if values.len() != 2 { bail!("{field} must contain two integers"); }
    let x = values[0].as_u64().with_context(|| format!("{field}[0] must be unsigned integer"))?;
    let y = values[1].as_u64().with_context(|| format!("{field}[1] must be unsigned integer"))?;
    Ok([u32::try_from(x)?, u32::try_from(y)?])
}

fn crop_image(image: DecodedPng, rect: RectU) -> Result<DecodedPng> {
    let x_end = rect.x.checked_add(rect.width);
    let y_end = rect.y.checked_add(rect.height);
    if x_end.map_or(true, |x| x > image.width)
        || y_end.map_or(true, |y| y > image.height)
        || rect.width == 0 || rect.height == 0
    { bail!("image frame/crop is outside PNG bounds"); }

    // Star::Image rectangles use lower-left image coordinates. PNG scanlines are stored top-down, so copy through that
    // coordinate transform rather than treating rect.y as a PNG row number.
    let mut rgba = vec![0; rect.width as usize * rect.height as usize * 4];
    for y in 0..rect.height {
        let source_png_row = image.height - 1 - (rect.y + y);
        let destination_png_row = rect.height - 1 - y;
        for x in 0..rect.width {
            let src = (source_png_row as usize * image.width as usize + (rect.x + x) as usize) * 4;
            let dst = (destination_png_row as usize * rect.width as usize + x as usize) * 4;
            rgba[dst..dst + 4].copy_from_slice(&image.rgba[src..src + 4]);
        }
    }
    Ok(DecodedPng { width: rect.width, height: rect.height, rgba })
}

/// Load an image reference (path, frame, directives) and apply every Vanilla
/// image operation that can change its size or alpha. Pure colour operations
/// never change occupancy and are skipped.
fn load_processed_image(assets: &AssetDatabase, path: &str, depth: usize) -> Result<DecodedPng> {
    if depth > 8 {
        bail!("image references nest too deeply at '{path}'");
    }
    let filtered = filter_processing(path)?;
    let reference = AssetReference::parse(&filtered)?;
    let mut image = decode_png(&assets.read(&reference.base_path)?)?;
    if let Some(frame) = reference.sub_path.as_deref() {
        let rect = frame_rect(assets, &reference.base_path, frame)
            .with_context(|| format!("resolve image frame '{frame}' for {}", reference.base_path))?;
        // Frame configs count rows from the top, images from the bottom.
        let bottom = image.height.checked_sub(rect.y.saturating_add(rect.height))
            .with_context(|| format!("image frame '{frame}' is outside {}", reference.base_path))?;
        image = crop_image(image, RectU { y: bottom, ..rect })?;
    }
    for directive in &reference.directives {
        image = apply_image_operation(assets, image, directive, depth)?;
    }
    Ok(image)
}

fn hex_color(value: Option<&&str>, directive: &str) -> Result<[u8; 4]> {
    let value = value.with_context(|| format!("missing colour in '{directive}'"))?;
    crate::item::object::parse_vanilla_hex_color(value.trim())
        .with_context(|| format!("bad colour '{value}' in '{directive}'"))
}

fn offset_arg(parts: &[&str], index: usize, directive: &str) -> Result<i32> {
    parts.get(index).map_or(Ok(0), |value| value.trim().parse::<i32>()
        .with_context(|| format!("bad offset in '{directive}'")))
}

/// Port of the size/alpha-changing cases of Vanilla `processImageOperations`.
fn apply_image_operation(assets: &AssetDatabase, mut image: DecodedPng, directive: &str, depth: usize) -> Result<DecodedPng> {
    let parts = directive_parts(directive);
    let op = parts.first().copied().unwrap_or_default().trim().to_ascii_lowercase();
    match op.as_str() {
        "" => {}
        "flipx" => image = flip_x(image),
        "flipy" => image = flip_y(image),
        "flipxy" => { image = flip_x(image); image = flip_y(image); }
        "crop" => {
            let values = parts.iter().skip(1).map(|value| value.trim().parse::<i32>()).collect::<std::result::Result<Vec<_>, _>>()
                .context("parse crop image directive")?;
            if values.len() != 4 { bail!("crop directive requires xMin;yMin;xMax;yMax"); }
            if values[2] <= values[0] || values[3] <= values[1] || values[0] < 0 || values[1] < 0 {
                bail!("invalid crop image directive '{directive}'");
            }
            image = crop_image(image, RectU {
                x: values[0] as u32,
                y: values[1] as u32,
                width: (values[2] - values[0]) as u32,
                height: (values[3] - values[1]) as u32,
            })?;
        }
        "scalenearest" => {
            let values = parts.iter().skip(1).map(|value| value.trim().parse::<f32>()).collect::<std::result::Result<Vec<_>, _>>()
                .context("parse scalenearest image directive")?;
            let scale = match values.as_slice() {
                [both] => [*both, *both],
                [x, y] => [*x, *y],
                _ => bail!("scalenearest directive requires one or two scales: '{directive}'"),
            };
            image = scale_nearest(image, scale, directive)?;
        }
        "replace" => {
            let mut map = Vec::new();
            for pair in parts[1..].chunks_exact(2) {
                map.push((hex_color(pair.first(), directive)?, hex_color(pair.get(1), directive)?));
            }
            for pixel in image.rgba.chunks_exact_mut(4) {
                if let Some((_, to)) = map.iter().find(|(from, _)| from[..] == pixel[..]) {
                    pixel.copy_from_slice(to);
                }
            }
        }
        "multiply" => {
            let color = hex_color(parts.get(1), directive)?;
            for pixel in image.rgba.chunks_exact_mut(4) {
                for channel in 0..4 { pixel[channel] = ((pixel[channel] as u32 * color[channel] as u32) / 255) as u8; }
            }
        }
        "blendmult" | "blendscreen" | "addmask" | "submask" => {
            let references = parts.get(1).with_context(|| format!("missing image in '{directive}'"))?;
            let offset = [offset_arg(&parts, 2, directive)?, offset_arg(&parts, 3, directive)?];
            let others = references.split('+').filter(|value| !value.is_empty())
                .map(|reference| load_processed_image(assets, reference, depth + 1))
                .collect::<Result<Vec<_>>>()?;
            if others.is_empty() { return Ok(image); }
            let width = image.width as usize;
            for (index, pixel) in image.rgba.chunks_exact_mut(4).enumerate() {
                // Vanilla Vec2U(Vec2I(x, y) + offset): negative wraps, so it is out of range.
                let px = (index % width) as i64 + offset[0] as i64;
                let py = (index / width) as i64 + offset[1] as i64;
                let at = |other: &DecodedPng| -> Option<[u8; 4]> {
                    (px >= 0 && py >= 0 && (px as u64) < other.width as u64 && (py as u64) < other.height as u64).then(|| {
                        let i = (py as usize * other.width as usize + px as usize) * 4;
                        [other.rgba[i], other.rgba[i + 1], other.rgba[i + 2], other.rgba[i + 3]]
                    })
                };
                if op.ends_with("mask") {
                    let mut mask = 0u8;
                    for other in &others {
                        if let Some(value) = at(other) {
                            mask = if op == "addmask" { mask.max(value[3]) } else { mask.min(value[3]) };
                        }
                    }
                    pixel[3] = pixel[3].min(mask);
                } else {
                    let mut value = [0f32; 4];
                    for channel in 0..4 { value[channel] = pixel[channel] as f32 / 255.0; }
                    for other in &others {
                        if let Some(blend) = at(other) {
                            for channel in 0..4 {
                                let b = blend[channel] as f32 / 255.0;
                                value[channel] = if op == "blendmult" { value[channel] * b } else { 1.0 - (1.0 - value[channel]) * (1.0 - b) };
                            }
                        }
                    }
                    for channel in 0..4 { pixel[channel] = (value[channel].clamp(0.0, 1.0) * 255.0) as u8; }
                }
            }
        }
        "border" | "outline" => {
            let pixels: i32 = parts.get(1).with_context(|| format!("missing size in '{directive}'"))?.trim().parse()
                .with_context(|| format!("bad border size in '{directive}'"))?;
            if !(0..=256).contains(&pixels) { bail!("border size out of range in '{directive}'"); }
            let start = hex_color(parts.get(2), directive)?;
            let end = if parts.len() > 3 { hex_color(parts.get(3), directive)? } else { start };
            image = border_image(&image, pixels, start, end, op == "outline");
        }
        "scale" | "scalebilinear" | "scalebicubic" => {
            bail!("imageSpaces directive '{op}' is not yet ported: '{directive}'");
        }
        other => bail!("unsupported imageSpaces directive '{other}' in '{directive}'"),
    }
    Ok(image)
}

/// Vanilla BorderImageOperation.
fn border_image(image: &DecodedPng, pixels: i32, start: [u8; 4], end: [u8; 4], outline_only: bool) -> DecodedPng {
    let (w, h) = (image.width as i32, image.height as i32);
    let (bw, bh) = (w + pixels * 2, h + pixels * 2);
    let source_alpha = |x: i32, y: i32| image.rgba[((y * w + x) * 4 + 3) as usize];
    let mut rgba = vec![0u8; (bw * bh * 4) as usize];
    for y in 0..h { for x in 0..w {
        let from = ((y * w + x) * 4) as usize;
        let to = (((y + pixels) * bw + x + pixels) * 4) as usize;
        rgba[to..to + 4].copy_from_slice(&image.rgba[from..from + 4]);
    } }
    for y in 0..bh { for x in 0..bw {
        let at = ((y * bw + x) * 4) as usize;
        if rgba[at + 3] == 0 {
            let mut dist = i32::MAX;
            'search: for j in -pixels..=pixels { for i in -pixels..=pixels {
                if i + x >= pixels && j + y >= pixels && i + x < bw - pixels && j + y < bh - pixels
                    && source_alpha(i + x - pixels, j + y - pixels) != 0 {
                    dist = dist.min(i.abs() + j.abs());
                    if dist == 1 { break 'search; }
                }
            } }
            if dist < i32::MAX {
                let percent = (dist - 1) as f32 / (2.0 * pixels as f32 - 1.0);
                for c in 0..4 { rgba[at + c] = (start[c] as f32 * (1.0 - percent) + end[c] as f32 * percent) as u8; }
            }
        } else if outline_only {
            rgba[at..at + 4].fill(0);
        }
    } }
    DecodedPng { width: bw as u32, height: bh as u32, rgba }
}

/// Vanilla `scaleNearest`: each destination pixel takes the source pixel at
/// round(dest / scale), clamped to the image.
fn scale_nearest(image: DecodedPng, scale: [f32; 2], directive: &str) -> Result<DecodedPng> {
    if !scale.iter().all(|value| value.is_finite() && *value > 0.0) {
        bail!("invalid scale in '{directive}'");
    }
    let width = rounded_image_extent(image.width, scale[0], directive)?.max(1);
    let height = rounded_image_extent(image.height, scale[1], directive)?.max(1);
    let pixels = (width as usize).checked_mul(height as usize).filter(|count| *count <= 64 * 1024 * 1024)
        .with_context(|| format!("scaled image is too large in '{directive}'"))?;
    let mut rgba = vec![0u8; pixels * 4];
    let clamp = |value: f32, size: u32| (value.round() as i64).clamp(0, size as i64 - 1) as usize;
    for y in 0..height as usize {
        let source_y = clamp(y as f32 / scale[1], image.height);
        for x in 0..width as usize {
            let source_x = clamp(x as f32 / scale[0], image.width);
            let from = (source_y * image.width as usize + source_x) * 4;
            let to = (y * width as usize + x) * 4;
            rgba[to..to + 4].copy_from_slice(&image.rgba[from..from + 4]);
        }
    }
    Ok(DecodedPng { width, height, rgba })
}

fn flip_x(mut image: DecodedPng) -> DecodedPng {
    for y in 0..image.height as usize {
        for x in 0..(image.width as usize / 2) {
            let a = (y * image.width as usize + x) * 4;
            let b = (y * image.width as usize + (image.width as usize - 1 - x)) * 4;
            for c in 0..4 { image.rgba.swap(a + c, b + c); }
        }
    }
    image
}

fn flip_y(mut image: DecodedPng) -> DecodedPng {
    let row = image.width as usize * 4;
    for y in 0..(image.height as usize / 2) {
        let other = image.height as usize - 1 - y;
        for x in 0..row { image.rgba.swap(y * row + x, other * row + x); }
    }
    image
}

/// Image::readPng: 8-bit RGBA from any non-interlaced PNG Vanilla loads.
pub(crate) fn decode_png(bytes: &[u8]) -> Result<DecodedPng> {
    const SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if bytes.get(..8) != Some(SIG) { bail!("image asset is not PNG"); }
    let mut cursor = 8usize;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut bit_depth = 0u8;
    let mut color_type = 0u8;
    let mut palette = Vec::<[u8; 3]>::new();
    let mut transparency = Vec::<u8>::new();
    let mut idat = Vec::new();
    while cursor + 12 <= bytes.len() {
        let length = u32::from_be_bytes(bytes[cursor..cursor + 4].try_into().unwrap()) as usize;
        let kind = &bytes[cursor + 4..cursor + 8];
        let start = cursor + 8;
        let end = start.checked_add(length).context("PNG chunk length overflow")?;
        if end + 4 > bytes.len() { bail!("truncated PNG chunk"); }
        let data = &bytes[start..end];
        match kind {
            b"IHDR" => {
                if data.len() != 13 { bail!("invalid PNG IHDR"); }
                width = u32::from_be_bytes(data[0..4].try_into().unwrap());
                height = u32::from_be_bytes(data[4..8].try_into().unwrap());
                bit_depth = data[8]; color_type = data[9];
                if data[10] != 0 || data[11] != 0 || data[12] != 0 { bail!("unsupported PNG compression/filter/interlace mode"); }
            }
            b"PLTE" => {
                if data.len() % 3 != 0 { bail!("invalid PNG palette"); }
                palette = data.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect();
            }
            b"tRNS" => transparency = data.to_vec(),
            b"IDAT" => idat.extend_from_slice(data),
            b"IEND" => break,
            _ => {}
        }
        cursor = end + 4;
    }
    if width == 0 || height == 0 { bail!("unsupported PNG dimensions/bit depth"); }
    // Image::readPng: 16-bit channels are stripped to 8 (png_set_strip_16),
    // 1/2/4-bit gray and palette pixels expanded (png_set_packing).
    let channels = match color_type { 6 => 4usize, 2 => 3, 0 => 1, 4 => 2, 3 => 1, _ => bail!("unsupported PNG color type {color_type}") };
    let depth_ok = match color_type { 0 => matches!(bit_depth, 1 | 2 | 4 | 8 | 16), 3 => matches!(bit_depth, 1 | 2 | 4 | 8), _ => matches!(bit_depth, 8 | 16) };
    if !depth_ok { bail!("unsupported PNG dimensions/bit depth"); }
    let bits_per_pixel = channels * bit_depth as usize;
    let bytes_per_pixel = bits_per_pixel.div_ceil(8);
    let stride = (width as usize * bits_per_pixel).div_ceil(8);
    let mut inflated = Vec::new();
    ZlibDecoder::new(idat.as_slice()).read_to_end(&mut inflated).context("inflate PNG IDAT")?;
    let expected = (stride + 1).checked_mul(height as usize).context("PNG size overflow")?;
    if inflated.len() != expected { bail!("unexpected PNG scanline size"); }
    let mut raw = vec![0u8; stride * height as usize];
    let mut previous = vec![0u8; stride];
    for y in 0..height as usize {
        let src = y * (stride + 1);
        let filter = inflated[src];
        let scan = &inflated[src + 1..src + 1 + stride];
        let out = &mut raw[y * stride..(y + 1) * stride];
        for x in 0..stride {
            let left = if x >= bytes_per_pixel { out[x - bytes_per_pixel] } else { 0 };
            let up = previous[x];
            let up_left = if x >= bytes_per_pixel { previous[x - bytes_per_pixel] } else { 0 };
            out[x] = match filter {
                0 => scan[x], 1 => scan[x].wrapping_add(left), 2 => scan[x].wrapping_add(up),
                3 => scan[x].wrapping_add(((u16::from(left) + u16::from(up)) / 2) as u8),
                4 => scan[x].wrapping_add(paeth(left, up, up_left)),
                _ => bail!("unsupported PNG filter {filter}"),
            };
        }
        previous.copy_from_slice(out);
    }
    // png_set_tRNS_to_alpha for gray and RGB images: pixels of the one key
    // color (compared at the file's own depth) are fully transparent.
    let keyed = |pixel: usize| -> bool {
        if !matches!(color_type, 0 | 2) || transparency.len() < channels * 2 { return false; }
        let row = &raw[pixel / width as usize * stride..];
        (0..channels).all(|channel| {
            let bit = (pixel % width as usize * channels + channel) * bit_depth as usize;
            let value = match bit_depth {
                16 => u16::from_be_bytes([row[bit / 8], row[bit / 8 + 1]]),
                depth => (u16::from(row[bit / 8]) >> (8 - depth as usize - bit % 8)) & ((1 << depth) - 1),
            };
            value == u16::from_be_bytes([transparency[channel * 2], transparency[channel * 2 + 1]])
        })
    };
    let transparent = (0..width as usize * height as usize).filter(|&pixel| keyed(pixel)).collect::<Vec<_>>();
    // Unpack to one byte per channel, as the 8-bit path expects.
    let raw = if bit_depth == 8 {
        raw
    } else if bit_depth == 16 {
        raw.chunks_exact(2).map(|c| c[0]).collect()
    } else {
        let depth = bit_depth as usize;
        let mask = (1u16 << depth) as u16 - 1;
        let scale = if color_type == 0 { 255 / mask } else { 1 };
        let mut out = Vec::with_capacity(width as usize * height as usize);
        for row in raw.chunks_exact(stride) {
            for x in 0..width as usize {
                let bit = x * depth;
                let value = (u16::from(row[bit / 8]) >> (8 - depth - bit % 8)) & mask;
                out.push((value * scale) as u8);
            }
        }
        out
    };
    let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
    for pixel in raw.chunks_exact(channels) {
        match color_type {
            6 => rgba.extend_from_slice(pixel),
            2 => rgba.extend_from_slice(&[pixel[0], pixel[1], pixel[2], 255]),
            0 => rgba.extend_from_slice(&[pixel[0], pixel[0], pixel[0], 255]),
            4 => rgba.extend_from_slice(&[pixel[0], pixel[0], pixel[0], pixel[1]]),
            3 => {
                let index = pixel[0] as usize;
                let rgb = palette.get(index).copied().context("PNG palette index outside PLTE")?;
                rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], transparency.get(index).copied().unwrap_or(255)]);
            }
            _ => unreachable!(),
        }
    }
    for pixel in transparent { rgba[pixel * 4 + 3] = 0; }
    Ok(DecodedPng { width, height, rgba })
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let a = i32::from(a); let b = i32::from(b); let c = i32::from(c);
    let p = a + b - c; let pa = (p - a).abs(); let pb = (p - b).abs(); let pc = (p - c).abs();
    if pa <= pb && pa <= pc { a as u8 } else if pb <= pc { b as u8 } else { c as u8 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_operation_tokens_match_vanilla_split_any() {
        assert_eq!(directive_parts("hueshift=12.5"), vec!["hueshift", "12.5"]);
        assert_eq!(directive_parts("crop=0;8;0;16"), vec!["crop", "0", "8", "0", "16"]);
        assert_eq!(directive_parts("replace;ffffff=000000"), vec!["replace", "ffffff", "000000"]);
    }

    #[test]
    fn image_spaces_filter_removes_visual_equals_directives() {
        let filtered = filter_processing("/plants/example.png?hueshift=37?saturation=-5?brightness=10?flipx").unwrap();
        assert_eq!(filtered, "/plants/example.png?flipx");
    }
    #[test]
    fn image_size_metadata_reads_png_header_without_inflating_pixels() {
        let mut png = vec![0u8; 33];
        png[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
        png[8..12].copy_from_slice(&13u32.to_be_bytes());
        png[12..16].copy_from_slice(b"IHDR");
        png[16..20].copy_from_slice(&32u32.to_be_bytes());
        png[20..24].copy_from_slice(&16u32.to_be_bytes());
        assert_eq!(png_dimensions(&png).unwrap(), [32, 16]);
    }

    fn png_bytes(width: u32, height: u32, depth: u8, color: u8, scanlines: &[u8]) -> Vec<u8> {
        png_bytes_keyed(width, height, depth, color, &[], scanlines)
    }

    fn png_bytes_keyed(width: u32, height: u32, depth: u8, color: u8, key: &[u8], scanlines: &[u8]) -> Vec<u8> {
        use std::io::Write;
        fn chunk(out: &mut Vec<u8>, kind: &[u8], data: &[u8]) {
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            out.extend_from_slice(kind);
            out.extend_from_slice(data);
            out.extend_from_slice(&[0, 0, 0, 0]);
        }
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[depth, color, 0, 0, 0]);
        chunk(&mut png, b"IHDR", &ihdr);
        if !key.is_empty() { chunk(&mut png, b"tRNS", key); }
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(scanlines).unwrap();
        chunk(&mut png, b"IDAT", &z.finish().unwrap());
        chunk(&mut png, b"IEND", &[]);
        png
    }

    #[test]
    fn png_16_bit_rgba_is_stripped_to_high_bytes_like_libpng() {
        // One row, two pixels: filter byte then RGBA16.
        let row = [0u8, 0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xff, 0xff, 0, 0, 0, 0, 0, 0, 0, 0];
        let decoded = decode_png(&png_bytes(2, 1, 16, 6, &row)).unwrap();
        assert_eq!(decoded.rgba, vec![0x12, 0x56, 0x9a, 0xff, 0, 0, 0, 0]);
    }

    #[test]
    fn png_key_color_is_transparent() {
        let alpha = |png: Vec<u8>| decode_png(&png).unwrap().rgba.chunks_exact(4).map(|p| p[3]).collect::<Vec<_>>();
        assert_eq!(alpha(png_bytes_keyed(3, 1, 1, 0, &[0, 0], &[0, 0b1010_0000])), [255, 0, 255]);
        assert_eq!(alpha(png_bytes_keyed(2, 1, 8, 2, &[0, 1, 0, 2, 0, 3], &[0, 1, 2, 3, 1, 2, 4])), [0, 255]);
        assert_eq!(alpha(png_bytes_keyed(2, 1, 16, 0, &[0x12, 0x34], &[0, 0x12, 0x34, 0x12, 0x35])), [0, 255]);
    }

    #[test]
    fn png_1_bit_gray_expands_to_full_range() {
        let row = [0u8, 0b1010_0000];
        let decoded = decode_png(&png_bytes(3, 1, 1, 0, &row)).unwrap();
        assert_eq!(decoded.rgba, vec![255, 255, 255, 255, 0, 0, 0, 255, 255, 255, 255, 255]);
    }

    #[test]
    fn image_size_scale_rounding_matches_vanilla_vector_round() {
        assert_eq!(rounded_image_extent(17, 0.5, "scale=0.5").unwrap(), 9);
        assert_eq!(rounded_image_extent(16, 2.0, "scale=2").unwrap(), 32);
    }

}
