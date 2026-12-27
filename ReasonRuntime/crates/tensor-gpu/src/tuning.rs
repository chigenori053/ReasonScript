// Persist only tile indices. Never load code or dispatch sizes from disk.
use std::{
    io::{Read, Write},
    path::PathBuf,
};
type Entry = ([u32; 20], usize);

fn path(id: u64) -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("REASONSCRIPT_GPU_TUNE_DIR")?);
    dir.is_absolute()
        .then(|| dir.join(format!("conv-{id:016x}.tiles")))
}

pub(super) fn load(id: u64) -> Vec<Entry> {
    let Some(file) = path(id).and_then(|p| std::fs::File::open(p).ok()) else {
        return vec![];
    };
    let mut text = String::new();
    if file.take(16385).read_to_string(&mut text).is_err() || text.len() > 16384 {
        return vec![];
    }
    text.lines()
        .filter_map(|line| {
            let mut words = line.split_ascii_whitespace();
            let choice = match words.next()? {
                "0" => 0,
                "1" => 1,
                _ => return None,
            };
            let mut key = [0; 20];
            for v in &mut key {
                *v = words.next()?.parse().ok()?;
            }
            words.next().is_none().then_some((key, choice))
        })
        .take(64)
        .collect()
}

pub(super) fn save(id: u64, entries: &[Entry]) -> std::io::Result<()> {
    let Some(path) = path(id) else { return Ok(()) };
    std::fs::create_dir_all(path.parent().unwrap())?;
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = std::fs::File::create_new(&tmp)?;
    let result = (|| {
        for (key, choice) in entries.iter().rev().take(64) {
            write!(file, "{choice}")?;
            for v in key {
                write!(file, " {v}")?;
            }
            writeln!(file)?;
        }
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result
}
