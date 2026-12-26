use super::*;
mod docker;
mod podman;
mod report;
mod status;
mod updates;
use chrono::{DateTime, Local, Utc};
use serde_json::Value;
fn time(at: DateTime<Utc>) -> String {
    at.with_timezone(&Local)
        .format("%d %b %Y %H:%M %:z")
        .to_string()
}
fn array<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v[key].as_array().map_or(&[], Vec::as_slice)
}
fn string(v: &Value) -> &str {
    v.as_str().unwrap_or("—")
}
