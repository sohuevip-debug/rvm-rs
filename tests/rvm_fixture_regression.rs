use rvm_rs::{parse_rvm, Store};

fn parse_fixture(name: &str) {
    let path = format!("tests/test-data/{name}");
    let data = std::fs::read(&path).unwrap_or_else(|error| panic!("failed to read {path}: {error}"));
    let mut store = Store::new();
    parse_rvm(&data, &mut store)
        .unwrap_or_else(|error| panic!("failed to parse {path}: {error}"));

    assert!(store.node_count() >= 2, "{path} should contain file and model nodes");
    assert!(store.geometry_count() > 0, "{path} should contain geometry");
}

#[test]
fn parses_small_rvm_fixture() {
    parse_fixture("test.rvm");
}

#[test]
fn parses_wall_rvm_fixture() {
    parse_fixture("wall.rvm");
}

#[test]
fn parses_large_shilou_rvm_fixture() {
    parse_fixture("shilou.rvm");
}


#[test]
fn preserves_v4_translations_model_primitives_obstruction_opacity_and_late_colors() {
    struct Writer {
        bytes: Vec<u8>,
        pending_offset: Option<usize>,
    }
    impl Writer {
        fn new() -> Self { Self { bytes: Vec::new(), pending_offset: None } }
        fn u32(&mut self, value: u32) { self.bytes.extend_from_slice(&value.to_be_bytes()); }
        fn f32(&mut self, value: f32) { self.u32(value.to_bits()); }
        fn string(&mut self, value: &str) {
            let padded = (value.len() + 3) / 4 * 4;
            self.u32((padded / 4) as u32);
            self.bytes.extend_from_slice(value.as_bytes());
            self.bytes.resize(self.bytes.len() + padded - value.len(), 0);
        }
        fn chunk(&mut self, name: &str) {
            if let Some(offset_pos) = self.pending_offset.take() {
                let next = self.bytes.len() as u32;
                self.bytes[offset_pos..offset_pos + 4].copy_from_slice(&next.to_be_bytes());
            }
            for byte in name.as_bytes().iter().copied().chain(std::iter::repeat(0).take(4 - name.len())) {
                self.bytes.extend_from_slice(&[0, 0, 0, byte]);
            }
            self.pending_offset = Some(self.bytes.len());
            self.u32(0);
            self.u32(0);
        }
        fn word_swapped_double(&mut self, value: f64) {
            let bits = value.to_bits();
            self.u32(bits as u32);
            self.u32((bits >> 32) as u32);
        }
        fn identity_matrix_and_bbox(&mut self, extent: f32) {
            for value in [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0] {
                self.f32(value);
            }
            for value in [-extent, -extent, -extent, extent, extent, extent] {
                self.f32(value);
            }
        }
        fn finish(mut self) -> Vec<u8> {
            if let Some(offset_pos) = self.pending_offset.take() {
                let next = self.bytes.len() as u32;
                self.bytes[offset_pos..offset_pos + 4].copy_from_slice(&next.to_be_bytes());
            }
            self.bytes
        }
    }

    let mut writer = Writer::new();
    writer.chunk("HEAD");
    writer.u32(1);
    for _ in 0..4 { writer.string(""); }
    writer.chunk("MODL");
    writer.u32(1);
    writer.string("P");
    writer.string("M");

    writer.chunk("CNTB");
    let cntb_reserved_pos = writer.bytes.len() - 4;
    writer.bytes[cntb_reserved_pos..cntb_reserved_pos + 4].copy_from_slice(&0x01020304u32.to_be_bytes());
    writer.u32(4);
    writer.string("V4-GROUP");
    for value in [1000.0, 2000.0, 3000.0] { writer.f32(value); }
    writer.u32(5); // Material ID
    writer.u32(0x12345678); // Four opaque v4 flag bytes
    for value in [1000.0, 2000.0, 3000.0] { writer.word_swapped_double(value); }

    writer.chunk("PRIM");
    writer.u32(2);
    writer.u32(9); // Sphere
    writer.identity_matrix_and_bbox(2.0);
    writer.f32(2.0); // Radius
    for value in [4000.0, 5000.0, 6000.0] { writer.word_swapped_double(value); }

    writer.chunk("OBST");
    writer.u32(2);
    writer.u32(2); // Box
    writer.u32(0x12345678); // Raw opacity immediately after kind
    writer.identity_matrix_and_bbox(1.0);
    for value in [2.0, 2.0, 2.0] { writer.f32(value); }

    // Unknown extension chunks must retain their complete raw bytes and parent context.
    let unknown_offset = writer.bytes.len();
    writer.chunk("XTRA");
    let reserved_pos = writer.bytes.len() - 4;
    writer.bytes[reserved_pos..reserved_pos + 4].copy_from_slice(&0xA1B2C3D4u32.to_be_bytes());
    writer.u32(0x11223344);
    writer.u32(0x55667788);
    let unknown_end = writer.bytes.len();

    writer.chunk("CNTE");
    writer.u32(1);

    // A model-level primitive must remain reachable from the Model node.
    writer.chunk("PRIM");
    writer.u32(2);
    writer.u32(2); // Box
    writer.identity_matrix_and_bbox(3.0);
    for value in [6.0, 6.0, 6.0] { writer.f32(value); }

    // Color arrives after all geometry and must still update the earlier group primitive.
    writer.chunk("COLR");
    writer.u32(7); // ColorKind
    writer.u32(5); // ColorIndex
    writer.u32(0x112233ff);

    writer.chunk("END:");
    writer.u32(9); // End marker version word
    let bytes = writer.finish();

    let mut store = Store::new();
    parse_rvm(&bytes, &mut store).expect("synthetic v4 RVM should parse");

    let file = store.roots()[0];
    let model = store.get_node(file).unwrap().first_child.unwrap();
    let group = store.get_node(model).unwrap().first_child.unwrap();
    assert_eq!(store.node_version(file), Some(1));
    assert_eq!(store.node_version(model), Some(1));
    assert_eq!(store.node_version(group), Some(4));
    let group_metadata = store.group_chunk_metadata(group).expect("CNTB/CNTE metadata retained");
    assert_eq!(group_metadata.cntb_flags, Some([0x12, 0x34, 0x56, 0x78]));
    assert_eq!(group_metadata.end_version, Some(1));
    assert_eq!(store.end_chunk_version(), Some(9));
    let cntb_header = store.chunk_headers().iter().find(|header| header.kind == "CNTB").unwrap();
    assert_eq!(cntb_header.reserved, 0x01020304);
    assert_eq!(store.chunk_headers().first().unwrap().kind, "HEAD");
    assert_eq!(store.chunk_headers().last().unwrap().kind, "END:");
    assert!(store.chunk_headers().iter().any(|header| header.kind == "CNTE"));

    let sphere = store.get_geometry(rvm_rs::store::geometry::GeometryId(0)).unwrap();
    assert_eq!(store.geometry_version(rvm_rs::store::geometry::GeometryId(0)), Some(2));
    assert_eq!(sphere.transform.translation.to_array(), [4.0, 5.0, 6.0]);
    assert_eq!(sphere.color_rgb, 0x112233);

    let obstruction_id = rvm_rs::store::geometry::GeometryId(1);
    assert_eq!(store.geometry_opacity(obstruction_id), Some(0x12345678));
    assert_eq!(store.get_geometry(obstruction_id).unwrap().geo_type, rvm_rs::store::geometry::GeometryType::Obstruction);

    let unknown = &store.unknown_chunks()[0];
    assert_eq!(unknown.kind, "XTRA");
    assert_eq!(unknown.offset, unknown_offset);
    assert_eq!(unknown.reserved, 0xA1B2C3D4);
    assert_eq!(unknown.parent, Some(group));
    assert_eq!(unknown.raw_bytes, bytes[unknown_offset..unknown_end]);

    let model_geometry = store.get_node(model).unwrap().first_geometry.expect("model-level PRIM must be linked");
    assert_eq!(model_geometry, rvm_rs::store::geometry::GeometryId(2));
    assert_eq!(store.color_records()[0].color_kind, 7);
    assert_eq!(store.color_records()[0].alpha, 0xff);
}

#[test]
fn preserves_trailing_extension_bytes_and_rejects_truncated_terminators() {
    struct Writer { bytes: Vec<u8>, offset: Option<usize> }
    impl Writer {
        fn new() -> Self { Self { bytes: Vec::new(), offset: None } }
        fn u32(&mut self, v: u32) { self.bytes.extend_from_slice(&v.to_be_bytes()); }
        fn string(&mut self, s: &str) {
            let n = (s.len() + 3) / 4 * 4;
            self.u32((n / 4) as u32);
            self.bytes.extend_from_slice(s.as_bytes());
            self.bytes.resize(self.bytes.len() + n - s.len(), 0);
        }
        fn chunk(&mut self, name: &str) {
            if let Some(p) = self.offset.take() {
                let end = self.bytes.len() as u32;
                self.bytes[p..p + 4].copy_from_slice(&end.to_be_bytes());
            }
            for b in name.as_bytes().iter().copied().chain(std::iter::repeat(0).take(4-name.len())) {
                self.bytes.extend_from_slice(&[0,0,0,b]);
            }
            self.offset = Some(self.bytes.len());
            self.u32(0); self.u32(0);
        }
        fn finish(mut self) -> Vec<u8> {
            if let Some(p) = self.offset.take() {
                let end = self.bytes.len() as u32;
                self.bytes[p..p + 4].copy_from_slice(&end.to_be_bytes());
            }
            self.bytes
        }
    }

    let mut w = Writer::new();
    w.chunk("HEAD"); w.u32(1);
    for _ in 0..4 { w.string(""); }
    w.bytes.extend_from_slice(&[0xA1, 0xB2]);
    w.chunk("MODL"); w.u32(1); w.string("P"); w.string("M");
    w.bytes.extend_from_slice(&[0xC1, 0xC2, 0xC3]);
    w.chunk("CNTB"); w.u32(1); w.string("G");
    for _ in 0..3 { w.u32(0); }
    w.u32(0);
    w.bytes.extend_from_slice(&[0xD1]);
    w.chunk("CNTE"); w.u32(1); w.bytes.extend_from_slice(&[0xE1, 0xE2]);
    w.chunk("END:"); w.u32(7); w.bytes.extend_from_slice(&[0xF1]);
    let bytes = w.finish();

    let mut store = Store::new();
    parse_rvm(&bytes, &mut store).expect("RVM with recognized chunk extensions should parse");
    let trailing = store.known_chunk_trailing_data();
    for (kind, expected) in [
        ("HEAD", vec![0xA1, 0xB2]),
        ("MODL", vec![0xC1, 0xC2, 0xC3]),
        ("CNTB", vec![0xD1]),
        ("CNTE", vec![0xE1, 0xE2]),
        ("END:", vec![0xF1]),
    ] {
        let record = trailing.iter().find(|r| r.kind == kind).expect("extension bytes retained");
        assert_eq!(record.bytes, expected, "wrong trailing bytes for {kind}");
    }

    // A CNTE without its required 32-bit version is malformed, not a silently
    // accepted empty terminator.
    let mut truncated = bytes;
    let cnte_tag = [0, 0, 0, b'C', 0, 0, 0, b'N', 0, 0, 0, b'T', 0, 0, 0, b'E'];
    let cnte_offset = truncated.windows(16).position(|w| w == cnte_tag).expect("CNTE header");
    let empty_end = (cnte_offset + 24) as u32;
    truncated[cnte_offset + 16..cnte_offset + 20].copy_from_slice(&empty_end.to_be_bytes());
    let mut malformed_store = Store::new();
    assert!(parse_rvm(&truncated, &mut malformed_store).is_err(),
        "CNTE without its required version word must fail");
}


#[test]
fn truncated_known_primitive_reports_eof_instead_of_unknown_kind() {
    struct Writer { bytes: Vec<u8>, pending: Option<usize> }
    impl Writer {
        fn new() -> Self { Self { bytes: Vec::new(), pending: None } }
        fn u32(&mut self, v: u32) { self.bytes.extend_from_slice(&v.to_be_bytes()); }
        fn f32(&mut self, v: f32) { self.u32(v.to_bits()); }
        fn string(&mut self, s: &str) {
            let n = (s.len() + 3) / 4 * 4;
            self.u32((n / 4) as u32);
            self.bytes.extend_from_slice(s.as_bytes());
            self.bytes.resize(self.bytes.len() + n - s.len(), 0);
        }
        fn chunk(&mut self, tag: &str) {
            if let Some(p) = self.pending.take() {
                let end = (self.bytes.len() as u32).to_be_bytes();
                self.bytes[p..p+4].copy_from_slice(&end);
            }
            for b in tag.bytes().chain(std::iter::repeat(0).take(4-tag.len())) {
                self.bytes.extend_from_slice(&[0,0,0,b]);
            }
            self.pending = Some(self.bytes.len());
            self.u32(0); self.u32(0);
        }
        fn finish(mut self) -> Vec<u8> {
            if let Some(p) = self.pending.take() {
                let end = (self.bytes.len() as u32).to_be_bytes();
                self.bytes[p..p+4].copy_from_slice(&end);
            }
            self.bytes
        }
    }

    let mut w = Writer::new();
    w.chunk("HEAD"); w.u32(1);
    for _ in 0..4 { w.string(""); }
    w.chunk("MODL"); w.u32(1); w.string("P"); w.string("M");
    w.chunk("CNTB"); w.u32(1); w.string("G");
    for _ in 0..4 { w.f32(0.0); }
    w.u32(0);
    w.chunk("PRIM");
    w.u32(1); // primitive version
    w.u32(9); // Sphere: valid kind, but radius is deliberately omitted
    for value in [1.0,0.0,0.0,0.0,1.0,0.0,0.0,0.0,1.0,0.0,0.0,0.0] {
        w.f32(value);
    }
    for _ in 0..6 { w.f32(0.0); }
    let bytes = w.finish();

    let mut store = Store::new();
    let error = parse_rvm(&bytes, &mut store).expect_err("truncated sphere payload must fail");
    assert!(matches!(error, rvm_rs::parser::ParseError::UnexpectedEof { .. }),
        "expected UnexpectedEof for a truncated Sphere, got {error:?}");
}
