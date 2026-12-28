#![cfg(not(target_arch = "wasm32"))]

#[allow(dead_code)]
#[path = "../examples/quickstart/native.rs"]
mod quickstart;
#[path = "../examples/quickstart/schema.rs"]
mod schema;

#[test]
fn quickstart_matches_readme_and_reopens() {
    let readme = include_str!("../README.md");
    let snippets: Vec<_> = readme
        .split("```rust\n")
        .skip(1)
        .map(|part| part.split_once("\n```").expect("README Rust example end").0)
        .collect();
    assert_eq!(
        snippets,
        [
            include_str!("../examples/quickstart/native.rs").trim(),
            include_str!("../examples/quickstart/schema.rs").trim()
        ]
    );

    let dir = tempfile::tempdir().unwrap();
    quickstart::run(&dir.path().join("books.git")).unwrap();
    schema::upgraded_schema().unwrap();
}
