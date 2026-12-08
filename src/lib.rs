#[cfg(feature = "cad-ir-adapter")]
pub mod ir_adapter;

pub mod export;
pub mod math;
pub mod parser;
pub mod store;
pub mod transform;
pub mod visitor;

pub use export::{
    ExportError, GltfExportOptions, GltfExporter, JsonExporter, ObjExportOptions, ObjExporter,
    SceneSnapshot, SceneSnapshotExporter, SnapshotMesh, SnapshotMeshDiagnostic, SnapshotMeshReport,
};
pub use parser::{parse_att, parse_att_with_report, parse_rvm, parse_rvm_text, AttDiagnostic, AttDiagnosticKind, AttParseReport, ParseError};
pub use store::Store;
pub use visitor::{traverse, Visitor};

/// Detect the RVM dialect and parse it: text ("UKP3d" / PDMS Mk12) vs
/// classic binary chunk format. Handles a leading UTF-8 BOM, which some
/// PDMS exporters prepend to otherwise valid text files.
pub fn parse_rvm_auto(input: &[u8], store: &mut Store) -> Result<(), ParseError> {
    let input = input.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(input);
    if input.starts_with(b"HEAD") {
        parse_rvm_text(input, store)
    } else {
        parse_rvm(input, store)
    }
}
