//! Loss-preserving parser-side snapshot of the RVM Store.
//! Arena indices are exposed only as transient handles, never as source identity.
//! Traversal is iterative and guards every linked list against cycles and bad indices.
use std::collections::HashSet;
use crate::math::BBox3;
use crate::store::{GeometryKind, GeometryType, GroupChunkMetadata, NodeId, NodeKind, Store};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SnapshotNodeId(pub u32);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SnapshotGeometryId(pub u32);

/// Snapshot-scoped identity shared by every representation derived from one native geometry.
/// This is deliberately not a file-stable identifier or a Store arena index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SnapshotGeometrySourceRef {
    pub geometry: SnapshotGeometryId,
}

/// Representation family available from the preserved native RVM record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotGeometryRepresentationKind {
    AnalyticPrimitive,
    FacetGroup,
    Line,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotNodeKind { File, Model, Group }
#[derive(Debug, Clone)]
pub struct FileMetadata { pub info:String, pub note:String, pub date:String, pub user:String, pub encoding:String, pub path:String }
#[derive(Debug, Clone)]
pub struct ModelMetadata { pub project:String, pub name:String, pub first_color:Option<u32> }
#[derive(Debug, Clone, Copy)]
pub struct SnapshotBounds { pub min:[f32;3], pub max:[f32;3], pub valid:bool }
impl From<BBox3> for SnapshotBounds {
    fn from(b:BBox3)->Self { Self { min:b.min.to_array(), max:b.max.to_array(), valid:b.is_valid() } }
}
#[derive(Debug, Clone)]
pub struct GroupMetadata {
    pub name:String, pub translation_m:[f32;3], pub material:u32,
    pub transparency_percent:u32, pub native_id:i32, pub bbox_world:SnapshotBounds,
    pub attributes:Vec<(String,String)>, pub chunk_metadata:Option<GroupChunkMetadata>,
}
#[derive(Debug, Clone)]
pub struct SnapshotNode {
    pub id:SnapshotNodeId,
    /// Store arena index; transient and not a persistent source identity.
    pub transient_store_index:u32,
    pub kind:SnapshotNodeKind, pub parent:Option<SnapshotNodeId>,
    pub children:Vec<SnapshotNodeId>, pub geometries:Vec<SnapshotGeometryId>,
    pub file:Option<FileMetadata>, pub model:Option<ModelMetadata>,
    pub group:Option<GroupMetadata>, pub native_version:Option<u32>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotGeometryRole { Primitive, Obstruction, Insulation }
impl From<GeometryType> for SnapshotGeometryRole {
    fn from(v:GeometryType)->Self { match v { GeometryType::Primitive=>Self::Primitive, GeometryType::Obstruction=>Self::Obstruction, GeometryType::Insulation=>Self::Insulation } }
}
#[derive(Debug, Clone)]
pub struct SnapshotGeometry {
    pub id:SnapshotGeometryId,
    /// Store arena index; transient and not a persistent source identity.
    pub transient_store_index:u32,
    pub owner:SnapshotNodeId, pub native_kind:GeometryKind, pub role:SnapshotGeometryRole,
    /// glam column-major affine matrix; source units/transforms are not recomposed.
    pub local_transform:[f32;12], pub bbox_local:SnapshotBounds, pub bbox_world:SnapshotBounds,
    pub color:u32, pub color_rgb:u32, pub color_name:Option<String>,
    pub transparency_percent:u32, pub sample_start_angle:f32,
    pub material_index:Option<u32>, pub raw_opacity:Option<u32>, pub native_version:Option<u32>,
}

impl SnapshotGeometry {
    /// Identity to attach to mesh, B-Rep, or other derived representations.
    pub fn source_ref(&self) -> SnapshotGeometrySourceRef {
        SnapshotGeometrySourceRef { geometry: self.id }
    }

    pub fn representation_kind(&self) -> SnapshotGeometryRepresentationKind {
        match &self.native_kind {
            GeometryKind::FacetGroup(_) => SnapshotGeometryRepresentationKind::FacetGroup,
            GeometryKind::Line(_) => SnapshotGeometryRepresentationKind::Line,
            _ => SnapshotGeometryRepresentationKind::AnalyticPrimitive,
        }
    }
}
#[derive(Debug, Clone)]
pub struct SnapshotColorRecord { pub color_kind:u32, pub color_index:u32, pub rgb:u32, pub alpha:u8 }
#[derive(Debug, Clone)]
pub struct SnapshotChunkHeader { pub kind:String, pub offset:usize, pub reserved:u32, pub parent_store_index:Option<u32>, pub payload_len:usize }
#[derive(Debug, Clone)]
pub struct SnapshotUnknownChunk { pub kind:String, pub offset:usize, pub reserved:u32, pub parent_store_index:Option<u32>, pub raw_bytes:Vec<u8> }
#[derive(Debug, Clone)]
pub struct SnapshotTrailingData { pub kind:String, pub offset:usize, pub bytes:Vec<u8> }
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnapshotDiagnostic {
    InvalidRoot(u32), InvalidChild{parent:u32,child:u32}, ChildCycle{parent:u32,child:u32},
    NodeReachedMoreThanOnce(u32), InvalidGeometry{owner:u32,geometry:u32},
    GeometryCycle{owner:u32,geometry:u32}, GeometryOwnedMoreThanOnce(u32),
}
#[derive(Debug, Clone)]
pub struct SceneSnapshot {
    pub roots:Vec<SnapshotNodeId>, pub nodes:Vec<SnapshotNode>, pub geometries:Vec<SnapshotGeometry>,
    pub colors:Vec<SnapshotColorRecord>, pub att_header_attributes:Vec<(String,String)>,
    pub chunk_headers:Vec<SnapshotChunkHeader>, pub unknown_chunks:Vec<SnapshotUnknownChunk>,
    pub known_chunk_trailing_data:Vec<SnapshotTrailingData>, pub end_chunk_version:Option<u32>,
    pub diagnostics:Vec<SnapshotDiagnostic>,
}
impl SceneSnapshot {
    pub fn node(&self,id:SnapshotNodeId)->Option<&SnapshotNode>{self.nodes.get(id.0 as usize)}
    pub fn geometry(&self,id:SnapshotGeometryId)->Option<&SnapshotGeometry>{self.geometries.get(id.0 as usize)}
    pub fn is_structurally_clean(&self)->bool{self.diagnostics.is_empty()}
}
#[derive(Debug, Default, Clone, Copy)]
pub struct SceneSnapshotExporter;
impl SceneSnapshotExporter {
    pub fn export(store:&Store)->SceneSnapshot {
        let mut out=SceneSnapshot {
            roots:Vec::new(), nodes:Vec::new(), geometries:Vec::new(),
            colors:store.color_records().iter().map(|c|SnapshotColorRecord{color_kind:c.color_kind,color_index:c.color_index,rgb:c.rgb,alpha:c.alpha}).collect(),
            att_header_attributes:store.att_header_attributes().iter().map(|(k,v)|(store.get_string(*k).to_owned(),store.get_string(*v).to_owned())).collect(),
            chunk_headers:store.chunk_headers().iter().map(|h|SnapshotChunkHeader{kind:h.kind.clone(),offset:h.offset,reserved:h.reserved,parent_store_index:h.parent.map(|n|n.0),payload_len:h.payload_len}).collect(),
            unknown_chunks:store.unknown_chunks().iter().map(|c|SnapshotUnknownChunk{kind:c.kind.clone(),offset:c.offset,reserved:c.reserved,parent_store_index:c.parent.map(|n|n.0),raw_bytes:c.raw_bytes.clone()}).collect(),
            known_chunk_trailing_data:store.known_chunk_trailing_data().iter().map(|d|SnapshotTrailingData{kind:d.kind.clone(),offset:d.offset,bytes:d.bytes.clone()}).collect(),
            end_chunk_version:store.end_chunk_version(), diagnostics:Vec::new(),
        };
        let mut visited=HashSet::<u32>::new();
        let mut geometry_owners=HashSet::<u32>::new();
        let mut stack:Vec<(NodeId,Option<SnapshotNodeId>)>=store.roots().iter().rev().map(|id|(*id,None)).collect();
        while let Some((native_id,parent))=stack.pop() {
            let Some(native)=store.get_node(native_id) else { out.diagnostics.push(SnapshotDiagnostic::InvalidRoot(native_id.0)); continue; };
            if !visited.insert(native_id.0) { out.diagnostics.push(SnapshotDiagnostic::NodeReachedMoreThanOnce(native_id.0)); continue; }
            let sid=SnapshotNodeId(out.nodes.len() as u32);
            let (kind,file,model,group)=match &native.kind {
                NodeKind::File(v)=>(SnapshotNodeKind::File,Some(FileMetadata{
                    info:store.get_string(v.info).into(),note:store.get_string(v.note).into(),date:store.get_string(v.date).into(),
                    user:store.get_string(v.user).into(),encoding:store.get_string(v.encoding).into(),path:store.get_string(v.path).into()
                }),None,None),
                NodeKind::Model(v)=>(SnapshotNodeKind::Model,None,Some(ModelMetadata{
                    project:store.get_string(v.project).into(),name:store.get_string(v.name).into(),first_color:v.first_color
                }),None),
                NodeKind::Group(v)=>(SnapshotNodeKind::Group,None,None,Some(GroupMetadata{
                    name:store.get_string(v.name).into(),translation_m:v.translation.to_array(),material:v.material,
                    transparency_percent:v.transparency,native_id:v.id,bbox_world:v.bbox_world.into(),
                    attributes:v.attributes.iter().map(|a|(store.get_string(a.key).into(),store.get_string(a.value).into())).collect(),
                    chunk_metadata:store.group_chunk_metadata(native_id)
                })),
            };
            out.nodes.push(SnapshotNode{id:sid,transient_store_index:native_id.0,kind,parent,children:Vec::new(),geometries:Vec::new(),file,model,group,native_version:store.node_version(native_id)});
            if let Some(p)=parent { out.nodes[p.0 as usize].children.push(sid); } else { out.roots.push(sid); }

            // Read sibling chain in source order; reject loops and dangling indices.
            let mut children=Vec::new(); let mut sibling_seen=HashSet::new(); let mut child=native.first_child;
            while let Some(cid)=child {
                if !sibling_seen.insert(cid.0) { out.diagnostics.push(SnapshotDiagnostic::ChildCycle{parent:native_id.0,child:cid.0}); break; }
                let Some(cnode)=store.get_node(cid) else { out.diagnostics.push(SnapshotDiagnostic::InvalidChild{parent:native_id.0,child:cid.0}); break; };
                children.push(cid); child=cnode.next;
            }
            let mut geometry_seen=HashSet::<u32>::new(); let mut gid=native.first_geometry;
            while let Some(geometry_id)=gid {
                if !geometry_seen.insert(geometry_id.0) { out.diagnostics.push(SnapshotDiagnostic::GeometryCycle{owner:native_id.0,geometry:geometry_id.0}); break; }
                let Some(g)=store.get_geometry(geometry_id) else { out.diagnostics.push(SnapshotDiagnostic::InvalidGeometry{owner:native_id.0,geometry:geometry_id.0}); break; };
                if !geometry_owners.insert(geometry_id.0) { out.diagnostics.push(SnapshotDiagnostic::GeometryOwnedMoreThanOnce(geometry_id.0)); break; }
                let export_id=SnapshotGeometryId(out.geometries.len() as u32);
                out.nodes[sid.0 as usize].geometries.push(export_id);
                out.geometries.push(SnapshotGeometry{
                    id:export_id,transient_store_index:geometry_id.0,owner:sid,native_kind:g.kind.clone(),role:g.geo_type.into(),
                    local_transform:g.transform.to_cols_array(),bbox_local:g.bbox_local.into(),bbox_world:g.bbox_world.into(),
                    color:g.color,color_rgb:g.color_rgb,color_name:g.color_name.map(|n|store.get_string(n).to_owned()),
                    transparency_percent:g.transparency,sample_start_angle:g.sample_start_angle,
                    material_index:store.geometry_material(geometry_id),raw_opacity:store.geometry_opacity(geometry_id),
                    native_version:store.geometry_version(geometry_id),
                });
                gid=g.next;
            }
            for cid in children.into_iter().rev(){stack.push((cid,Some(sid)));}
        }
        out
    }
}
