use crate::{Collection, Edit, Error, Query};
use serde::{Serialize, de::DeserializeOwned};

impl Collection {
    /// Read one row into an application type. An incompatible row returns
    /// `Document` without exposing its contents in the error.
    pub fn get_as<T: DeserializeOwned>(&self, id: &str) -> Result<Option<T>, Error> {
        self.get(id)?
            .map(|row| serde_json::from_value(row).map_err(|_| Error::Document))
            .transpose()
    }
}

impl Query {
    /// Read matching rows into application types in ID order. A failed
    /// conversion returns `Document` without exposing the stored row.
    /// `where_eq` compares stored strings exactly, so `12.5` does not match `12.50`.
    pub fn collect_as<T: DeserializeOwned>(self) -> Result<Vec<T>, Error> {
        self.collect()?
            .into_iter()
            .map(|row| serde_json::from_value(row).map_err(|_| Error::Document))
            .collect()
    }
}

impl Edit {
    /// Convert an application value to a row. A failed conversion returns
    /// `Document`; `apply` checks the row against its model.
    pub fn put_as<T: Serialize>(collection: &str, value: &T) -> Result<Self, Error> {
        Ok(Self::put(
            collection,
            serde_json::to_value(value).map_err(|_| Error::Document)?,
        ))
    }
}
