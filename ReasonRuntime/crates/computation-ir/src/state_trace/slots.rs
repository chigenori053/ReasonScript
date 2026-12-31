//! The trace uses the VM's physical slots until the VM compacts. Only
//! sparse arrays need this index. Each block stores 64 liveness bits and
//! a Fenwick partial sum, so rank and select never scan the suffix.
use super::{encoded, pointer, Json, Path, TraceState};
use crate::vm::managed_memory::SLOT;
use std::borrow::Cow;

#[derive(Default)]
pub(super) struct Slots {
    blocks: Vec<(u64, usize)>,
    pub len: usize,
    pub live: usize,
}

fn low_bit(i: usize) -> usize {
    i & i.wrapping_neg()
}

impl Slots {
    pub fn dense(len: usize) -> Self {
        let mut blocks = Vec::with_capacity(len.div_ceil(64));
        for i in 1..=len.div_ceil(64) {
            let unused = (i * 64).saturating_sub(len);
            blocks.push((u64::MAX >> unused, low_bit(i) * 64 - unused));
        }
        Self {
            blocks,
            len,
            live: len,
        }
    }

    fn sum(&self, mut blocks: usize) -> usize {
        let mut n = 0;
        while blocks > 0 {
            n += self.blocks[blocks - 1].1;
            blocks -= low_bit(blocks);
        }
        n
    }

    pub(super) fn contains(&self, i: usize) -> bool {
        self.blocks[i / 64].0 & (1 << (i % 64)) != 0
    }

    pub fn rank(&self, slot: usize) -> usize {
        debug_assert!(self.contains(slot));
        let mask = (1u64 << (slot % 64)) - 1;
        self.sum(slot / 64) + (self.blocks[slot / 64].0 & mask).count_ones() as usize
    }

    pub fn select(&self, mut rank: usize) -> usize {
        debug_assert!(rank < self.live);
        let mut index = 0;
        let mut step = self.blocks.len().next_power_of_two();
        while step != 0 {
            let next = index + step;
            if next <= self.blocks.len() && self.blocks[next - 1].1 <= rank {
                rank -= self.blocks[next - 1].1;
                index = next;
            }
            step >>= 1;
        }
        let mut bits = self.blocks[index].0;
        for _ in 0..rank {
            bits &= bits - 1;
        }
        index * 64 + bits.trailing_zeros() as usize
    }

    pub fn remove(&mut self, slot: usize) {
        debug_assert!(self.contains(slot));
        self.blocks[slot / 64].0 &= !(1 << (slot % 64));
        self.live -= 1;
        let mut i = slot / 64 + 1;
        while i <= self.blocks.len() {
            self.blocks[i - 1].1 -= 1;
            i += low_bit(i);
        }
    }

    pub fn push(&mut self) {
        if self.len % 64 == 0 {
            let i = self.blocks.len() + 1;
            self.blocks.push((0, self.live - self.sum(i - low_bit(i))));
        }
        let block = self.blocks.last_mut().unwrap();
        block.0 |= 1 << (self.len % 64);
        block.1 += 1;
        self.len += 1;
        self.live += 1;
    }

    // Added to the dense JSON charge.
    pub fn extra(&self) -> u64 {
        24 + 16 * self.blocks.len() as u64 + SLOT * (self.len - self.live) as u64
    }

    pub fn compact(&self, rows: &mut Vec<Json>) {
        let mut slot = 0;
        rows.retain(|_| {
            let keep = self.contains(slot);
            slot += 1;
            keep
        });
        if rows.capacity() > 3 * rows.len() {
            rows.shrink_to_fit();
        }
    }

    pub fn expand(&self, rows: &mut Vec<Json>) {
        assert_eq!(rows.len(), self.live);
        rows.resize(self.len, Json::Null);
        let mut next = self.live;
        for i in (0..self.len).rev() {
            if self.contains(i) {
                next -= 1;
                rows.swap(i, next);
            }
        }
    }
}

impl TraceState {
    pub(super) fn wire_path(&self, physical: &[String]) -> Path {
        let mut path = physical.to_vec();
        if !self.sparse.is_empty() {
            for i in 1..physical.len() {
                if let Some(slots) = self.sparse.get(&physical[..i]) {
                    path[i] = slots.rank(physical[i].parse().unwrap()).to_string();
                }
            }
        }
        path
    }

    // A mutation can have multiple physical targets. Logical ordering
    // is applied after expanding their shared parent bindings.
    pub(super) fn paths(&self, owner: &super::Value) -> Vec<Path> {
        super::identity(owner)
            .and_then(|id| self.aliases.get(&id))
            .map(|paths| paths.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub(super) fn install(&mut self, path: &Path, slots: Slots) {
        self.slot_bytes += encoded(path) + slots.extra();
        self.sparse.insert(path.clone(), slots);
    }

    pub(super) fn detach(&mut self, path: &Path) -> Option<Slots> {
        let slots = self.sparse.remove(path)?;
        self.slot_bytes -= encoded(path) + slots.extra();
        Some(slots)
    }

    // Materialize only the requested subtree. Compact descendants before
    // their parents, while physical paths still point to the right rows.
    pub(super) fn dense_at<'a>(&'a self, path: &Path) -> Cow<'a, Json> {
        let mut result = Cow::Borrowed(self.root(&path[0]).pointer(&pointer(&path[1..])).unwrap());
        for (p, root) in self
            .store
            .links
            .range(path.clone()..)
            .take_while(|(p, _)| p.starts_with(path))
        {
            let child = self.dense_at(&vec![root.clone()]).into_owned();
            *result
                .to_mut()
                .pointer_mut(&pointer(&p[path.len()..]))
                .unwrap() = child;
        }
        if let Some(slots) = self.sparse.get(path) {
            slots.compact(result.to_mut().as_array_mut().unwrap());
        }
        result
    }

    pub(crate) fn into_saved(
        mut self,
        shared: bool,
        control: &super::ExecutionControl,
    ) -> Result<Self, super::RuntimeError> {
        // Version 3 reuses the frame locals and VM value graph. Only the
        // hash accumulator, pending edits and trace cursor need persistence.
        if shared {
            self.save_journals(control)?;
            self.state.clear();
        } else {
            self.state = self.expanded();
        }
        self.store = Default::default();
        self.sparse.clear();
        self.slot_bytes = 0;
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rank_select_across_block_boundaries() {
        for n in [1, 63, 64, 65, 128, 1025] {
            let mut slots = Slots::dense(n);
            let mut live: Vec<_> = (0..n).collect();
            for slot in (0..n).step_by(3) {
                slots.remove(slot);
                live.retain(|i| *i != slot);
            }
            for i in n..n + 200 {
                slots.push();
                live.push(i);
            }
            for (rank, slot) in live.iter().enumerate() {
                assert_eq!(slots.rank(*slot), rank);
                assert_eq!(slots.select(rank), *slot);
            }
            let mut rows: Vec<Json> = live.iter().copied().map(Json::from).collect();
            slots.expand(&mut rows);
            for slot in &live {
                assert_eq!(rows[*slot], *slot);
            }
            slots.compact(&mut rows);
            assert_eq!(rows, live);
        }
    }
}
