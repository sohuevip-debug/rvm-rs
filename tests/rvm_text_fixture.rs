//! Synthetic text-variant RVM ("UKP3d") fixtures validating the line-based
//! parser contract against PlantAssistant-confirmed semantics.

use rvm_rs::parse_rvm_text;
use rvm_rs::store::geometry::GeometryKind;
use rvm_rs::store::geometry::GeometryId;
use rvm_rs::store::node::NodeId;
use rvm_rs::store::{NodeKind, Store};

/// Minimal text RVM: HEAD/MODL, one group, one cylinder primitive, one color,
/// END. Mirrors the layout observed in SITE.rvm (PlantAssistant ground truth).
fn make_text_rvm() -> Vec<u8> {
    let body = "\
HEAD\r
 1 1\r
UKP3d\r

Sun,04 Oct 2026 14:06:46 \r

MODL\r
 1 1\r
样例工程\r
/DESIGN\r
CNTB\r
 1 3\r
TUBI 1\r
18357.25 30896.18 4249.44\r
101 0 2\r
PRIM\r
 1 1\r
8\r
0 0.001 0 18.3572\r
0.001 0 0 30.8961\r
-0 0 -0.001 4.2494\r
18357.25 30896.18 4249.44\r
18357.25 30896.18 4249.44\r
150 690.8\r
CNTE\r
 1 1\r
COLR\r
 1 1\r
 101 255 190 0\r
END:\r
 1 1\r
";
    body.as_bytes().to_vec()
}

#[test]
fn text_rvm_parses_hierarchy_and_geometry() {
    let mut store = Store::new();
    parse_rvm_text(&make_text_rvm(), &mut store).expect("text RVM should parse");

    // File + Model + 1 group
    let groups: Vec<_> = (0..store.node_count())
        .filter_map(|i| store.get_node(NodeId(i as u32)))
        .filter(|node| matches!(node.kind, NodeKind::Group(_)))
        .collect();
    assert_eq!(groups.len(), 1, "one CNTB group expected");

    // One cylinder with binary-equivalent parameters
    let mut cylinders = 0usize;
    for gi in 0..store.geometry_count() {
        let id = GeometryId(gi as u32);
        if let Some(geo) = store.get_geometry(id) {
            if let GeometryKind::Cylinder(cyl) = &geo.kind {
                cylinders += 1;
                assert!((cyl.radius - 150.0).abs() < 1e-3, "radius from params");
                assert!((cyl.height - 690.8).abs() < 1e-3, "height from params");
                // Matrix translation column (metres) x1000 -> mm position
                let t = geo.transform.translation;
                assert!((t.x - 18357.2).abs() < 0.1, "world x, got {}", t.x);
                assert!((t.y - 30896.2).abs() < 0.1, "world y, got {}", t.y);
                assert!((t.z - 4249.4).abs() < 0.1, "world z, got {}", t.z);
            }
        }
    }
    assert_eq!(cylinders, 1, "one PRIM (cylinder) expected");
}

#[test]
fn text_rvm_applies_colr_colors_by_material() {
    let mut store = Store::new();
    parse_rvm_text(&make_text_rvm(), &mut store).expect("text RVM should parse");

    // Group material 101 -> COLR entry 101 = (255, 190, 0)
    for gi in 0..store.geometry_count() {
        let id = GeometryId(gi as u32);
        if let Some(geo) = store.get_geometry(id) {
            assert_eq!(geo.color_rgb, (255 << 16) | (190 << 8) | 0, "COLR 101 rgb");
        }
    }
}

#[test]
fn text_rvm_matrix_rotation_is_millimetre_scaled() {
    let mut store = Store::new();
    parse_rvm_text(&make_text_rvm(), &mut store).expect("text RVM should parse");

    // Cylinder axis is local +z (RVM convention, centred -h/2..h/2). Text
    // matrix column 2 = (0, 0, -1): local +z maps to world -z, so the top
    // face centre must land at world z = 4249.4 - 345.4.
    for gi in 0..store.geometry_count() {
        let geo = store.get_geometry(GeometryId(gi as u32)).expect("geometry");
        let top = geo
            .transform
            .transform_point3(glam::Vec3::new(0.0, 0.0, 690.8 / 2.0));
        let expected = glam::Vec3::new(18357.2, 30896.2, 4249.4 - 690.8 / 2.0);
        assert!(
            top.distance(expected) < 0.1,
            "cylinder top should map to world -z, got {:?} expected {:?}",
            top,
            expected
        );
    }
}
