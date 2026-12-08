# cad-IR adapter ownership

RVM parsing remains in `rvm-rs`. The RVM-to-IR conversion code has moved to
`sohuevip-debug/cad-IR`, under `cad_ir::adapters::rvm`.

The parser crate no longer exposes `rvm_rs::ir_adapter`, has no
`cad-ir-adapter` feature, and does not depend on `cad-ir`.

Application-facing entry points are maintained in cad-IR:

- `import_file_document(path, tolerance, scale)` reads an RVM file, attaches
  adjacent ATT/TXT sidecars and returns `cad_ir::Document`.
- `import_bytes_document(bytes, file_name, source_path, tolerance, scale)`
  imports bytes to `cad_ir::Document`.
- `import_store_document(store, file_name, source_path, tolerance, scale)`
  converts an already parsed Store.

All source-to-IR mapping, validation, normalized records and diagnostics belong
to cad-IR. The parser repository must not add a second IR bridge.
