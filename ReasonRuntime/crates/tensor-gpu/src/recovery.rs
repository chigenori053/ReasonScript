//! Keep the replay recipe but release reverse-only workspace immediately
//! after encoding. An input or externally referenced output must stay live.
use super::*;
use std::collections::HashMap;

struct Step {
    op: Op,
    inputs: [usize; 2],
    bias: Option<usize>,
    variance: Option<usize>,
    output: usize,
    mask: u32,
}

struct Slot {
    tensor: Option<DeviceTensor>,
    bytes: u64,
    half_len: Option<usize>,
    defined: bool,
}

pub struct Recovery {
    steps: Vec<Step>,
    slots: Vec<Slot>,
}

impl Gpu {
    pub fn checkpoint_reverse(&self, commands: Vec<Command>) -> Recovery {
        let mut slots = Vec::new();
        let mut ids = HashMap::new();
        let mut uses = Vec::new();
        let mut index = |v: &DeviceTensor, output: bool| {
            let i = *ids.entry(Rc::as_ptr(&v.buffer)).or_insert_with(|| {
                uses.push(0);
                slots.push(Slot {
                    tensor: Some(v.clone()),
                    bytes: v.buffer.size(),
                    half_len: v.half_len,
                    defined: output,
                });
                slots.len() - 1
            });
            uses[i] += 1;
            i
        };
        let steps = commands
            .iter()
            .map(|c| Step {
                op: c.op,
                inputs: [index(&c.a, false), index(&c.b, false)],
                bias: c.bias.as_ref().map(|t| index(t, false)),
                variance: c.variance.as_ref().map(|t| index(t, false)),
                output: index(&c.output, true),
                mask: c.pack_mask,
            })
            .collect();
        for (slot, count) in slots.iter_mut().zip(uses) {
            let t = slot.tensor.as_ref().unwrap();
            if slot.defined && Rc::strong_count(&t.buffer) == count + 1 {
                self.recovery_released
                    .set(self.recovery_released.get() + t.buffer.size());
                slot.tensor = None;
            }
        }
        Recovery { steps, slots }
    }

    pub fn restore_reverse(self: &Rc<Self>, plan: Recovery) -> Result<Vec<Command>, DispatchError> {
        let mut slots = Vec::with_capacity(plan.slots.len());
        for Slot {
            tensor,
            bytes,
            half_len,
            ..
        } in plan.slots
        {
            let t = if let Some(v) = tensor {
                v
            } else {
                if self.resident_bytes() + bytes > RESIDENT_LIMIT {
                    return Err("recovery exceeds GPU memory budget".to_owned().into());
                }
                let mut t = self.track(self.storage(bytes, None)?);
                t.half_len = half_len;
                if half_len.is_some() {
                    self.half_bytes.set(self.half_bytes.get() + bytes);
                }
                t
            };
            slots.push(t);
        }
        let get = |i: usize| slots[i].clone();
        Ok(plan
            .steps
            .into_iter()
            .map(|s| Command {
                op: s.op,
                a: get(s.inputs[0]),
                b: get(s.inputs[1]),
                bias: s.bias.map(get),
                variance: s.variance.map(get),
                output: get(s.output),
                pack_mask: s.mask,
            })
            .collect())
    }
}

impl Recovery {
    // The VM may release saved activations only after the loop back edge.
    // Never discard a graph input or a value consumed by the following step.
    pub fn prune(&mut self) {
        for slot in &mut self.slots {
            if let Some(t) = &slot.tensor {
                if slot.defined && Rc::strong_count(&t.buffer) == 1 {
                    t.gpu
                        .recovery_released
                        .set(t.gpu.recovery_released.get() + t.buffer.size());
                    slot.tensor = None;
                }
            }
        }
    }
}
