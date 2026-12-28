#![cfg(not(target_arch = "wasm32"))]

#[allow(dead_code)]
#[path = "../examples/quickstart/native.rs"]
mod quickstart;
#[path = "../examples/quickstart/schema.rs"]
mod schema;

#[test]
fn quickstart_reopens_and_schema_builds() {
    let dir = tempfile::tempdir().unwrap();
    quickstart::run(&dir.path().join("books.git")).unwrap();
    schema::upgraded_schema().unwrap();
}
