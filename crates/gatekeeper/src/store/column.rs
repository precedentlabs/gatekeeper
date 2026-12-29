//! Columns whose text is parsed. A value that does not parse was not written by this program.

use std::error::Error;

use rusqlite::{Row, types::Type};
use serde::de::{
    DeserializeOwned,
    value::{self, StrDeserializer},
};

pub(super) fn parse<T, E: Into<Box<dyn Error + Send + Sync>>>(
    row: &Row<'_>,
    column: usize,
    parse: impl FnOnce(&str) -> Result<T, E>,
) -> rusqlite::Result<T> {
    parse(row.get_ref(column)?.as_str()?).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(column, Type::Text, error.into())
    })
}

pub(super) fn json<T: DeserializeOwned>(row: &Row<'_>, column: usize) -> rusqlite::Result<T> {
    parse(row, column, |text| serde_json::from_str(text))
}

/// A variant by its name in JSON, stored without quotes.
pub(super) fn variant<T: DeserializeOwned>(row: &Row<'_>, column: usize) -> rusqlite::Result<T> {
    parse(row, column, |name| {
        T::deserialize(StrDeserializer::<value::Error>::new(name))
    })
}
