mod common;

use json_vault::{Database, Edit};
use serde_json::json;

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let db = Database::memory(common::books(), vec![])?;
    db.apply(
        db.view().revision(),
        vec![
            Edit::put("books", json!({"id":"b2","title":"Dune"})),
            Edit::put("books", json!({"id":"b1","title":"Dune"})),
        ],
    )?;
    let view = db.view();
    let books = view.collection("books")?;
    assert_eq!(books.find().where_eq("title", "Dune").iter()?.count(), 2);
    let first: Vec<_> = books.find().iter()?.take(1).collect();
    assert_eq!(first[0]["id"], "b1");
    assert_eq!(books.find().after("b1").iter()?.next().unwrap()["id"], "b2");
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    run()
}

#[test]
fn example() {
    run().unwrap();
}
