//! Helium's Z3 query log.
//!
//! A Helium build with query logging appends one JSON line per Z3 query to the
//! file named by `HELIUM_Z3_LOG`, in older builds `SILVER_OXIDE_Z3_LOG`
//! (Helium's `src/verify/z3/log.rs`).
//! Logging slows Helium down, so it is never on in a timed run. Instead:
//!
//! 1. Every Helium warm-up run gets both variables and writes the log. The
//!    warm-up is untimed and happens anyway, so logging costs no extra run.
//! 2. After the timed runs are stored, [`store_log`] stores whatever log the
//!    warm-up wrote in `z3_query_logs` / `z3_queries`, once per (build, file).
//!
//! No warm-up (no warm-up runs configured, or the file's timed runs were
//! stored earlier) means no log, and a build without query logging writes
//! none: such files get no row.

use std::path::{Path, PathBuf};

use chrono::Local;
use log::{debug, warn};
use sea_orm::ActiveValue::Set;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, DbErr, EntityTrait, FromQueryResult,
    PaginatorTrait, QueryFilter, Statement, TransactionTrait,
};
use serde_json::{Map, Value};

use super::helium::{run_status, BenchRun, Helium};
use super::{Measurement, RunContext};
use crate::db::{z3_queries, z3_query_logs, z3_query_shapes};
use crate::explorer::Benchmark;
use crate::utils::{hash_file, sha256};

/// The environment variables Helium reads the log's path from: the current name
/// and the one before Helium's PR 116. Both are always set; a build reads only
/// the one it knows.
pub const ENV: [&str; 2] = ["HELIUM_Z3_LOG", "SILVER_OXIDE_Z3_LOG"];

/// Rows per `INSERT` into `z3_queries`: 21 columns, well below Postgres's
/// 65535 bind parameters.
const CHUNK: usize = 1000;

/// Where Helium writes the log of the file being measured.
pub fn path(ctx: &RunContext) -> PathBuf {
    ctx.scratch.join("z3-queries.jsonl")
}

/// Remove the log at `path`, if any: Helium appends, so every run that writes
/// one starts from no file.
pub fn remove(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// What the timed runs of one build on one file say about Z3, for the
/// `z3_query_logs` row: medians of the times over the iterations, maxima of
/// the counts (which are deterministic).
#[derive(Debug, Clone, Default, PartialEq, FromQueryResult)]
pub struct Z3Summary {
    pub z3_s: Option<f64>,
    pub self_s: Option<f64>,
    pub calls: Option<i64>,
    pub unknown: Option<i64>,
}

impl Z3Summary {
    /// From the `helium_runs` rows of this build on this file. `z3_timing` has
    /// no column of its own, so it is read from `meta.stats`. Runs without it
    /// (timed out, crashed, or a Helium without the stats) do not count.
    async fn load<C: ConnectionTrait>(conn: &C, commit: &str, dirty: bool, vpr_sha256: &str) -> Result<Self, DbErr> {
        let sql = r#"
            SELECT percentile_cont(0.5) WITHIN GROUP (ORDER BY
                       (z->>'build')::float8 + (z->>'solve')::float8 + COALESCE((z->>'init')::float8, 0)) AS z3_s,
                   percentile_cont(0.5) WITHIN GROUP (ORDER BY self_s) AS self_s,
                   max((z->>'calls')::int8) AS calls,
                   max((z->>'unknown')::int8) AS unknown
            FROM helium_runs, LATERAL (SELECT meta->'stats'->'z3_timing' AS z) t
            WHERE backend_version = $1 AND dirty = $2 AND vpr_sha256 = $3 AND z IS NOT NULL"#;
        let stmt = Statement::from_sql_and_values(DbBackend::Postgres, sql, [commit.into(), dirty.into(), vpr_sha256.into()]);
        Ok(Self::find_by_statement(stmt).one(conn).await?.unwrap_or_default())
    }

}

/// One log, read: the rows for `z3_queries` (without `log_id`), the query
/// texts they refer to, and totals.
#[derive(Debug, Default)]
pub struct ParsedLog {
    /// The lines' `schema`, if they agree; `None` without lines.
    pub schema: Option<i32>,
    pub queries: Vec<z3_queries::ActiveModel>,
    /// `z3_query_shapes` rows by key, each once.
    pub shapes: std::collections::BTreeMap<String, z3_query_shapes::ActiveModel>,
    pub unsat: i32,
    pub sat: i32,
    pub unknown: i32,
    /// Lines that were not a JSON object with a known verdict, e.g. one cut
    /// off by a timeout.
    pub skipped: usize,
}

/// Read the lines Helium wrote. A line from another commit than `commit` is
/// kept but warned about: the log file is the runner's own, so it means
/// `verify --version` and the logging build disagree.
pub fn parse_log(text: &str, commit: &str) -> ParsedLog {
    let mut log = ParsedLog::default();
    let mut schemas = std::collections::BTreeSet::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let Ok(Value::Object(mut obj)) = serde_json::from_str::<Value>(line) else {
            log.skipped += 1;
            continue;
        };
        let verdict = take_str(&mut obj, "verdict");
        match verdict.as_deref() {
            Some("unsat") => log.unsat += 1,
            Some("sat") => log.sat += 1,
            Some("unknown") => log.unknown += 1,
            _ => {
                log.skipped += 1;
                continue;
            }
        }
        if let Some(s) = take_int(&mut obj, "schema") {
            schemas.insert(s as i32);
        }
        if let Some(c) = take_str(&mut obj, "commit")
            && c != commit
        {
            warn!("Z3 query log line from commit {c}, expected {commit}");
        }
        // Known from the run: which file, and whether the build was dirty.
        obj.remove("file");
        obj.remove("dirty");
        let shape = take_str(&mut obj, "l2").map(|l2| {
            let key = sha256(l2.as_bytes());
            let l3 = take_str(&mut obj, "l3").unwrap_or_default();
            let l4 = take_str(&mut obj, "l4").unwrap_or_default();
            log.shapes.entry(key.clone()).or_insert_with(|| z3_query_shapes::ActiveModel {
                shape: Set(key.clone()),
                l2: Set(l2),
                l3: Set(l3),
                l4: Set(l4),
            });
            key
        });
        let row = z3_queries::ActiveModel {
            seq: Set(log.queries.len() as i32),
            unit_kind: Set(take_str(&mut obj, "unit_kind")),
            unit: Set(take_str(&mut obj, "unit")),
            block: Set(take_str(&mut obj, "block")),
            inst_idx: Set(take_int(&mut obj, "inst_idx").map(|v| v as i32)),
            inst: Set(take_str(&mut obj, "inst")),
            construct: Set(take_str(&mut obj, "construct")),
            obligation: Set(take_str(&mut obj, "obligation").unwrap_or_default()),
            verdict: Set(verdict.unwrap_or_default()),
            needs_foralls: Set(take_bool(&mut obj, "needs_foralls")),
            retried: Set(take_bool(&mut obj, "retried")),
            build_s: Set(take_f64(&mut obj, "build_secs")),
            solve_s: Set(take_f64(&mut obj, "solve_secs")),
            rlimit: Set(take_int(&mut obj, "rlimit")),
            rlimit_used: Set(take_int(&mut obj, "rlimit_used")),
            pc_lits: Set(take_int(&mut obj, "pc_lits").map(|v| v as i32)),
            shape: Set(shape),
            // Fields of a newer schema stay with the row; nulls say nothing.
            extra: Set({
                obj.retain(|_, v| !v.is_null());
                (!obj.is_empty()).then(|| Value::Object(obj))
            }),
            ..Default::default()
        };
        log.queries.push(row);
    }
    if schemas.len() > 1 {
        warn!("Z3 query log mixes schemas {schemas:?}");
    }
    log.schema = schemas.into_iter().next_back();
    log
}

/// Remove `key` if it holds the type asked for; otherwise it stays for `extra`.
fn take<T>(obj: &mut Map<String, Value>, key: &str, f: impl FnOnce(&Value) -> Option<T>) -> Option<T> {
    let v = f(obj.get(key)?)?;
    obj.remove(key);
    Some(v)
}

fn take_str(obj: &mut Map<String, Value>, key: &str) -> Option<String> {
    take(obj, key, |v| v.as_str().map(String::from))
}

fn take_int(obj: &mut Map<String, Value>, key: &str) -> Option<i64> {
    take(obj, key, Value::as_i64)
}

fn take_f64(obj: &mut Map<String, Value>, key: &str) -> Option<f64> {
    take(obj, key, Value::as_f64)
}

fn take_bool(obj: &mut Map<String, Value>, key: &str) -> Option<bool> {
    take(obj, key, Value::as_bool)
}

/// Call after `helium`'s `measurements` of `bench` are stored (also when
/// there were none because the runs existed already). Stores the log the
/// warm-up wrote, if any, and removes it. Returns the number of queries
/// stored (0: no log, an empty one, or this build and file have one already).
pub async fn store_log(
    conn: &DatabaseConnection,
    helium: &Helium,
    run: &BenchRun,
    bench: &Benchmark,
    ctx: &RunContext,
    measurements: &[Measurement],
) -> Result<usize, DbErr> {
    let log_path = path(ctx);
    let result = store(conn, helium, run, bench, measurements, &log_path).await;
    // Never let one file's log be read for the next one.
    if let Err(e) = remove(&log_path) {
        warn!("{bench}: cannot remove {}: {e}", log_path.display());
    }
    result
}

async fn store(
    conn: &DatabaseConnection,
    helium: &Helium,
    run: &BenchRun,
    bench: &Benchmark,
    measurements: &[Measurement],
    log_path: &Path,
) -> Result<usize, DbErr> {
    let Ok(text) = std::fs::read_to_string(log_path) else {
        return Ok(0);
    };
    // The warm-up's outcome is that of the timed runs after it; without them
    // (they could not be stored) the log has no row to belong with.
    let (Some(first), Some(vpr)) = (measurements.first(), bench.viper.as_deref()) else {
        return Ok(0);
    };
    let (commit, dirty) = (helium.commit().to_string(), helium.dirty());
    let log = parse_log(&text, &commit);
    if log.skipped > 0 {
        warn!("{bench}: {} unreadable Z3 query log lines skipped", log.skipped);
    }
    if log.queries.is_empty() {
        return Ok(0);
    }

    let vpr_sha256 = hash_file(vpr).map_err(|e| DbErr::Custom(format!("cannot read {}: {e}", vpr.display())))?;
    let exists = z3_query_logs::Entity::find()
        .filter(z3_query_logs::Column::BackendVersion.eq(&commit))
        .filter(z3_query_logs::Column::Dirty.eq(dirty))
        .filter(z3_query_logs::Column::VprSha256.eq(&vpr_sha256))
        .count(conn)
        .await?;
    if exists > 0 {
        debug!("{bench}: Z3 queries already logged for this build");
        return Ok(0);
    }

    let summary = Z3Summary::load(conn, &commit, dirty, &vpr_sha256).await?;
    let n = log.queries.len();
    let header = z3_query_logs::ActiveModel {
        backend_version: Set(commit),
        dirty: Set(dirty),
        vpr_sha256: Set(vpr_sha256),
        run_id: Set(run.run_id.clone()),
        logged_at: Set(Local::now().fixed_offset()),
        status: Set(run_status(&first.outcomes.verdict)),
        log_schema: Set(log.schema),
        // Every file is logged; the column is from when files were selected.
        reasons: Set(vec![]),
        z3_s: Set(summary.z3_s),
        self_s: Set(summary.self_s),
        z3_calls: Set(summary.calls),
        z3_unknown: Set(summary.unknown),
        queries: Set(n as i32),
        unsat: Set(log.unsat),
        sat: Set(log.sat),
        unknown: Set(log.unknown),
        ..Default::default()
    };
    let txn = conn.begin().await?;
    // Query texts first (z3_queries refers to them); most exist already
    // from earlier builds.
    let mut shapes: Vec<_> = log.shapes.into_values().collect();
    while !shapes.is_empty() {
        let rest = shapes.split_off(shapes.len().min(CHUNK));
        z3_query_shapes::Entity::insert_many(shapes)
            .on_conflict_do_nothing_on([z3_query_shapes::Column::Shape])
            .exec(&txn)
            .await?;
        shapes = rest;
    }
    let log_id = z3_query_logs::Entity::insert(header).exec(&txn).await?.last_insert_id;
    let mut rows = log.queries;
    for row in &mut rows {
        row.log_id = Set(log_id);
    }
    while !rows.is_empty() {
        let rest = rows.split_off(rows.len().min(CHUNK));
        z3_queries::Entity::insert_many(rows).exec(&txn).await?;
        rows = rest;
    }
    txn.commit().await?;
    debug!("{bench}: logged {n} Z3 queries");
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lines_into_rows() {
        let text = concat!(
            r#"{"schema":2,"commit":"abc","dirty":false,"file":"a.vpr","unit_kind":"method","unit":"m","block":"b0","inst_idx":3,"inst":"exhale","construct":"exhale","obligation":"perm","verdict":"unknown","needs_foralls":false,"retried":true,"build_secs":0.5,"solve_secs":1.5,"rlimit":1500000,"rlimit_used":1499999,"pc_lits":2,"l2":"[?0] |- f(?0)","l3":"[?0] |- fn(?0)","l4":"[?0] |- fn(?0)","new_field":7}"#,
            "\n",
            r#"{"schema":2,"commit":"abc","unit_kind":null,"unit":null,"block":null,"inst_idx":null,"inst":null,"construct":null,"obligation":"assert","verdict":"unsat","rlimit_used":null}"#,
            "\n",
            r#"{"schema":2,"commit":"abc","verdict":"#,
            "\n"
        );
        let log = parse_log(text, "abc");
        assert_eq!((log.schema, log.queries.len(), log.skipped), (Some(2), 2, 1));
        assert_eq!((log.unsat, log.sat, log.unknown), (1, 0, 1));
        let q = &log.queries[0];
        assert_eq!(q.seq, Set(0));
        assert_eq!(q.verdict, Set("unknown".into()));
        assert_eq!(q.inst_idx, Set(Some(3)));
        assert_eq!(q.solve_s, Set(Some(1.5)));
        assert_eq!(q.rlimit_used, Set(Some(1_499_999)));
        let key = sha256(b"[?0] |- f(?0)");
        assert_eq!(q.shape, Set(Some(key.clone())));
        assert_eq!(log.shapes.len(), 1);
        assert_eq!(log.shapes[&key].l3, Set("[?0] |- fn(?0)".into()));
        assert_eq!(q.extra, Set(Some(serde_json::json!({"new_field": 7}))));
        let q = &log.queries[1];
        assert_eq!((q.seq.clone(), q.unit.clone(), q.shape.clone(), q.extra.clone()), (Set(1), Set(None), Set(None), Set(None)));
    }
}
