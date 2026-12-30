use lsondb::{DbSchema, Error, Model, Type};
use serde_json::{Value, json};

pub fn catalog() -> Result<DbSchema, Error> {
    let author = Model::closed("authors")
        .primary_key("id", Type::Text)
        .required("name", Type::Text);

    let edition = Type::closed_object()
        .required("year", Type::Integer)
        .required("languages", Type::array(Type::Text));

    let book = Model::closed("books")
        .primary_key("id", Type::Text)
        .required("authorId", Type::reference("authors"))
        .required("title", Type::Text)
        .required("genre", Type::Text)
        .required("stock", Type::Integer)
        .required("edition", edition)
        .index("authorId")
        .index("genre");

    DbSchema::new(1).add_model(author).add_model(book).build()
}

pub fn rows() -> [(&'static str, Value); 4] {
    [
        (
            "books",
            json!({
                "id": "b1", "authorId": "a1", "title": "Tides",
                "genre": "Thriller", "stock": 3,
                "edition": {"year": 2024, "languages": ["en", "fr"]}
            }),
        ),
        (
            "books",
            json!({
                "id": "b2", "authorId": "a1", "title": "Wind",
                "genre": "Thriller", "stock": 0,
                "edition": {"year": 2025, "languages": ["en"]}
            }),
        ),
        ("authors", json!({"id": "a1", "name": "Ada"})),
        ("authors", json!({"id": "a2", "name": "Dev"})),
    ]
}
