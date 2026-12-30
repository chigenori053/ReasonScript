//! Request-local graph store. Only an observation, one pair's evidence,
//! a bounded page cache and the current DFS path need to be resident.
use super::*;
use crate::causal_bridge::CausalBridgeProjection;
use crate::vm::{trace_file::TraceFile, ExecutionControl, RuntimeError};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::path::Path;

pub(crate) const CACHE_BYTES: u64 = 256 * 1024;
const PAGE: u64 = 4096;
type Result<T> = std::result::Result<T, RuntimeError>;

impl From<rusqlite::Error> for RuntimeError {
    fn from(e: rusqlite::Error) -> Self {
        if e.sqlite_error_code() == Some(rusqlite::ErrorCode::DiskFull) {
            Self::new(
                "CAUSAL-STORAGE-002",
                "causal graph page limit or disk capacity exceeded",
            )
        } else {
            Self::new("CAUSAL-STORAGE-001", format!("causal graph storage: {e}"))
        }
    }
}

// Both arrival orders use the same unique edge index. A new producer
// resolves earlier requirements without rescanning any unrelated node.
const INIT: &str = r#"
BEGIN;
CREATE TABLE nodes(id TEXT PRIMARY KEY, body BLOB NOT NULL) WITHOUT ROWID;
CREATE TABLE producers(k TEXT,id TEXT,PRIMARY KEY(k,id)) WITHOUT ROWID;
CREATE TABLE needs(k TEXT,id TEXT,blocked INTEGER,available INTEGER,UNIQUE(k,id,blocked));
CREATE INDEX present ON needs(id,available,k);
CREATE TABLE edges(src TEXT,dst TEXT,k TEXT,blocked INTEGER,
 PRIMARY KEY(src,dst,k,blocked)) WITHOUT ROWID;
CREATE TABLE pairs(src TEXT,dst TEXT,flags INTEGER,
 PRIMARY KEY(src,dst)) WITHOUT ROWID;
CREATE TRIGGER produced AFTER INSERT ON producers BEGIN
 UPDATE needs SET available=1 WHERE k=NEW.k AND available=0;
 INSERT OR IGNORE INTO edges SELECT NEW.id,id,NEW.k,blocked FROM needs
 WHERE k=NEW.k AND id<>NEW.id;
END;
CREATE TRIGGER needed AFTER INSERT ON needs BEGIN
 INSERT OR IGNORE INTO edges SELECT id,NEW.id,NEW.k,NEW.blocked FROM producers
 WHERE k=NEW.k AND id<>NEW.id;
END;
-- 0 temporal, 1 required, 2 blocked, 3 conflict. The union is
-- monotone even when new evidence supersedes a temporal pair.
CREATE TRIGGER classify AFTER INSERT ON edges BEGIN
 INSERT INTO pairs VALUES(NEW.src,NEW.dst,1 << NEW.blocked)
 ON CONFLICT(src,dst) DO UPDATE SET flags=flags | excluded.flags;
END;
CREATE TABLE direct(src TEXT,dst TEXT,PRIMARY KEY(src,dst)) WITHOUT ROWID;
CREATE TABLE indirect(src TEXT,dst TEXT,depth INTEGER,PRIMARY KEY(src,dst)) WITHOUT ROWID;
CREATE TABLE result(src TEXT,dst TEXT,kind TEXT,body BLOB);
CREATE INDEX ordered ON result(src,dst,kind);
"#;

pub(crate) struct DiskGraph {
    // Close the database before removing its private directory.
    db: Connection,
    _dir: tempfile::TempDir,
    previous: Option<String>,
    count: usize,
    duplicate: bool,
    conflict: bool,
    hash: Sha256,
    control: ExecutionControl,
    armed: bool,
}

impl DiskGraph {
    pub(crate) fn create(parent: &Path, limit: Option<u64>) -> Result<Self> {
        let mut builder = tempfile::Builder::new();
        builder.prefix(".reason-graph-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let dir = builder
            .tempdir_in(parent)
            .map_err(|e| RuntimeError::new("CAUSAL-STORAGE-001", e.to_string()))?;
        let db = Connection::open(dir.path().join("graph.db"))?;
        // The scratch database is discarded on every exit. It never needs
        // rollback, a WAL, a memory mapping or a durable commit.
        db.execute_batch(
            "PRAGMA page_size=4096; PRAGMA cache_size=-256; PRAGMA mmap_size=0;
            PRAGMA journal_mode=OFF; PRAGMA synchronous=OFF; PRAGMA temp_store=FILE;",
        )?;
        if let Some(bytes) = limit {
            if bytes < PAGE {
                return Err(RuntimeError::new(
                    "CAUSAL-STORAGE-002",
                    "graph limit is less than one page",
                ));
            }
            db.pragma_update(None, "max_page_count", (bytes / PAGE).min(4294967294))?;
        }
        db.execute_batch(INIT)?;
        Ok(Self {
            db,
            _dir: dir,
            previous: None,
            count: 0,
            duplicate: false,
            conflict: false,
            hash: Sha256::new().chain_update(b"["),
            control: ExecutionControl::default(),
            armed: false,
        })
    }

    pub(crate) fn bytes(&self) -> Result<u64> {
        Ok(self
            .db
            .query_row("PRAGMA page_count", [], |r| r.get::<_, u64>(0))?
            * PAGE)
    }

    pub(crate) fn arm(&mut self, control: &ExecutionControl) {
        if !self.armed {
            self.control = control.clone();
            let stop = control.clone();
            self.db
                .progress_handler(1000, Some(move || stop.check().is_err()));
            self.armed = true;
        }
    }

    pub(crate) fn observe(&mut self, row: &CausalObservation, merge: bool) -> Result<bool> {
        self.control.check()?;
        let body = serde_json::to_vec(row).unwrap();
        let id = &row.ru_id;
        let inserted = self
            .db
            .prepare_cached("INSERT OR IGNORE INTO nodes VALUES(?,?)")?
            .execute(params![id, &body])?;
        if inserted == 0 {
            if merge {
                self.conflict |= self.db.query_row(
                    "SELECT body<>? FROM nodes WHERE id=?",
                    params![&body, id],
                    |r| r.get::<_, bool>(0),
                )?;
                return Ok(false);
            }
            self.duplicate = true;
            self.db
                .execute("UPDATE nodes SET body=? WHERE id=?", params![&body, id])?;
        }
        if let Some(prev) = &self.previous {
            self.db
                .prepare_cached("INSERT OR IGNORE INTO pairs VALUES(?,?,0)")?
                .execute(params![prev, id])?;
            self.hash.update(b",");
        }
        self.hash.update(body);
        self.count += 1;
        self.previous = Some(id.clone());
        let mut produce = self
            .db
            .prepare_cached("INSERT OR IGNORE INTO producers VALUES(?,?)")?;
        for key in &row.produces {
            produce.execute(params![key, id])?;
        }
        let mut need=self.db.prepare_cached("INSERT OR IGNORE INTO needs VALUES(?1,?2,?3,EXISTS(SELECT 1 FROM producers WHERE k=?1))")?;
        for key in row.requires.iter().chain(row.requires_any.iter().flatten()) {
            need.execute(params![key, id, false])?;
        }
        for key in &row.blocked_by {
            need.execute(params![key, id, true])?;
        }
        Ok(true)
    }

    fn store(&self, row: &CausalRelation) -> Result<()> {
        self.db
            .prepare_cached("INSERT INTO result VALUES(?,?,?,?)")?
            .execute(params![
                row.source_ref,
                row.target_ref,
                row.relation_kind,
                serde_json::to_vec(row).unwrap()
            ])?;
        Ok(())
    }

    fn diagnostics(&self, trace: &mut CausalTrace) -> Result<()> {
        if self.duplicate {
            trace.diagnostics.push("CAUSAL-001");
        }
        // Match first appearance in the request, after late producers resolved.
        let mut sql = self.db.prepare(
            "SELECT k='' FROM needs WHERE blocked=0 AND (k='' OR available=0) ORDER BY rowid",
        )?;
        let mut rows = sql.query([])?;
        while let Some(row) = rows.next()? {
            let code = if row.get::<_, bool>(0)? {
                "CAUSAL-002"
            } else {
                "CAUSAL-003"
            };
            if !trace.diagnostics.contains(&code) {
                trace.diagnostics.push(code);
            }
        }
        Ok(())
    }

    fn evaluate_pairs(
        &self,
        config: &CausalConfig,
        trace: &mut CausalTrace,
        file: &mut TraceFile,
        suppress: bool,
    ) -> Result<()> {
        let mut pairs = self
            .db
            .prepare("SELECT src,dst,flags FROM pairs ORDER BY src,dst")?;
        let mut rows = pairs.query([])?;
        let mut edges = self
            .db
            .prepare("SELECT k FROM edges WHERE src=? AND dst=?")?;
        let mut node = self.db.prepare("SELECT body FROM nodes WHERE id=?")?;
        let mut available = self
            .db
            .prepare("SELECT k FROM needs WHERE id=? AND available=1")?;
        let mut load = |id: &str| -> Result<CausalObservation> {
            let body: Vec<u8> = node.query_row([id], |r| r.get(0))?;
            serde_json::from_slice(&body).map_err(corrupt)
        };
        while let Some(pair) = rows.next()? {
            self.control.check()?;
            let (src, dst, flags): (String, String, u8) =
                (pair.get(0)?, pair.get(1)?, pair.get(2)?);
            if flags == 0 {
                self.store(&temporal_relation(0, &src, &dst))?;
                continue;
            }
            let mut candidate = Candidate {
                required: flags & 1 != 0,
                blocked: flags & 2 != 0,
                ..Candidate::default()
            };
            let mut links = edges.query(params![src, dst])?;
            while let Some(link) = links.next()? {
                candidate.evidence.insert(link.get(0)?);
            }
            let source = load(&src)?;
            let target = load(&dst)?;
            let mut present = BTreeSet::new();
            let metrics = &mut trace.metrics;
            metrics.causal_candidate_count += 1;
            if config.mode.counterfactual()
                && metrics.counterfactual_run_count < config.max_counterfactual_runs as u64
            {
                let mut keys = available.query([&dst])?;
                while let Some(row) = keys.next()? {
                    present.insert(row.get::<_, String>(0)?);
                }
            }
            let (relation, probe) = evaluate_pair(
                &source,
                &target,
                &candidate,
                config,
                metrics,
                &mut trace.diagnostics,
                |k| present.contains(k),
            );
            if relation.relation_kind == "CAUSES" && relation.status == "CONFIRMED" {
                self.db
                    .prepare_cached("INSERT INTO direct VALUES(?,?)")?
                    .execute(params![src, dst])?;
            }
            self.store(&relation)?;
            if let Some(mut probe) = probe {
                if suppress {
                    probe.runtime_ns = 0;
                }
                file.append("causal_trace.counterfactuals", &probe, 0)?;
            }
        }
        Ok(())
    }

    // Resume each adjacency cursor by key. A wide frontier never creates
    // a stack of pending siblings or copies of their visited sets.
    fn traverse(&self, max_depth: usize, trace: &mut CausalTrace) -> Result<()> {
        if max_depth == 0 {
            return Ok(());
        }
        let mut roots = self
            .db
            .prepare("SELECT DISTINCT src FROM direct ORDER BY src")?;
        let mut next = self
            .db
            .prepare("SELECT dst FROM direct WHERE src=? AND dst>? ORDER BY dst LIMIT 1")?;
        let mut first = self
            .db
            .prepare("SELECT dst FROM direct WHERE src=? ORDER BY dst LIMIT 1")?;
        let mut insert = self.db.prepare(
            "INSERT INTO indirect VALUES(?,?,?) ON CONFLICT(src,dst)
            DO UPDATE SET depth=min(depth,excluded.depth)",
        )?;
        let mut roots = roots.query([])?;
        while let Some(root) = roots.next()? {
            let source: String = root.get(0)?;
            let mut stack = vec![(source.clone(), None::<String>)];
            while !stack.is_empty() {
                self.control.check()?;
                let depth = stack.len();
                let (current, after) = stack.last_mut().unwrap();
                let target: Option<String> = if let Some(last) = after.as_ref() {
                    next.query_row(params![*current, last], |r| r.get(0))
                        .optional()?
                } else {
                    first
                        .query_row([current.as_str()], |r| r.get(0))
                        .optional()?
                };
                let Some(target) = target else {
                    stack.pop();
                    continue;
                };
                *after = Some(target.clone());
                trace.metrics.causal_traversal_count += 1;
                trace.metrics.causal_max_depth = trace.metrics.causal_max_depth.max(depth as u64);
                if stack.iter().any(|(id, _)| id == &target) {
                    if !trace.diagnostics.contains(&"CAUSAL-CYCLE-001") {
                        trace.diagnostics.push("CAUSAL-CYCLE-001");
                    }
                    continue;
                }
                if depth >= 2 {
                    insert.execute(params![source, target, depth])?;
                }
                if depth < max_depth {
                    stack.push((target, None));
                }
            }
        }
        let mut missing = self.db.prepare(
            "SELECT src,dst,depth FROM indirect i WHERE NOT EXISTS
            (SELECT 1 FROM pairs p WHERE p.src=i.src AND p.dst=i.dst)",
        )?;
        let mut rows = missing.query([])?;
        while let Some(row) = rows.next()? {
            self.control.check()?;
            self.store(&indirect_relation(row.get(0)?, row.get(1)?, row.get(2)?))?;
            trace.metrics.causal_confirmed_count += 1;
        }
        Ok(())
    }

    pub(crate) fn finish(
        &self,
        bridge: &mut CausalBridgeProjection,
        config: &CausalConfig,
        state: &[CausalRelation],
        file: &mut TraceFile,
        suppress: bool,
    ) -> Result<CausalTrace> {
        let started = Instant::now();
        let mut trace = empty_trace(started);
        bridge.observation_count = self.count;
        bridge.metrics.causal_bridge_observation_count = self.count as u64;
        bridge.observation_hash = format!(
            "sha256:{:x}",
            self.hash.clone().chain_update(b"]").finalize()
        );
        if self.conflict {
            bridge.diagnostics.push("CAUSAL-BRIDGE-006".into());
        }
        if config.mode != CausalMode::Off {
            self.diagnostics(&mut trace)?;
            self.evaluate_pairs(config, &mut trace, file, suppress)?;
            self.traverse(config.max_causal_depth, &mut trace)?;
        }
        for relation in state {
            self.control.check()?;
            self.store(relation)?;
        }
        let mut ordered = self
            .db
            .prepare("SELECT body FROM result ORDER BY src,dst,kind,rowid")?;
        let mut rows = ordered.query([])?;
        let mut hash = RelationHash::new();
        let mut ordinal = 0u64;
        while let Some(row) = rows.next()? {
            self.control.check()?;
            let data: Vec<u8> = row.get(0)?;
            let mut relation: Value = serde_json::from_slice(&data).map_err(corrupt)?;
            ordinal += 1;
            relation["id"] = json!(format!("causal-relation:{ordinal:08}"));
            hash.fields(&[
                &relation["source_ref"],
                &relation["target_ref"],
                &relation["relation_kind"],
                &relation["dependency"],
                &relation["necessity"],
                &relation["sufficiency"],
                &relation["status"],
            ]);
            file.append("causal_trace.relations", &relation, 0)?;
        }
        trace.hashes.insert("causal_relation_hash", hash.finish());
        let metrics = &mut trace.metrics;
        metrics.causal_evaluation_ns = started.elapsed().as_nanos() as u64;
        metrics.cost_per_intervention_ns = metrics
            .counterfactual_runtime_ns
            .checked_div(metrics.counterfactual_run_count)
            .unwrap_or(0);
        Ok(trace)
    }
}

fn corrupt(error: serde_json::Error) -> RuntimeError {
    RuntimeError::new("CAUSAL-STORAGE-001", format!("invalid graph row: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_waiting_requirements_before_finalization() {
        let parent = tempfile::tempdir().unwrap();
        let mut graph = DiskGraph::create(parent.path(), None).unwrap();
        let input = |v: Value| serde_json::from_value::<CausalObservation>(v).unwrap();
        graph
            .observe(
                &input(json!({"ru_id":"consumer","requires":["x"],"blocked_by":["y"]})),
                false,
            )
            .unwrap();
        let status = |g: &DiskGraph| -> (u64, u64) {
            g.db.query_row(
                "SELECT (SELECT count(*) FROM needs WHERE available=1),
                coalesce((SELECT flags FROM pairs WHERE src='producer' AND dst='consumer'),0)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap()
        };
        assert_eq!(status(&graph), (0, 0));
        graph
            .observe(&input(json!({"ru_id":"producer","produces":["x"]})), false)
            .unwrap();
        assert_eq!(status(&graph), (1, 1));
        graph
            .observe(
                &input(json!({"ru_id":"producer","produces":["x","y"]})),
                false,
            )
            .unwrap();
        assert_eq!(status(&graph), (2, 3));
        drop(graph);
        assert!(parent.path().read_dir().unwrap().next().is_none());
    }
}
