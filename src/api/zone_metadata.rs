//! Owner-supplied metadata for exact zone IDs, independent of live discovery.

use std::{collections::BTreeMap, io};

use axum::{
    extract::Path,
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde_json::{Map, Value};

use super::{
    read_settings_document, save_settings_locked, ErrorResponse, StoredSettings,
    SETTINGS_WRITE_LOCK,
};
use crate::bus::PrefixedZoneId;

pub type Metadata = BTreeMap<String, String>;
pub(super) const STORAGE_KEY: &str = "zone_metadata";
const MAX_METADATA_BYTES: usize = 4096;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Expected an exact provider-qualified zone ID and a string map with nonempty, trimmed keys (up to 4096 bytes as compact JSON)")]
    Invalid,
    #[error(
        "Could not read or save zone metadata. Check the app settings file and its permissions."
    )]
    Storage,
}

fn valid_zone_id(zone_id: &str) -> bool {
    zone_id
        .split_once(':')
        .is_some_and(|(_, id)| !id.is_empty())
        && PrefixedZoneId::parse(zone_id).is_some()
}

// Count the actual UTF-8 and escape bytes without allocating another copy of the document.
struct JsonByteBudget(usize);

impl io::Write for JsonByteBudget {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_sub(bytes.len())
            .ok_or(io::ErrorKind::InvalidData)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn valid_metadata(metadata: &Value) -> bool {
    metadata.as_object().is_some_and(|entries| {
        entries
            .iter()
            .all(|(key, value)| !key.is_empty() && key.trim() == key && value.is_string())
            && serde_json::to_writer(JsonByteBudget(MAX_METADATA_BYTES), metadata).is_ok()
    })
}

fn take_rooms(document: &mut Map<String, Value>) -> Result<Map<String, Value>, Error> {
    match document.remove(STORAGE_KEY) {
        None => Ok(Map::new()),
        Some(Value::Object(rooms))
            if rooms
                .iter()
                .all(|(id, metadata)| valid_zone_id(id) && valid_metadata(metadata)) =>
        {
            Ok(rooms)
        }
        _ => Err(Error::Storage),
    }
}

fn read_document() -> Result<Option<Map<String, Value>>, Error> {
    read_settings_document().map_err(|error| {
        tracing::warn!(%error, "Could not load app settings for zone metadata");
        Error::Storage
    })
}

fn response(zone_id: &str, metadata: Value) -> Value {
    Value::from_iter([
        ("zone_id", Value::String(zone_id.to_owned())),
        ("metadata", metadata),
    ])
}

pub fn read(zone_id: &str) -> Result<Value, Error> {
    if !valid_zone_id(zone_id) {
        return Err(Error::Invalid);
    }
    // Writers replace the complete file atomically; a reader can see either committed version.
    let mut rooms = take_rooms(&mut read_document()?.unwrap_or_default())?;
    let metadata = rooms
        .remove(zone_id)
        .unwrap_or_else(|| Value::Object(Map::new()));
    Ok(response(zone_id, metadata))
}

pub fn replace(zone_id: &str, metadata: Metadata) -> Result<Value, Error> {
    if !valid_zone_id(zone_id) {
        return Err(Error::Invalid);
    }
    let clear = metadata.is_empty();
    let metadata = Value::Object(
        metadata
            .into_iter()
            .map(|(key, value)| (key, Value::String(value)))
            .collect(),
    );
    if !valid_metadata(&metadata) {
        return Err(Error::Invalid);
    }

    let _guard = SETTINGS_WRITE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut document = read_document()?;
    let mut rooms = document
        .as_mut()
        .map(take_rooms)
        .transpose()?
        .unwrap_or_default();
    let changed = if clear {
        rooms.remove(zone_id).is_some()
    } else if rooms.get(zone_id) == Some(&metadata) {
        false
    } else {
        rooms.insert(zone_id.to_owned(), metadata.clone());
        true
    };
    if changed {
        let saved = match document {
            Some(mut document) => {
                if !rooms.is_empty() {
                    document.insert(STORAGE_KEY.to_owned(), Value::Object(rooms));
                }
                save_settings_locked(&document)
            }
            // A file containing only metadata would be read as explicit settings with
            // no adapters enabled, rather than the defaults of a fresh installation.
            None => save_settings_locked(&StoredSettings {
                settings: Default::default(),
                zone_metadata: Some(Value::Object(rooms)),
            }),
        };
        if !saved {
            return Err(Error::Storage);
        }
    }
    Ok(response(zone_id, metadata))
}

fn http_response(result: Result<Value, Error>) -> Response {
    let mut response = match result {
        Ok(value) => Json(value).into_response(),
        Err(error) => {
            let status = match error {
                Error::Invalid => StatusCode::BAD_REQUEST,
                Error::Storage => StatusCode::INTERNAL_SERVER_ERROR,
            };
            (
                status,
                Json(ErrorResponse {
                    error: error.to_string(),
                }),
            )
                .into_response()
        }
    };
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("private, no-store"),
    );
    response
}

pub async fn get_handler(Path(zone_id): Path<String>) -> Response {
    http_response(read(&zone_id))
}

pub async fn put_handler(
    Path(zone_id): Path<String>,
    Json(mut body): Json<BTreeMap<String, Metadata>>,
) -> Response {
    if body.len() == 1 {
        if let Some(metadata) = body.remove("metadata") {
            return http_response(replace(&zone_id, metadata));
        }
    }
    http_response(Err(Error::Invalid))
}
