//! Optional direct RVM Parser-to-IR integration.
//!
//! This adapter consumes the parser's loss-preserving SceneSnapshot and
//! tessellator output. Snapshot/arena indices are used only as import-local
//! keys; they are never promoted to persistent source identities.

use std::collections::{BTreeMap, HashMap};

use mycad_ir::{
    Diagnostic, DiagnosticSeverity, MeshQuality, Transform, UnitSystem,
    attributes::NativeValue,
    rvm::{
        RvmAdapter, RvmGeometryRole, RvmImportError, RvmImportReport,
        RvmLineRecord, RvmLodRecord, RvmMaterialRecord, RvmMeshRecord,
        RvmNormalizedDocument, RvmObjectKind, RvmObjectRecord, RvmRawAttribute,
    },
};
use crate::{
    export::{
        SceneSnapshotExporter, SnapshotGeometry, SnapshotGeometryRole,
        SnapshotMesh, SnapshotNode, SnapshotNodeId,
    },
    parse_rvm_auto,
    store::{GeometryKind, Store},
    ParseError,
};

/// Errors from parsing source bytes or converting the parsed Store into IR.
#[derive(Debug, thiserror::Error)]
pub enum RvmIrAdapterError {
    #[error("RVM parse failed: {0}")]
    Parse(#[from] ParseError),
    #[error("RVM-to-IR conversion failed: {0:?}")]
    Import(#[from] RvmImportError),
}

/// Parse one RVM file and import it into the common IR document.
///
/// `tolerance` and `scale` are passed to the parser's existing tessellator.
/// RVM parser coordinates and tessellated local geometry are already expressed
/// in metres; this adapter never applies a second unit conversion.
pub fn import_bytes(
    bytes: &[u8],
    file_name: impl Into<String>,
    source_path: Option<String>,
    tolerance: f32,
    scale: f32,
) -> Result<RvmImportReport, RvmIrAdapterError> {
    let mut store = Store::new();
    parse_rvm_auto(bytes, &mut store)?;
    Ok(import_store(&store, file_name, source_path, tolerance, scale)?)
}

/// Convert an already parsed RVM Store into a validated common IR document.
pub fn import_store(
    store: &Store,
    file_name: impl Into<String>,
    source_path: Option<String>,
    tolerance: f32,
    scale: f32,
) -> Result<RvmImportReport, RvmImportError> {
    let snapshot = SceneSnapshotExporter::export(store);
    let meshes = snapshot.build_meshes(tolerance, scale);
    let normalized = snapshot_to_normalized(
        &snapshot,
        &meshes,
        file_name.into(),
        source_path,
    );
    let mut report = RvmAdapter::import(normalized)?;
    for diagnostic in &snapshot.diagnostics {
        let message = format!("RVM snapshot recovery: {diagnostic:?}");
        report.warnings.push(message.clone());
        report.document.diagnostics.push(Diagnostic {
            severity: DiagnosticSeverity::Warning,
            code: "RVM_SNAPSHOT_RECOVERY".into(),
            message,
            source_id: None,
        });
    }
    for diagnostic in &meshes.diagnostics {
        let message = format!("RVM tessellation recovery: {diagnostic:?}");
        report.warnings.push(message.clone());
        report.document.diagnostics.push(Diagnostic {
            severity: DiagnosticSeverity::Warning,
            code: "RVM_TESSELLATION_RECOVERY".into(),
            message,
            source_id: None,
        });
    }
    report.summary = mycad_ir::import::ImportSummary::from_document(&report.document);
    Ok(report)
}

fn snapshot_to_normalized(
    snapshot: &crate::export::SceneSnapshot,
    mesh_report: &crate::export::SnapshotMeshReport,
    requested_file_name: String,
    requested_source_path: Option<String>,
) -> RvmNormalizedDocument {
    let file = snapshot.nodes.iter().find_map(|node| node.file.as_ref());
    let model = snapshot.nodes.iter().find_map(|node| node.model.as_ref());
    let file_name = if !requested_file_name.trim().is_empty() {
        requested_file_name
    } else {
        file.map(|item| item.path.clone())
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "untitled.rvm".into())
    };
    let source_path = requested_source_path.or_else(|| {
        file.map(|item| item.path.clone())
            .filter(|value| !value.trim().is_empty())
    });
    // CNTE's version is retained as native metadata, not promoted to a
    // document-wide source version without a parser guarantee.
    let source_version = None;

    let mut document_attributes = Vec::new();
    if let Some(version) = snapshot.end_chunk_version {
        document_attributes.push(raw_unsigned("end_chunk_version", version as u64, "CNTE", None, None));
    }
    if let Some(file) = file {
        for (name, value) in [
            ("info", &file.info), ("note", &file.note), ("date", &file.date),
            ("user", &file.user), ("encoding", &file.encoding), ("path", &file.path),
        ] {
            document_attributes.push(raw_string(name, value, "FILE", None, None));
        }
    }
    if let Some(model) = model {
        for (name, value) in [("project", &model.project), ("name", &model.name)] {
            document_attributes.push(raw_string(name, value, "MODL", None, None));
        }
        if let Some(color) = model.first_color {
            document_attributes.push(raw_unsigned("first_color", color as u64, "MODL", None, None));
        }
    }
    for (key, value) in &snapshot.att_header_attributes {
        document_attributes.push(raw_string(
            &format!("ATT:{key}"), value, "ATT", None, None,
        ));
    }
    for color in &snapshot.colors {
        document_attributes.push(raw_unsigned(
            &format!("COLR[{}].color_kind", color.color_index),
            color.color_kind as u64, "COLR", None, None,
        ));
        document_attributes.push(raw_unsigned(
            &format!("COLR[{}].alpha_raw", color.color_index),
            color.alpha as u64, "COLR", None, None,
        ));
    }
    for (index, header) in snapshot.chunk_headers.iter().enumerate() {
        let prefix = format!("chunk_header[{index}]");
        document_attributes.push(raw_string(&format!("{prefix}.kind"), &header.kind, "CHUNK", Some(header.offset as u64), None));
        document_attributes.push(raw_unsigned(&format!("{prefix}.reserved"), header.reserved as u64, "CHUNK", Some(header.offset as u64), None));
        document_attributes.push(raw_unsigned(&format!("{prefix}.payload_len"), header.payload_len as u64, "CHUNK", Some(header.offset as u64), None));
        if let Some(parent) = header.parent_store_index {
            document_attributes.push(raw_unsigned(&format!("{prefix}.parent_store_index"), parent as u64, "CHUNK", Some(header.offset as u64), None));
        }
    }
    for (index, chunk) in snapshot.unknown_chunks.iter().enumerate() {
        let prefix = format!("unknown_chunk[{index}]");
        document_attributes.push(raw_string(&format!("{prefix}.kind"), &chunk.kind, "UNKNOWN_CHUNK", Some(chunk.offset as u64), None));
        document_attributes.push(RvmRawAttribute {
            name: format!("{prefix}.raw_bytes"),
            value: NativeValue::Bytes(chunk.raw_bytes.clone()),
            record_type: Some(chunk.kind.clone()),
            byte_offset: Some(chunk.offset as u64),
            byte_length: Some(chunk.raw_bytes.len() as u64),
            field_path: Some(prefix),
        });
        document_attributes.push(raw_unsigned(&format!("unknown_chunk[{index}].reserved"), chunk.reserved as u64, "UNKNOWN_CHUNK", Some(chunk.offset as u64), None));
    }
    for (index, trailing) in snapshot.known_chunk_trailing_data.iter().enumerate() {
        document_attributes.push(RvmRawAttribute {
            name: format!("trailing_data[{index}]"),
            value: NativeValue::Bytes(trailing.bytes.clone()),
            record_type: Some(trailing.kind.clone()),
            byte_offset: Some(trailing.offset as u64),
            byte_length: Some(trailing.bytes.len() as u64),
            field_path: Some(format!("trailing_data[{index}]")),
        });
    }
    for (index, diagnostic) in snapshot.diagnostics.iter().enumerate() {
        document_attributes.push(raw_string(
            &format!("snapshot_diagnostic[{index}]"),
            &format!("{diagnostic:?}"), "SNAPSHOT_DIAGNOSTIC", None, None,
        ));
    }
    for (index, diagnostic) in mesh_report.diagnostics.iter().enumerate() {
        document_attributes.push(raw_string(
            &format!("tessellation_diagnostic[{index}]"),
            &format!("{diagnostic:?}"), "TESSELLATION_DIAGNOSTIC", None, None,
        ));
    }
    document_attributes.push(raw_unsigned(
        "empty_tessellations", mesh_report.empty_tessellations as u64, "IR_ADAPTER", None, None,
    ));
    document_attributes.push(raw_unsigned(
        "line_records_without_surface_mesh",
        mesh_report.line_records_without_surface_mesh as u64,
        "IR_ADAPTER", None, None,
    ));

    let mut materials = BTreeMap::<String, RvmMaterialRecord>::new();
    for color in &snapshot.colors {
        let key = format!("color-index:{}:kind:{}", color.color_index, color.color_kind);
        materials.entry(key.clone()).or_insert_with(|| RvmMaterialRecord {
            key,
            name: Some(format!("RVM color {}", color.color_index)),
            color_rgba: rgb_to_rgba(color.rgb),
            metallic: 0.0,
            roughness: 0.7,
            raw_attributes: vec![
                raw_unsigned("color_index", color.color_index as u64, "COLR", None, None),
                raw_unsigned("color_kind", color.color_kind as u64, "COLR", None, None),
                raw_unsigned("alpha_raw", color.alpha as u64, "COLR", None, None),
            ],
        });
    }

    let mesh_by_geometry: HashMap<u32, &SnapshotMesh> = mesh_report.meshes.iter()
        .map(|mesh| (mesh.source_geometry.0, mesh))
        .collect();

    let mut node_to_object_index = HashMap::<SnapshotNodeId, usize>::new();
    let mut objects = Vec::with_capacity(snapshot.nodes.len());
    for node in &snapshot.nodes {
        let parent_index = node.parent.and_then(|parent| node_to_object_index.get(&parent).copied());
        let (name, kind, transform, mut raw_attributes) = node_record(node);
        let mut meshes = Vec::new();
        let mut lines = Vec::new();
        let mut material_key = None;
        let mut group_transparency_percent = None;

        if let Some(group) = &node.group {
            // Group material is a file-local index. The parser snapshot does
            // not carry a resolved group RGB, so preserve the index natively
            // rather than risk assigning a color from another appended file.
            material_key = None;
            group_transparency_percent = Some(group.transparency_percent);
            raw_attributes.push(raw_signed("native_group_id", group.native_id as i64, "CNTB", None, None));
            raw_attributes.push(raw_unsigned("material_index", group.material as u64, "CNTB", None, None));
            raw_attributes.push(raw_unsigned("transparency_percent", group.transparency_percent as u64, "CNTB", None, None));
            raw_attributes.push(raw_float_array("bbox_world_min", &group.bbox_world.min.map(|v| v as f64), "CNTB"));
            raw_attributes.push(raw_float_array("bbox_world_max", &group.bbox_world.max.map(|v| v as f64), "CNTB"));
            for (key, value) in &group.attributes {
                raw_attributes.push(raw_string(&format!("ATT:{key}"), value, "ATT", None, None));
            }
            if let Some(chunk) = group.chunk_metadata {
                if let Some(flags) = chunk.cntb_flags {
                    raw_attributes.push(RvmRawAttribute {
                        name: "CNTB.flags".into(),
                        value: NativeValue::Bytes(flags.to_vec()),
                        record_type: Some("CNTB".into()),
                        byte_offset: None,
                        byte_length: Some(4),
                        field_path: Some("CNTB.flags".into()),
                    });
                }
                if let Some(version) = chunk.end_version {
                    raw_attributes.push(raw_unsigned("CNTE.version", version as u64, "CNTE", None, None));
                }
            }
        }

        for geometry_id in &node.geometries {
            let Some(geometry) = snapshot.geometry(*geometry_id) else { continue; };
            // Geometry.color_rgb is already resolved by the parser's
            // file-range-aware color application. Prefer it over the raw
            // material index, whose namespace may collide in appended files.
            let geometry_material_key = Some(rgb_material_key(geometry.color_rgb));
            if let Some(key) = &geometry_material_key {
                materials.entry(key.clone()).or_insert_with(|| RvmMaterialRecord {
                    key: key.clone(),
                    name: geometry.color_name.clone(),
                    color_rgba: rgb_to_rgba(geometry.color_rgb),
                    metallic: 0.0,
                    roughness: 0.7,
                    raw_attributes: vec![raw_unsigned("rgb", geometry.color_rgb as u64, "GEOMETRY", None, None)],
                });
            }
            let geometry_attrs = geometry_raw_attributes(geometry);
            let role = geometry_role(geometry.role);
            match &geometry.native_kind {
                GeometryKind::Line(line) => {
                    lines.push(RvmLineRecord {
                        line_id: format!("geometry-{}", geometry.id.0),
                        source_line_id: None,
                        role,
                        radius: line.radius as f64,
                        height: line.height as f64,
                        local_transform: affine3x4_to_ir(geometry.local_transform),
                        tolerance: None,
                        raw_attributes: geometry_attrs,
                    });
                }
                _ => {
                    if let Some(mesh) = mesh_by_geometry.get(&geometry.id.0) {
                        meshes.push(mesh_record(geometry, mesh, geometry_material_key, geometry_attrs));
                    } else {
                        raw_attributes.extend(geometry_attrs);
                        // SnapshotGeometry preserves the decoded native kind and
                        // parameters, but not the original byte slice for this record.
                        // Do not label a Debug rendering as raw source payload.
                        raw_attributes.push(raw_string(
                            &format!("geometry[{}].native_geometry_debug", geometry.id.0),
                            &format!("{:?}", geometry.native_kind),
                            "GEOMETRY",
                            None,
                            None,
                        ));
                        raw_attributes.push(raw_string(
                            &format!("geometry[{}].tessellation_status", geometry.id.0),
                            "No triangle mesh was emitted; decoded native geometry metadata retained; raw source bytes unavailable from SceneSnapshot",
                            "IR_ADAPTER",
                            None,
                            None,
                        ));
                    }
                }
            }
        }

        let object_id = format!("snapshot-node-{}", node.id.0);
        let object_index = objects.len();
        objects.push(RvmObjectRecord {
            object_id: object_id.clone(),
            source_object_id: None,
            definition_key: format!("snapshot-definition-{}", node.id.0),
            source_definition_id: None,
            name,
            kind,
            parent_index,
            transform,
            meshes,
            lines,
            material_key,
            group_transparency_percent,
            visible: None,
            suppressed: None,
            properties: Vec::new(),
            prototype_attributes: Vec::new(),
            raw_attributes,
        });
        node_to_object_index.insert(node.id, object_index);
    }

    RvmNormalizedDocument {
        file_name,
        source_path,
        source_version,
        units: UnitSystem::Meter,
        document_attributes,
        materials: materials.into_values().collect(),
        objects,
    }
}

fn node_record(node: &SnapshotNode) -> (String, RvmObjectKind, Transform, Vec<RvmRawAttribute>) {
    let mut attrs = Vec::new();
    match node.kind {
        crate::export::SnapshotNodeKind::File => {
            let file = node.file.as_ref();
            let name = file.map(|item| item.path.clone())
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| format!("RVM File {}", node.id.0));
            if let Some(file) = file {
                for (key, value) in [
                    ("info", &file.info), ("note", &file.note), ("date", &file.date),
                    ("user", &file.user), ("encoding", &file.encoding), ("path", &file.path),
                ] {
                    attrs.push(raw_string(key, value, "FILE", None, None));
                }
            }
            (name, RvmObjectKind::Assembly, Transform::IDENTITY, attrs)
        }
        crate::export::SnapshotNodeKind::Model => {
            let model = node.model.as_ref();
            let name = model.map(|item| item.name.clone())
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| format!("RVM Model {}", node.id.0));
            if let Some(model) = model {
                attrs.push(raw_string("project", &model.project, "MODL", None, None));
                attrs.push(raw_string("name", &model.name, "MODL", None, None));
                if let Some(color) = model.first_color {
                    attrs.push(raw_unsigned("first_color", color as u64, "MODL", None, None));
                }
            }
            (name, RvmObjectKind::Assembly, Transform::IDENTITY, attrs)
        }
        crate::export::SnapshotNodeKind::Group => {
            let group = node.group.as_ref();
            let name = group.map(|item| item.name.clone())
                .unwrap_or_else(|| format!("RVM Group {}", node.id.0));
            let mut matrix = Transform::IDENTITY.matrix;
            if let Some(group) = group {
                matrix[12] = group.translation_m[0] as f64;
                matrix[13] = group.translation_m[1] as f64;
                matrix[14] = group.translation_m[2] as f64;
            }
            (name, RvmObjectKind::Group, Transform::from_column_major(matrix), attrs)
        }
    }
}

fn mesh_record(
    geometry: &SnapshotGeometry,
    mesh: &SnapshotMesh,
    material_key: Option<String>,
    mut raw_attributes: Vec<RvmRawAttribute>,
) -> RvmMeshRecord {
    let positions = mesh.positions.chunks_exact(3)
        .map(|p| [p[0] as f64, p[1] as f64, p[2] as f64]).collect();
    let normals = mesh.normals.chunks_exact(3)
        .map(|n| [n[0] as f64, n[1] as f64, n[2] as f64]).collect();
    let triangle_sources = mesh.triangle_sources.iter()
        .map(|source| source.map(|value| value.source_polygon_index as i64).unwrap_or(-1))
        .collect();
    raw_attributes.push(RvmRawAttribute {
        name: "tessellation.source_polygon_per_triangle".into(),
        value: NativeValue::IntegerArray(triangle_sources),
        record_type: Some("FACETGROUP_TESSELLATION".into()),
        byte_offset: None,
        byte_length: None,
        field_path: Some("triangle_sources".into()),
    });
    let vertex_sources = mesh.vertex_sources.iter()
        .map(|source| source.map(|value| value.source_polygon_index as i64).unwrap_or(-1))
        .collect();
    raw_attributes.push(RvmRawAttribute {
        name: "tessellation.source_polygon_per_vertex".into(),
        value: NativeValue::IntegerArray(vertex_sources),
        record_type: Some("FACETGROUP_TESSELLATION".into()),
        byte_offset: None,
        byte_length: None,
        field_path: Some("vertex_sources".into()),
    });
    let contour_vertex_links = mesh.vertex_source_details.iter().enumerate()
        .flat_map(|(vertex, sources)| sources.iter().map(move |source| {
            format!("{vertex}:{}:{}:{}", source.source_polygon_index, source.source_contour_index, source.source_vertex_index)
        }))
        .collect::<Vec<_>>();
    raw_attributes.push(RvmRawAttribute {
        name: "tessellation.contour_vertex_links".into(),
        value: NativeValue::StringArray(contour_vertex_links),
        record_type: Some("FACETGROUP_TESSELLATION".into()),
        byte_offset: None,
        byte_length: None,
        field_path: Some("vertex_source_details".into()),
    });
    let contour_edge_links = mesh.triangle_edge_sources.iter().enumerate()
        .flat_map(|(edge_slot, sources)| sources.iter().map(move |source| {
            format!("{edge_slot}:{}:{}:{}:{:?}:{:.9}:{:.9}",
                source.source_polygon_index, source.source_contour_index,
                source.source_edge_index, source.direction,
                source.source_interval[0], source.source_interval[1])
        }))
        .collect::<Vec<_>>();
    raw_attributes.push(RvmRawAttribute {
        name: "tessellation.contour_edge_links".into(),
        value: NativeValue::StringArray(contour_edge_links),
        record_type: Some("FACETGROUP_TESSELLATION".into()),
        byte_offset: None,
        byte_length: None,
        field_path: Some("triangle_edge_sources".into()),
    });
    let quality_error = mesh.tessellation_error;
    RvmMeshRecord {
        mesh_id: format!("geometry-{}", geometry.id.0),
        source_mesh_id: None,
        role: geometry_role(geometry.role),
        local_transform: affine3x4_to_ir(geometry.local_transform),
        geometry_transparency_percent: Some(geometry.transparency_percent),
        raw_opacity: geometry_raw_opacity(geometry),
        material_key,
        positions,
        normals,
        indices: mesh.indices.clone(),
        source_face_ids: Vec::new(),
        triangle_material_keys: Vec::new(),
        edges: Vec::new(),
        quality: MeshQuality {
            chordal_deviation: (quality_error.is_finite() && quality_error >= 0.0)
                .then_some(quality_error as f64),
            angular_deviation_radians: None,
        },
        raw_attributes,
        lods: Vec::<RvmLodRecord>::new(),
    }
}

fn geometry_raw_opacity(geometry: &SnapshotGeometry) -> Option<u32> {
    // Raw opacity is copied separately from the display transparency percentage.
    // SnapshotGeometry intentionally exposes it through the parser Store accessor;
    // this value is appended by the caller's raw attributes when available.
    geometry_raw_unsigned(geometry, "raw_opacity").and_then(|value| u32::try_from(value).ok())
}

fn geometry_raw_attributes(geometry: &SnapshotGeometry) -> Vec<RvmRawAttribute> {
    let mut attrs = vec![
        raw_string("native_geometry_kind", &format!("{:?}", geometry.native_kind), "GEOMETRY", None, None),
        raw_unsigned("native_geometry_index", geometry.transient_store_index as u64, "GEOMETRY", None, None),
        raw_unsigned("geometry_color", geometry.color as u64, "GEOMETRY", None, None),
        raw_unsigned("geometry_color_rgb", geometry.color_rgb as u64, "GEOMETRY", None, None),
        raw_unsigned("geometry_transparency_percent", geometry.transparency_percent as u64, "GEOMETRY", None, None),
        raw_float_array("bbox_local_min", &geometry.bbox_local.min.map(|v| v as f64), "GEOMETRY"),
        raw_float_array("bbox_local_max", &geometry.bbox_local.max.map(|v| v as f64), "GEOMETRY"),
        raw_float_array("bbox_world_min", &geometry.bbox_world.min.map(|v| v as f64), "GEOMETRY"),
        raw_float_array("bbox_world_max", &geometry.bbox_world.max.map(|v| v as f64), "GEOMETRY"),
    ];
    if let Some(material_index) = geometry.material_index {
        attrs.push(raw_unsigned("material_index", material_index as u64, "GEOMETRY", None, None));
    }
    if let Some(name) = &geometry.color_name {
        attrs.push(raw_string("color_name", name, "GEOMETRY", None, None));
    }
    if let Some(version) = geometry.native_version {
        attrs.push(raw_unsigned("native_version", version as u64, "GEOMETRY", None, None));
    }
    if let Some(opacity) = geometry.raw_opacity {
        attrs.push(raw_unsigned("raw_opacity", opacity as u64, "GEOMETRY", None, None));
    }
    attrs.push(RvmRawAttribute {
        name: "local_transform_column_major_3x4".into(),
        value: NativeValue::FloatArray(geometry.local_transform.iter().map(|value| *value as f64).collect()),
        record_type: Some("GEOMETRY_TRANSFORM".into()),
        byte_offset: None,
        byte_length: None,
        field_path: Some("transform".into()),
    });
    attrs.push(RvmRawAttribute {
        name: "sample_start_angle".into(),
        value: NativeValue::Float(geometry.sample_start_angle as f64),
        record_type: Some("GEOMETRY".into()),
        byte_offset: None,
        byte_length: None,
        field_path: Some("sample_start_angle".into()),
    });
    attrs
}

fn geometry_raw_unsigned(geometry: &SnapshotGeometry, field: &str) -> Option<u64> {
    match field {
        "raw_opacity" => geometry.raw_opacity.map(u64::from),
        _ => None,
    }
}

fn geometry_role(role: SnapshotGeometryRole) -> RvmGeometryRole {
    match role {
        SnapshotGeometryRole::Primitive => RvmGeometryRole::Primitive,
        SnapshotGeometryRole::Obstruction => RvmGeometryRole::Obstruction,
        SnapshotGeometryRole::Insulation => RvmGeometryRole::Insulation,
    }
}

fn affine3x4_to_ir(matrix: [f32; 12]) -> Transform {
    Transform::from_column_major([
        matrix[0] as f64, matrix[1] as f64, matrix[2] as f64, 0.0,
        matrix[3] as f64, matrix[4] as f64, matrix[5] as f64, 0.0,
        matrix[6] as f64, matrix[7] as f64, matrix[8] as f64, 0.0,
        matrix[9] as f64, matrix[10] as f64, matrix[11] as f64, 1.0,
    ])
}

fn rgb_material_key(rgb: u32) -> String {
    format!("rgb:{:08x}", rgb)
}

fn rgb_to_rgba(rgb: u32) -> [f32; 4] {
    [
        ((rgb >> 16) & 0xff) as f32 / 255.0,
        ((rgb >> 8) & 0xff) as f32 / 255.0,
        (rgb & 0xff) as f32 / 255.0,
        1.0,
    ]
}

fn raw_string(
    name: &str,
    value: &str,
    record_type: &str,
    byte_offset: Option<u64>,
    byte_length: Option<u64>,
) -> RvmRawAttribute {
    RvmRawAttribute {
        name: name.into(),
        value: NativeValue::String(value.into()),
        record_type: Some(record_type.into()),
        byte_offset,
        byte_length,
        field_path: Some(name.into()),
    }
}

fn raw_unsigned(
    name: &str,
    value: u64,
    record_type: &str,
    byte_offset: Option<u64>,
    byte_length: Option<u64>,
) -> RvmRawAttribute {
    RvmRawAttribute {
        name: name.into(),
        value: NativeValue::Unsigned(value),
        record_type: Some(record_type.into()),
        byte_offset,
        byte_length,
        field_path: Some(name.into()),
    }
}

fn raw_signed(name: &str, value: i64, record_type: &str, byte_offset: Option<u64>, byte_length: Option<u64>) -> RvmRawAttribute {
    RvmRawAttribute {
        name: name.into(),
        value: NativeValue::Signed(value),
        record_type: Some(record_type.into()),
        byte_offset,
        byte_length,
        field_path: Some(name.into()),
    }
}

fn raw_float_array(name: &str, value: &[f64; 3], record_type: &str) -> RvmRawAttribute {
    RvmRawAttribute {
        name: name.into(),
        value: NativeValue::FloatArray(value.to_vec()),
        record_type: Some(record_type.into()),
        byte_offset: None,
        byte_length: None,
        field_path: Some(name.into()),
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn affine3x4_conversion_preserves_column_major_axes_and_translation() {
        let transform = affine3x4_to_ir([
            2.0, 0.0, 0.0,
            0.0, 3.0, 0.0,
            0.0, 0.0, 4.0,
            5.0, 6.0, 7.0,
        ]);
        assert_eq!(transform.matrix, [
            2.0, 0.0, 0.0, 0.0,
            0.0, 3.0, 0.0, 0.0,
            0.0, 0.0, 4.0, 0.0,
            5.0, 6.0, 7.0, 1.0,
        ]);
        assert!(transform.is_affine());
    }

    #[test]
    fn rgb_conversion_does_not_infer_source_alpha() {
        assert_eq!(rgb_to_rgba(0x123456), [
            0x12 as f32 / 255.0,
            0x34 as f32 / 255.0,
            0x56 as f32 / 255.0,
            1.0,
        ]);
    }

    #[test]
    fn synthetic_store_imports_through_the_real_rvm_adapter() {
        use crate::{
            math::BBox3,
            store::{geometry::{Box as RvmBox, GeometryKind}, GroupNode, NodeKind},
        };

        let mut store = Store::new();
        let name = store.intern_string("Root Group");
        let root = store.new_node(NodeKind::Group(GroupNode {
            name,
            translation: glam::Vec3::new(1.0, 2.0, 3.0),
            material: 0,
            transparency: 0,
            id: -1,
            bbox_world: BBox3::new(),
            first_geometry: None,
            attributes: Vec::new(),
        }));
        store.new_geometry(root, GeometryKind::Box(RvmBox {
            lengths: [2.0, 3.0, 4.0],
        }));

        let report = import_store(&store, "synthetic.rvm", None, 0.01, 1.0)
            .expect("synthetic Store should convert into a validated IR document");
        assert_eq!(report.document.units, UnitSystem::Meter);
        assert_eq!(report.document.occurrences.len(), 1);
        assert_eq!(report.document.root_occurrences().count(), 1);
        assert_eq!(report.document.geometries.len(), 1);
        let occurrence = report.document.root_occurrences().next().unwrap();
        assert_eq!(occurrence.transform.matrix[12], 1.0);
        assert_eq!(occurrence.transform.matrix[13], 2.0);
        assert_eq!(occurrence.transform.matrix[14], 3.0);
    }
}
