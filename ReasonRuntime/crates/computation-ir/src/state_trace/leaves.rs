//! Cache the XOR of a leaf across a batch of direct alias paths. Both
//! halves of the exact JSON input must match, even after alias rebinding.
use super::shared::{Projection, Views};
use super::{xor, Digest, Json, Sha256};
use std::cell::{RefCell, RefMut};
use std::collections::VecDeque;
use std::sync::{Arc, Weak};

// Bound scratch work between cancellation checks and retained data per
// frame. Larger inputs still use the same batched hashing on a miss.
const BATCH: usize = 128;
const MAX_BATCHES: usize = 16;
const MAX_PATH_BYTES: usize = 4096;
const MAX_SUFFIX_BYTES: usize = 128;
const MAX_ENTRIES: usize = 8;

#[derive(Default)]
struct Batch {
    projection: Weak<Projection>,
    paths: Box<[u8]>,
    entries: VecDeque<(Box<[u8]>, [u8; 32])>,
}

#[derive(Default)]
pub(super) struct Cache(RefCell<Vec<Batch>>);

#[derive(Default)]
pub(super) struct Leaves<'a> {
    paths: Vec<u8>,
    batch: Option<RefMut<'a, Batch>>,
    prefixes: Vec<Sha256>,
    suffix: Vec<u8>,
    pub digest: [u8; 32],
}

fn prepare_prefixes(paths: &[u8], prefixes: &mut Vec<Sha256>) {
    prefixes.extend(
        paths
            .split_inclusive(|&c| c == 0)
            .map(|part| Sha256::new_with_prefix(&part[..part.len() - 1])),
    );
}

pub(super) fn direct<'a>(
    views: &'a Views,
    cache: &'a Cache,
) -> impl Iterator<Item = (&'a [String], Leaves<'a>)> {
    views
        .chunks(BATCH)
        .enumerate()
        .filter_map(move |(index, chunk)| {
            if let Views::Cached(p) = views {
                let batches = cache.0.borrow_mut();
                if batches
                    .get(index)
                    .is_some_and(|b| b.projection.as_ptr() == Arc::as_ptr(p))
                {
                    let batch = RefMut::map(batches, |b| &mut b[index]);
                    return Some((
                        &[][..],
                        Leaves {
                            batch: Some(batch),
                            ..Default::default()
                        },
                    ));
                }
            }
            let mut paths = chunk.iter().filter_map(|view| match &view.scope {
                None => Some(view.wire.as_slice()),
                Some(scope) if scope.direct() => Some(scope.path.as_slice()),
                _ => None,
            });
            let first = paths.next()?;
            let Some(second) = paths.next() else {
                return Some((first, Leaves::default()));
            };
            let mut out = Leaves::default();
            // Raw NUL cannot occur in serialized JSON, including escaped names.
            for path in [first, second].into_iter().chain(paths) {
                #[cfg(test)]
                super::PATH_ENCODINGS.with(|n| n.set(n.get() + 1));
                debug_assert!(!path.is_empty());
                out.paths.push(b'[');
                serde_json::to_writer(&mut out.paths, path).expect("JSON state path");
                *out.paths.last_mut().unwrap() = 0;
                // Stream oversized batches instead of buffering all long paths.
                if out.paths.len() > MAX_PATH_BYTES {
                    prepare_prefixes(&out.paths, &mut out.prefixes);
                    out.paths.clear();
                }
            }
            if !out.prefixes.is_empty() {
                prepare_prefixes(&out.paths, &mut out.prefixes);
                out.paths.clear();
            } else if index < MAX_BATCHES {
                let mut batches = cache.0.borrow_mut();
                if batches.len() <= index {
                    batches.resize_with(index + 1, Batch::default);
                }
                let mut batch = RefMut::map(batches, |b| &mut b[index]);
                if *batch.paths != out.paths {
                    batch.paths = out.paths.as_slice().into();
                    batch.entries.clear();
                }
                batch.projection = match views {
                    Views::Cached(p) => Arc::downgrade(p),
                    Views::Owned(_) => Weak::new(),
                };
                out.batch = Some(batch);
            }
            Some((&[][..], out))
        })
}

pub(super) fn hash_leaf(path: &[String], marker: &Json, out: &mut Leaves) {
    #[cfg(test)]
    super::PREPARED_LEAVES.with(|n| n.set(n.get() + 1));
    if out.batch.is_none() && out.paths.is_empty() && out.prefixes.is_empty() {
        #[cfg(test)]
        super::HASHED_LEAVES.with(|n| n.set(n.get() + 1));
        let mut hasher = Sha256::new();
        serde_json::to_writer(&mut hasher, &(path, marker)).expect("JSON state leaf");
        xor(&mut out.digest, &hasher.finalize().into());
        return;
    }

    // Together with the open prefix this is exactly JSON([path, marker]).
    let buf = &mut out.suffix;
    buf.clear();
    #[cfg(test)]
    super::SUFFIX_PARTS.with(|n| n.set(n.get() + path.len()));
    for part in path {
        buf.push(b',');
        serde_json::to_writer(&mut *buf, part).expect("JSON state path");
    }
    buf.extend_from_slice(b"],");
    serde_json::to_writer(&mut *buf, marker).expect("JSON state marker");
    buf.push(b']');
    let batch = out.batch.as_deref_mut();
    let cacheable = buf.len() <= MAX_SUFFIX_BYTES;
    if let Some((_, digest)) = batch
        .as_ref()
        .filter(|_| cacheable)
        .and_then(|b| b.entries.iter().rev().find(|(key, _)| **key == *buf))
    {
        xor(&mut out.digest, digest);
        return;
    }
    if out.prefixes.is_empty() {
        let paths = batch.as_ref().map_or(out.paths.as_slice(), |b| &b.paths);
        prepare_prefixes(paths, &mut out.prefixes);
    }
    #[cfg(test)]
    super::HASHED_LEAVES.with(|n| n.set(n.get() + out.prefixes.len()));
    let mut digest = [0; 32];
    for prefix in &out.prefixes {
        let hash = prefix.clone().chain_update(&*buf).finalize();
        xor(&mut digest, &hash.into());
    }
    xor(&mut out.digest, &digest);
    if let Some(batch) = batch.filter(|_| cacheable) {
        if batch.entries.len() == MAX_ENTRIES {
            batch.entries.pop_front();
        }
        batch.entries.push_back((buf.as_slice().into(), digest));
    }
}
