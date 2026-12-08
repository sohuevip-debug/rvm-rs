//! Aggregate inventory over a completed scene snapshot.
use std::collections::{BTreeMap, BTreeSet};
use crate::store::GeometryKind;
use super::{SceneSnapshot, SnapshotGeometryRole, SnapshotNodeKind};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SceneSnapshotSummary {
    pub file_nodes: usize,
    pub model_nodes: usize,
    pub group_nodes: usize,
    pub primitive_geometries: usize,
    pub obstruction_geometries: usize,
    pub insulation_geometries: usize,
    pub line_geometries: usize,
    pub facet_groups: usize,
    pub analytic_geometries: usize,
    pub materials_referenced: usize,
    pub color_records: usize,
    pub unknown_chunks: usize,
    pub known_chunk_trailing_records: usize,
    pub structural_diagnostics: usize,
    pub geometry_kind_counts: BTreeMap<&'static str, usize>,
}

impl SceneSnapshot {
    /// Build a compact inventory without traversing the native Store again.
    pub fn summary(&self) -> SceneSnapshotSummary {
        let mut out = SceneSnapshotSummary {
            color_records: self.colors.len(),
            unknown_chunks: self.unknown_chunks.len(),
            known_chunk_trailing_records: self.known_chunk_trailing_data.len(),
            structural_diagnostics: self.diagnostics.len(),
            ..Default::default()
        };
        let mut materials = BTreeSet::new();
        for node in &self.nodes {
            match node.kind {
                SnapshotNodeKind::File => out.file_nodes += 1,
                SnapshotNodeKind::Model => out.model_nodes += 1,
                SnapshotNodeKind::Group => out.group_nodes += 1,
            }
        }
        for geometry in &self.geometries {
            match geometry.role {
                SnapshotGeometryRole::Primitive => out.primitive_geometries += 1,
                SnapshotGeometryRole::Obstruction => out.obstruction_geometries += 1,
                SnapshotGeometryRole::Insulation => out.insulation_geometries += 1,
            }
            if let Some(material) = geometry.material_index { materials.insert(material); }
            let kind = match &geometry.native_kind {
                GeometryKind::Pyramid(_) => "Pyramid",
                GeometryKind::Box(_) => "Box",
                GeometryKind::RectangularTorus(_) => "RectangularTorus",
                GeometryKind::CircularTorus(_) => "CircularTorus",
                GeometryKind::EllipticalDish(_) => "EllipticalDish",
                GeometryKind::SphericalDish(_) => "SphericalDish",
                GeometryKind::Snout(_) => "Snout",
                GeometryKind::Cylinder(_) => "Cylinder",
                GeometryKind::Sphere(_) => "Sphere",
                GeometryKind::Line(_) => { out.line_geometries += 1; "Line" },
                GeometryKind::FacetGroup(_) => { out.facet_groups += 1; "FacetGroup" },
            };
            *out.geometry_kind_counts.entry(kind).or_insert(0) += 1;
        }
        out.analytic_geometries = out.geometries_total().saturating_sub(out.facet_groups).saturating_sub(out.line_geometries);
        out.materials_referenced = materials.len();
        out
    }
}

impl SceneSnapshotSummary {
    pub fn geometries_total(&self) -> usize {
        self.primitive_geometries + self.obstruction_geometries + self.insulation_geometries
    }
}
