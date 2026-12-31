//! The state hash includes every visible path. Feed each path's JSON prefix
//! into a SHA-256 state once per edit, then append identical relative paths
//! and markers to copies of those states. No prefix survives the operation.
use super::{shared::View, xor, Digest, Json, Sha256};

// Limit scratch space and the amount of work between cancellation checks.
const BATCH: usize = 128;

#[derive(Default)]
pub(super) struct Leaves {
    prefixes: Vec<Sha256>,
    suffix: Vec<u8>,
    pub digest: [u8; 32],
}

pub(super) fn direct(views: &[View]) -> impl Iterator<Item = (&[String], Leaves)> {
    views.chunks(BATCH).filter_map(|chunk| {
        let mut paths = chunk.iter().filter_map(|view| match &view.scope {
            None => Some(view.wire.as_slice()),
            Some(scope) if scope.direct() => Some(scope.path.as_slice()),
            // Ordinary arrays need a separate before/after classification.
            _ => None,
        });
        let first = paths.next()?;
        let Some(second) = paths.next() else {
            return Some((first, Leaves::default()));
        };
        let mut prefixes = Vec::with_capacity(chunk.len());
        let mut buf = Vec::new();
        for path in [first, second].into_iter().chain(paths) {
            debug_assert!(!path.is_empty());
            buf.clear();
            buf.push(b'[');
            serde_json::to_writer(&mut buf, path).expect("JSON state path");
            buf.pop(); // leave the path array open
            prefixes.push(Sha256::new_with_prefix(&buf));
        }
        Some((
            &[][..],
            Leaves {
                prefixes,
                ..Default::default()
            },
        ))
    })
}

pub(super) fn hash_leaf(path: &[String], marker: &Json, out: &mut Leaves) {
    #[cfg(test)]
    {
        super::PREPARED_LEAVES.with(|n| n.set(n.get() + 1));
        super::HASHED_LEAVES.with(|n| n.set(n.get() + out.prefixes.len().max(1)));
    }
    if out.prefixes.is_empty() {
        let mut hasher = Sha256::new();
        serde_json::to_writer(&mut hasher, &(path, marker)).expect("JSON state leaf");
        xor(&mut out.digest, &hasher.finalize().into());
        return;
    }

    // Together with the open prefix this is exactly JSON([path, marker]).
    let buf = &mut out.suffix;
    buf.clear();
    for part in path {
        buf.push(b',');
        serde_json::to_writer(&mut *buf, part).expect("JSON state path");
    }
    buf.extend_from_slice(b"],");
    serde_json::to_writer(&mut *buf, marker).expect("JSON state marker");
    buf.push(b']');
    for prefix in &out.prefixes {
        let hash = prefix.clone().chain_update(&*buf).finalize();
        xor(&mut out.digest, &hash.into());
    }
}
