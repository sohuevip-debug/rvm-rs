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
