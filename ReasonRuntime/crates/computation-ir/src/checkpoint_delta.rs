//! Each generation names a verified parent, appends new projection actions,
//! and patches the parent's serialized state. No VM addresses enter the file.
use super::*;

const MAX_GENERATION: usize = 32;
const ANCHOR: usize = 16;
const BLOCK: usize = 1024;

#[derive(Serialize, Deserialize, Clone)]
struct Parent {
    path: String,
    digest: [u8; 32],
}
pub(super) struct Base {
    parent: Parent,
    pub generation: usize,
    index: BlockIndex,
}
impl Base {
    pub fn path(&self) -> &str {
        &self.parent.path
    }
    pub fn write(
        &self,
        spool: &mut Spool,
        snap: &Snapshot,
        control: &ExecutionControl,
    ) -> Result<(), RuntimeError> {
        let next = serde_json::to_string(&("state", snap)).map_err(io_error)?;
        let patch = self.index.diff(&next, control)?;
        if managed_memory::encoded(&("delta", &patch)) < next.len() as u64 {
            spool.line(&("delta", patch))
        } else {
            // For a small or completely changed state, only history is shared.
            writeln!(spool.writer, "{next}").map_err(io_error)
        }
    }
}

#[derive(Serialize, Deserialize)]
enum Edit {
    Copy(usize, usize),
    Insert(String),
}

// Retain only this index while the resumed VM runs. A short prefix is a
// cheap candidate filter. Verify the whole block before emitting a copy.
// Scan at byte granularity to resynchronize after insertions and deletions.
struct BlockIndex {
    prefixes: std::collections::HashSet<[u8; ANCHOR]>,
    offsets: HashMap<[u8; 32], usize>,
}
impl BlockIndex {
    fn new(old: &str, control: &ExecutionControl) -> Result<Self, RuntimeError> {
        let mut index = Self {
            prefixes: Default::default(),
            offsets: Default::default(),
        };
        let mut pos = 0;
        while pos + BLOCK <= old.len() {
            control.check()?;
            let end = old.floor_char_boundary(pos + BLOCK);
            let block = &old.as_bytes()[pos..end];
            index.prefixes.insert(block[..ANCHOR].try_into().unwrap());
            index
                .offsets
                .entry(Sha256::digest(block).into())
                .or_insert(pos);
            pos = end;
        }
        Ok(index)
    }
    fn diff(&self, new: &str, control: &ExecutionControl) -> Result<Vec<Edit>, RuntimeError> {
        let mut edits = vec![];
        let (mut start, mut i) = (0, 0);
        while i + BLOCK <= new.len() {
            if i % 4096 == 0 {
                control.check()?
            }
            if !self.prefixes.contains(&new.as_bytes()[i..i + ANCHOR]) {
                i += 1;
                continue;
            }
            let end = new.floor_char_boundary(i + BLOCK);
            let digest: [u8; 32] = Sha256::digest(&new.as_bytes()[i..end]).into();
            let Some(&pos) = self.offsets.get(&digest) else {
                i += 1;
                continue;
            };
            if start < i {
                edits.push(Edit::Insert(new[start..i].into()));
            }
            match edits.last_mut() {
                Some(Edit::Copy(offset, len)) if *offset + *len == pos => *len += end - i,
                _ => edits.push(Edit::Copy(pos, end - i)),
            }
            i = end;
            start = i;
        }
        if start < new.len() {
            edits.push(Edit::Insert(new[start..].into()));
        }
        Ok(edits)
    }
}
fn apply(old: &str, edits: Vec<Edit>) -> Result<String, RuntimeError> {
    let mut state = String::new();
    for edit in edits {
        match edit {
            Edit::Insert(text) => state.push_str(&text),
            Edit::Copy(pos, len) => state.push_str(
                old.get(pos..pos.saturating_add(len))
                    .ok_or_else(|| invalid("invalid checkpoint range"))?,
            ),
        }
    }
    Ok(state)
}

struct Layer {
    reader: BufReader<std::io::Take<File>>,
    parent: Option<Parent>,
    digest: [u8; 32],
    elapsed: Duration,
}
fn read_layer(
    mut file: File,
    fingerprint: &str,
    format: &str,
    control: &ExecutionControl,
) -> Result<Layer, RuntimeError> {
    let bad = || invalid("invalid checkpoint data");
    let len = file
        .metadata()
        .map_err(io_error)?
        .len()
        .checked_sub(32)
        .ok_or_else(bad)?;
    let digest = checksum(&mut file, len, control)?;
    let mut expected = [0; 32];
    file.read_exact(&mut expected).map_err(io_error)?;
    if digest != expected {
        return Err(invalid("checkpoint checksum mismatch"));
    }
    let body = len.checked_sub(12).ok_or_else(bad)?;
    file.seek(std::io::SeekFrom::Start(body))
        .map_err(io_error)?;
    let mut secs = [0; 8];
    let mut nanos = [0; 4];
    file.read_exact(&mut secs).map_err(io_error)?;
    file.read_exact(&mut nanos).map_err(io_error)?;
    let nanos = u32::from_le_bytes(nanos);
    if nanos >= 1_000_000_000 {
        return Err(bad());
    }
    let elapsed = Duration::new(u64::from_le_bytes(secs), nanos);
    file.rewind().map_err(io_error)?;
    let mut reader = BufReader::new(file.take(body));
    let mut header = String::new();
    reader.read_line(&mut header).map_err(io_error)?;
    if header != format!("{}\n", fingerprint.replace(FORMAT, format))
        && !(format == STACK_FORMAT && header == format!("{fingerprint}\n"))
    {
        return Err(invalid("checkpoint incompatible with request or runtime"));
    }
    let parent = if reader.fill_buf().map_err(io_error)?.starts_with(b"@") {
        header.clear();
        reader.read_line(&mut header).map_err(io_error)?;
        Some(serde_json::from_str(&header[1..]).map_err(|_| bad())?)
    } else {
        None
    };
    Ok(Layer {
        reader,
        parent,
        digest,
        elapsed,
    })
}

pub(super) fn open(root: &Path, path: &str) -> Result<File, RuntimeError> {
    let p = resolve(root, path)?;
    if !fs::symlink_metadata(&p).map_err(io_error)?.is_file() {
        return Err(invalid("expected regular checkpoint file"));
    }
    File::open(p).map_err(io_error)
}

impl Vm<'_> {
    pub(super) fn load_chain(
        &self,
        s: &mut Session,
        path: String,
        input: File,
    ) -> Result<Snapshot, RuntimeError> {
        let control = &self.budget.control;
        let first = read_layer(input, &s.fingerprint, self.checkpoint_format(), control)?;
        control.elapsed.set(first.elapsed);
        control.check()?;
        let parent = Parent {
            path,
            digest: first.digest,
        };
        let mut layers = vec![first];
        while let Some(link) = &layers.last().unwrap().parent {
            if layers.len() > MAX_GENERATION {
                return Err(invalid("checkpoint ancestry too deep"));
            }
            let layer = read_layer(
                open(&self.resource_root, &link.path)?,
                &s.fingerprint,
                self.checkpoint_format(),
                control,
            )?;
            if layer.digest != link.digest {
                return Err(invalid("checkpoint parent mismatch"));
            }
            layers.push(layer);
        }
        let generation = layers.len();
        if s.incremental && generation > MAX_GENERATION {
            return Err(invalid(
                "checkpoint chain full; save a standalone checkpoint",
            ));
        }
        let history = self.reason_structure.borrow().history.clone();
        if s.incremental {
            let mut spool = history.0.as_ref().unwrap().borrow_mut();
            spool.writer.write_all(b"@").map_err(io_error)?;
            spool.line(&parent)?;
            spool.replaying = true;
        }
        let mut stack = vec![];
        let mut state = String::new();
        let bad = || invalid("invalid checkpoint data");
        let mut line = String::new();
        for layer in layers.into_iter().rev() {
            let mut reader = layer.reader;
            loop {
                control.check()?;
                line.clear();
                if reader.read_line(&mut line).map_err(io_error)? == 0 {
                    return Err(bad());
                }
                if line.starts_with('[') {
                    if !stack.is_empty() || !reader.fill_buf().map_err(io_error)?.is_empty() {
                        return Err(bad());
                    }
                    if line.starts_with("[\"delta\",") {
                        let (_, edits): (String, Vec<Edit>) =
                            serde_json::from_str(&line).map_err(|_| bad())?;
                        state = apply(&state, edits)?;
                    } else {
                        state = line.trim_end().to_owned();
                    }
                    break;
                }
                self.project_action(serde_json::from_str(&line).map_err(|_| bad())?, &mut stack)?;
            }
        }
        let (tag, snapshot): (String, Snapshot) =
            serde_json::from_str(&state).map_err(|_| bad())?;
        if tag != "state" {
            return Err(bad());
        }
        if s.incremental {
            history.0.as_ref().unwrap().borrow_mut().replaying = false;
            s.parent = Some(Base {
                parent,
                generation,
                index: BlockIndex::new(&state, control)?,
            });
        }
        Ok(snapshot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shifted_unicode_and_repeated_ranges() {
        let old = "計算αβ🦀abc".repeat(1200);
        let new = format!("new{old}🦀{}!", old.trim_start_matches("計"));
        let control = ExecutionControl::default();
        let patch = BlockIndex::new(&old, &control)
            .unwrap()
            .diff(&new, &control)
            .unwrap();
        assert!(managed_memory::encoded(&patch) < new.len() as u64);
        assert_eq!(apply(&old, patch).unwrap(), new);
        assert!(apply("", vec![Edit::Copy(1, usize::MAX)]).is_err());
    }
}
