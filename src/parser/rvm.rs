use crate::parser::common::{parse_f32, parse_u32, parse_vec3};
use crate::parser::ParseError;
use crate::store::geometry::*;
use crate::store::node::*;
use crate::store::Store;
use glam::{Affine3A, Mat3A, Vec3};
use nom::IResult;
use std::convert::TryInto;

pub fn parse_rvm(input: &[u8], store: &mut Store) -> Result<(), ParseError> {
    let mut offset = 0usize;
    let mut current_color: u32 = 0;

    while offset + 20 <= input.len() {
        if input[offset..offset + 16].iter().all(|b| *b == 0) {
            break;
        }

        let (chunk_type, next_offset, chunk_data) = read_chunk(input, offset)?;

        match chunk_type.as_str() {
            "HEAD" => parse_head(chunk_data, store)?,
            "MODL" => parse_modl(chunk_data, store)?,
            "CNTB" => parse_cntb(chunk_data, store)?,
            "CNTE" => parse_cnte(store),
            "COLR" => {
                current_color = parse_colr(chunk_data)?;
            }
            "PRIM" | "OBST" | "INSU" => {
                let geo_type = match chunk_type.as_str() {
                    "OBST" => GeometryType::Obstruction,
                    "INSU" => GeometryType::Insulation,
                    _ => GeometryType::Primitive,
                };
                parse_geometry_chunk(chunk_data, store, geo_type, current_color)?;
            }
            "END" | "END\0" | "END:" => break,
            _ => { /* 未知块直接跳过 */ }
        }

        if next_offset <= offset {
            break;
        }
        offset = next_offset;
    }

    Ok(())
}

fn read_chunk(input: &[u8], offset: usize) -> Result<(String, usize, &[u8]), ParseError> {
    if offset + 20 > input.len() {
        return Err(ParseError::UnexpectedEof { offset });
    }

    let tag_bytes = &input[offset..offset + 16];
    let chunk_type = decode_chunk_type(tag_bytes);
    let next_offset =
        u32::from_be_bytes(input[offset + 16..offset + 20].try_into().unwrap()) as usize;

    let minimum_next_offset = offset.checked_add(24).ok_or(ParseError::UnexpectedEof { offset })?;
    if next_offset > input.len() || next_offset < minimum_next_offset {
        return Err(ParseError::InvalidChunkHeader {
            offset,
            expected: "valid next offset after the 24-byte RVM chunk header".to_string(),
            found: format!("{} -> {}", chunk_type, next_offset),
        });
    }

    let data = &input[offset + 20..next_offset];
    Ok((chunk_type, next_offset, data))
}

fn decode_chunk_type(bytes: &[u8]) -> String {
    if bytes.len() == 16 {
        bytes
            .chunks_exact(4)
            .filter_map(|chunk| {
                let v = u32::from_be_bytes(chunk.try_into().ok()?);
                char::from_u32(v)
            })
            .collect()
    } else {
        String::from_utf8_lossy(bytes).to_string()
    }
}

fn decode_padded_string(bytes: &[u8]) -> String {
    let trimmed = bytes.split(|b| *b == 0).next().unwrap_or(&[]);
    String::from_utf8_lossy(trimmed).to_string()
}

fn read_u32(data: &[u8], pos: &mut usize) -> Result<u32, ParseError> {
    if *pos + 4 > data.len() {
        return Err(ParseError::UnexpectedEof { offset: *pos });
    }
    let v = u32::from_be_bytes(data[*pos..*pos + 4].try_into().unwrap());
    *pos += 4;
    Ok(v)
}

fn read_f32(data: &[u8], pos: &mut usize) -> Result<f32, ParseError> {
    if *pos + 4 > data.len() {
        return Err(ParseError::UnexpectedEof { offset: *pos });
    }
    let v = f32::from_bits(u32::from_be_bytes(data[*pos..*pos + 4].try_into().unwrap()));
    *pos += 4;
    Ok(v)
}

fn read_rvm_string(data: &[u8], pos: &mut usize) -> Result<String, ParseError> {
    let words = read_u32(data, pos)? as usize;
    let byte_len = words.checked_mul(4).ok_or(ParseError::UnexpectedEof { offset: *pos })?;
    let end = pos.checked_add(byte_len).ok_or(ParseError::UnexpectedEof { offset: *pos })?;
    if end > data.len() {
        return Err(ParseError::UnexpectedEof { offset: *pos });
    }
    let value = data[*pos..end].split(|byte| *byte == 0).next().unwrap_or(&[]);
    *pos = end;
    Ok(String::from_utf8_lossy(value).to_string())
}

fn parse_head(data: &[u8], store: &mut Store) -> Result<(), ParseError> {
    // read_chunk retains the last 4-byte chunk-header field at data[0].
    let mut pos = 0usize;
    let _header_reserved = read_u32(data, &mut pos)?;
    let version = read_u32(data, &mut pos)?;
    let info = read_rvm_string(data, &mut pos)?;
    let note = read_rvm_string(data, &mut pos)?;
    let date = read_rvm_string(data, &mut pos)?;
    let user = read_rvm_string(data, &mut pos)?;
    let encoding = if version >= 2 { read_rvm_string(data, &mut pos)? } else { String::new() };

    let file_node = FileNode {
        info: store.intern_string(&info),
        note: store.intern_string(&note),
        date: store.intern_string(&date),
        user: store.intern_string(&user),
        encoding: store.intern_string(&encoding),
        path: store.intern_string(""),
    };

    let file_id = store.new_node(NodeKind::File(file_node));
    store.push_node_context(file_id);
    Ok(())
}

fn parse_modl(data: &[u8], store: &mut Store) -> Result<(), ParseError> {
    let mut pos = 0usize;
    let _header_reserved = read_u32(data, &mut pos)?;
    let _version = read_u32(data, &mut pos)?;
    let project = read_rvm_string(data, &mut pos)?;
    let model_name = read_rvm_string(data, &mut pos)?;

    let model_node = ModelNode {
        project: store.intern_string(&project),
        name: store.intern_string(&model_name),
        first_color: None,
    };

    let node_id = store.new_node(NodeKind::Model(model_node));
    store.push_node_context(node_id);
    Ok(())
}

fn parse_cntb(data: &[u8], store: &mut Store) -> Result<(), ParseError> {
    let mut pos = 0usize;
    let _header_reserved = read_u32(data, &mut pos)?;
    let version = read_u32(data, &mut pos)?;
    let name = read_rvm_string(data, &mut pos)?;

    let translation = Vec3::new(
        read_f32(data, &mut pos)?,
        read_f32(data, &mut pos)?,
        read_f32(data, &mut pos)?,
    ) * 0.001;
    let material = read_u32(data, &mut pos)?;

    let inherited_transparency = store.current_node()
        .and_then(|id| store.get_node(id))
        .and_then(|node| match &node.kind {
            NodeKind::Group(group) => Some(group.transparency),
            _ => None,
        }).unwrap_or(0);
    let transparency = if version > 2 {
        (read_u32(data, &mut pos)? >> 24) & 0xff
    } else {
        inherited_transparency
    };

    let group_node = GroupNode {
        name: store.intern_string(&name),
        translation,
        material,
        transparency,
        id: -1,
        bbox_world: crate::math::BBox3::new(),
        first_geometry: None,
        attributes: Vec::new(),
    };

    let node_id = store.new_node(NodeKind::Group(group_node));
    store.push_node_context(node_id);
    Ok(())
}

fn parse_cnte(store: &mut Store) {
    let is_group = store.current_node()
        .and_then(|id| store.get_node(id))
        .map(|node| matches!(&node.kind, NodeKind::Group(_)))
        .unwrap_or(false);
    if is_group {
        store.pop_node_context();
    }
}

fn parse_colr(data: &[u8]) -> Result<u32, ParseError> {
    if data.len() < 16 {
        return Err(ParseError::UnexpectedEof { offset: data.len() });
    }

    let color = u32::from_be_bytes(data[12..16].try_into().unwrap());
    Ok(color & 0x00FF_FFFF)
}

fn parse_geometry_chunk(
    data: &[u8],
    store: &mut Store,
    geo_type: GeometryType,
    current_color: u32,
) -> Result<(), ParseError> {
    // Minimum size: reserved(4) + version(4) + kind(4) + matrix(48) + bbox(24) = 84 bytes
    if data.len() < 84 {
        return Err(ParseError::UnexpectedEof { offset: data.len() });
    }

    let mut pos = 0usize;
    let _header_reserved = read_u32(data, &mut pos)?;
    let _version = read_u32(data, &mut pos)?;
    let kind_id = read_u32(data, &mut pos)?;

    // RVM 使用列优先 3x4 矩阵，字段顺序为：
    // m00 m10 m20 m01 m11 m21 m02 m12 m22 m03 m13 m23
    let mut m = [0f32; 12];
    for item in &mut m {
        *item = read_f32(data, &mut pos)?;
    }

    let m00 = m[0];
    let m10 = m[1];
    let m20 = m[2];
    let m01 = m[3];
    let m11 = m[4];
    let m21 = m[5];
    let m02 = m[6];
    let m12 = m[7];
    let m22 = m[8];
    let m03 = m[9];
    let m13 = m[10];
    let m23 = m[11];

    let mat = Mat3A::from_cols_array(&[
        m00, m10, m20, //
        m01, m11, m21, //
        m02, m12, m22,
    ]);
    let translation = Vec3::new(m03, m13, m23);
    let transform = Affine3A::from_mat3_translation(mat.into(), translation);

    let bbox_min = Vec3::new(
        read_f32(data, &mut pos)?,
        read_f32(data, &mut pos)?,
        read_f32(data, &mut pos)?,
    );
    let bbox_max = Vec3::new(
        read_f32(data, &mut pos)?,
        read_f32(data, &mut pos)?,
        read_f32(data, &mut pos)?,
    );
    let bbox = crate::math::BBox3::from_min_max(bbox_min, bbox_max);

    let inherited_transparency = store.current_node()
        .and_then(|id| store.get_node(id))
        .and_then(|node| match &node.kind {
            NodeKind::Group(group) => Some(group.transparency),
            _ => None,
        }).unwrap_or(0);
    let transparency = if geo_type == GeometryType::Primitive {
        inherited_transparency
    } else {
        (read_u32(data, &mut pos)? >> 24) & 0xff
    };
    let remaining = &data[pos..];
    let kind = match kind_id {
        1 if remaining.len() >= 28 => {
            // Pyramid
            let mut p = 0;
            GeometryKind::Pyramid(Pyramid {
                bottom: [read_f32(remaining, &mut p)?, read_f32(remaining, &mut p)?],
                top: [read_f32(remaining, &mut p)?, read_f32(remaining, &mut p)?],
                offset: [read_f32(remaining, &mut p)?, read_f32(remaining, &mut p)?],
                height: read_f32(remaining, &mut p)?,
            })
        }
        2 if remaining.len() >= 12 => {
            // Box
            let mut p = 0;
            GeometryKind::Box(Box {
                lengths: [
                    read_f32(remaining, &mut p)?,
                    read_f32(remaining, &mut p)?,
                    read_f32(remaining, &mut p)?,
                ],
            })
        }
        3 if remaining.len() >= 16 => {
            // RectangularTorus
            let mut p = 0;
            GeometryKind::RectangularTorus(RectangularTorus {
                inner_radius: read_f32(remaining, &mut p)?,
                outer_radius: read_f32(remaining, &mut p)?,
                height: read_f32(remaining, &mut p)?,
                angle: read_f32(remaining, &mut p)?,
            })
        }
        4 if remaining.len() >= 12 => {
            // CircularTorus
            let mut p = 0;
            GeometryKind::CircularTorus(CircularTorus {
                offset: read_f32(remaining, &mut p)?,
                radius: read_f32(remaining, &mut p)?,
                angle: read_f32(remaining, &mut p)?,
            })
        }
        5 if remaining.len() >= 8 => {
            // EllipticalDish
            let mut p = 0;
            GeometryKind::EllipticalDish(EllipticalDish {
                base_radius: read_f32(remaining, &mut p)?,
                height: read_f32(remaining, &mut p)?,
            })
        }
        6 if remaining.len() >= 8 => {
            // SphericalDish
            let mut p = 0;
            GeometryKind::SphericalDish(SphericalDish {
                base_radius: read_f32(remaining, &mut p)?,
                height: read_f32(remaining, &mut p)?,
            })
        }
        7 if remaining.len() >= 36 => {
            // Snout
            let mut p = 0;
            GeometryKind::Snout(Snout {
                radius_bottom: read_f32(remaining, &mut p)?,
                radius_top: read_f32(remaining, &mut p)?,
                height: read_f32(remaining, &mut p)?,
                offset_x: read_f32(remaining, &mut p)?,
                offset_y: read_f32(remaining, &mut p)?,
                bottom_shear_x: read_f32(remaining, &mut p)?,
                bottom_shear_y: read_f32(remaining, &mut p)?,
                top_shear_x: read_f32(remaining, &mut p)?,
                top_shear_y: read_f32(remaining, &mut p)?,
            })
        }
        8 if remaining.len() >= 8 => {
            // Cylinder
            let mut p = 0;
            GeometryKind::Cylinder(Cylinder {
                radius: read_f32(remaining, &mut p)?,
                height: read_f32(remaining, &mut p)?,
            })
        }
        9 if remaining.len() >= 4 => {
            // Sphere
            let mut p = 0;
            GeometryKind::Sphere(Sphere {
                radius: read_f32(remaining, &mut p)?,
            })
        }
        10 if remaining.len() >= 8 => {
            // Line
            let mut p = 0;
            GeometryKind::Line(Line {
                start_radius: read_f32(remaining, &mut p)?,
                end_radius: read_f32(remaining, &mut p)?,
            })
        }
        11 => {
            // FacetGroup
            let facet = parse_facet_group(remaining)?;
            GeometryKind::FacetGroup(facet)
        }
        _ => {
            // Unknown geometry kind or insufficient data - create a box from bbox as fallback
            let lengths = (bbox_max - bbox_min).to_array();
            GeometryKind::Box(Box { lengths })
        }
    };

    if let Some(parent_id) = store
        .current_node()
        .or_else(|| store.roots().last().copied())
    {
        let geo_id = store.new_geometry(parent_id, kind);
        if let Some(geo) = store.get_geometry_mut(geo_id) {
            geo.transform = transform;
            geo.geo_type = geo_type;
            geo.color = current_color;
            geo.color_rgb = current_color;
            geo.transparency = transparency;
            geo.bbox_local = bbox;
            geo.bbox_world = bbox.transform(&transform);
        }
    }

    Ok(())
}

fn parse_facet_group(data: &[u8]) -> Result<FacetGroup, ParseError> {
    let mut pos = 0usize;
    if data.len() < 4 {
        return Err(ParseError::UnexpectedEof { offset: pos });
    }

    let num_polygons = read_u32(data, &mut pos)? as usize;
    if num_polygons > data.len().saturating_sub(pos) / 4 {
        return Err(ParseError::UnexpectedEof { offset: pos });
    }
    let mut polygons = Vec::new();

    for _ in 0..num_polygons {
        if pos + 4 > data.len() {
            return Err(ParseError::UnexpectedEof { offset: pos });
        }
        let num_contours = read_u32(data, &mut pos)? as usize;
        if num_contours > data.len().saturating_sub(pos) / 4 {
            return Err(ParseError::UnexpectedEof { offset: pos });
        }
        let mut contours = Vec::with_capacity(num_contours);

        for _ in 0..num_contours {
            if pos + 4 > data.len() {
                return Err(ParseError::UnexpectedEof { offset: pos });
            }
            let vertex_count = read_u32(data, &mut pos)? as usize;
            if vertex_count > data.len().saturating_sub(pos) / 24 {
                return Err(ParseError::UnexpectedEof { offset: pos });
            }
            let mut vertices = Vec::with_capacity(vertex_count);
            let mut normals = Vec::with_capacity(vertex_count);

            for _ in 0..vertex_count {
                if pos + 24 > data.len() {
                    return Err(ParseError::UnexpectedEof { offset: pos });
                }
                let x = read_f32(data, &mut pos)?;
                let y = read_f32(data, &mut pos)?;
                let z = read_f32(data, &mut pos)?;
                let nx = read_f32(data, &mut pos)?;
                let ny = read_f32(data, &mut pos)?;
                let nz = read_f32(data, &mut pos)?;
                vertices.push(Vec3::new(x, y, z));
                normals.push(Vec3::new(nx, ny, nz));
            }

            contours.push(Contour { vertices, normals });
        }

        polygons.push(Polygon { contours });
    }

    Ok(FacetGroup { polygons })
}

#[allow(dead_code)]
fn parse_geometry_kind(input: &[u8], kind_id: u32) -> IResult<&[u8], GeometryKind> {
    match kind_id {
        1 => {
            // Pyramid
            let (input, bottom_x) = parse_f32(input)?;
            let (input, bottom_y) = parse_f32(input)?;
            let (input, top_x) = parse_f32(input)?;
            let (input, top_y) = parse_f32(input)?;
            let (input, offset_x) = parse_f32(input)?;
            let (input, offset_y) = parse_f32(input)?;
            let (input, height) = parse_f32(input)?;

            Ok((
                input,
                GeometryKind::Pyramid(Pyramid {
                    bottom: [bottom_x, bottom_y],
                    top: [top_x, top_y],
                    offset: [offset_x, offset_y],
                    height,
                }),
            ))
        }
        2 => {
            // Box
            let (input, x) = parse_f32(input)?;
            let (input, y) = parse_f32(input)?;
            let (input, z) = parse_f32(input)?;

            Ok((input, GeometryKind::Box(Box { lengths: [x, y, z] })))
        }
        3 => {
            // RectangularTorus
            let (input, inner) = parse_f32(input)?;
            let (input, outer) = parse_f32(input)?;
            let (input, height) = parse_f32(input)?;
            let (input, angle) = parse_f32(input)?;

            Ok((
                input,
                GeometryKind::RectangularTorus(RectangularTorus {
                    inner_radius: inner,
                    outer_radius: outer,
                    height,
                    angle,
                }),
            ))
        }
        4 => {
            // CircularTorus
            let (input, offset) = parse_f32(input)?;
            let (input, radius) = parse_f32(input)?;
            let (input, angle) = parse_f32(input)?;

            Ok((
                input,
                GeometryKind::CircularTorus(CircularTorus {
                    offset,
                    radius,
                    angle,
                }),
            ))
        }
        5 => {
            // EllipticalDish
            let (input, base_radius) = parse_f32(input)?;
            let (input, height) = parse_f32(input)?;

            Ok((
                input,
                GeometryKind::EllipticalDish(EllipticalDish {
                    base_radius,
                    height,
                }),
            ))
        }
        6 => {
            // SphericalDish
            let (input, base_radius) = parse_f32(input)?;
            let (input, height) = parse_f32(input)?;

            Ok((
                input,
                GeometryKind::SphericalDish(SphericalDish {
                    base_radius,
                    height,
                }),
            ))
        }
        7 => {
            // Snout
            let (input, rb) = parse_f32(input)?;
            let (input, rt) = parse_f32(input)?;
            let (input, height) = parse_f32(input)?;
            let (input, ox) = parse_f32(input)?;
            let (input, oy) = parse_f32(input)?;
            let (input, bshear_x) = parse_f32(input)?;
            let (input, bshear_y) = parse_f32(input)?;
            let (input, tshear_x) = parse_f32(input)?;
            let (input, tshear_y) = parse_f32(input)?;

            Ok((
                input,
                GeometryKind::Snout(Snout {
                    radius_bottom: rb,
                    radius_top: rt,
                    height,
                    offset_x: ox,
                    offset_y: oy,
                    bottom_shear_x: bshear_x,
                    bottom_shear_y: bshear_y,
                    top_shear_x: tshear_x,
                    top_shear_y: tshear_y,
                }),
            ))
        }
        8 => {
            // Cylinder
            let (input, radius) = parse_f32(input)?;
            let (input, height) = parse_f32(input)?;

            Ok((input, GeometryKind::Cylinder(Cylinder { radius, height })))
        }
        9 => {
            // Sphere
            let (input, radius) = parse_f32(input)?;

            Ok((input, GeometryKind::Sphere(Sphere { radius })))
        }
        10 => {
            // Line
            let (input, start_radius) = parse_f32(input)?;
            let (input, end_radius) = parse_f32(input)?;

            Ok((
                input,
                GeometryKind::Line(Line {
                    start_radius,
                    end_radius,
                }),
            ))
        }
        11 => {
            // FacetGroup
            let (input, num_polygons) = parse_u32(input)?;
            let mut polygons = Vec::new();

            let mut remaining = input;
            for _ in 0..num_polygons {
                let (rest, num_vertices) = parse_u32(remaining)?;
                let mut vertices = Vec::new();

                let mut vert_remaining = rest;
                for _ in 0..num_vertices {
                    let (rest, vertex) = parse_vec3(vert_remaining)?;
                    vertices.push(vertex);
                    vert_remaining = rest;
                }

                let (rest, normal) = parse_vec3(vert_remaining)?;
                let normals = vec![normal; num_vertices as usize];
                polygons.push(Polygon {
                    contours: vec![Contour { vertices, normals }],
                });
                remaining = rest;
            }

            Ok((remaining, GeometryKind::FacetGroup(FacetGroup { polygons })))
        }
        _ => Err(nom::Err::Error(nom::error::Error::new(
            input,
            nom::error::ErrorKind::Tag,
        ))),
    }
}


#[cfg(test)]
mod rvm_format_tests {
    use super::*;
    use crate::store::node::NodeKind;

    fn append_string(payload: &mut Vec<u8>, value: &str) {
        let bytes = value.as_bytes();
        let words = (bytes.len() + 1 + 3) / 4;
        payload.extend_from_slice(&(words as u32).to_be_bytes());
        payload.extend_from_slice(bytes);
        payload.resize(payload.len() + words * 4 - bytes.len(), 0);
    }

    fn append_chunk(output: &mut Vec<u8>, tag: &str, payload: &[u8]) {
        let start = output.len();
        for ch in tag.chars().take(4) {
            output.extend_from_slice(&(ch as u32).to_be_bytes());
        }
        for _ in tag.len().min(4)..4 {
            output.extend_from_slice(&0u32.to_be_bytes());
        }
        output.extend_from_slice(&0u32.to_be_bytes()); // absolute next-chunk offset
        output.extend_from_slice(&0u32.to_be_bytes()); // reserved header word
        output.extend_from_slice(payload);
        let end = output.len();
        output[start + 16..start + 20].copy_from_slice(&(end as u32).to_be_bytes());
    }

    #[test]
    fn parses_length_prefixed_head_model_and_group_units() {
        let mut bytes = Vec::new();

        let mut head = Vec::new();
        head.extend_from_slice(&2u32.to_be_bytes());
        append_string(&mut head, "AVEVA RVM");
        append_string(&mut head, "sample note");
        append_string(&mut head, "2026-12-04");
        append_string(&mut head, "test user");
        append_string(&mut head, "UTF-8");
        append_chunk(&mut bytes, "HEAD", &head);

        let mut model = Vec::new();
        model.extend_from_slice(&1u32.to_be_bytes());
        append_string(&mut model, "PROJECT_A");
        append_string(&mut model, "MODEL_B");
        append_chunk(&mut bytes, "MODL", &model);

        let mut group = Vec::new();
        group.extend_from_slice(&1u32.to_be_bytes());
        append_string(&mut group, "/ROOT");
        for value in [1000.0f32, 2000.0, 3000.0] {
            group.extend_from_slice(&value.to_bits().to_be_bytes());
        }
        group.extend_from_slice(&7u32.to_be_bytes());
        append_chunk(&mut bytes, "CNTB", &group);
        append_chunk(&mut bytes, "CNTE", &1u32.to_be_bytes());
        append_chunk(&mut bytes, "CNTE", &1u32.to_be_bytes()); // stray root-level CNTE
        append_chunk(&mut bytes, "END:", &1u32.to_be_bytes());

        let mut store = Store::new();
        parse_rvm(&bytes, &mut store).expect("synthetic RVM should parse");

        let file_id = store.roots()[0];
        let file_node = store.get_node(file_id).unwrap();
        let file = match &file_node.kind {
            NodeKind::File(file) => file,
            _ => panic!("first root must be the file node"),
        };
        assert_eq!(store.get_string(file.info), "AVEVA RVM");
        assert_eq!(store.get_string(file.note), "sample note");
        assert_eq!(store.get_string(file.encoding), "UTF-8");

        let model_id = file_node.first_child.unwrap();
        let model_node = store.get_node(model_id).unwrap();
        let model = match &model_node.kind {
            NodeKind::Model(model) => model,
            _ => panic!("file child must be the model node"),
        };
        assert_eq!(store.get_string(model.project), "PROJECT_A");
        assert_eq!(store.get_string(model.name), "MODEL_B");

        let group_id = model_node.first_child.unwrap();
        let group_node = store.get_node(group_id).unwrap();
        match &group_node.kind {
            NodeKind::Group(group) => {
                assert_eq!(store.get_string(group.name), "/ROOT");
                assert_eq!(group.translation, Vec3::new(1.0, 2.0, 3.0));
                assert_eq!(group.material, 7);
            }
            _ => panic!("model child must be a group node"),
        }
    }
}
