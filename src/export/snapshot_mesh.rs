//! Native geometry to local-space triangle mesh conversion for scene snapshots.
//!
//! Mesh vertices remain in each geometry's local frame. The original affine
//! transform, analytic payload and facet contours remain available on the source
//! SnapshotGeometry, so tessellation never destroys native geometry semantics.
use crate::export::{FacetGroupContourEdgeProvenance, FacetGroupPolygonRange, FacetGroupTessellationStats, Tessellate, Triangulation};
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
pub enum SnapshotMeshContourEdgeDirection { Same, Reversed }

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SnapshotMeshContourEdgeSource {
    pub source_polygon_index: u32,
    pub source_contour_index: u32,
    /// Original contour edge start vertex; the edge wraps to the next vertex.
    pub source_edge_index: u32,
    /// Direction of this indexed mesh edge relative to the source contour edge.
    pub direction: SnapshotMeshContourEdgeDirection,
    /// Directed mesh-edge endpoint parameters on the source edge, in [0, 1].
    pub source_interval: [f64; 2],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SnapshotMeshContourVertexSource {
    pub source_polygon_index: u32,
    /// Original index in Polygon::contours; invalid contours are not renumbered.
    pub source_contour_index: u32,
    /// Original index in Contour::vertices.
    pub source_vertex_index: u32,
}

/// Strict zero-tolerance segment test retained for legacy regression coverage.
/// Production provenance now comes from tessellator topology, not coordinate matching.
#[cfg(test)]
fn exact_segment_parameter(a: glam::Vec3, b: glam::Vec3, p: glam::Vec3) -> Option<f64> {
    let d = [b.x as f64-a.x as f64, b.y as f64-a.y as f64, b.z as f64-a.z as f64];
    let q = [p.x as f64-a.x as f64, p.y as f64-a.y as f64, p.z as f64-a.z as f64];
    let cross = [d[1]*q[2]-d[2]*q[1], d[2]*q[0]-d[0]*q[2], d[0]*q[1]-d[1]*q[0]];
    if cross.iter().any(|value| *value != 0.0) { return None; }
    let axis = if d[0].abs() >= d[1].abs() && d[0].abs() >= d[2].abs() { 0 }
        else if d[1].abs() >= d[2].abs() { 1 } else { 2 };
    if d[axis] == 0.0 { return None; }
    let parameter = q[axis] / d[axis];
    (parameter >= 0.0 && parameter <= 1.0).then_some(parameter)
}

/// Build per-triangle-edge provenance from output vertex identities emitted by
/// the tessellator. An undirected vertex-pair index keeps this near-linear in
/// triangle-edge and provenance counts, without coordinate-based re-identification.
fn collect_contour_edge_sources_from_topology(
    indices: &[u32],
    provenance: &[FacetGroupContourEdgeProvenance],
) -> (Vec<Vec<SnapshotMeshContourEdgeSource>>, bool) {
    let mut result = vec![Vec::new(); indices.len()];
    let mut valid = indices.len() % 3 == 0;
    let referenced_vertices: std::collections::HashSet<u32> = indices.iter().copied().collect();
    let mut provenance_matched = vec![false; provenance.len()];
    let mut source_edge_intervals: std::collections::HashMap<(u32, u32, u32), Vec<(f64, f64)>> =
        std::collections::HashMap::with_capacity(provenance.len());
    let mut provenance_by_edge: std::collections::HashMap<(u32, u32), Vec<usize>> =
        std::collections::HashMap::with_capacity(provenance.len());
    for (source_index, source) in provenance.iter().enumerate() {
        if source.mesh_vertex_from == source.mesh_vertex_to
            || !referenced_vertices.contains(&source.mesh_vertex_from)
            || !referenced_vertices.contains(&source.mesh_vertex_to) {
            valid = false;
            continue;
        }
        let interval = source.source_interval;
        if !interval[0].is_finite() || !interval[1].is_finite()
            || !(0.0..=1.0).contains(&interval[0])
            || !(0.0..=1.0).contains(&interval[1])
            || interval[0] == interval[1] {
            valid = false;
            continue;
        }
        source_edge_intervals
            .entry((source.polygon_index, source.source_contour_index, source.source_edge_index))
            .or_default()
            .push((interval[0].min(interval[1]), interval[0].max(interval[1])));
        let key = if source.mesh_vertex_from <= source.mesh_vertex_to {
            (source.mesh_vertex_from, source.mesh_vertex_to)
        } else {
            (source.mesh_vertex_to, source.mesh_vertex_from)
        };
        provenance_by_edge.entry(key).or_default().push(source_index);
    }
    for (triangle_index, face) in indices.chunks_exact(3).enumerate() {
        for local_edge in 0..3 {
            let slot = triangle_index * 3 + local_edge;
            let from = face[local_edge];
            let to = face[(local_edge + 1) % 3];
            let key = if from <= to { (from, to) } else { (to, from) };
            if let Some(source_indices) = provenance_by_edge.get(&key) {
            for &source_index in source_indices {
                let source = &provenance[source_index];
                let (direction, interval) = if source.mesh_vertex_from == from
                    && source.mesh_vertex_to == to {
                    (SnapshotMeshContourEdgeDirection::Same, source.source_interval)
                } else if source.mesh_vertex_from == to && source.mesh_vertex_to == from {
                    (SnapshotMeshContourEdgeDirection::Reversed,
                     [source.source_interval[1], source.source_interval[0]])
                } else {
                    continue;
                };
                if !interval[0].is_finite() || !interval[1].is_finite()
                    || !(0.0..=1.0).contains(&interval[0])
                    || !(0.0..=1.0).contains(&interval[1])
                    || interval[0] == interval[1] {
                    valid = false;
                    continue;
                }
                provenance_matched[source_index] = true;
                result[slot].push(SnapshotMeshContourEdgeSource {
                    source_polygon_index: source.polygon_index,
                    source_contour_index: source.source_contour_index,
                    source_edge_index: source.source_edge_index,
                    direction,
                    source_interval: interval,
                });
            }
            }
            result[slot].sort_by(|a,b| (a.source_polygon_index,a.source_contour_index,a.source_edge_index,a.direction)
                .cmp(&(b.source_polygon_index,b.source_contour_index,b.source_edge_index,b.direction))
                .then_with(||a.source_interval[0].total_cmp(&b.source_interval[0]))
                .then_with(||a.source_interval[1].total_cmp(&b.source_interval[1])));
            result[slot].dedup_by(|a,b| a.source_polygon_index==b.source_polygon_index
                && a.source_contour_index==b.source_contour_index && a.source_edge_index==b.source_edge_index
                && a.direction==b.direction && a.source_interval==b.source_interval);
        }
    }
    if provenance_matched.iter().any(|matched| !matched) { valid = false; }
    if source_edge_intervals.values().any(|intervals| !source_edge_interval_coverage_is_complete(intervals)) {
        valid = false;
    }
    (result, valid)
}

/// Verify that the emitted sub-edges cover the complete original contour edge.
/// Overlaps are tolerated (for coincident topology records); gaps are not.
fn source_edge_interval_coverage_is_complete(intervals: &[(f64, f64)]) -> bool {
    if intervals.is_empty() {
        return false;
    }
    let mut ordered = intervals.to_vec();
    ordered.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    const ENDPOINT_EPSILON: f64 = 1.0e-9;
    if ordered[0].0 > ENDPOINT_EPSILON {
        return false;
    }
    let mut covered_until = ordered[0].1;
    for &(start, end) in ordered.iter().skip(1) {
        if start > covered_until + ENDPOINT_EPSILON {
            return false;
        }
        covered_until = covered_until.max(end);
    }
    covered_until >= 1.0 - ENDPOINT_EPSILON
}

#[cfg(test)]
fn collect_contour_edge_sources(
    positions: &[f32], indices: &[u32],
    triangle_sources: &[Option<SnapshotMeshTriangleSource>],
    ranges: &[FacetGroupPolygonRange], group: &crate::store::geometry::FacetGroup,
) -> (Vec<Vec<SnapshotMeshContourEdgeSource>>, bool) {
    let mut result = vec![Vec::new(); indices.len()];
    let mut valid = true;
    for (triangle_index, face) in indices.chunks_exact(3).enumerate() {
        let Some(source) = triangle_sources.get(triangle_index).copied().flatten() else { continue; };
        let Some(range) = ranges.iter().find(|range| range.polygon_index == source.source_polygon_index) else {
            valid = false; continue;
        };
        let Some(polygon) = group.polygons.get(source.source_polygon_index as usize) else {
            valid = false; continue;
        };
        for local_edge in 0..3 {
            let slot = triangle_index * 3 + local_edge;
            let (Some(mesh_a), Some(mesh_b)) = (
                mesh_position(positions, face[local_edge]),
                mesh_position(positions, face[(local_edge + 1) % 3]),
            ) else { valid = false; continue; };
            if mesh_a == mesh_b { continue; }
            for &contour_index in &range.valid_contour_indices {
                let Some(contour) = polygon.contours.get(contour_index as usize) else {
                    valid = false; continue;
                };
                for edge_index in 0..contour.vertices.len() {
                    let a=contour.vertices[edge_index];
                    let b=contour.vertices[(edge_index+1)%contour.vertices.len()];
                    let (Some(ta),Some(tb))=(exact_segment_parameter(a,b,mesh_a),exact_segment_parameter(a,b,mesh_b)) else { continue; };
                    if ta==tb { continue; }
                    result[slot].push(SnapshotMeshContourEdgeSource {
                        source_polygon_index:source.source_polygon_index,
                        source_contour_index:contour_index,
                        source_edge_index:edge_index as u32,
                        direction:if ta<tb { SnapshotMeshContourEdgeDirection::Same } else { SnapshotMeshContourEdgeDirection::Reversed },
                        source_interval:[ta,tb],
                    });
                }
            }
            result[slot].sort_by(|a,b| (a.source_polygon_index,a.source_contour_index,a.source_edge_index,a.direction)
                .cmp(&(b.source_polygon_index,b.source_contour_index,b.source_edge_index,b.direction))
                .then_with(||a.source_interval[0].total_cmp(&b.source_interval[0]))
                .then_with(||a.source_interval[1].total_cmp(&b.source_interval[1])));
            result[slot].dedup_by(|a,b| a.source_polygon_index==b.source_polygon_index
                && a.source_contour_index==b.source_contour_index && a.source_edge_index==b.source_edge_index
                && a.direction==b.direction && a.source_interval==b.source_interval);
        }
    }
    (result,valid)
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
        for &contour_index in &range.valid_contour_indices {
            let Some(contour) = polygon.contours.get(contour_index as usize) else { valid = false; continue; };
            for (vertex_index, point) in contour.vertices.iter().enumerate() {
                if !point.x.is_finite() || !point.y.is_finite() || !point.z.is_finite() {
                    continue;
                }
                let source = SnapshotMeshContourVertexSource {
                    source_polygon_index: range.polygon_index,
                    source_contour_index: contour_index,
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
    /// Mesh triangle edges mapped to source contour segments through tessellator topology.
    pub triangle_edges_with_contour_sources: usize,
    /// Mesh triangle edges without a mapped source contour segment (usually CDT interior edges).
    pub triangle_edges_without_contour_sources: usize,
    /// Total topology-derived edge-to-source-contour-segment provenance links.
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
            let mut contour_edge_provenance = Vec::new();
            let tri = match &geometry.native_kind {
                GeometryKind::Line(_) => {
                    report.line_records_without_surface_mesh += 1;
                    continue;
                }
                GeometryKind::FacetGroup(group) => {
                    let (tri, stats, ranges, edge_provenance) =
                        group.tessellate_with_polygon_ranges_and_edge_provenance(tolerance, scale);
                    polygon_ranges = ranges;
                    contour_edge_provenance = edge_provenance;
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
                GeometryKind::FacetGroup(_) => collect_contour_edge_sources_from_topology(
                    &tri.indices, &contour_edge_provenance,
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

#[cfg(test)]
mod provenance_regression_tests {
 use super::*;
    #[test]
    fn cdt_splits_source_edge_at_existing_contour_vertex() {
        // The inner contour touches the outer contour at (5, 0), which lies
        // strictly inside outer contour edge 0. Spade must return both
        // directed sub-edges for that original source constraint.
        let group = crate::store::geometry::FacetGroup { polygons: vec![Polygon {
            contours: vec![
                contour(&[(0.0,0.0),(10.0,0.0),(10.0,10.0),(0.0,10.0)]),
                contour(&[(5.0,0.0),(6.0,2.0),(4.0,2.0)]),
            ],
        }]};
        let (tri, stats, _, provenance) =
            group.tessellate_with_polygon_ranges_and_edge_provenance(0.0, 1.0);
        assert_eq!(stats.polygons_triangulated, 1);
        assert!(!tri.indices.is_empty());

        let mut split: Vec<[f64; 2]> = provenance.iter()
            .filter(|edge| edge.source_contour_index == 0 && edge.source_edge_index == 0)
            .map(|edge| edge.source_interval)
            .collect();
        split.sort_by(|a,b| a[0].total_cmp(&b[0]));
        assert_eq!(split.len(), 2);
        assert!((split[0][0] - 0.0).abs() < 1e-12);
        assert!((split[0][1] - 0.5).abs() < 1e-12);
        assert!((split[1][0] - 0.5).abs() < 1e-12);
        assert!((split[1][1] - 1.0).abs() < 1e-12);

        let (_, valid) =
            collect_contour_edge_sources_from_topology(&tri.indices, &provenance);
        assert!(valid);
    }

    #[test]
    fn intersecting_contour_constraints_leave_no_partial_mesh_or_provenance() {
        // A non-degenerate bow-tie contour: the final edge intersects the
        // first constraint, so Spade rejects the conflicting insertion.
        let group = crate::store::geometry::FacetGroup { polygons: vec![Polygon {
            contours: vec![contour(&[(0.0,0.0),(4.0,4.0),(0.0,3.0),(3.0,0.0)])],
        }]};
        let (tri, stats, ranges, provenance) =
            group.tessellate_with_polygon_ranges_and_edge_provenance(0.0, 1.0);
        assert_eq!(stats.polygons_constraint_conflict, 1);
        assert!(ranges.is_empty());
        assert!(tri.vertices.is_empty());
        assert!(tri.normals.is_empty());
        assert!(tri.indices.is_empty());
        assert!(provenance.is_empty());
    }

    #[test]
    fn topology_collector_keeps_multiple_sources_for_same_mesh_edge() {
        let metadata = vec![
            FacetGroupContourEdgeProvenance {
                polygon_index: 0, source_contour_index: 0, source_edge_index: 2,
                mesh_vertex_from: 0, mesh_vertex_to: 1, source_interval: [0.0, 1.0],
            },
            FacetGroupContourEdgeProvenance {
                polygon_index: 0, source_contour_index: 1, source_edge_index: 3,
                mesh_vertex_from: 1, mesh_vertex_to: 0, source_interval: [1.0, 0.0],
            },
        ];
        let (edges, valid) =
            collect_contour_edge_sources_from_topology(&[0, 1, 2], &metadata);
        assert!(valid);
        assert_eq!(edges[0].len(), 2);
        assert!(edges[0].iter().any(|source|
            source.source_contour_index == 0
                && source.direction == SnapshotMeshContourEdgeDirection::Same
                && source.source_interval == [0.0, 1.0]));
        assert!(edges[0].iter().any(|source|
            source.source_contour_index == 1
                && source.direction == SnapshotMeshContourEdgeDirection::Reversed
                && source.source_interval == [0.0, 1.0]));
    }

    #[test]
    fn topology_collector_rejects_zero_length_mesh_edge_provenance() {
        let metadata = vec![FacetGroupContourEdgeProvenance {
            polygon_index: 0,
            source_contour_index: 0,
            source_edge_index: 0,
            mesh_vertex_from: 1,
            mesh_vertex_to: 1,
            source_interval: [0.0, 1.0],
        }];
        let (edges, valid) =
            collect_contour_edge_sources_from_topology(&[1, 2, 3], &metadata);
        assert!(!valid);
        assert!(edges.iter().all(Vec::is_empty));
    }

    #[test]
    fn topology_collector_rejects_orphaned_and_unreferenced_provenance() {
        let orphaned = vec![FacetGroupContourEdgeProvenance {
            polygon_index:0,source_contour_index:0,source_edge_index:0,
            mesh_vertex_from:0,mesh_vertex_to:1,source_interval:[0.0,1.0],
        }];
        let (edges,valid)=collect_contour_edge_sources_from_topology(&[0,2,3],&orphaned);
        assert!(!valid); assert!(edges.iter().all(Vec::is_empty));
        let unreferenced=vec![FacetGroupContourEdgeProvenance {
            polygon_index:0,source_contour_index:0,source_edge_index:0,
            mesh_vertex_from:7,mesh_vertex_to:8,source_interval:[0.0,1.0],
        }];
        let (_,valid)=collect_contour_edge_sources_from_topology(&[0,1,2],&unreferenced);
        assert!(!valid);
    }

    #[test]
    fn topology_collector_rejects_non_triangle_index_tail() {
        let (edges,valid)=collect_contour_edge_sources_from_topology(&[0,1,2,3],&[]);
        assert!(!valid); assert_eq!(edges.len(),4);
    }

    #[test]
    fn topology_collector_validates_complete_split_edge_coverage() {
        let complete = vec![
            FacetGroupContourEdgeProvenance {
                polygon_index: 0, source_contour_index: 0, source_edge_index: 0,
                mesh_vertex_from: 0, mesh_vertex_to: 1, source_interval: [0.0, 0.5],
            },
            FacetGroupContourEdgeProvenance {
                polygon_index: 0, source_contour_index: 0, source_edge_index: 0,
                mesh_vertex_from: 1, mesh_vertex_to: 3, source_interval: [0.5, 1.0],
            },
        ];
        let (edges, valid) = collect_contour_edge_sources_from_topology(
            &[0, 1, 2, 1, 3, 2], &complete,
        );
        assert!(valid);
        assert_eq!(edges[0].len(), 1);
        assert_eq!(edges[3].len(), 1);

        let incomplete = vec![
            complete[0],
            FacetGroupContourEdgeProvenance {
                source_interval: [0.6, 1.0],
                ..complete[1]
            },
        ];
        let (_, valid) = collect_contour_edge_sources_from_topology(
            &[0, 1, 2, 1, 3, 2], &incomplete,
        );
        assert!(!valid);
    }

    #[test]
    fn source_edge_interval_coverage_accepts_contiguous_split_and_reverse_segments() {
        assert!(source_edge_interval_coverage_is_complete(&[(0.5, 1.0), (0.0, 0.5)]));
        assert!(source_edge_interval_coverage_is_complete(&[(1.0, 0.5), (0.5, 0.0)]));
    }

    #[test]
    fn source_edge_interval_coverage_rejects_missing_prefix_middle_and_suffix() {
        assert!(!source_edge_interval_coverage_is_complete(&[(0.2, 1.0)]));
        assert!(!source_edge_interval_coverage_is_complete(&[(0.0, 0.4), (0.6, 1.0)]));
        assert!(!source_edge_interval_coverage_is_complete(&[(0.0, 0.8)]));
        assert!(!source_edge_interval_coverage_is_complete(&[]));
    }

    #[test]
    fn source_edge_interval_coverage_keeps_overlapping_fragments_covered() {
        assert!(source_edge_interval_coverage_is_complete(&[
            (0.0, 0.6), (0.4, 1.0), (0.0, 1.0),
        ]));
    }

    #[test]
    fn topology_collector_rejects_invalid_source_intervals() {
        let invalid_intervals = [
            [-0.01, 0.5],
            [0.0, 1.01],
            [0.5, 0.5],
            [f64::NAN, 0.5],
            [0.0, f64::INFINITY],
        ];
        for interval in invalid_intervals {
            let metadata = vec![FacetGroupContourEdgeProvenance {
                polygon_index: 0,
                source_contour_index: 0,
                source_edge_index: 0,
                mesh_vertex_from: 1,
                mesh_vertex_to: 2,
                source_interval: interval,
            }];
            let (edges, valid) =
                collect_contour_edge_sources_from_topology(&[1, 2, 3], &metadata);
            assert!(!valid, "interval must be rejected: {interval:?}");
            assert!(edges.iter().all(Vec::is_empty));
        }
    }

 fn assert_tessellated_edge_metadata_matches_triangles(
  group: &crate::store::geometry::FacetGroup,
 ) {
  let (tri, _, _, provenance) =
   group.tessellate_with_polygon_ranges_and_edge_provenance(0.0, 1.0);
  assert!(!tri.indices.is_empty());
  assert!(!provenance.is_empty());
  for source in &provenance {
   assert!(source.source_interval[0].is_finite() && (0.0..=1.0).contains(&source.source_interval[0]));
   assert!(source.source_interval[1].is_finite() && (0.0..=1.0).contains(&source.source_interval[1]));
   assert_ne!(source.source_interval[0], source.source_interval[1]);
   assert!(tri.indices.chunks_exact(3).any(|face| (0..3).any(|i|
    (face[i] == source.mesh_vertex_from && face[(i+1)%3] == source.mesh_vertex_to)
    || (face[i] == source.mesh_vertex_to && face[(i+1)%3] == source.mesh_vertex_from))));
  }
  let (edges, valid) = collect_contour_edge_sources_from_topology(&tri.indices, &provenance);
  assert!(valid);
  assert!(edges.iter().any(|edge| !edge.is_empty()));
 }

 #[test]
 fn tessellator_emits_topology_provenance_for_fast_and_cdt_paths() {
  let triangle = crate::store::geometry::FacetGroup { polygons: vec![Polygon {
   contours: vec![contour(&[(0.0,0.0),(3.0,0.0),(0.0,2.0)])]
  }]};
  assert_tessellated_edge_metadata_matches_triangles(&triangle);
  let quad = crate::store::geometry::FacetGroup { polygons: vec![Polygon {
   contours: vec![contour(&[(0.0,0.0),(3.0,0.0),(3.0,2.0),(0.0,2.0)])]
  }]};
  assert_tessellated_edge_metadata_matches_triangles(&quad);
  let concave = crate::store::geometry::FacetGroup { polygons: vec![Polygon {
   contours: vec![contour(&[(0.0,0.0),(4.0,0.0),(4.0,1.0),(1.0,1.0),(1.0,4.0),(0.0,4.0)])]
  }]};
  assert_tessellated_edge_metadata_matches_triangles(&concave);
 }

 #[test]
 fn tessellator_keeps_hole_boundary_edge_sources() {
  let group = crate::store::geometry::FacetGroup { polygons: vec![Polygon { contours: vec![
   contour(&[(0.0,0.0),(10.0,0.0),(10.0,10.0),(0.0,10.0)]),
   contour(&[(2.0,2.0),(2.0,4.0),(4.0,4.0),(4.0,2.0)]),
  ]}]};
  let (tri, _, _, provenance) = group.tessellate_with_polygon_ranges_and_edge_provenance(0.0, 1.0);
  assert!(!tri.indices.is_empty());
  assert!(provenance.iter().any(|edge| edge.source_contour_index == 0));
  assert!(provenance.iter().any(|edge| edge.source_contour_index == 1));
  let (edges, valid) = collect_contour_edge_sources_from_topology(&tri.indices, &provenance);
  assert!(valid);
  assert!(edges.iter().flatten().any(|edge| edge.source_contour_index == 1));
 }
 use glam::Vec3; use crate::store::geometry::{Contour,Polygon};
 fn contour(points:&[(f32,f32)])->Contour { Contour{vertices:points.iter().map(|&(x,y)|Vec3::new(x,y,0.0)).collect(),normals:Vec::new()} }
 #[test] fn exact_segment_mapping_accepts_split_subedges_and_rejects_nearby_edges(){let a=Vec3::ZERO;let b=Vec3::new(4.0,0.0,0.0);assert_eq!(exact_segment_parameter(a,b,Vec3::new(1.0,0.0,0.0)),Some(0.25));assert_eq!(exact_segment_parameter(a,b,Vec3::new(1.0,0.001,0.0)),None);assert_eq!(exact_segment_parameter(a,b,Vec3::new(5.0,0.0,0.0)),None);}
 #[test] fn invalid_contours_are_excluded_without_renumbering(){let group=crate::store::geometry::FacetGroup{polygons:vec![Polygon{contours:vec![contour(&[(0.0,0.0),(1.0,0.0)]),contour(&[(0.0,0.0),(2.0,0.0),(0.0,2.0)]),Contour{vertices:vec![Vec3::new(f32::NAN,0.0,0.0),Vec3::ZERO,Vec3::X],normals:Vec::new()}]}]};let (_,_,ranges)=group.tessellate_with_polygon_ranges(0.0,1.0);assert_eq!(ranges[0].valid_contour_indices,vec![1]);}
 #[test] fn triangle_quad_hole_and_internal_edges_have_expected_sources(){let triangle=crate::store::geometry::FacetGroup{polygons:vec![Polygon{contours:vec![contour(&[(0.0,0.0),(2.0,0.0),(0.0,2.0)])]}]};let (tri,_,ranges)=triangle.tessellate_with_polygon_ranges(0.0,1.0);let ts=vec![Some(SnapshotMeshTriangleSource{source_polygon_index:0,source_contour_count:1});tri.indices.len()/3];let (edges,ok)=collect_contour_edge_sources(&tri.vertices,&tri.indices,&ts,&ranges,&triangle);assert!(ok);assert_eq!(edges.iter().filter(|e|!e.is_empty()).count(),3);
 let quad=crate::store::geometry::FacetGroup{polygons:vec![Polygon{contours:vec![contour(&[(0.0,0.0),(2.0,0.0),(2.0,2.0),(0.0,2.0)])]}]};let (tri,_,ranges)=quad.tessellate_with_polygon_ranges(0.0,1.0);let ts=vec![Some(SnapshotMeshTriangleSource{source_polygon_index:0,source_contour_count:1});tri.indices.len()/3];let (edges,ok)=collect_contour_edge_sources(&tri.vertices,&tri.indices,&ts,&ranges,&quad);assert!(ok);assert_eq!(edges.iter().filter(|e|!e.is_empty()).count(),4);assert_eq!(edges.iter().filter(|e|e.is_empty()).count(),2);
 let hole=crate::store::geometry::FacetGroup{polygons:vec![Polygon{contours:vec![contour(&[(0.0,0.0),(10.0,0.0),(10.0,10.0),(0.0,10.0)]),contour(&[(2.0,2.0),(2.0,4.0),(4.0,4.0),(4.0,2.0)])]}]};let (tri,_,ranges)=hole.tessellate_with_polygon_ranges(0.0,1.0);let ts=vec![Some(SnapshotMeshTriangleSource{source_polygon_index:0,source_contour_count:2});tri.indices.len()/3];let (edges,ok)=collect_contour_edge_sources(&tri.vertices,&tri.indices,&ts,&ranges,&hole);assert!(ok);assert!(edges.iter().flatten().any(|e|e.source_contour_index==1));assert!(edges.iter().any(Vec::is_empty));}
 #[test] fn split_source_edge_retains_parameter_interval_and_direction(){let group=crate::store::geometry::FacetGroup{polygons:vec![Polygon{contours:vec![contour(&[(0.0,0.0),(4.0,0.0),(4.0,2.0),(0.0,2.0)])]}]};let ranges=vec![FacetGroupPolygonRange{polygon_index:0,first_triangle:0,triangle_count:1,first_vertex:0,vertex_count:3,contour_count:1,valid_contour_indices:vec![0]}];let positions=vec![1.0,0.0,0.0,3.0,0.0,0.0,2.0,1.0,0.0];let (edges,ok)=collect_contour_edge_sources(&positions,&[0,1,2],&[Some(SnapshotMeshTriangleSource{source_polygon_index:0,source_contour_count:1})],&ranges,&group);assert!(ok);let source=edges[0].iter().find(|e|e.source_edge_index==0).unwrap();assert_eq!(source.source_interval,[0.25,0.75]);assert_eq!(source.direction,SnapshotMeshContourEdgeDirection::Same);}
 #[test] fn reversed_mesh_edge_reports_reversed_direction(){let group=crate::store::geometry::FacetGroup{polygons:vec![Polygon{contours:vec![contour(&[(0.0,0.0),(4.0,0.0),(4.0,2.0),(0.0,2.0)])]}]};let ranges=vec![FacetGroupPolygonRange{polygon_index:0,first_triangle:0,triangle_count:1,first_vertex:0,vertex_count:3,contour_count:1,valid_contour_indices:vec![0]}];let positions=vec![3.0,0.0,0.0,1.0,0.0,0.0,2.0,1.0,0.0];let (edges,ok)=collect_contour_edge_sources(&positions,&[0,1,2],&[Some(SnapshotMeshTriangleSource{source_polygon_index:0,source_contour_count:1})],&ranges,&group);assert!(ok);let source=edges[0].iter().find(|e|e.source_edge_index==0).unwrap();assert_eq!(source.source_interval,[0.75,0.25]);assert_eq!(source.direction,SnapshotMeshContourEdgeDirection::Reversed);}

 #[test] fn oblique_source_edges_map_exact_subsegments_without_tolerance(){
  let a=Vec3::new(-2.0,1.0,3.0); let b=Vec3::new(6.0,5.0,3.0);
  assert_eq!(exact_segment_parameter(a,b,Vec3::new(0.0,2.0,3.0)),Some(0.25));
  assert_eq!(exact_segment_parameter(a,b,Vec3::new(4.0,4.0,3.0)),Some(0.75));
  assert_eq!(exact_segment_parameter(a,b,Vec3::new(4.0,4.0001,3.0)),None);
  assert_eq!(exact_segment_parameter(a,a,a),None);
 }
 #[test] fn coincident_source_edges_preserve_each_source_identity(){
  let group=crate::store::geometry::FacetGroup{polygons:vec![Polygon{contours:vec![
   contour(&[(0.0,0.0),(4.0,0.0),(4.0,2.0),(0.0,2.0)]),
   contour(&[(0.0,0.0),(4.0,0.0),(4.0,-2.0),(0.0,-2.0)])
  ]}]};
  let ranges=vec![FacetGroupPolygonRange{polygon_index:0,first_triangle:0,triangle_count:1,first_vertex:0,vertex_count:3,contour_count:2,valid_contour_indices:vec![0,1]}];
  let positions=vec![1.0,0.0,0.0,3.0,0.0,0.0,2.0,1.0,0.0];
  let (edges,ok)=collect_contour_edge_sources(&positions,&[0,1,2],
   &[Some(SnapshotMeshTriangleSource{source_polygon_index:0,source_contour_count:2})],&ranges,&group);
  assert!(ok);
  let sources=&edges[0];
  assert!(sources.iter().any(|e|e.source_contour_index==0 && e.source_edge_index==0));
  assert!(sources.iter().any(|e|e.source_contour_index==1 && e.source_edge_index==0));
 }
 #[test] fn coincident_contour_vertices_keep_all_valid_sources(){let group=crate::store::geometry::FacetGroup{polygons:vec![Polygon{contours:vec![contour(&[(0.0,0.0),(2.0,0.0),(0.0,2.0)]),contour(&[(0.0,0.0),(1.0,0.0),(0.0,1.0)]),contour(&[(0.0,0.0),(1.0,0.0)])]}]};let ranges=vec![FacetGroupPolygonRange{polygon_index:0,first_triangle:0,triangle_count:1,first_vertex:0,vertex_count:1,contour_count:3,valid_contour_indices:vec![0,1]}];let (details,ok)=collect_contour_vertex_sources(&[0.0,0.0,0.0],1,&ranges,&group);assert!(ok);assert_eq!(details[0].len(),2);assert!(details[0].iter().any(|v|v.source_contour_index==0));assert!(details[0].iter().any(|v|v.source_contour_index==1));}
}
