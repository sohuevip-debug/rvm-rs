# Optional cad-IR adapter

The RVM parser provides an optional direct integration with the format-neutral
`mycad-ir` crate. It is a **Parser-to-IR adapter**, not a MYcad frontend
consumer bridge.

## Enable

```toml
[dependencies]
rvm-rs = { git = "https://github.com/sohuevip-debug/rvm-rs", features = ["cad-ir-adapter"] }
```

## API

```rust
use rvm_rs::ir_adapter;

let report = ir_adapter::import_bytes(
    &bytes,
    "assembly.rvm",
    Some("assembly.rvm".into()),
    0.01, // tessellation chord tolerance, in parser-local units
    1.0,  // adaptive tessellation scale
)?;

let document = report.document;
```

For callers that already parsed the file into a Store, use
`ir_adapter::import_store(&store, file_name, source_path, tolerance, scale)`.

## Mapping rules

- Uses `SceneSnapshotExporter` and `SceneSnapshot::build_meshes`; it does not
  duplicate Store linked-list traversal or tessellation.
- Retains File and Model wrapper nodes as assembly occurrences, and Group nodes
  as group occurrences. Parent indices refer to the snapshot's preorder.
- Group translation remains on its occurrence. Geometry-local affine transforms
  are applied by the existing IR `RvmAdapter` exactly once.
- Parser coordinates and tessellated local geometry are already in metres;
  document units are `UnitSystem::Meter`. No second millimetre conversion is
  applied.
- Geometry meshes, native LINE radius/height, PRIM/OBST/INSU role, material
  indices, RGB values, display transparency, raw opacity, and group transparency
  are mapped separately.
- Source polygon, contour-vertex, and contour-edge tessellation provenance is
  retained as derived native attributes. It is not advertised as stable source
  face identity.
- Chunk headers, unknown chunk bytes, recognized-chunk trailing bytes, file and
  model metadata, ATT header/group attributes, bounds, native versions and
  parser recovery diagnostics are retained.
- For a geometry that produces no mesh, the adapter retains decoded
  `GeometryKind` metadata and a diagnostic status. The current snapshot API
  does not expose that geometry's original source byte slice; this is not raw
  per-geometry payload preservation.
- Snapshot and arena indices are adapter-local keys only. They are not emitted
  as stable source object, prototype, or mesh IDs.
- The parser currently does not expose a reusable prototype graph, alternate
  source LODs, or typed per-instance visibility. The adapter does not infer them.

The integration is optional, so the default parser dependency graph remains
unchanged. The optional feature depends one-way on `mycad-ir`; the IR crate
does not depend on `rvm-rs`, OCCT, or MYcad.
