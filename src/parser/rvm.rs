use crate::parser::ParseError;
use crate::store::geometry::*;
use crate::store::node::*;
use crate::store::{ChunkHeaderRecord, KnownChunkTrailingData, Store, UnknownChunk};
use glam::{Affine3A, Mat3A, Vec3};
use std::collections::HashMap;
use std::convert::TryInto;

const CHUNK_HEADER_SIZE: usize = 24;

#[derive(Debug)]
struct Chunk<'a> {
    kind: String,
    next_offset: usize,
    data: &'a [u8],
    reserved: u32,
    raw_bytes: &'a [u8],
}

pub fn parse_rvm(input: &[u8], store: &mut Store) -> Result<(), ParseError> {
    // Colors are scoped to the RVM currently being appended. Capture the first
    // geometry so a later file cannot recolor geometry from an earlier file.
    let geometry_start = store.geometry_count();
    let mut offset = 0usize;
    let mut colors = HashMap::<u32, u32>::new();

    let head = read_chunk(input, offset)?;
    if head.kind != "HEAD" {
        return Err(ParseError::InvalidChunkHeader {
            offset,
            expected: "HEAD".to_string(),
            found: head.kind,
        });
    }
    store.push_chunk_header(ChunkHeaderRecord { kind: head.kind.clone(), offset, reserved: head.reserved, parent: store.current_node(), payload_len: head.data.len() });
    let consumed = parse_head(head.data, store)?;
    store.push_known_chunk_trailing_data(KnownChunkTrailingData {
        kind: head.kind.clone(), offset: offset + CHUNK_HEADER_SIZE + consumed,
        bytes: head.data[consumed..].to_vec(),
    });
    offset = head.next_offset;

    let model = read_chunk(input, offset)?;
    if model.kind != "MODL" {
        return Err(ParseError::InvalidChunkHeader {
            offset,
            expected: "MODL".to_string(),
            found: model.kind,
        });
    }
    store.push_chunk_header(ChunkHeaderRecord { kind: model.kind.clone(), offset, reserved: model.reserved, parent: store.current_node(), payload_len: model.data.len() });
    let consumed = parse_modl(model.data, store)?;
    store.push_known_chunk_trailing_data(KnownChunkTrailingData {
        kind: model.kind.clone(), offset: offset + CHUNK_HEADER_SIZE + consumed,
        bytes: model.data[consumed..].to_vec(),
    });
    offset = model.next_offset;

    while offset < input.len() {
        if input.len() - offset < CHUNK_HEADER_SIZE {
            if input[offset..].iter().all(|byte| *byte == 0) {
                break;
            }
            return Err(ParseError::UnexpectedEof { offset });
        }

        let chunk = read_chunk(input, offset)?;
        store.push_chunk_header(ChunkHeaderRecord { kind: chunk.kind.clone(), offset, reserved: chunk.reserved, parent: store.current_node(), payload_len: chunk.data.len() });
        match chunk.kind.as_str() {
            "CNTB" => {
                let consumed = parse_cntb(chunk.data, store)?;
                store.push_known_chunk_trailing_data(KnownChunkTrailingData {
                    kind: chunk.kind.clone(), offset: offset + CHUNK_HEADER_SIZE + consumed,
                    bytes: chunk.data[consumed..].to_vec(),
                });
            }
            "CNTE" => {
                // The terminator carries its own version word; retain it without
                // assuming it must match the corresponding CNTB version.
                let end_version = read_u32_at(chunk.data, 0)?;
                store.push_known_chunk_trailing_data(KnownChunkTrailingData {
                    kind: chunk.kind.clone(), offset: offset + CHUNK_HEADER_SIZE + 4,
                    bytes: chunk.data[4..].to_vec(),
                });
                // Some AVEVA Marine files contain an extra CNTE at root level.
                if let Some(id) = store.current_node().filter(|id| {
                    matches!(store.get_node(*id).map(|node| &node.kind), Some(NodeKind::Group(_)))
                }) {
                    store.set_group_end_version(id, end_version);
                    store.pop_node_context();
                }
            }
            "PRIM" | "OBST" | "INSU" => {
                let geo_type = match chunk.kind.as_str() {
                    "OBST" => GeometryType::Obstruction,
                    "INSU" => GeometryType::Insulation,
                    _ => GeometryType::Primitive,
                };
                let consumed = parse_geometry_chunk(chunk.data, store, geo_type, &colors)?;
                store.push_known_chunk_trailing_data(KnownChunkTrailingData {
                    kind: chunk.kind.clone(), offset: offset + CHUNK_HEADER_SIZE + consumed,
                    bytes: chunk.data[consumed..].to_vec(),
                });
            }
            "COLR" => {
                let (record, consumed) = parse_colr(chunk.data)?;
                colors.insert(record.color_index, record.rgb);
                store.push_color_record(record);
                store.push_known_chunk_trailing_data(KnownChunkTrailingData {
                    kind: chunk.kind.clone(), offset: offset + CHUNK_HEADER_SIZE + consumed,
                    bytes: chunk.data[consumed..].to_vec(),
                });
            }
            "END:" | "END " => {
                let version = read_u32_at(chunk.data, 0)?;
                store.set_end_chunk_version(version);
                store.push_known_chunk_trailing_data(KnownChunkTrailingData {
                    kind: chunk.kind.clone(), offset: offset + CHUNK_HEADER_SIZE + 4,
                    bytes: chunk.data[4..].to_vec(),
                });
                break;
            },
            // Preserve extension chunks instead of silently discarding data we do not understand.
            _ => store.push_unknown_chunk(UnknownChunk {
                kind: chunk.kind.clone(),
                offset,
                reserved: chunk.reserved,
                parent: store.current_node(),
                raw_bytes: chunk.raw_bytes.to_vec(),
            }),
        }

        if chunk.next_offset <= offset {
            return Err(ParseError::InvalidChunkHeader {
                offset,
                expected: "strictly increasing chunk offset".to_string(),
                found: format!("{} -> {}", chunk.kind, chunk.next_offset),
            });
        }
        offset = chunk.next_offset;
    }

    while store.current_node().is_some() {
        store.pop_node_context();
    }
    store.apply_rvm_colors_for_range(geometry_start, &colors);
    Ok(())
}

fn read_chunk(input: &[u8], offset: usize) -> Result<Chunk<'_>, ParseError> {
    let header_end = offset
        .checked_add(CHUNK_HEADER_SIZE)
        .ok_or(ParseError::UnexpectedEof { offset })?;
    if header_end > input.len() {
        return Err(ParseError::UnexpectedEof { offset });
    }

    let mut kind = String::with_capacity(4);
    for word in input[offset..offset + 16].chunks_exact(4) {
        if word[..3] != [0, 0, 0] {
            return Err(ParseError::InvalidChunkHeader {
                offset,
                expected: "four 32-bit big-endian ASCII tag words".to_string(),
                found: format!("{:02x?}", &input[offset..offset + 16]),
            });
        }
        let ch = word[3];
        if ch == 0 || !ch.is_ascii() {
            break;
        }
        kind.push(ch as char);
    }

    let next_offset_raw = read_u32_at(input, offset + 16)?;
    let reserved = read_u32_at(input, offset + 20)?;
    // RVM stores 32-bit absolute offsets; they wrap at the 4 GiB boundary.
    let chunk_length = next_offset_raw.wrapping_sub(offset as u32) as usize;
    let next_offset = offset.checked_add(chunk_length).ok_or(ParseError::UnexpectedEof { offset })?;
    if chunk_length < CHUNK_HEADER_SIZE || next_offset > input.len() {
        return Err(ParseError::InvalidChunkHeader {
            offset,
            expected: format!("chunk end in {header_end}..={}", input.len()),
            found: format!("{} -> {}", kind, next_offset),
        });
    }

    Ok(Chunk {
        kind,
        next_offset,
        data: &input[header_end..next_offset],
        reserved,
        raw_bytes: &input[offset..next_offset],
    })
}

fn read_u32_at(data: &[u8], offset: usize) -> Result<u32, ParseError> {
    let bytes = data
        .get(offset..offset + 4)
        .ok_or(ParseError::UnexpectedEof { offset })?;
    Ok(u32::from_be_bytes(bytes.try_into().unwrap()))
}

fn read_u32(data: &[u8], pos: &mut usize) -> Result<u32, ParseError> {
    let value = read_u32_at(data, *pos)?;
    *pos += 4;
    Ok(value)
}

fn read_u8(data: &[u8], pos: &mut usize) -> Result<u8, ParseError> {
    let value = *data.get(*pos).ok_or(ParseError::UnexpectedEof { offset: *pos })?;
    *pos += 1;
    Ok(value)
}

fn read_f32(data: &[u8], pos: &mut usize) -> Result<f32, ParseError> {
    Ok(f32::from_bits(read_u32(data, pos)?))
}

fn read_rvm_string(data: &[u8], pos: &mut usize) -> Result<String, ParseError> {
    let words = read_u32(data, pos)? as usize;
    let byte_len = words.checked_mul(4).ok_or(ParseError::UnexpectedEof { offset: *pos })?;
    let end = pos.checked_add(byte_len).ok_or(ParseError::UnexpectedEof { offset: *pos })?;
    let bytes = data.get(*pos..end).ok_or(ParseError::UnexpectedEof { offset: *pos })?;
    *pos = end;
    let visible = bytes.split(|byte| *byte == 0).next().unwrap_or_default();
    Ok(String::from_utf8_lossy(visible).into_owned())
}

fn parse_head(data: &[u8], store: &mut Store) -> Result<usize, ParseError> {
    let mut pos = 0usize;
    let version = read_u32(data, &mut pos)?;
    let info = read_rvm_string(data, &mut pos)?;
    let note = read_rvm_string(data, &mut pos)?;
    let date = read_rvm_string(data, &mut pos)?;
    let user = read_rvm_string(data, &mut pos)?;
    let encoding = if version >= 2 {
        read_rvm_string(data, &mut pos)?
    } else {
        String::new()
    };

    let file_node = FileNode {
        info: store.intern_string(&info),
        note: store.intern_string(&note),
        date: store.intern_string(&date),
        user: store.intern_string(&user),
        encoding: store.intern_string(&encoding),
        path: store.intern_string(""),
    };
    let file_id = store.new_node(NodeKind::File(file_node));
    store.set_node_version(file_id, version);
    store.push_node_context(file_id);
    Ok(pos)
}

fn parse_modl(data: &[u8], store: &mut Store) -> Result<usize, ParseError> {
    let mut pos = 0usize;
    let version = read_u32(data, &mut pos)?;
    let project = read_rvm_string(data, &mut pos)?;
    let name = read_rvm_string(data, &mut pos)?;
    let model_node = ModelNode {
        project: store.intern_string(&project),
        name: store.intern_string(&name),
        first_color: None,
    };
    let model_id = store.new_node(NodeKind::Model(model_node));
    store.set_node_version(model_id, version);
    store.push_node_context(model_id);
    Ok(pos)
}

fn parse_cntb(data: &[u8], store: &mut Store) -> Result<usize, ParseError> {
    let mut pos = 0usize;
    let version = read_u32(data, &mut pos)?;
    let name = read_rvm_string(data, &mut pos)?;
    let mut translation = Vec3::new(
        read_f32(data, &mut pos)?,
        read_f32(data, &mut pos)?,
        read_f32(data, &mut pos)?,
    ) * 0.001;
    let material = read_u32(data, &mut pos)?;
    let cntb_flags = if version == 3 || version == 4 {
        // Preserve these bytes as opaque metadata; their meaning is not yet established.
        let bytes = data.get(pos..pos + 4).ok_or(ParseError::UnexpectedEof { offset: pos })?;
        let flags: [u8; 4] = bytes.try_into().unwrap();
        pos += 4;
        Some(flags)
    } else {
        None
    };
    let transparency = if version == 3 || version == 4 {
        // For v4, a word-swapped double-precision translation follows the flags.
        if version == 4 {
            translation = read_word_swapped_translation(data, &mut pos)?;
        }
        store.current_node()
            .and_then(|id| store.get_node(id))
            .and_then(|node| match &node.kind {
                NodeKind::Group(group) => Some(group.transparency),
                _ => None,
            })
            .unwrap_or(0)
    } else {
        store.current_node()
            .and_then(|id| store.get_node(id))
            .and_then(|node| match &node.kind {
                NodeKind::Group(group) => Some(group.transparency),
                _ => None,
            })
            .unwrap_or(0)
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
    if let Some(flags) = cntb_flags {
        store.set_group_cntb_flags(node_id, flags);
    }
    store.set_node_version(node_id, version);
    store.push_node_context(node_id);
    Ok(pos)
}

fn parse_colr(data: &[u8]) -> Result<(ColorRecord, usize), ParseError> {
    let mut pos = 0usize;
    let color_kind = read_u32(data, &mut pos)?;
    let color_index = read_u32(data, &mut pos)?;
    let packed = read_u32(data, &mut pos)?;
    let rgb = ((packed >> 24) & 0xff) << 16
        | ((packed >> 16) & 0xff) << 8
        | ((packed >> 8) & 0xff);
    let alpha = (packed & 0xff) as u8;
    Ok((ColorRecord { color_kind, color_index, rgb, alpha }, pos))
}

fn read_word_swapped_double(data: &[u8], pos: &mut usize) -> Result<f64, ParseError> {
    let low = read_u32(data, pos)? as u64;
    let high = read_u32(data, pos)? as u64;
    Ok(f64::from_bits((high << 32) | low))
}

fn read_word_swapped_translation(data: &[u8], pos: &mut usize) -> Result<Vec3, ParseError> {
    Ok(Vec3::new(
        (read_word_swapped_double(data, pos)? * 0.001) as f32,
        (read_word_swapped_double(data, pos)? * 0.001) as f32,
        (read_word_swapped_double(data, pos)? * 0.001) as f32,
    ))
}

/// Standard PDMS material palette, ported from Equinor RvmSharp's PdmsColors.
/// COLR entries override this palette; this is only the material-ID fallback.
pub(crate) fn pdms_color_rgb(material: u32) -> Option<u32> {
    match material {
        1 => Some(0x000000),
        2 => Some(0xcc0000),
        3 => Some(0xed9900),
        4 => Some(0xcccc00),
        5 => Some(0x00cc00),
        6 => Some(0x00eded),
        7 => Some(0x0000cc),
        8 => Some(0xdd00dd),
        9 => Some(0xcc2b2b),
        10 => Some(0xffffff),
        11 => Some(0xf97f70),
        12 => Some(0xbfbfbf),
        13 => Some(0xa8a8a8),
        14 => Some(0x8c668c),
        15 => Some(0xf4f4f4),
        16 => Some(0x8e236b),
        17 => Some(0x00ff7f),
        18 => Some(0xf4ddb2),
        19 => Some(0xedc933),
        20 => Some(0x4775ff),
        21 => Some(0xede8aa),
        22 => Some(0xed1189),
        23 => Some(0x238e23),
        24 => Some(0xffa500),
        25 => Some(0xedede0),
        26 => Some(0xed7521),
        27 => Some(0x4782b5),
        28 => Some(0xffffff),
        29 => Some(0x2d2d4f),
        30 => Some(0x00007f),
        31 => Some(0xcc919e),
        32 => Some(0xcc5b44),
        33 => Some(0x000000),
        34 => Some(0xcc0000),
        35 => Some(0xed9900),
        36 => Some(0xcccc00),
        37 => Some(0x00cc00),
        38 => Some(0x00eded),
        39 => Some(0x0000cc),
        40 => Some(0xdd00dd),
        41 => Some(0xcc2b2b),
        42 => Some(0xffffff),
        43 => Some(0xf97f70),
        44 => Some(0xbfbfbf),
        45 => Some(0xa8a8a8),
        46 => Some(0x8c668c),
        47 => Some(0xf4f4f4),
        48 => Some(0x8e236b),
        49 => Some(0x00ff7f),
        50 => Some(0xf4ddb2),
        51 => Some(0xedc933),
        52 => Some(0x4775ff),
        53 => Some(0xede8aa),
        54 => Some(0xed1189),
        55 => Some(0x238e23),
        56 => Some(0xffa500),
        57 => Some(0xedede0),
        58 => Some(0xed7521),
        59 => Some(0x4782b5),
        60 => Some(0xffffff),
        61 => Some(0x2d2d4f),
        62 => Some(0x00007f),
        63 => Some(0xcc919e),
        64 => Some(0xcc5b44),
        206 => Some(0x000000),
        207 => Some(0xffffff),
        208 => Some(0xf4f4f4),
        209 => Some(0xedede0),
        210 => Some(0xa8a8a8),
        211 => Some(0xbfbfbf),
        212 => Some(0x518c8c),
        213 => Some(0x2d4f4f),
        214 => Some(0xcc0000),
        215 => Some(0xff0000),
        216 => Some(0xcc5b44),
        217 => Some(0xff6347),
        218 => Some(0x8c668c),
        219 => Some(0xed1189),
        220 => Some(0xcc919e),
        221 => Some(0xf97f70),
        222 => Some(0xed9900),
        223 => Some(0xffa500),
        224 => Some(0xff7f00),
        225 => Some(0x8e236b),
        226 => Some(0xcccc00),
        227 => Some(0xedc933),
        228 => Some(0xededd1),
        229 => Some(0xede8aa),
        230 => Some(0x99cc33),
        231 => Some(0x00ff7f),
        232 => Some(0x00cc00),
        233 => Some(0x238e23),
        234 => Some(0x2d4f2d),
        235 => Some(0x00eded),
        236 => Some(0x00bfcc),
        237 => Some(0x75edc6),
        238 => Some(0x0000cc),
        239 => Some(0x4775ff),
        240 => Some(0x00007f),
        241 => Some(0xafe0e5),
        242 => Some(0x2d2d4f),
        243 => Some(0x4782b5),
        244 => Some(0x330066),
        245 => Some(0x660099),
        246 => Some(0xed82ed),
        247 => Some(0xdd00dd),
        248 => Some(0xf4f4db),
        249 => Some(0xf4ddb2),
        250 => Some(0xdb9370),
        251 => Some(0xf4a55e),
        252 => Some(0xcc2b2b),
        253 => Some(0x9e9e5e),
        254 => Some(0xed7521),
        255 => Some(0x8c4414),
        _ => None,
    }
}

fn parse_geometry_chunk(
    data: &[u8],
    store: &mut Store,
    geo_type: GeometryType,
    colors: &HashMap<u32, u32>,
) -> Result<usize, ParseError> {
    let mut pos = 0usize;
    let version = read_u32(data, &mut pos)?;
    let kind_id = read_u32(data, &mut pos)?;
    let opacity = if geo_type == GeometryType::Primitive { None } else { Some(read_u32(data, &mut pos)?) };

    let mut matrix = [0.0f32; 12];
    for item in &mut matrix {
        *item = read_f32(data, &mut pos)?;
    }
    // NOTE: UKP3d dialect files (rotation entries ~0.001) are NOT corrupted.
    // The 0.001 factor folds the mm->metres conversion into the matrix:
    // applying it to millimetre local geometry yields rotated geometry in
    // metres, matching the metre translation column. Do not "restore" the
    // rotation scale.

    let mat = Mat3A::from_cols_array(&[
        matrix[0], matrix[1], matrix[2],
        matrix[3], matrix[4], matrix[5],
        matrix[6], matrix[7], matrix[8],
    ]);
    let translation = Vec3::new(matrix[9], matrix[10], matrix[11]);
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

    let remaining = &data[pos..];
    let mut facet_payload_size = None;

    // Validate fixed-size primitive payloads before decoding. Without this
    // preflight, a truncated known primitive fell through to InvalidGeometryKind,
    // incorrectly reporting a valid kind as unsupported.
    if kind_id != 11 {
        let expected = match kind_id {
            1 => 28, 2 => 12, 3 => 16, 4 => 12, 5 | 6 => 8,
            7 => 36, 8 => 8, 9 => 4, 10 => 8,
            _ => return Err(ParseError::InvalidGeometryKind { kind: kind_id }),
        };
        if remaining.len() < expected {
            return Err(ParseError::UnexpectedEof {
                offset: pos + remaining.len(),
            });
        }
    }

    let kind = match kind_id {
        1 => {
            let mut p = 0;
            GeometryKind::Pyramid(Pyramid {
                bottom: [read_f32(remaining, &mut p)?, read_f32(remaining, &mut p)?],
                top: [read_f32(remaining, &mut p)?, read_f32(remaining, &mut p)?],
                offset: [read_f32(remaining, &mut p)?, read_f32(remaining, &mut p)?],
                height: read_f32(remaining, &mut p)?,
            })
        }
        2 => {
            let mut p = 0;
            GeometryKind::Box(Box {
                lengths: [
                    read_f32(remaining, &mut p)?,
                    read_f32(remaining, &mut p)?,
                    read_f32(remaining, &mut p)?,
                ],
            })
        }
        3 => {
            let mut p = 0;
            GeometryKind::RectangularTorus(RectangularTorus {
                inner_radius: read_f32(remaining, &mut p)?,
                outer_radius: read_f32(remaining, &mut p)?,
                height: read_f32(remaining, &mut p)?,
                angle: read_f32(remaining, &mut p)?,
            })
        }
        4 => {
            let mut p = 0;
            GeometryKind::CircularTorus(CircularTorus {
                offset: read_f32(remaining, &mut p)?,
                radius: read_f32(remaining, &mut p)?,
                angle: read_f32(remaining, &mut p)?,
            })
        }
        5 => {
            let mut p = 0;
            GeometryKind::EllipticalDish(EllipticalDish {
                base_radius: read_f32(remaining, &mut p)?,
                height: read_f32(remaining, &mut p)?,
            })
        }
        6 => {
            let mut p = 0;
            GeometryKind::SphericalDish(SphericalDish {
                base_radius: read_f32(remaining, &mut p)?,
                height: read_f32(remaining, &mut p)?,
            })
        }
        7 => {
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
        8 => {
            let mut p = 0;
            GeometryKind::Cylinder(Cylinder {
                radius: read_f32(remaining, &mut p)?,
                height: read_f32(remaining, &mut p)?,
            })
        }
        9 => {
            let mut p = 0;
            // RvmSharp preserves the RVM Sphere value as Radius; its bounding box confirms this value is the radius.
            GeometryKind::Sphere(Sphere {
                radius: read_f32(remaining, &mut p)?,
            })
        }
        10 => {
            let mut p = 0;
            GeometryKind::Line(Line {
                radius: read_f32(remaining, &mut p)?,
                height: read_f32(remaining, &mut p)?,
            })
        }
        11 => {
            let (facet_group, consumed) = parse_facet_group(remaining)?;
            facet_payload_size = Some(consumed);
            GeometryKind::FacetGroup(facet_group)
        },
        _ => return Err(ParseError::InvalidGeometryKind { kind: kind_id }),
    };

    let mut transform = transform;
    let parent_id = store.current_node().ok_or_else(|| ParseError::InvalidChunkHeader {
        offset: 0,
        expected: "PRIM/OBST/INSU inside a model or CNTB group".to_string(),
        found: "no current group".to_string(),
    })?;
    let parent_transparency = store.get_node(parent_id).and_then(|node| match &node.kind {
        NodeKind::Group(group) => Some(group.transparency),
        _ => None,
    }).unwrap_or(0);
    let material = store.get_node(parent_id).and_then(|node| match &node.kind {
        NodeKind::Group(group) => Some(group.material),
        _ => None,
    }).unwrap_or(0);
    let color = colors.get(&material).copied()
        .or_else(|| pdms_color_rgb(material))
        .unwrap_or(0x808080);
    // V4 primitive chunks optionally carry a 24-byte word-swapped double translation trailer.
    let group_version = store.node_version(parent_id).unwrap_or(0);
    let consumed = pos + match facet_payload_size {
        Some(size) => size,
        None => geometry_payload_size(kind_id, remaining)?,
    };
    let has_v4_translation_trailer = group_version == 4 && data.len().saturating_sub(consumed) == 24;
    if has_v4_translation_trailer {
        let mut trailer_pos = consumed;
        let precise_translation = read_word_swapped_translation(data, &mut trailer_pos)?;
        transform.translation = precise_translation.into();
    }

    let geo_id = store.new_geometry(parent_id, kind);
    if let Some(geo) = store.get_geometry_mut(geo_id) {
        geo.transform = transform;
        geo.geo_type = geo_type;
        geo.transparency = parent_transparency;
        geo.color = color;
        geo.color_rgb = color;
        geo.bbox_local = bbox;
        geo.bbox_world = bbox.transform(&transform);
    }
    store.set_geometry_version(geo_id, version);
    store.set_geometry_material(geo_id, material);
    if let Some(raw_opacity) = opacity {
        store.set_geometry_opacity(geo_id, raw_opacity);
    }
    Ok(consumed + if has_v4_translation_trailer { 24 } else { 0 })
}

fn geometry_payload_size(kind_id: u32, remaining: &[u8]) -> Result<usize, ParseError> {
    let fixed = match kind_id {
        1 => 28, 2 => 12, 3 => 16, 4 => 12, 5 | 6 => 8, 7 => 36, 8 => 8, 9 => 4, 10 => 8,
        11 => return Ok(remaining.len()),
        _ => return Err(ParseError::InvalidGeometryKind { kind: kind_id }),
    };
    if remaining.len() < fixed {
        return Err(ParseError::UnexpectedEof { offset: remaining.len() });
    }
    Ok(fixed)
}

fn parse_facet_group(data: &[u8]) -> Result<(FacetGroup, usize), ParseError> {
    let mut pos = 0usize;
    let num_polygons = read_u32(data, &mut pos)? as usize;
    if num_polygons > data.len().saturating_sub(pos) / 4 {
        return Err(ParseError::UnexpectedEof { offset: pos });
    }
    // Counts come from untrusted input. Grow vectors as records are actually
    // decoded instead of reserving count-sized buffers up front.
    let mut polygons = Vec::new();

    for _ in 0..num_polygons {
        let num_contours = read_u32(data, &mut pos)? as usize;
        if num_contours > data.len().saturating_sub(pos) / 4 {
            return Err(ParseError::UnexpectedEof { offset: pos });
        }
        let mut contours = Vec::new();

        for _ in 0..num_contours {
            let vertex_count = read_u32(data, &mut pos)? as usize;
            if vertex_count > data.len().saturating_sub(pos) / 24 {
                return Err(ParseError::UnexpectedEof { offset: pos });
            }
            let mut vertices = Vec::new();
            let mut normals = Vec::new();

            for _ in 0..vertex_count {
                vertices.push(Vec3::new(
                    read_f32(data, &mut pos)?,
                    read_f32(data, &mut pos)?,
                    read_f32(data, &mut pos)?,
                ));
                normals.push(Vec3::new(
                    read_f32(data, &mut pos)?,
                    read_f32(data, &mut pos)?,
                    read_f32(data, &mut pos)?,
                ));
            }
            contours.push(Contour { vertices, normals });
        }
        polygons.push(Polygon { contours });
    }

    Ok((FacetGroup { polygons }, pos))
}


#[cfg(test)]
mod facet_group_tests {
    use super::*;

    #[test]
    fn facet_group_rejects_impossible_counts_before_allocating() {
        let data = u32::MAX.to_be_bytes();
        assert!(matches!(
            parse_facet_group(&data),
            Err(ParseError::UnexpectedEof { .. })
        ));
    }

    #[test]
    fn facet_group_reports_truncated_polygon_contour_and_vertex_records() {
        // One polygon, but its contour-count word is absent.
        let polygon_missing_contour_count = [0, 0, 0, 1];
        assert!(matches!(
            parse_facet_group(&polygon_missing_contour_count),
            Err(ParseError::UnexpectedEof { .. })
        ));

        // One polygon with one contour, but no vertex-count word.
        let contour_missing_vertex_count = [0, 0, 0, 1, 0, 0, 0, 1];
        assert!(matches!(
            parse_facet_group(&contour_missing_vertex_count),
            Err(ParseError::UnexpectedEof { .. })
        ));

        // One vertex requires six f32 values (position + normal).
        let vertex_missing_coordinates = [
            0, 0, 0, 1, // polygon count
            0, 0, 0, 1, // contour count
            0, 0, 0, 1, // vertex count
            0, 0, 0, 0, // only one f32 instead of six
        ];
        assert!(matches!(
            parse_facet_group(&vertex_missing_coordinates),
            Err(ParseError::UnexpectedEof { .. })
        ));
    }

    #[test]
    fn facet_group_accepts_empty_group() {
        let (group, consumed) = parse_facet_group(&[0, 0, 0, 0]).unwrap();
        assert!(group.polygons.is_empty());
        assert_eq!(consumed, 4);
    }
}


#[cfg(test)]
mod pdms_color_tests {
    use super::pdms_color_rgb;

    #[test]
    fn standard_pdms_material_ids_resolve_to_reference_palette() {
        assert_eq!(pdms_color_rgb(1), Some(0x000000));
        assert_eq!(pdms_color_rgb(7), Some(0x0000cc));
        assert_eq!(pdms_color_rgb(13), Some(0xa8a8a8));
        assert_eq!(pdms_color_rgb(206), Some(0x000000));
        assert_eq!(pdms_color_rgb(255), Some(0x8c4414));
        assert_eq!(pdms_color_rgb(65), None);
        assert_eq!(pdms_color_rgb(205), None);
    }
}
