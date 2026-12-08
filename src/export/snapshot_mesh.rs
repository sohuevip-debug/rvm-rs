//! Native geometry to local-space triangle mesh conversion for scene snapshots.
//!
//! Mesh vertices remain in each geometry's local frame. The original affine
//! transform, analytic payload and facet contours remain available on the source
//! SnapshotGeometry, so tessellation never destroys native geometry semantics.
use crate::export::{FacetGroupPolygonRange, FacetGroupTessellationStats, Tessellate, Triangulation};
use crate::store::GeometryKind;
use super::{SceneSnapshot, SnapshotGeometryId, SnapshotGeometrySourceRef};

#[derive(Debug, Clone)]
pub struct SnapshotMesh {
    pub source_geometry: SnapshotGeometryId,
    /// Local-space positions and normals, three f32 values per vertex.
    pub positions: Vec<f32>,
    pub normals: Vec<f32>,
    /// Triangle indices into positions/normals.
    pub indices: Vec<u32>,
    pub tessellation_error: f32,
    pub facet_group_stats: Option<FacetGroupTessellationStats>,
    /// One entry per vertex. Steiner vertices are still attributed to their containing source polygon.
    pub vertex_sources: Vec<Option<SnapshotMeshVertexSource>>,
    /// One entry per triangle. None means no exact source-polygon provenance is available.
    pub triangle_sources: Vec<Option<SnapshotMeshTriangleSource>>,
    /// Exact coordinate matches back to original contour vertices. Multiple entries
    /// are retained when CDT merged coincident input vertices into one output vertex.
    /// Empty lists identify generated/Steiner vertices or unavailable correspondence.
    pub vertex_source_details: Vec<Vec<SnapshotMeshContourVertexSource>>,
    /// One entry per indexed triangle edge (three per triangle).
    pub triangle_edge_sources: Vec<Vec<SnapshotMeshContourEdgeSource>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotMeshVertexSource {
    pub source_polygon_index: u32,
    pub source_contour_count: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotMeshTriangleSource {
    pub source_polygon_index: u32,
    pub source_contour_count: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SnapshotMeshContourEdgeSource {
    pub source_polygon_index: u32,
    pub source_contour_index: u32,
    /// Original contour edge start vertex; the edge wraps to the next vertex.
    pub source_edge_index: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SnapshotMeshContourVertexSource {
    pub source_polygon_index: u32,
    /// Original index in Polygon::contours; invalid contours are not renumbered.
    pub source_contour_index: u32,
    /// Original index in Contour::vertices.
    pub source_vertex_index: u32,
}

type ContourEdgeKey = ((u32, u32, u32), (u32, u32, u32));

fn canonical_contour_edge(a: (u32, u32, u32), b: (u32, u32, u32)) -> ContourEdgeKey {
    if a <= b { (a, b) } else { (b, a) }
}

/// Exact endpoint matching attributes original contour segments. Internal CDT
/// diagonals and edges incident to generated Steiner points remain unattributed.
fn collect_contour_edge_sources(
    positions: &[f32],
    indices: &[u32],
    triangle_sources: &[Option<SnapshotMeshTriangleSource>],
    group: &crate::store::geometry::FacetGroup,
) -> (Vec<Vec<SnapshotMeshContourEdgeSource>>, bool) {
    let mut source_edges: std::collections::HashMap<ContourEdgeKey, Vec<SnapshotMeshContourEdgeSource>> =
        std::collections::HashMap::new();
    for (polygon_index, polygon) in group.polygons.iter().enumerate() {
        for (contour_index, contour) in polygon.contours.iter().enumerate() {
            if contour.vertices.len() < 2 { continue; }
            for edge_index in 0..contour.vertices.len() {
                let a = contour.vertices[edge_index];
                let b = contour.vertices[(edge_index + 1) % contour.vertices.len()];
                if !a.is_finite() || !b.is_finite() { continue; }
                let ka = contour_position_key(a.x, a.y, a.z);
                let kb = contour_position_key(b.x, b.y, b.z);
                if ka == kb { continue; }
                source_edges.entry(canonical_contour_edge(ka, kb)).or_default().push(
                    SnapshotMeshContourEdgeSource {
                        source_polygon_index: polygon_index as u32,
                        source_contour_index: contour_index as u32,
                        source_edge_index: edge_index as u32,
                    }
                );
            }
        }
    }
    let mut result = vec![Vec::new(); indices.len()];
    let mut valid = true;
    for (triangle_index, face) in indices.chunks_exact(3).enumerate() {
        let Some(source) = triangle_sources.get(triangle_index).copied().flatten() else { continue; };
        for local_edge in 0..3 {
            let slot = triangle_index * 3 + local_edge;
            let (Some(a), Some(b)) = (
                mesh_position(positions, face[local_edge]),
                mesh_position(positions, face[(local_edge + 1) % 3]),
            ) else { valid = false; continue; };
            let ka = contour_position_key(a.x, a.y, a.z);
            let kb = contour_position_key(b.x, b.y, b.z);
            if ka == kb { continue; }
            if let Some(matches) = source_edges.get(&canonical_contour_edge(ka, kb)) {
                result[slot].extend(matches.iter().copied().filter(|edge|
                    edge.source_polygon_index == source.source_polygon_index));
                result[slot].sort_unstable();
                result[slot].dedup();
            }
        }
    }
    (result, valid)
}

fn expand_polygon_ranges(triangle_count: usize, ranges: &[FacetGroupPolygonRange]) -> (Vec<Option<SnapshotMeshTriangleSource>>, bool) {
    let mut sources = vec![None; triangle_count];
    let mut valid = true;
    for range in ranges {
        let start = range.first_triangle as usize;
        let end = start.saturating_add(range.triangle_count as usize);
        if start > triangle_count || end > triangle_count || start > end {
            valid = false;
            continue;
        }
        let source = Some(SnapshotMeshTriangleSource {
            source_polygon_index: range.polygon_index,
            source_contour_count: range.contour_count,
        });
        for slot in &mut sources[start..end] {
            match *slot {
                None => *slot = source,
                Some(existing) if Some(existing) == source => {}
                Some(_) => {
                    valid = false;
                    *slot = None;
                }
            }
        }
    }
    (sources, valid)
}

fn expand_vertex_ranges(vertex_count: usize, ranges: &[FacetGroupPolygonRange]) -> (Vec<Option<SnapshotMeshVertexSource>>, bool) {
    let mut sources = vec![None; vertex_count];
    let mut valid = true;
    for range in ranges {
        let start = range.first_vertex as usize;
        let end = start.saturating_add(range.vertex_count as usize);
        if start > vertex_count || end > vertex_count || start > end {
            valid = false;
            continue;
        }
        let source = Some(SnapshotMeshVertexSource {
            source_polygon_index: range.polygon_index,
            source_contour_count: range.contour_count,
        });
        for slot in &mut sources[start..end] {
            match *slot {
                None => *slot = source,
                Some(existing) if Some(existing) == source => {}
                Some(_) => {
                    valid = false;
                    *slot = None;
                }
            }
        }
    }
    (sources, valid)
}

/// Cross-check face provenance against all three indexed vertex provenance records.
/// A mismatch is downgraded to unknown rather than emitting a false correspondence.
fn contour_position_key(x: f32, y: f32, z: f32) -> (u32, u32, u32) {
    // Normalize signed zero because f32 equality considers +0.0 and -0.0 equal.
    let bits = |value: f32| if value == 0.0 { 0 } else { value.to_bits() };
    (bits(x), bits(y), bits(z))
}

fn collect_contour_vertex_sources(
    positions: &[f32],
    vertex_count: usize,
    ranges: &[FacetGroupPolygonRange],
    group: &crate::store::geometry::FacetGroup,
) -> (Vec<Vec<SnapshotMeshContourVertexSource>>, bool) {
    use std::collections::HashMap;

    // Index original vertices once. This avoids an O(mesh_vertices × source_vertices)
    // nested scan on large RVM facet groups while preserving every coincident source.
    let mut source_index: HashMap<(u32, u32, u32), Vec<SnapshotMeshContourVertexSource>> =
        HashMap::new();
    let mut valid = true;
    for range in ranges {
        let start = range.first_vertex as usize;
        let end = start.saturating_add(range.vertex_count as usize);
        if start > vertex_count || end > vertex_count || start > end {
            valid = false;
            continue;
        }
        let Some(polygon) = group.polygons.get(range.polygon_index as usize) else {
            valid = false;
            continue;
        };
        for (contour_index, contour) in polygon.contours.iter().enumerate() {
            for (vertex_index, point) in contour.vertices.iter().enumerate() {
                if !point.x.is_finite() || !point.y.is_finite() || !point.z.is_finite() {
                    continue;
                }
                let source = SnapshotMeshContourVertexSource {
                    source_polygon_index: range.polygon_index,
                    source_contour_index: contour_index as u32,
                    source_vertex_index: vertex_index as u32,
                };
                let entries = source_index.entry(contour_position_key(point.x, point.y, point.z))
                    .or_default();
                if !entries.contains(&source) {
                    entries.push(source);
                }
            }
        }
    }

    let mut sources = vec![Vec::new(); vertex_count];
    for output_index in 0..vertex_count {
        let offset = match output_index.checked_mul(3) {
            Some(offset) => offset,
            None => { valid = false; continue; }
        };
        let Some(output) = positions.get(offset..offset.saturating_add(3)) else {
            valid = false;
            continue;
        };
        if let Some(matches) = source_index.get(&contour_position_key(output[0], output[1], output[2])) {
            sources[output_index].extend_from_slice(matches);
        }
    }
    (sources, valid)
}

fn validate_triangle_sources(
    indices: &[u32],
    vertex_sources: &[Option<SnapshotMeshVertexSource>],
    triangle_sources: &mut [Option<SnapshotMeshTriangleSource>],
) -> bool {
    let mut valid = true;
    for (triangle_index, face) in indices.chunks_exact(3).enumerate() {
        let Some(expected) = triangle_sources.get(triangle_index).copied().flatten() else {
            continue;
        };
        let matches = face.iter().all(|&index| {
            vertex_sources.get(index as usize).copied().flatten().is_some_and(|source| {
                source.source_polygon_index == expected.source_polygon_index
                    && source.source_contour_count == expected.source_contour_count
            })
        });
        if !matches {
            triangle_sources[triangle_index] = None;
            valid = false;
        }
    }
    valid
}
impl SnapshotMesh {
    pub fn vertex_count(&self) -> usize { self.positions.len() / 3 }
    pub fn triangle_count(&self) -> usize { self.indices.len() / 3 }

    /// Shared native source identity; derived meshes never become source identities.
    pub fn source_ref(&self) -> SnapshotGeometrySourceRef {
        SnapshotGeometrySourceRef { geometry: self.source_geometry }
    }

    /// Measure mesh defects without mutating or silently repairing source geometry.
    pub fn quality_summary(&self) -> SnapshotMeshQualitySummary {
        // Public mesh fields may be edited by callers. Diagnostics must remain safe
        // even when the arrays no longer satisfy the builder's original invariants.
        let vertex_count = self.vertex_count();
        let mut referenced = vec![false; vertex_count];
        let out_of_range_indices = self.indices.iter().filter(|&&index| {
            let valid = (index as usize) < vertex_count;
            if valid { referenced[index as usize] = true; }
            !valid
        }).count();
        let mut degenerate_triangles = 0;
        let mut duplicate_triangles = 0;
        let mut zero_length_edges = 0;
        let mut edge_incidence: std::collections::HashMap<(u32, u32), (usize, usize)> =
            std::collections::HashMap::new();
        // Topology metrics use only complete triangles with distinct, in-range indices.
        // Coincident positions remain distinct vertices: no implicit geometric welding.
        let mut topology_parent: Vec<usize> = (0..vertex_count).collect();
        let mut topology_used = vec![false; vertex_count];
        let mut topology_edges: std::collections::HashSet<(u32, u32)> =
            std::collections::HashSet::new();
        let mut topology_faces = 0usize;
        let mut position_counts: std::collections::HashMap<(u32, u32, u32), usize> =
            std::collections::HashMap::new();
        for point in self.positions.chunks_exact(3) {
            if point.iter().all(|value| value.is_finite()) {
                let key = contour_position_key(point[0], point[1], point[2]);
                *position_counts.entry(key).or_insert(0) += 1;
            }
        }
        let duplicate_position_vertices = position_counts.values()
            .map(|count| count.saturating_sub(1)).sum::<usize>();
        let mut seen_faces: std::collections::HashSet<(u32, u32, u32)> =
            std::collections::HashSet::new();
        for face in self.indices.chunks_exact(3) {
            if face.iter().all(|&index| (index as usize) < vertex_count)
                && face[0] != face[1] && face[1] != face[2] && face[2] != face[0]
            {
                topology_faces += 1;
                for &index in face {
                    topology_used[index as usize] = true;
                }
                for (from, to) in [(face[0], face[1]), (face[1], face[2]), (face[2], face[0])] {
                    let key = if from < to { (from, to) } else { (to, from) };
                    topology_edges.insert(key);
                    topology_union(&mut topology_parent, from as usize, to as usize);
                }
            }
            let (Some(a), Some(b), Some(c)) = (
                mesh_position(&self.positions, face[0]),
                mesh_position(&self.positions, face[1]),
                mesh_position(&self.positions, face[2]),
            ) else { continue; };
            let area2 = (b - a).cross(c - a).length_squared();
            if area2.is_finite() && area2 <= 1.0e-20 { degenerate_triangles += 1; }

            // Canonical face keys detect duplicate triangles regardless of winding.
            let mut canonical = [face[0], face[1], face[2]];
            canonical.sort_unstable();
            if !seen_faces.insert((canonical[0], canonical[1], canonical[2])) {
                duplicate_triangles += 1;
            }

            // Directed edge incidence detects open boundaries, non-manifold edges,
            // and adjacent faces that traverse a shared edge in the same direction.
            for (from, to) in [(face[0], face[1]), (face[1], face[2]), (face[2], face[0])] {
                if from as usize >= vertex_count || to as usize >= vertex_count {
                    continue;
                }
                if from == to {
                    zero_length_edges += 1;
                    continue;
                }
                if let (Some(a), Some(b)) = (
                    mesh_position(&self.positions, from),
                    mesh_position(&self.positions, to),
                ) {
                    if (b - a).length_squared() <= 1.0e-20 {
                        zero_length_edges += 1;
                    }
                }
                let (key, forward) = if from < to { ((from, to), true) } else { ((to, from), false) };
                let counts = edge_incidence.entry(key).or_insert((0, 0));
                if forward { counts.0 += 1; } else { counts.1 += 1; }
            }
        }
        let mut boundary_edges = 0;
        let mut non_manifold_edges = 0;
        let mut inconsistent_winding_edges = 0;
        let mut boundary_adjacency: std::collections::HashMap<u32, Vec<u32>> =
            std::collections::HashMap::new();
        for (edge, (forward, reverse)) in edge_incidence {
            let incidence = forward + reverse;
            if incidence == 1 {
                boundary_edges += 1;
                boundary_adjacency.entry(edge.0).or_default().push(edge.1);
                boundary_adjacency.entry(edge.1).or_default().push(edge.0);
            }
            if incidence > 2 { non_manifold_edges += 1; }
            if incidence == 2 && (forward == 2 || reverse == 2) {
                inconsistent_winding_edges += 1;
            }
        }
        // Boundary topology is an undirected graph of one-face edges.
        // It uses indexed vertices and never welds coincident positions.
        let boundary_vertex_count = boundary_adjacency.len();
        let boundary_branch_vertices = boundary_adjacency.values()
            .filter(|neighbors| neighbors.len() > 2).count();
        let mut boundary_visited = std::collections::HashSet::new();
        let mut boundary_loops = 0usize;
        let mut boundary_chains = 0usize;
        for &start in boundary_adjacency.keys() {
            if !boundary_visited.insert(start) { continue; }
            let mut stack = vec![start];
            let mut component_vertices = 0usize;
            let mut degree_one_vertices = 0usize;
            let mut has_branch = false;
            while let Some(vertex) = stack.pop() {
                component_vertices += 1;
                if let Some(adjacent) = boundary_adjacency.get(&vertex) {
                    if adjacent.len() == 1 { degree_one_vertices += 1; }
                    if adjacent.len() > 2 { has_branch = true; }
                    for &next in adjacent {
                        if boundary_visited.insert(next) { stack.push(next); }
                    }
                }
            }
            let degree_two_only = !has_branch && degree_one_vertices == 0
                && component_vertices > 0
                && boundary_adjacency.get(&start).is_some_and(|v| v.len() == 2);
            if degree_two_only { boundary_loops += 1; }
            else if !has_branch && degree_one_vertices == 2 { boundary_chains += 1; }
        }
        let mut component_roots = std::collections::HashSet::new();
        let topology_vertex_count = topology_used.iter().filter(|&&used| used).count();
        for (index, &used) in topology_used.iter().enumerate() {
            if used {
                component_roots.insert(topology_root(&mut topology_parent, index));
            }
        }
        let connected_components = component_roots.len();
        let topology_edge_count = topology_edges.len();
        let euler_characteristic = (topology_vertex_count as i128
            - topology_edge_count as i128 + topology_faces as i128)
            .clamp(i64::MIN as i128, i64::MAX as i128) as i64;
        let non_finite_positions = self.positions.iter().filter(|v| !v.is_finite()).count();
        let non_finite_normals = self.normals.iter().filter(|v| !v.is_finite()).count();
        let non_unit_normals = self.normals.chunks_exact(3).filter(|normal| {
            let n = glam::Vec3::new(normal[0], normal[1], normal[2]);
            let length = n.length();
            length.is_finite() && (length - 1.0).abs() > 1.0e-3
        }).count();
        SnapshotMeshQualitySummary {
            degenerate_triangles,
            duplicate_triangles,
            duplicate_position_vertices,
            zero_length_edges,
            topology_vertex_count,
            topology_edge_count,
            topology_face_count: topology_faces,
            connected_components,
            euler_characteristic,
            boundary_edges,
            boundary_vertex_count,
            boundary_loops,
            boundary_chains,
            boundary_branch_vertices,
            non_manifold_edges,
            inconsistent_winding_edges,
            unreferenced_vertices: referenced.iter().filter(|used| !**used).count(),
            non_unit_normals,
            malformed_attribute_lengths: usize::from(self.positions.len() % 3 != 0)
                + usize::from(self.normals.len() != self.positions.len())
                + usize::from(self.indices.len() % 3 != 0),
            out_of_range_indices,
            non_finite_positions,
            non_finite_normals,
            malformed_provenance_lengths: usize::from(self.vertex_sources.len() != vertex_count)
                + usize::from(self.triangle_sources.len() != self.triangle_count())
                + usize::from(self.vertex_source_details.len() != vertex_count)
                + usize::from(self.triangle_edge_sources.len() != self.indices.len()),
            vertices_with_contour_vertex_sources: self.vertex_source_details.iter().filter(|v| !v.is_empty()).count(),
            vertices_with_multiple_contour_sources: self.vertex_source_details.iter().filter(|v| v.len() > 1).count(),
            contour_vertex_source_links: self.vertex_source_details.iter().map(Vec::len).sum(),
        }
    }

    pub fn provenance_summary(&self) -> SnapshotMeshProvenanceSummary {
        SnapshotMeshProvenanceSummary {
            vertices_with_source_polygon: self.vertex_sources.iter().filter(|v| v.is_some()).count(),
            vertices_without_source_polygon: self.vertex_sources.iter().filter(|v| v.is_none()).count(),
            triangles_with_source_polygon: self.triangle_sources.iter().filter(|v| v.is_some()).count(),
            triangles_without_source_polygon: self.triangle_sources.iter().filter(|v| v.is_none()).count(),
            vertices_with_contour_vertex_sources: self.vertex_source_details.iter().filter(|v| !v.is_empty()).count(),
            vertices_with_multiple_contour_sources: self.vertex_source_details.iter().filter(|v| v.len() > 1).count(),
            contour_vertex_source_links: self.vertex_source_details.iter().map(Vec::len).sum(),
            triangle_edges_with_contour_sources: self.triangle_edge_sources.iter().filter(|v| !v.is_empty()).count(),
            triangle_edges_without_contour_sources: self.triangle_edge_sources.iter().filter(|v| v.is_empty()).count(),
            contour_edge_source_links: self.triangle_edge_sources.iter().map(Vec::len).sum(),
        }
    }
}

fn topology_root(parent: &mut [usize], mut index: usize) -> usize {
    while parent[index] != index {
        let grandparent = parent[parent[index]];
        parent[index] = grandparent;
        index = grandparent;
    }
    index
}

fn topology_union(parent: &mut [usize], a: usize, b: usize) {
    let root_a = topology_root(parent, a);
    let root_b = topology_root(parent, b);
    if root_a != root_b {
        parent[root_b] = root_a;
    }
}

fn mesh_position(positions: &[f32], index: u32) -> Option<glam::Vec3> {
    let offset = (index as usize).checked_mul(3)?;
    let values = positions.get(offset..offset.checked_add(3)?)?;
    Some(glam::Vec3::new(values[0], values[1], values[2]))
}

/// Non-destructive mesh quality counters. These are observations, not automatic repairs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SnapshotMeshQualitySummary {
    pub degenerate_triangles: usize,
    /// Duplicate faces counted independent of triangle winding.
    pub duplicate_triangles: usize,
    /// Extra vertices sharing an exact finite position with another mesh vertex.
    /// Informational: split normals and material seams may intentionally duplicate positions.
    pub duplicate_position_vertices: usize,
    /// Indexed edges whose endpoints occupy the same position within the zero-area threshold.
    pub zero_length_edges: usize,
    /// Counts for the valid indexed triangle complex; malformed faces are excluded.
    pub topology_vertex_count: usize,
    pub topology_edge_count: usize,
    pub topology_face_count: usize,
    /// Indexed connected components; coincident positions are not welded.
    pub connected_components: usize,
    /// V - E + F for the valid indexed triangle complex; not a solid/B-Rep invariant.
    pub euler_characteristic: i64,
    /// Edges referenced by exactly one triangle (open surface boundary).
    pub boundary_edges: usize,
    /// Distinct indexed vertices incident to at least one boundary edge.
    pub boundary_vertex_count: usize,
    /// Connected boundary components in which every vertex has degree two.
    pub boundary_loops: usize,
    /// Connected boundary components with exactly two degree-one endpoints and no branches.
    pub boundary_chains: usize,
    /// Boundary vertices with degree greater than two.
    pub boundary_branch_vertices: usize,
    /// Edges referenced by more than two triangles.
    pub non_manifold_edges: usize,
    /// Two incident faces traverse their shared edge in the same direction.
    pub inconsistent_winding_edges: usize,
    pub unreferenced_vertices: usize,
    pub non_unit_normals: usize,
    pub malformed_attribute_lengths: usize,
    pub out_of_range_indices: usize,
    pub non_finite_positions: usize,
    pub non_finite_normals: usize,
    pub malformed_provenance_lengths: usize,
    pub vertices_with_contour_vertex_sources: usize,
    pub vertices_with_multiple_contour_sources: usize,
    pub contour_vertex_source_links: usize,
}
impl SnapshotMeshQualitySummary {
    pub fn is_clean(&self) -> bool {
        self.degenerate_triangles == 0 && self.duplicate_triangles == 0
            && self.non_manifold_edges == 0 && self.inconsistent_winding_edges == 0
            && self.unreferenced_vertices == 0 && self.non_unit_normals == 0 && self.malformed_attribute_lengths == 0
            && self.out_of_range_indices == 0 && self.non_finite_positions == 0
            && self.non_finite_normals == 0 && self.malformed_provenance_lengths == 0
    }
}

/// Counts are based on exact polygon-level provenance, not guessed geometric matches.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SnapshotMeshProvenanceSummary {
    pub vertices_with_source_polygon: usize,
    pub vertices_without_source_polygon: usize,
    pub triangles_with_source_polygon: usize,
    pub triangles_without_source_polygon: usize,
    /// Vertices with at least one exact original contour-vertex match.
    pub vertices_with_contour_vertex_sources: usize,
    /// Vertices matched to more than one original contour vertex.
    pub vertices_with_multiple_contour_sources: usize,
    /// Total number of vertex-to-contour-vertex provenance links.
    pub contour_vertex_source_links: usize,
    /// Mesh triangle edges exactly matching at least one original contour segment.
    pub triangle_edges_with_contour_sources: usize,
    /// Mesh triangle edges without an exact original contour segment (usually CDT edges).
    pub triangle_edges_without_contour_sources: usize,
    /// Total edge-to-source-contour-segment provenance links.
    pub contour_edge_source_links: usize,
}
impl SnapshotMeshProvenanceSummary {
    pub fn vertices_total(&self) -> usize {
        self.vertices_with_source_polygon + self.vertices_without_source_polygon
    }
    pub fn triangles_total(&self) -> usize {
        self.triangles_with_source_polygon + self.triangles_without_source_polygon
    }
    pub fn is_complete(&self) -> bool {
        self.vertices_without_source_polygon == 0 && self.triangles_without_source_polygon == 0
    }

    /// True only when every mesh vertex has an exact original contour-vertex match.
    /// Generated interior/Steiner vertices intentionally make this false.
    pub fn has_complete_contour_vertex_sources(&self) -> bool {
        self.vertices_with_contour_vertex_sources == self.vertices_total()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnapshotMeshDiagnostic {
    InvalidOptions,
    MalformedAttributeLengths { geometry: SnapshotGeometryId },
    NonFiniteVertexData { geometry: SnapshotGeometryId },
    IndexOutOfRange { geometry: SnapshotGeometryId, index: u32, vertex_count: usize },
    FacetGroupPartial { geometry: SnapshotGeometryId },
    InvalidProvenanceRange { geometry: SnapshotGeometryId },
}

#[derive(Debug, Clone, Default)]
pub struct SnapshotMeshReport {
    pub meshes: Vec<SnapshotMesh>,
    pub diagnostics: Vec<SnapshotMeshDiagnostic>,
    /// RVM Line records are native axes/annotations, not surface geometry.
    pub line_records_without_surface_mesh: usize,
    pub empty_tessellations: usize,
    pub triangles_with_source_polygon: usize,
    pub triangles_without_source_polygon: usize,
}
impl SnapshotMeshReport {
    pub fn triangle_count(&self) -> usize { self.meshes.iter().map(SnapshotMesh::triangle_count).sum() }
    pub fn vertex_count(&self) -> usize { self.meshes.iter().map(SnapshotMesh::vertex_count).sum() }
    pub fn is_valid(&self) -> bool { self.diagnostics.is_empty() }

    /// Aggregate exact source-polygon coverage across all emitted meshes.
    pub fn provenance_summary(&self) -> SnapshotMeshProvenanceSummary {
        self.meshes.iter().fold(SnapshotMeshProvenanceSummary::default(), |mut total, mesh| {
            let current = mesh.provenance_summary();
            total.vertices_with_source_polygon += current.vertices_with_source_polygon;
            total.vertices_without_source_polygon += current.vertices_without_source_polygon;
            total.triangles_with_source_polygon += current.triangles_with_source_polygon;
            total.triangles_without_source_polygon += current.triangles_without_source_polygon;
            total.vertices_with_contour_vertex_sources += current.vertices_with_contour_vertex_sources;
            total.vertices_with_multiple_contour_sources += current.vertices_with_multiple_contour_sources;
            total.contour_vertex_source_links += current.contour_vertex_source_links;
            total.triangle_edges_with_contour_sources += current.triangle_edges_with_contour_sources;
            total.triangle_edges_without_contour_sources += current.triangle_edges_without_contour_sources;
            total.contour_edge_source_links += current.contour_edge_source_links;
            total
        })
    }

    pub fn quality_summary(&self) -> SnapshotMeshQualitySummary {
        self.meshes.iter().fold(SnapshotMeshQualitySummary::default(), |mut total, mesh| {
            let current = mesh.quality_summary();
            total.degenerate_triangles += current.degenerate_triangles;
            total.duplicate_triangles += current.duplicate_triangles;
            total.duplicate_position_vertices += current.duplicate_position_vertices;
            total.zero_length_edges += current.zero_length_edges;
            total.topology_vertex_count += current.topology_vertex_count;
            total.topology_edge_count += current.topology_edge_count;
            total.topology_face_count += current.topology_face_count;
            total.connected_components += current.connected_components;
            total.euler_characteristic = total.euler_characteristic.saturating_add(current.euler_characteristic);
            total.boundary_edges += current.boundary_edges;
            total.boundary_vertex_count += current.boundary_vertex_count;
            total.boundary_loops += current.boundary_loops;
            total.boundary_chains += current.boundary_chains;
            total.boundary_branch_vertices += current.boundary_branch_vertices;
            total.non_manifold_edges += current.non_manifold_edges;
            total.inconsistent_winding_edges += current.inconsistent_winding_edges;
            total.unreferenced_vertices += current.unreferenced_vertices;
            total.non_unit_normals += current.non_unit_normals;
            total.malformed_attribute_lengths += current.malformed_attribute_lengths;
            total.out_of_range_indices += current.out_of_range_indices;
            total.non_finite_positions += current.non_finite_positions;
            total.non_finite_normals += current.non_finite_normals;
            total.malformed_provenance_lengths += current.malformed_provenance_lengths;
            total
        })
    }

    pub fn meshes_with_complete_provenance(&self) -> usize {
        self.meshes.iter().filter(|mesh| mesh.provenance_summary().is_complete()).count()
    }
}

impl SceneSnapshot {
    /// Tessellate all surface-capable native geometry into local-space meshes.
    /// tolerance controls chord error; scale controls adaptive sampling density.
    pub fn build_meshes(&self, tolerance: f32, scale: f32) -> SnapshotMeshReport {
        let mut report = SnapshotMeshReport::default();
        if !tolerance.is_finite() || tolerance <= 0.0 || !scale.is_finite() || scale <= 0.0 {
            report.diagnostics.push(SnapshotMeshDiagnostic::InvalidOptions);
            return report;
        }
        for geometry in &self.geometries {
            let mut facet_stats = None;
            let mut polygon_ranges = Vec::new();
            let tri = match &geometry.native_kind {
                GeometryKind::Line(_) => {
                    report.line_records_without_surface_mesh += 1;
                    continue;
                }
                GeometryKind::FacetGroup(group) => {
                    let (tri, stats, ranges) = group.tessellate_with_polygon_ranges(tolerance, scale);
                    polygon_ranges = ranges;
                    if stats.polygons_invalid > 0 || stats.polygons_degenerate > 0
                        || stats.polygons_vertex_insert_failed > 0
                        || stats.polygons_constraint_conflict > 0 || stats.polygons_without_faces > 0 {
                        report.diagnostics.push(SnapshotMeshDiagnostic::FacetGroupPartial { geometry: geometry.id });
                    }
                    facet_stats = Some(stats);
                    tri
                }
                kind => tessellate_native(kind, tolerance, scale),
            };
            if tri.indices.is_empty() || tri.vertices.is_empty() {
                report.empty_tessellations += 1;
                continue;
            }
            if tri.vertices.len() % 3 != 0 || tri.normals.len() != tri.vertices.len() || tri.indices.len() % 3 != 0 {
                report.diagnostics.push(SnapshotMeshDiagnostic::MalformedAttributeLengths { geometry: geometry.id });
                continue;
            }
            let vertex_count = tri.vertices.len() / 3;
            if !tri.vertices.iter().chain(tri.normals.iter()).all(|v| v.is_finite()) {
                report.diagnostics.push(SnapshotMeshDiagnostic::NonFiniteVertexData { geometry: geometry.id });
                continue;
            }
            if let Some(&bad) = tri.indices.iter().find(|&&index| index as usize >= vertex_count) {
                report.diagnostics.push(SnapshotMeshDiagnostic::IndexOutOfRange {
                    geometry: geometry.id, index: bad, vertex_count,
                });
                continue;
            }
            let is_facet_group = matches!(&geometry.native_kind, GeometryKind::FacetGroup(_));
            let (vertex_sources, vertex_provenance_valid) = if is_facet_group {
                expand_vertex_ranges(vertex_count, &polygon_ranges)
            } else {
                (vec![None; vertex_count], true)
            };
            let (vertex_source_details, contour_sources_valid) = match &geometry.native_kind {
                GeometryKind::FacetGroup(group) => collect_contour_vertex_sources(
                    &tri.vertices, vertex_count, &polygon_ranges, group,
                ),
                _ => (vec![Vec::new(); vertex_count], true),
            };
            let (mut triangle_sources, triangle_ranges_valid) = if is_facet_group {
                expand_polygon_ranges(tri.indices.len() / 3, &polygon_ranges)
            } else {
                (vec![None; tri.indices.len() / 3], true)
            };
            let triangle_vertices_valid = validate_triangle_sources(
                &tri.indices, &vertex_sources, &mut triangle_sources,
            );
            let (triangle_edge_sources, edge_sources_valid) = match &geometry.native_kind {
                GeometryKind::FacetGroup(group) => collect_contour_edge_sources(
                    &tri.vertices, &tri.indices, &triangle_sources, group,
                ),
                _ => (vec![Vec::new(); tri.indices.len()], true),
            };
            if !vertex_provenance_valid || !triangle_ranges_valid || !triangle_vertices_valid
                || !contour_sources_valid || !edge_sources_valid {
                report.diagnostics.push(SnapshotMeshDiagnostic::InvalidProvenanceRange { geometry: geometry.id });
            }
            report.triangles_with_source_polygon += triangle_sources.iter().filter(|source| source.is_some()).count();
            report.triangles_without_source_polygon += triangle_sources.iter().filter(|source| source.is_none()).count();
            report.meshes.push(SnapshotMesh {
                source_geometry: geometry.id, positions: tri.vertices, normals: tri.normals,
                vertex_sources, triangle_sources, vertex_source_details, triangle_edge_sources,
                indices: tri.indices, tessellation_error: tri.error, facet_group_stats: facet_stats,
            });
        }
        report
    }
}

fn tessellate_native(kind: &GeometryKind, tolerance: f32, scale: f32) -> Triangulation {
    match kind {
        GeometryKind::Pyramid(v) => v.tessellate(tolerance, scale),
        GeometryKind::Box(v) => v.tessellate(tolerance, scale),
        GeometryKind::RectangularTorus(v) => v.tessellate(tolerance, scale),
        GeometryKind::CircularTorus(v) => v.tessellate(tolerance, scale),
        GeometryKind::EllipticalDish(v) => v.tessellate(tolerance, scale),
        GeometryKind::SphericalDish(v) => v.tessellate(tolerance, scale),
        GeometryKind::Snout(v) => v.tessellate(tolerance, scale),
        GeometryKind::Cylinder(v) => v.tessellate(tolerance, scale),
        GeometryKind::Sphere(v) => v.tessellate(tolerance, scale),
        GeometryKind::Line(v) => v.tessellate(tolerance, scale),
        GeometryKind::FacetGroup(v) => v.tessellate(tolerance, scale),
    }
}
