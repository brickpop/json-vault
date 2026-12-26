use crate as json_vault;
mod common {
    use super::json_vault;
    include!("../../tests/common/mod.rs");
}
mod faults;
#[path = "../../tests/store-consumer/tests/journey.rs"]
mod journey;
#[test]
fn git() {
    crate::store::with_git(check_store);
}
#[test]
fn snapshot() {
    crate::store::with_snapshot(check_store);
}

// The public caller checks named records and indexes. Only the private oracle
// enumerates the complete membership of each authenticated view.
fn exact_keys(view: &crate::View, moved: bool) -> bool {
    let tables = &view.0.tables;
    let ids = |name: &str| tables[name].rows.keys().map(|id| id.as_ref());
    let authors: &[&str] = if moved { &["a2"] } else { &["a1", "a2"] };
    tables.len() == 2 && ids("authors").eq(authors.iter().copied()) && ids("books").eq(["b1", "b2"])
}
fn check_store<S: crate::store::Store>(store: &S) {
    let [a, b, c] = journey::run(store);
    assert!(exact_keys(&a, false));
    assert!(exact_keys(&b, true));
    assert!(exact_keys(&c, false));
}
#[test]
fn extra_author_fails_membership() {
    let mut rows = common::rows().to_vec();
    rows.push(("authors", serde_json::json!({"id":"a3","name":"Extra"})));
    let db = crate::Database::memory(common::catalog().unwrap(), rows).unwrap();
    assert!(!exact_keys(&db.view(), false));
}
