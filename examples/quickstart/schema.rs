use json_vault::{DbSchema, Error, Model, Type};

pub fn upgraded_schema() -> Result<DbSchema, Error> {
    let v1 = DbSchema::new(1)
        .add_model(
            Model::closed("books")
                .primary_key("id", Type::Text)
                .required("title", Type::Text),
        )
        .build()?;
    DbSchema::from(&v1)
        .version(2)
        .rename_field("books", "title", "name")
        .change_model("books", |m| m.required("read", Type::Boolean))
        .build()
}
