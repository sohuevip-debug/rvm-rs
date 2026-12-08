//! Text-variant RVM parser ("UKP3d" / line-based PDMS text format).
//!
//! Some exporters write RVM in a plain-text dialect instead of the classic
//! big-endian binary chunk format. The file starts with an ASCII `HEAD` line
//! followed by `UKP3d`, and encodes the same records:
//!
//! ```text
//! HEAD / " 1 1" / UKP3d / date
//! MODL / " 1 1" / <project> / <db name>
//! CNTB / " 1 3" / <name> / <tx ty tz> / <material> <transparency> <2>
//!   ... nested CNTB ... / PRIM ... / CNTE
//! PRIM / " 1 1" / <kind> / 3x4 matrix (metres) / <pos> / <pos> / <params...>
//! COLR / " 1 1" / <index> <r> <g> <b>
//! END: / " 1 1"
//! ```
//!
//! Key semantic notes (verified against PlantAssistant's SITE.g3d parse cache):
//! - The PRIM 3x4 matrix is stored in metres: rotation entries are cos/sin
//!   divided by 1000 and the translation column equals the world position in
//!   metres. Multiplying by 1000 recovers the binary format's mm values.
//! - Primitive parameters use the same unit and ordering as the binary
//!   variant (Cylinder = radius/height, Snout = 9 values across two lines...).
//! - CNTB line 4 carries the material id (a COLR index), transparency, and a
//!   constant trailing `2`.
//! - PRIM blocks repeat the world position on two lines; both always agree
//!   with the matrix translation column, so the matrix alone is used.

use crate::math::BBox3;
use crate::parser::rvm::pdms_color_rgb;
use crate::parser::ParseError;
use crate::store::geometry::*;
use crate::store::node::*;
use crate::store::Store;
use glam::{Affine3A, Mat3A, Vec3};
use std::collections::HashMap;

/// Number of trailing scalar parameters for each fixed-size primitive kind.
/// Faceted geometry (kind 11) is variable-length and handled separately.
fn param_count(kind_id: u32) -> Result<usize, ParseError> {
    Ok(match kind_id {
        1 => 7,  // Pyramid
        2 => 3,  // Box
        3 => 4,  // RectangularTorus
        4 => 3,  // CircularTorus
        5 => 2,  // EllipticalDish
        6 => 2,  // SphericalDish
        7 => 9,  // Snout
        8 => 2,  // Cylinder
        9 => 1,  // Sphere
        10 => 2, // Line
        _ => return Err(ParseError::InvalidGeometryKind { kind: kind_id }),
    })
}

struct Lines<'a> {
    lines: Vec<&'a str>,
    cursor: usize,
}

impl<'a> Lines<'a> {
    fn new(input: &'a str) -> Self {
        Lines {
            lines: input.lines().collect(),
            cursor: 0,
        }
    }

    /// Next non-empty line, or None at end of file.
    fn next_non_empty(&mut self) -> Option<&'a str> {
        while self.cursor < self.lines.len() {
            let line = self.lines[self.cursor];
            self.cursor += 1;
            if !line.trim().is_empty() {
                return Some(line);
            }
        }
        None
    }
}

/// Reads `count` whitespace-separated f32 values, spanning as many lines as
/// needed (PDMS text writers wrap parameter lists at arbitrary widths).
fn read_params(lines: &mut Lines, count: usize) -> Result<Vec<f32>, ParseError> {
    let mut values = Vec::with_capacity(count);
    while values.len() < count {
        let line = lines
            .next_non_empty()
            .ok_or(ParseError::UnexpectedEof { offset: 0 })?;
        for token in line.split_whitespace() {
            let value: f32 = token
                .parse()
                .map_err(|_| ParseError::AttributeError(format!("invalid number {:?} in primitive parameters", token)))?;
            values.push(value);
            if values.len() == count {
                break;
            }
        }
    }
    Ok(values)
}

fn read_vec3_line(lines: &mut Lines) -> Result<Vec3, ParseError> {
    let values = read_params(lines, 3)?;
    Ok(Vec3::new(values[0], values[1], values[2]))
}

/// Reads 1..=max whitespace-separated f32 values from a single non-empty line.
/// Unlike `read_params`, this never consumes the following line: PDMS Mk12
/// text exports write a single-value CNTB flag line, and consuming the next
/// line as a continuation would swallow the following chunk tag.
fn read_params_line(lines: &mut Lines, min: usize, max: usize) -> Result<Vec<f32>, ParseError> {
    let line = lines
        .next_non_empty()
        .ok_or(ParseError::UnexpectedEof { offset: 0 })?;
    let mut values = Vec::with_capacity(max);
    for token in line.split_whitespace() {
        if values.len() == max {
            break;
        }
        let value: f32 = token.parse().map_err(|_| {
            ParseError::AttributeError(format!("invalid number {:?} in {:?}", token, line))
        })?;
        values.push(value);
    }
    if values.len() < min {
        return Err(ParseError::AttributeError(format!(
            "expected at least {min} values on one line, found {} in {:?}",
            values.len(),
            line
        )));
    }
    Ok(values)
}

/// Conservative local bounding box per primitive kind, mirroring the
/// tessellator's local conventions after `into_rvm_frame`: cylinder/snout
/// span z -h/2..h/2 with radius in xy, pyramid/dish span z 0..h, a 90-degree
/// torus sweeps the +x/+y quadrant with its tube along z. Only used for
/// metadata; tessellation comes from parameters.
fn local_bbox(kind_id: u32, params: &[f32]) -> BBox3 {
    match kind_id {
        1 => {
            // Pyramid: bottom radii, top radii, offset, height (z 0..h)
            let rx = params[0].max(params[2]) + params[4].abs();
            let ry = params[1].max(params[3]) + params[5].abs();
            let h = params[6];
            BBox3::from_min_max(Vec3::new(-rx, -ry, 0.0), Vec3::new(rx, ry, h))
        }
        2 => {
            let (hx, hy, hz) = (params[0] / 2.0, params[1] / 2.0, params[2] / 2.0);
            BBox3::from_min_max(Vec3::new(-hx, -hy, -hz), Vec3::new(hx, hy, hz))
        }
        3 => {
            // RectangularTorus: inner/outer radius, height; sweep in xy
            let (ri, ro) = (params[0].abs(), params[1].abs());
            let (lo, hi) = quadrant_range(ri, ro, params[3]);
            BBox3::from_min_max(
                Vec3::new(lo, lo, -params[2].abs() / 2.0),
                Vec3::new(hi, hi, params[2].abs() / 2.0),
            )
        }
        4 => {
            // CircularTorus: bend radius = offset, tube = radius; sweep xy
            let (r_bend, r_tube) = (params[0].abs(), params[1].abs());
            let (lo, hi) = quadrant_range(r_bend - r_tube, r_bend + r_tube, params[2]);
            BBox3::from_min_max(
                Vec3::new(lo, lo, -r_tube),
                Vec3::new(hi, hi, r_tube),
            )
        }
        5 | 6 => {
            // Elliptical/Spherical dish: z 0..h
            let r = params[0].abs();
            BBox3::from_min_max(Vec3::new(-r, -r, 0.0), Vec3::new(r, r, params[1].abs()))
        }
        7 => {
            // Snout: z -h/2..h/2 centred, radius in xy
            let r = params[0].abs().max(params[1].abs()) + params[3].abs().max(params[4].abs());
            BBox3::from_min_max(
                Vec3::new(-r, -r, -params[2].abs() / 2.0),
                Vec3::new(r, r, params[2].abs() / 2.0),
            )
        }
        8 | 10 => {
            // Cylinder and centreline rod: radius xy, height z centred
            let r = params[0].abs();
            BBox3::from_min_max(
                Vec3::new(-r, -r, -params[1].abs() / 2.0),
                Vec3::new(r, r, params[1].abs() / 2.0),
            )
        }
        9 => {
            // Sphere
            let r = params[0].abs();
            BBox3::from_min_max(Vec3::splat(-r), Vec3::splat(r))
        }
        _ => BBox3::new(),
    }
}

/// Radial sweep envelope for an arc of `angle` radians starting on the +x
/// axis: a 90-degree sweep covers exactly [inner, outer] on both bend axes;
/// other angles fall back to the symmetric full envelope.
fn quadrant_range(inner: f32, outer: f32, angle: f32) -> (f32, f32) {
    if (angle - std::f32::consts::FRAC_PI_2).abs() < 0.05 {
        (inner.min(0.0), outer)
    } else {
        (-outer, outer)
    }
}

fn parse_text_facet_group(lines: &mut Lines) -> Result<FacetGroup, ParseError> {
    let polygon_count_line = lines
        .next_non_empty()
        .ok_or(ParseError::UnexpectedEof { offset: 0 })?;
    let num_polygons: usize = polygon_count_line
        .trim()
        .parse()
        .map_err(|_| ParseError::AttributeError(format!("invalid facet polygon count {:?}", polygon_count_line)))?;

    // Grow vectors as records are actually decoded instead of reserving
    // count-sized buffers up front (counts come from untrusted input).
    let mut polygons = Vec::new();
    for _ in 0..num_polygons {
        let contour_count_line = lines
            .next_non_empty()
            .ok_or(ParseError::UnexpectedEof { offset: 0 })?;
        let num_contours: usize = contour_count_line
            .trim()
            .parse()
            .map_err(|_| ParseError::AttributeError(format!("invalid facet contour count {:?}", contour_count_line)))?;
        let mut contours = Vec::new();
        for _ in 0..num_contours {
            let vertex_count_line = lines
                .next_non_empty()
                .ok_or(ParseError::UnexpectedEof { offset: 0 })?;
            let vertex_count: usize = vertex_count_line
                .trim()
                .parse()
                .map_err(|_| ParseError::AttributeError(format!("invalid facet vertex count {:?}", vertex_count_line)))?;
            let mut vertices = Vec::new();
            let mut normals = Vec::new();
            for _ in 0..vertex_count {
                let position = read_vec3_line(lines)?;
                let normal = read_vec3_line(lines)?;
                vertices.push(position);
                normals.push(normal);
            }
            contours.push(Contour { vertices, normals });
        }
        polygons.push(Polygon { contours });
    }
    Ok(FacetGroup { polygons })
}

pub fn parse_rvm_text(input: &[u8], store: &mut Store) -> Result<(), ParseError> {
    let geometry_start = store.geometry_count();
    let text = std::str::from_utf8(input)
        .map_err(|_| ParseError::AttributeError("text RVM file is not valid UTF-8".to_string()))?;
    // Rust's `str::trim()` does not remove the Unicode BOM (U+FEFF), so strip
    // it here before the line scanner sees the leading "HEAD" tag.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = Lines::new(text);
    let mut colors = HashMap::<u32, u32>::new();

    // ---- HEAD ----
    let head_tag = lines
        .next_non_empty()
        .ok_or(ParseError::UnexpectedEof { offset: 0 })?;
    if head_tag.trim() != "HEAD" {
        return Err(ParseError::InvalidChunkHeader {
            offset: 0,
            expected: "HEAD".to_string(),
            found: head_tag.trim().to_string(),
        });
    }
    let _head_version_line = lines.next_non_empty(); // " 1 1"
    let info = lines
        .next_non_empty()
        .unwrap_or_default()
        .trim()
        .to_string();
    let date = lines
        .next_non_empty()
        .unwrap_or_default()
        .trim()
        .to_string();

    // PDMS Mk12 text exports insert extra metadata lines (user name,
    // "Unicode UTF-8", ...) between the date and MODL. The UKP3d dialect has
    // none. Skip any such line until MODL turns up, but never skip a real
    // chunk tag so a malformed file still fails loudly.
    let mut modl_tag = lines
        .next_non_empty()
        .ok_or(ParseError::UnexpectedEof { offset: 0 })?;
    let mut skipped_header = 0usize;
    while modl_tag.trim() != "MODL" {
        skipped_header += 1;
        if skipped_header > 16
            || matches!(
                modl_tag.trim(),
                "CNTB" | "CNTE" | "PRIM" | "OBST" | "INSU" | "COLR" | "END:"
            )
        {
            return Err(ParseError::InvalidChunkHeader {
                offset: 0,
                expected: "MODL".to_string(),
                found: modl_tag.trim().to_string(),
            });
        }
        modl_tag = lines
            .next_non_empty()
            .ok_or(ParseError::UnexpectedEof { offset: 0 })?;
    }

    let file_node = FileNode {
        info: store.intern_string(&info),
        note: store.intern_string(""),
        date: store.intern_string(&date),
        user: store.intern_string(""),
        encoding: store.intern_string(&info),
        path: store.intern_string(""),
    };
    let file_id = store.new_node(NodeKind::File(file_node));
    store.set_node_version(file_id, 1);
    store.push_node_context(file_id);

    // ---- MODL (tag already consumed by the header scan above) ----
    let _modl_version_line = lines.next_non_empty();
    let project = lines
        .next_non_empty()
        .unwrap_or_default()
        .trim()
        .to_string();
    let db_name = lines
        .next_non_empty()
        .unwrap_or_default()
        .trim()
        .to_string();
    let model_node = ModelNode {
        project: store.intern_string(&project),
        name: store.intern_string(&db_name),
        first_color: None,
    };
    let model_id = store.new_node(NodeKind::Model(model_node));
    store.set_node_version(model_id, 1);
    store.push_node_context(model_id);

    // ---- body ----
    while let Some(tag_line) = lines.next_non_empty() {
        match tag_line.trim() {
            "CNTB" => {
                let _version_line = lines.next_non_empty();
                let name = lines
                    .next_non_empty()
                    .ok_or(ParseError::UnexpectedEof { offset: 0 })?
                    .trim()
                    .to_string();
                // Binary CNTB translations are stored in mm and scaled to
                // metres on load; the text variant stores mm as well.
                let translation_mm = read_vec3_line(&mut lines)?;
                // UKP3d writes three flag values ("101 0 2"); PDMS Mk12
                // writes a single material id ("1"). Never let this consume
                // a following line, or the next chunk tag would be swallowed.
                let flags = read_params_line(&mut lines, 1, 3)?;
                let material = flags[0] as u32;
                let transparency = flags.get(1).copied().unwrap_or(0.0) as u32;
                let third_flag = flags.get(2).copied().unwrap_or(0.0) as u8;

                let group_node = GroupNode {
                    name: store.intern_string(&name),
                    translation: translation_mm * 0.001,
                    material,
                    transparency,
                    id: -1,
                    bbox_world: BBox3::new(),
                    first_geometry: None,
                    attributes: Vec::new(),
                };
                let node_id = store.new_node(NodeKind::Group(group_node));
                store.set_group_cntb_flags(node_id, [flags[0] as u8, transparency as u8, third_flag, 0]);
                store.set_node_version(node_id, 1);
                store.push_node_context(node_id);
            }
            "CNTE" => {
                // Consume the terminator's own version line (" 1 1").
                let _version_line = lines.next_non_empty();
                // Mirrors the binary parser: pop only when inside a group.
                if let Some(id) = store.current_node().filter(|id| {
                    matches!(
                        store.get_node(*id).map(|node| &node.kind),
                        Some(NodeKind::Group(_))
                    )
                }) {
                    store.set_group_end_version(id, 1);
                    store.pop_node_context();
                }
            }
            "PRIM" | "OBST" | "INSU" => {
                let geo_type = match tag_line.trim() {
                    "OBST" => GeometryType::Obstruction,
                    "INSU" => GeometryType::Insulation,
                    _ => GeometryType::Primitive,
                };
                let _version_line = lines.next_non_empty();
                let kind_line = lines
                    .next_non_empty()
                    .ok_or(ParseError::UnexpectedEof { offset: 0 })?
                    .trim()
                    .to_string();
                let kind_id: u32 = kind_line
                    .parse()
                    .map_err(|_| ParseError::AttributeError(format!("invalid primitive kind {:?}", kind_line)))?;

                // 3x4 matrix stored in metres -> binary-equivalent mm
                // transform. Text rows are the matrix rows; glam columns are
                // built from the transposed layout.
                let mut matrix = [0.0f32; 12];
                for row in 0..3 {
                    let values = read_params(&mut lines, 4)?;
                    matrix[row * 4..row * 4 + 4].copy_from_slice(&values);
                }
                let mat = Mat3A::from_cols_array(&[
                    matrix[0] * 1000.0, matrix[4] * 1000.0, matrix[8] * 1000.0,
                    matrix[1] * 1000.0, matrix[5] * 1000.0, matrix[9] * 1000.0,
                    matrix[2] * 1000.0, matrix[6] * 1000.0, matrix[10] * 1000.0,
                ]);
                let translation = Vec3::new(
                    matrix[3] * 1000.0,
                    matrix[7] * 1000.0,
                    matrix[11] * 1000.0,
                );
                let transform = Affine3A::from_mat3_translation(mat.into(), translation);

                // Two identical world-position lines follow; both always agree
                // with the matrix translation column, so they are skipped.
                let _pos_a = read_vec3_line(&mut lines)?;
                let _pos_b = read_vec3_line(&mut lines)?;

                let parent_id = store.current_node().ok_or(ParseError::InvalidChunkHeader {
                    offset: 0,
                    expected: "PRIM/OBST/INSU inside a model or CNTB group".to_string(),
                    found: "no current group".to_string(),
                })?;
                let material = store
                    .get_node(parent_id)
                    .and_then(|node| match &node.kind {
                        NodeKind::Group(group) => Some(group.material),
                        _ => None,
                    })
                    .unwrap_or(0);
                let parent_transparency = store
                    .get_node(parent_id)
                    .and_then(|node| match &node.kind {
                        NodeKind::Group(group) => Some(group.transparency),
                        _ => None,
                    })
                    .unwrap_or(0);
                let color = colors
                    .get(&material)
                    .copied()
                    .or_else(|| pdms_color_rgb(material))
                    .unwrap_or(0x808080);

                let (kind, bbox_local) = if kind_id == 11 {
                    let facet_group = parse_text_facet_group(&mut lines)?;
                    let mut bbox = BBox3::from_min_max(Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
                    for polygon in &facet_group.polygons {
                        for contour in &polygon.contours {
                            for vertex in &contour.vertices {
                                bbox.min = bbox.min.min(*vertex);
                                bbox.max = bbox.max.max(*vertex);
                            }
                        }
                    }
                    (GeometryKind::FacetGroup(facet_group), bbox)
                } else {
                    let params = read_params(&mut lines, param_count(kind_id)?)?;
                    (
                        geometry_kind_from_params(kind_id, &params)?,
                        local_bbox(kind_id, &params),
                    )
                };

                let geo_id = store.new_geometry(parent_id, kind);
                if let Some(geo) = store.get_geometry_mut(geo_id) {
                    geo.transform = transform;
                    geo.geo_type = geo_type;
                    geo.transparency = parent_transparency;
                    geo.color = color;
                    geo.color_rgb = color;
                    geo.bbox_local = bbox_local;
                    geo.bbox_world = bbox_local.transform(&transform);
                }
                store.set_geometry_version(geo_id, 1);
                store.set_geometry_material(geo_id, material);
            }
            "COLR" => {
                let _version_line = lines.next_non_empty();
                let values = read_params(&mut lines, 4)?;
                let record = ColorRecord {
                    color_kind: 1,
                    color_index: values[0] as u32,
                    rgb: ((values[1] as u32 & 0xff) << 16)
                        | ((values[2] as u32 & 0xff) << 8)
                        | (values[3] as u32 & 0xff),
                    alpha: 255,
                };
                colors.insert(record.color_index, record.rgb);
                store.push_color_record(record);
            }
            "END:" | "END" => {
                break;
            }
            other => {
                return Err(ParseError::AttributeError(format!(
                    "unexpected text RVM record {:?}",
                    other
                )))
            }
        }
    }

    while store.current_node().is_some() {
        store.pop_node_context();
    }
    store.apply_rvm_colors_for_range(geometry_start, &colors);
    Ok(())
}

fn geometry_kind_from_params(kind_id: u32, params: &[f32]) -> Result<GeometryKind, ParseError> {
    let v = |i: usize| params[i];
    Ok(match kind_id {
        1 => GeometryKind::Pyramid(Pyramid {
            bottom: [v(0), v(1)],
            top: [v(2), v(3)],
            offset: [v(4), v(5)],
            height: v(6),
        }),
        2 => GeometryKind::Box(Box {
            lengths: [v(0), v(1), v(2)],
        }),
        3 => GeometryKind::RectangularTorus(RectangularTorus {
            inner_radius: v(0),
            outer_radius: v(1),
            height: v(2),
            angle: v(3),
        }),
        4 => GeometryKind::CircularTorus(CircularTorus {
            offset: v(0),
            radius: v(1),
            angle: v(2),
        }),
        5 => GeometryKind::EllipticalDish(EllipticalDish {
            base_radius: v(0),
            height: v(1),
        }),
        6 => GeometryKind::SphericalDish(SphericalDish {
            base_radius: v(0),
            height: v(1),
        }),
        7 => GeometryKind::Snout(Snout {
            radius_bottom: v(0),
            radius_top: v(1),
            height: v(2),
            offset_x: v(3),
            offset_y: v(4),
            bottom_shear_x: v(5),
            bottom_shear_y: v(6),
            top_shear_x: v(7),
            top_shear_y: v(8),
        }),
        8 => GeometryKind::Cylinder(Cylinder {
            radius: v(0),
            height: v(1),
        }),
        9 => GeometryKind::Sphere(Sphere { radius: v(0) }),
        10 => GeometryKind::Line(Line {
            radius: v(0),
            height: v(1),
        }),
        _ => return Err(ParseError::InvalidGeometryKind { kind: kind_id }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PDMS Mk12 text exports: UTF-8 BOM, extra HEAD metadata lines (user,
    /// encoding), and a single-value CNTB flag line. All three used to break
    /// parsing (the BOM even routed the file into the binary parser).
    #[test]
    fn parses_bom_prefixed_mk12_text() {
        let text = "\u{feff}HEAD\r\n     1     2\r\nAVEVA PDMS Design Mk12\r\n\r\nTue Jan 27 17:25:46 2026\r\nasus@T174\r\nUnicode UTF-8\r\nMODL\r\n     1     1\r\nXYU\r\n/all\r\nCNTB\r\n     1     2\r\n/GROUP\r\n0 0 0\r\n1\r\nPRIM\r\n     1     1\r\n     8\r\n0 -0.001 0 1.5\r\n-0.001 0 0 10.15\r\n0 0 -0.001 1.575\r\n-16.7 -16.7 -1225\r\n16.7 16.7 1225\r\n100 200\r\nCNTE\r\n     1     1\r\nEND:\r\n     1     1\r\n";
        let mut store = Store::new();
        parse_rvm_text(text.as_bytes(), &mut store).expect("BOM-prefixed Mk12 text RVM must parse");
        assert_eq!(store.geometry_count(), 1);
        assert!(store.node_count() >= 3, "expected file + model + group nodes");
    }

    /// The three-value CNTB flag line of the UKP3d dialect must still work.
    #[test]
    fn parses_ukp3d_three_value_flags() {
        let text = "HEAD\r\n 1 1\r\nUKP3d\r\n\r\nSun,04 Oct 2026 14:06:46\r\n\r\nMODL\r\n 1 1\r\nproject\r\n/DESIGN\r\nCNTB\r\n 1 3\r\nSITE\r\n0 0 0\r\n101 0 2\r\nPRIM\r\n 1 1\r\n8\r\n0 0.001 0 18.3572\r\n0.001 0 0 30.8961\r\n-0 0 -0.001 4.2494\r\n18357.25 30896.18 4249.44\r\n18357.25 30896.18 4249.44\r\n150 690.8\r\nCNTE\r\n 1 1\r\nEND:\r\n 1 1\r\n";
        let mut store = Store::new();
        parse_rvm_text(text.as_bytes(), &mut store).expect("UKP3d text RVM must parse");
        assert_eq!(store.geometry_count(), 1);
    }
}
