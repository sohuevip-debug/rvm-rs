use rvm_rs::{parse_rvm, Store};
use rvm_rs::store::geometry::GeometryId;

struct Writer {
    bytes: Vec<u8>,
    pending_offset: Option<usize>,
}

impl Writer {
    fn new() -> Self {
        Self { bytes: Vec::new(), pending_offset: None }
    }

    fn u32(&mut self, value: u32) {
        self.bytes.extend_from_slice(&value.to_be_bytes());
    }

    fn f32(&mut self, value: f32) {
        self.u32(value.to_bits());
    }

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
        self.u32(1);
    }

    fn finish(mut self) -> Vec<u8> {
        if let Some(offset_pos) = self.pending_offset.take() {
            let next = self.bytes.len() as u32;
            self.bytes[offset_pos..offset_pos + 4].copy_from_slice(&next.to_be_bytes());
        }
        self.bytes
    }
}

fn build_rvm_with_material_color(rgb: u32) -> Vec<u8> {
    let mut writer = Writer::new();

    writer.chunk("HEAD");
    writer.u32(1);
    for value in ["", "", "", ""] {
        writer.string(value);
    }

    writer.chunk("MODL");
    writer.u32(1);
    writer.string("PROJECT");
    writer.string("MODEL");

    writer.chunk("CNTB");
    writer.u32(1);
    writer.string("GROUP");
    for _ in 0..3 {
        writer.f32(0.0);
    }
    writer.u32(5); // Material index is intentionally identical in both files.

    writer.chunk("PRIM");
    writer.u32(1);
    writer.u32(2); // Box
    for value in [
        1.0, 0.0, 0.0,
        0.0, 1.0, 0.0,
        0.0, 0.0, 1.0,
        0.0, 0.0, 0.0,
    ] {
        writer.f32(value);
    }
    for value in [-1.0, -1.0, -1.0, 1.0, 1.0, 1.0] {
        writer.f32(value);
    }
    for _ in 0..3 {
        writer.f32(2.0);
    }

    writer.chunk("CNTE");
    writer.u32(1);

    // Put COLR after geometry to exercise the deferred color application path.
    writer.chunk("COLR");
    writer.u32(7);
    writer.u32(5);
    writer.u32((rgb << 8) | 0xff);

    writer.chunk("END:");
    writer.u32(1);

    writer.finish()
}

#[test]
fn colors_are_scoped_to_each_rvm_when_multiple_files_share_a_store() {
    let first_rgb = 0x12_34_56;
    let second_rgb = 0xab_cd_ef;
    let mut store = Store::new();

    parse_rvm(&build_rvm_with_material_color(first_rgb), &mut store)
        .expect("first RVM should parse");
    parse_rvm(&build_rvm_with_material_color(second_rgb), &mut store)
        .expect("second RVM should parse");

    assert_eq!(store.geometry_count(), 2);
    assert_eq!(
        store.get_geometry(GeometryId(0)).unwrap().color_rgb,
        first_rgb,
        "parsing the second file must not recolor the first file's geometry"
    );
    assert_eq!(
        store.get_geometry(GeometryId(1)).unwrap().color_rgb,
        second_rgb
    );
}
