//! Stream the host envelope from the retained categories. Preflight and
//! emission use the same view, including the legacy combined sequence.
use super::Vm;
use crate::reason_structure::ReasonStructure;
use serde::{ser::SerializeMap, Serialize, Serializer};
use serde_json::Value as Json;

const CATEGORIES: [&str; 5] = [
    "loop_trace",
    "tensor_trace",
    "vision_trace",
    "reasoning_trace",
    "complex_trace",
];

struct Response {
    envelope: Json,
    categories: [Vec<Json>; 5],
    semantic_indices: Vec<usize>,
    structure: ReasonStructure,
    compact: bool,
}

impl Vm<'_> {
    /// Consume a finished VM, moving its event buffers into the response.
    pub fn into_trace_response(self, envelope: Json, compact: bool) -> impl Serialize {
        let mut loops = self.loop_trace.into_inner();
        let tail = self.sampled_tail.into_inner();
        if !tail.is_empty() {
            loops.extend(tail.into_iter().flatten().map(|sample| sample.event));
            loops.sort_by_key(|event| event["event_id"].as_u64().unwrap_or(0));
        }
        Response {
            envelope,
            compact,
            structure: self.reason_structure.into_inner(),
            semantic_indices: self.semantic_indices.into_inner(),
            categories: [
                loops,
                self.tensor_trace.into_inner(),
                self.vision_trace.into_inner(),
                self.reasoning_trace.into_inner(),
                self.complex_trace.into_inner(),
            ],
        }
    }
}

impl Serialize for Response {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut map = s.serialize_map(None)?;
        for (key, value) in self.envelope.as_object().unwrap() {
            if key == "metadata" {
                map.serialize_entry(key, &Metadata(self))?;
            } else {
                map.serialize_entry(key, value)?;
            }
        }
        map.end()
    }
}

struct Metadata<'a>(&'a Response);

#[derive(Serialize)]
struct Storage<'a> {
    schema: &'static str,
    categories: &'static [&'static str],
    values: &'a [Json],
    semantic_indices: &'a [usize],
}

impl Serialize for Metadata<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let r = self.0;
        let mut map = s.serialize_map(None)?;
        for (key, value) in r.envelope["metadata"].as_object().unwrap() {
            match key.as_str() {
                "trace" if r.compact => map.serialize_entry(key, &[(); 0])?,
                "trace" => map.serialize_entry(key, &Events(r, 0..CATEGORIES.len()))?,
                "reason_unit_trace" => {
                    map.serialize_entry(key, &r.structure.executable_view(r.compact))?
                }
                "reason_structure_trace" => {
                    map.serialize_entry(key, &r.structure.structure_view(r.compact))?
                }
                _ => {
                    if let Some(i) = CATEGORIES.iter().position(|name| *name == key) {
                        map.serialize_entry(key, &Events(r, i..i + 1))?;
                    } else {
                        map.serialize_entry(key, value)?;
                    }
                }
            }
        }
        if r.compact {
            map.serialize_entry(
                "trace_storage",
                &Storage {
                    schema: "reasonscript-trace-storage/1.0",
                    categories: &CATEGORIES,
                    values: &r.structure.pool.values,
                    semantic_indices: &r.semantic_indices,
                },
            )?;
        }
        map.end()
    }
}

struct Events<'a>(&'a Response, std::ops::Range<usize>);
impl Serialize for Events<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        let r = self.0;
        let mut seq = s.serialize_seq(None)?;
        for category in self.1.clone() {
            let mut semantic = r.semantic_indices.iter().copied().peekable();
            for (i, event) in r.categories[category].iter().enumerate() {
                if !r.compact
                    && CATEGORIES[category] == "reasoning_trace"
                    && semantic.peek() == Some(&i)
                {
                    semantic.next();
                    let id = event["evidence"].as_u64().unwrap() as usize;
                    seq.serialize_element(&Semantic(event, &r.structure.pool.values[id]))?;
                } else {
                    seq.serialize_element(event)?;
                }
            }
        }
        seq.end()
    }
}

struct Semantic<'a>(&'a Json, &'a Json);
impl Serialize for Semantic<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_map(
            self.0
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k, if k == "evidence" { self.1 } else { v })),
        )
    }
}
