//! Version 4 inline history. Pack known event records as tuples, leaving
//! arbitrary user JSON and nonstandard event shapes untouched. The public
//! trace and the serialized projection log keep their normal representation.
use super::*;

const LOOP: &[&str] = &[
    "frame_id",
    "parent_event_id",
    "previous_state_hash",
    "changes",
    "resulting_state_hash",
    "loop_id",
    "iteration",
    "condition",
    "event_id",
    "step_id",
    "break_triggered",
    "continue_triggered",
    "shared_checkpoint",
];
const SNAPSHOT: &[&str] = &[
    "schema",
    "frame_depth",
    "durable",
    "base_event_id",
    "bindings",
    "collections",
    "links",
];
const CHANGE: &[&str] = &["operation", "path", "old", "new"];

fn pack(value: &mut Json, fields: &[&str]) {
    if let Some(map) = value.as_object_mut() {
        if map.len() == fields.len() && fields.iter().all(|k| map.contains_key(*k)) {
            *value = Json::Array(
                fields
                    .iter()
                    .map(|k| map.get_mut(*k).unwrap().take())
                    .collect(),
            );
        }
    }
}

fn unpack(value: &mut Json, fields: &[&str]) -> Result<(), RuntimeError> {
    if let Json::Array(items) = value {
        if items.len() != fields.len() {
            return Err(invalid("invalid checkpoint event tuple"));
        }
        *value = Json::Object(
            fields
                .iter()
                .map(|k| k.to_string())
                .zip(items.drain(..))
                .collect(),
        );
    }
    Ok(())
}

pub(super) fn convert(
    events: &mut [Json],
    restore: bool,
    control: &ExecutionControl,
) -> Result<(), RuntimeError> {
    let mut previous = Json::Null;
    for event in events {
        control.check()?;
        if restore {
            unpack(event, LOOP)?;
        }
        if let Some(snapshot) = event.get_mut("shared_checkpoint") {
            if restore {
                unpack(snapshot, SNAPSHOT)?;
            } else {
                pack(snapshot, SNAPSHOT);
            }
        }
        if let Some(changes) = event.get_mut("changes").and_then(Json::as_array_mut) {
            for change in changes {
                control.check()?;
                if restore {
                    unpack(change, CHANGE)?;
                } else {
                    pack(change, CHANGE);
                }
            }
        }
        if restore {
            if event["previous_state_hash"].is_null() {
                if !previous.is_string() {
                    return Err(invalid("missing previous trace hash"));
                }
                event["previous_state_hash"] = previous;
            }
        } else if previous.is_string() && event["previous_state_hash"] == previous {
            event["previous_state_hash"] = Json::Null;
        }
        previous = event["resulting_state_hash"].clone();
        if !restore {
            pack(event, LOOP);
        }
    }
    Ok(())
}
