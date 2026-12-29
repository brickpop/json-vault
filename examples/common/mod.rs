use json_vault::{DbSchema, Model, Type};

pub fn books() -> DbSchema {
    DbSchema::new(1)
        .add_model(
            Model::closed("books")
                .primary_key("id", Type::Text)
                .required("title", Type::Text)
                .index("title"),
        )
        .build()
        .expect("fixed example schema")
}
