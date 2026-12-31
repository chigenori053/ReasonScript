//! Version 4 and later inline history. Pack known event records as tuples, leaving
//! arbitrary user JSON and nonstandard event shapes untouched. The public
//! trace and the serialized projection log keep their normal representation.
use super::*;

const LOOP: &[&str; 13] = &[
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

// Version 7 also packs loops without periodic snapshots. The fourth
// tuple element is an array for expanded events and an object for shared
// changes. Snapshot-free tuples end at continue_triggered.
fn loop_tuple(event: &mut Json, restore: bool) -> Result<(), RuntimeError> {
    let mut fields = *LOOP;
    let (shared, snapshot) = if restore {
        let Some(items) = event.as_array() else {
            return Ok(());
        };
        (
            items.get(3).is_some_and(Json::is_object),
            items.len() == LOOP.len(),
        )
    } else {
        (
            event.get("shared_changes").is_some(),
            event.get("shared_checkpoint").is_some(),
        )
    };
    if shared {
        fields[3] = "shared_changes";
    } else if (restore && event[3].as_array().is_some_and(|v| !v.is_empty()))
        || (!restore && event.get("compact_changes").is_some())
    {
        fields[3] = "compact_changes";
    }
    let keys = if snapshot {
        &fields[..]
    } else {
        &fields[..LOOP.len() - 1]
    };
    if restore {
        unpack(event, keys)
    } else {
        pack(event, keys);
        Ok(())
    }
}

// The disk-only false marker repeats the last explicit list in this file's
// history. Null always means an intra-event reference on the public wire.
fn path_lists(
    event: &mut Json,
    previous: &mut Json,
    restore: bool,
    control: &ExecutionControl,
) -> Result<(), RuntimeError> {
    let Some(shared) = event.get_mut("shared_changes") else {
        return Ok(());
    };
    let bad = || invalid("invalid packed change group");
    if shared["schema"] != "reasonscript-state-changes/2.0" {
        return Err(bad());
    }
    let mut local = false;
    for group in shared["groups"].as_array_mut().ok_or_else(bad)? {
        control.check()?;
        let items = group.as_array_mut().ok_or_else(bad)?;
        if items.len() == 4 {
            continue;
        }
        if items.len() != 2
            || items[1].as_array().is_none_or(|edits| {
                edits.is_empty()
                    || edits
                        .iter()
                        .any(|edit| edit.as_array().is_none_or(|e| e.len() != 4))
            })
        {
            return Err(bad());
        }
        let paths = &mut items[0];
        if paths.is_null() && local {
            continue;
        }
        if let Some(list) = paths.as_array() {
            if list.len() < 2
                || list
                    .iter()
                    .any(|path| !path.as_str().is_some_and(|p| p.starts_with('/')))
            {
                return Err(bad());
            }
            if !restore && paths == previous {
                *paths = Json::Bool(false);
            } else {
                previous.clone_from(paths);
            }
        } else if restore && *paths == Json::Bool(false) && previous.is_array() {
            paths.clone_from(previous);
        } else {
            return Err(bad());
        }
        local = true;
    }
    if !local {
        return Err(bad());
    }
    Ok(())
}

pub(super) fn convert(
    events: &mut [Json],
    tail: &mut VecDeque<Option<Sample>>,
    adaptive: bool,
    restore: bool,
    control: &ExecutionControl,
) -> Result<(), RuntimeError> {
    let mut previous = Json::Null;
    let mut previous_paths = Json::Null;
    let samples = tail
        .iter_mut()
        .flatten()
        .filter(|_| adaptive)
        .map(|s| &mut s.event);
    for event in events.iter_mut().chain(samples) {
        control.check()?;
        if restore {
            if adaptive {
                loop_tuple(event, true)?;
            } else {
                unpack(event, LOOP)?;
            }
        }
        if adaptive {
            path_lists(event, &mut previous_paths, restore, control)?;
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
            if adaptive {
                loop_tuple(event, false)?;
            } else {
                pack(event, LOOP);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_alias_table_is_local_to_saved_history() {
        let control = ExecutionControl::default();
        let mut event = json!({"shared_changes":{
            "schema":"reasonscript-state-changes/2.0",
            "groups":[[["/a","/b"],[["replace","",1,2]]],[null,[["replace","",2,3]]]]
        }});
        let original = event.clone();
        let mut previous = Json::Null;
        path_lists(&mut event, &mut previous, false, &control).unwrap();
        assert_eq!(event, original);
        path_lists(&mut event, &mut previous, false, &control).unwrap();
        assert_eq!(event["shared_changes"]["groups"][0][0], false);
        for marker in [Json::Null, json!(false), json!(["/a"])] {
            let mut bad = event.clone();
            bad["shared_changes"]["groups"][0][0] = marker;
            assert_eq!(
                path_lists(&mut bad, &mut Json::Null, true, &control)
                    .unwrap_err()
                    .code,
                "RT-CHECKPOINT-001"
            );
        }
        path_lists(&mut event, &mut previous, true, &control).unwrap();
        assert_eq!(event, original);
    }
}
