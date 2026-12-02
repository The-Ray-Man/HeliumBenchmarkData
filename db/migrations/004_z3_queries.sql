-- Z3 queries: what Helium's Z3 rung was asked, for the files where Z3 matters
-- (README, "Z3 queries"). The runner fills these tables when the suite config
-- sets `helium.z3_log`.
--
-- Only adds tables, so every existing row is kept. Nothing is backfilled: a
-- file is logged when the runner next measures it with a Helium build that
-- writes the query log.
--
-- Apply to an existing database (idempotent), as the owner of the tables:
--
--   docker compose exec -T postgres psql -v ON_ERROR_STOP=1 -1 -U helium -d helium_bench < db/migrations/004_z3_queries.sql
--
-- Apply it before a runner with `helium.z3_log` set runs against the
-- database; otherwise every file logs an error. The bench_ci role
-- (db/bench_ci_role.sql), where it exists, gets its grants on the new tables
-- through the owner's default privileges. A fresh database gets these from
-- db/schema.sql.

CREATE TABLE IF NOT EXISTS z3_query_logs (
    id                  BIGINT        GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    backend_version     VARCHAR       NOT NULL,    -- = helium_runs.backend_version
    dirty               BOOLEAN       NOT NULL,    -- = helium_runs.dirty
    vpr_sha256          VARCHAR       NOT NULL REFERENCES viper_metrics,
    run_id              VARCHAR       NOT NULL,    -- benchmark run that logged it (= helium_runs.run_id)
    logged_at           TIMESTAMPTZ   NOT NULL,
    status              run_status    NOT NULL,    -- outcome of the logging run; TIMED_OUT keeps the lines written before the kill
    log_schema          INTEGER,                   -- the log lines' `schema`; NULL if no lines

    -- why the file was picked, from its timed runs (medians over iterations)
    reasons             VARCHAR[]     NOT NULL,    -- any of 'z3_time', 'z3_share', 'unknown'
    z3_s                DOUBLE PRECISION,          -- z3_timing build + solve + init
    self_s              DOUBLE PRECISION,          -- Helium's own total
    z3_calls            BIGINT,
    z3_unknown          BIGINT,

    -- totals of the logged queries, so file-level panels need no aggregate
    queries             INTEGER       NOT NULL,
    unsat               INTEGER       NOT NULL,
    sat                 INTEGER       NOT NULL,
    unknown             INTEGER       NOT NULL,

    UNIQUE (backend_version, dirty, vpr_sha256)
);

-- A query `[pc] |- goal` at three levels of abstraction (see Helium's
-- src/verify/z3/log.rs): l2 keeps function and type names, l3 replaces the
-- program-specific ones by their role, l4 is l3 cut off at depth 3. l2
-- determines the others, so its hash is the key. Group by l3 or l4 to find
-- query shapes that recur across files.
CREATE TABLE IF NOT EXISTS z3_query_shapes (
    shape               VARCHAR       PRIMARY KEY, -- sha256 of l2
    l2                  TEXT          NOT NULL,
    l3                  TEXT          NOT NULL,
    l4                  TEXT          NOT NULL
);

CREATE INDEX IF NOT EXISTS z3_query_shapes_l4 ON z3_query_shapes (l4);

-- One line of the query log, in the order Helium asked.
CREATE TABLE IF NOT EXISTS z3_queries (
    log_id              BIGINT        NOT NULL REFERENCES z3_query_logs ON DELETE CASCADE,
    seq                 INTEGER       NOT NULL,    -- 0-based position in the log

    -- origin
    unit_kind           VARCHAR,                   -- method, function, predicate, ...
    unit                VARCHAR,                   -- the member's name
    block               VARCHAR,
    inst_idx            INTEGER,
    inst                VARCHAR,
    construct           VARCHAR,
    obligation          VARCHAR       NOT NULL,

    -- outcome and cost
    verdict             VARCHAR       NOT NULL CHECK (verdict IN ('unsat', 'sat', 'unknown')),
    needs_foralls       BOOLEAN,                   -- only asked with the program's quantifiers
    retried             BOOLEAN,                   -- asked again with them after failing without
    build_s             DOUBLE PRECISION,
    solve_s             DOUBLE PRECISION,
    rlimit              BIGINT,                    -- per-check limit in force
    rlimit_used         BIGINT,                    -- deterministic cost, unlike the times

    -- the query
    pc_lits             INTEGER,
    shape               VARCHAR       REFERENCES z3_query_shapes,  -- NULL if the line had no l2
    extra               JSONB,                     -- fields of newer log schemas without a column

    PRIMARY KEY (log_id, seq)
);

CREATE INDEX IF NOT EXISTS z3_queries_shape ON z3_queries (shape);
