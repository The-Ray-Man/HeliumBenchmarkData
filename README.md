# helium-benchmark

Benchmark suites (`suites`) for [Helium](https://github.com/viperproject/helium), Silicon and rustc, the runner that measures them, and a Postgres + Grafana setup that stores the results and shows them in dashboards. CI benchmarks every Helium commit on main and every pull request with it.

## Layout

- `suites/<suite>/<family>/<test>.vpr` – benchmark programs. `suites/README.md` says where each suite comes from and under which licence.
- `generation/` – generators for the `scaling` suite (`scaling/gen_*.py`), and `subsample_suite.py`, which built `cratesTop100Split800` from `cratesTop100Split2000` (800 evenly spaced files, copied unchanged so their Silicon and rustc results are reused). CI benchmarks `cratesTop100Split800`; `cratesTop100Split2000` is deactivated, and its Helium runs stay under that suite name.
- `db/schema.sql` – results schema (`db/bench_ci_role.sql` adds the restricted role CI connects as): `rust_metrics` and `viper_metrics` (metrics per file, keyed by the file's sha256), and `helium_runs`, `silicon_runs`, `rustc_runs` (one row per execution of that backend on a file, with backend-specific metric columns), and `z3_query_logs`, `z3_queries`, `z3_query_shapes` (the Z3 queries Helium asked, see [Z3 queries](#z3-queries)).
- `runner/` – the benchmark runner (a single Rust crate). `runner/suite.example.json` describes every suite and family and how to run them (see [Suite configuration](#suite-configuration)).
  - `runner/src/db/` – database access: the SeaORM entities for `db/schema.sql` (`entities/`, generated), connecting (`connection.rs`, reads `DATABASE_URL`, defaulting to the compose Postgres), metric lookups (`queries.rs`), and the writes that insert or overwrite a row (`upserts.rs`).
  - `runner/src/file_analyzer/` – static metrics of `.rs` and `.vpr` files.
- `compose.yaml` – Postgres, Grafana and pgAdmin (`pgadmin/servers.json` preconfigures the server). `compose.ci.yaml` adds the CI benchmark machine's GitHub runner (see [Benchmark machine](#benchmark-machine)).
- `grafana/` – Grafana provisioning (Postgres data source) and dashboards (`grafana/dashboards/*.json`).
  - `helium-stats.json` – one base Helium commit against several heads: coverage and soundness, speedup by phase (including the Z3 timings in `helium_runs.meta`) and between every pair, verdicts per file. Branches and pull requests come live from GitHub through the Infinity plugin (`grafana/provisioning/datasources/github.yaml`; unauthenticated GitHub allows 60 requests per hour, the file says how to add a token). File names link to this repository on GitHub.
  - `helium-performance.json` – one Helium version against Silicon on one, several or all suites, with the files split into groups (by suite, by family, by number of Z3 queries, or with / without a Viper feature such as `Seq`, quantified permissions or fold/unfold) and filtered by feature, size and Silicon time: files and verdict agreement per group, speedup (geometric mean, percentiles, distribution), speedup with and without each feature, where Helium spends its time (phases, verifier activity, Z3, counters), Z3 queries (count, answers, time per query), how slower files differ from faster ones, and the files where Helium is slower than Silicon. Speedups count only files where both reach the same verdict.
  - `helium-file-performance.json` – where one Helium version spent its time on one file: phases and every timed verifier activity (rule search / application / rebuilding, graph kinds, Z3), time per member and per rewrite rule, Z3 queries and verifier counters, each next to the median, mean and percentile over the file's suite, and, for files whose Z3 queries were logged, every logged query by origin and by shape. Opened from the slower-files table in Helium Performance.
  - `helium-rules.json` – Helium E-Graph: what happens in Helium's e-graphs for two Helium versions (base and head, by default the newest main commit and the main commit before it) on one or more suites (default: all). Mean peak e-graph size (`egraph_nodes_peak`, `egraph_classes_peak`), scratch-graph clones, and every verifier counter (saturations, probes, prover decisions, time per step and per graph) as mean, median and max per file; a histogram of peak e-graph sizes, and the files whose peak e-graph changed most or is largest (linking to Helium File Performance). Below, the rewrite rules: search + apply time and applications per rule (`rule_timing`, `per_rule`), what changed and by how much, and for one rule the files where its time changed most. Only files both versions ran are compared (identified by content), by default only those that ended the same way. Program-specific rules (`fn-<function>`, `proj-N`, `accessor-N`, …) can be grouped into one rule per kind so they compare across files.
  - `helium-file.json` – one benchmark file: Helium's verdict per method, function and predicate next to Silicon's, with the code coloured by where they differ. Helium's per-member results (`helium_runs.members`) exist only for runs recorded since the runner stores them, and the source (`viper_sources`) for files `runner index` / `bench` have stored. Opened from the "details" links in Helium Stats' file tables.
  - `benchmark-runs.json` – the Helium commits CI benchmarked, by branch: whether each is running or complete, and for the running one its progress, speed against main and an estimate of the remaining time.
  - `benchmark-statistics.json` – the benchmarks themselves: per suite and family, distributions of the static file metrics (`viper_metrics`, `rust_metrics`).
  - `helium-z3.json` – how Helium versions use Z3: how many files send it queries, how many queries, and the time per file in each Z3 phase (`helium_runs.meta`).
  - `helium-z3-queries.json` – the logged Z3 queries of one Helium version across all logged files (`z3_query_logs`, `z3_queries`, see [Z3 queries](#z3-queries)): where they come from, which query shapes cost the most Z3 time, which Z3 never proves (candidates for queries not to ask), how much of the resource limit the answers used, whether the retry with the program's quantifiers pays off, every query of one shape, and the details of one proof obligation (the constructs and query shapes that reach it, its files). Shapes and files link to Helium File Performance and back.
  - `scaling.json` – Helium, Silicon and rustc on one scaling family over one knob (absolute, relative to each backend's smallest value, and the best-fitting linear / polynomial / exponential curve). Knob values are the numbers in the test name; their names live in the hidden `knobmap` variable, copied from the scaling families' `knobs` in `runner/suite.example.json`, so update it when a family is added.

## Quick start

```bash
docker compose up -d
```

- Grafana: http://localhost:3000 (admin / admin unless `GRAFANA_ADMIN_USER` / `GRAFANA_ADMIN_PASSWORD` are set)
- Postgres: `postgres://helium:helium@localhost:5432/helium_bench` (user / password from `POSTGRES_USER` / `POSTGRES_PASSWORD`)
- pgAdmin: http://localhost:5050 (admin@example.com / admin unless `PGADMIN_EMAIL` / `PGADMIN_PASSWORD` are set); the `helium-bench` server is preconfigured, it asks for the Postgres password on first connect. From another machine, tunnel it: `ssh -L 5050:localhost:5050 <bench-host>`.

`db/schema.sql` is applied when the Postgres volume is first created. After changing the schema, recreate the database (this deletes all results) and regenerate the entities:

```bash
docker compose down -v && docker compose up -d
cd runner
sea-orm-cli generate entity -u postgres://helium:helium@localhost:5432/helium_bench -o src/db/entities --with-copy-enums
```

To keep existing results, change the existing database with an idempotent SQL script instead (`ALTER TABLE … ADD COLUMN IF NOT EXISTS …`), and make the same change in `db/schema.sql`, so a fresh database ends up the same:

```bash
docker compose exec -T postgres psql -v ON_ERROR_STOP=1 -U helium -d helium_bench < change.sql
```

Such scripts are kept in `db/migrations/` (e.g. `004_z3_queries.sql`, which adds the Z3 query tables); each says in its header how to apply it.

A change that adds `viper_metrics` / `rust_metrics` columns needs no backfill: the runner re-measures every file whose row has a NULL column on its next pass.

The CLI's major version must match the `sea-orm` dependency (`cargo install sea-orm-cli@2.0.4`). Generation overwrites only `src/db/entities/`; the rest of the `db` module is hand-written and re-exports the entities, so both `db::rustc_runs` and `db::entities::rustc_runs` work.

Example query:

```sql
SELECT suite, family, test, percentile_cont(0.5) WITHIN GROUP (ORDER BY wall_s) AS median_s,
       max(egraph_nodes_peak) AS nodes
FROM helium_runs
WHERE status = 'VERIFIED'
GROUP BY suite, family, test ORDER BY median_s DESC;
```

`docker compose down -v` deletes all results, Grafana's state (users, UI-made dashboards) and the database.

## Suite configuration

The runner reads a suite configuration: which tools to run, how often, and which suites. `runner/suite.example.json` is the template. Copy it to `runner/suite.local.json` (git-ignored) and adapt it to your machine:

```bash
cp runner/suite.example.json runner/suite.local.json
```

Relative paths are resolved against the folder of the config file (`runner/`). The config is the only source of settings: there are no defaults for required fields and no overrides. When it is loaded, before anything runs, every required field must be present, every path must exist (Helium's `target_dir` is created by cargo), and every family `pattern` must be a valid regex.

| Field | Required | Meaning |
|---|---|---|
| `rustc_toolchain` | no | rustup toolchain for `rustc` and for rebuilding Helium (e.g. `nightly-2026-08-19`); omitted uses `rust-toolchain.toml` / rustup's default |
| `java` | yes | Java command; a bare name is looked up on `PATH` |
| `silicon.jar` | yes | Silicon's fat jar (`sbt assembly` in the Silicon repo) |
| `silicon.jvm_args` | yes | JVM arguments, e.g. `["-Xss128m"]` |
| `silicon.args` | yes | extra Silicon arguments for every file (`[]` for none) |
| `silicon.warm.corpus` | yes | directories whose `.vpr` files warm up each new JVM before measuring, e.g. Silicon's and Silver's `src/test/resources` |
| `silicon.warm.warmup_s` | yes | seconds of warm-up per JVM |
| `silicon.warm.file_timeout_s` | yes | Silicon `--timeout` per warm-up file |
| `helium.crate` | yes | Helium's crate; `verify` is rebuilt there with `cargo build --release` before measuring |
| `helium.start_commit` | yes | first commit on Helium's `main` that CI benchmarks (full hash); `runner sync` keeps every main commit from it on |
| `helium.target_dir` | yes | cargo target dir for that build, e.g. `<crate>/target`, or a folder outside the checkout to keep the build cache. Always passed as `--target-dir`, so a `CARGO_TARGET_DIR` in the environment does not redirect the build |
| `suites_dir` | yes | folder with one subfolder per suite, e.g. `../suites` |
| `repeat_runs` | yes | measured runs per benchmark (at least 1) |
| `warmup_runs` | yes | untimed runs per benchmark before the measured ones (`0` for none) |
| `timeout` | no (no limit) | seconds after which a run is killed |
| `suites` | yes | the benchmark suites, see below |

Each suite has a `name` (its folder under `suites/`), `activated` (`false` skips the suite without removing it), and an optional `description` and `tags`. `families` is optional; without it the suite is flat. Each family has a `name` (its subfolder), an optional `description`, and optionally a `pattern`: a regex whose named groups, listed in `knobs`, extract knob values from the file name (e.g. `depth_d(?P<depth>\d+)` for `depth_d3`).

### Z3 queries

A Helium build with query logging (`SILVER_OXIDE_Z3_LOG`, Helium's `src/verify/z3/log.rs`) writes one JSON line per query its Z3 rung runs: where it came from (member, block, instruction, construct, obligation), Z3's verdict, its cost (time, `rlimit` used), and the query `[pc] |- goal` at three levels of abstraction (`l2`, `l3`, `l4`). The runner stores these lines for every file, once per Helium build and file:

1. Every Helium warm-up run writes the log. The warm-up is untimed and happens anyway, so logging costs no extra run and never slows down a timed one.
2. After the timed runs are stored, the runner stores whatever log the warm-up wrote. A file without a warm-up (`warmup_runs` is `0`, or its timed runs were stored by an earlier run) has no log and gets no row; so does a file without Z3 queries, and every file of a Helium build without query logging.

`z3_query_logs` has a row per logged file with totals and the file's `z3_timing` stats from its timed runs (medians over the iterations), `z3_queries` a row per query, and `z3_query_shapes` the query texts, each once (about 2 kB each on disk, and consecutive builds ask mostly the same queries). `reasons` is empty in rows logged since every file is logged; older rows say which threshold selected the file.

A build of all CI suites logs about 50,000–65,000 queries (about 30 MB, most query texts being stored already).

Example query, the query shapes of one build that Z3 most often could not decide:

```sql
SELECT s.l4, count(*) AS queries, count(DISTINCT l.vpr_sha256) AS files,
       count(*) FILTER (WHERE q.verdict = 'unknown') AS unknown,
       sum(q.build_s + q.solve_s) AS z3_s, sum(q.rlimit_used) AS rlimit_used
FROM z3_query_logs l
JOIN z3_queries q ON q.log_id = l.id
JOIN z3_query_shapes s USING (shape)
WHERE l.backend_version = $commit AND NOT l.dirty
GROUP BY s.l4 ORDER BY unknown DESC, z3_s DESC;
```

`runner/suite.ci.json` is the config of the CI benchmark machine: every suite, with that machine's fixed paths (`/opt/bench/...`) and the Helium checkout next to this repository's.

## Command line

`runner` without a subcommand is `runner bench`, so `cargo run` in `runner/` measures with `./suite.local.json`. `--config <file>` uses another config, e.g. `cargo run --release -- bench --config suite.ci.json`.

### Indexing

```bash
runner index [--config <file>]
```

Stores the static metrics (`rust_metrics`, `viper_metrics`) of every benchmark file of the activated suites, like `bench` does before measuring, but sets up and runs no tool. Files whose rows are complete are skipped, so it is also the quick way to fill a column a migration added.

### CI mode

```bash
runner bench --config suite.ci.json --ci --run-id gh-<run id>-<attempt> --helium-commit <full sha> [--github-run-url <url>] [--pr <number>]
```

- Registers `--helium-commit` in `bench_targets` (see below) before anything else, unless it already is: as a head of PR `--pr`, or as a main commit without it. So a run's rows always have a target, also when it fails or is cancelled.
- Checks out `--helium-commit` (fetched from `origin` if missing) in `helium.crate`, with its submodules, and builds it. Refuses when the checkout has local changes to tracked files, and fails unless `verify --version` then reports exactly that commit.
- Records the run in `bench_runs`, which makes its rows CI-owned. The row is inserted as `RUNNING` (a taken `--run-id` fails), and ends as `COMPLETE` once every benchmark was gone through, whatever the verification results; `FAILED` if the runner crashes midway; `CANCELLED` on Ctrl-C / SIGTERM (what GitHub Actions sends on cancel).
- A file is skipped only when CI-owned runs of the same commit already measured it, so a run of the same commit on another machine does not count. A re-run of a cancelled or failed commit measures only what is missing. A timeout ends a file's measurement after one run, so a re-run measures Helium's timed-out files again. Silicon and rustc runs are shared as before: they don't depend on Helium's commit, and a file one of them timed out on (with the same build) is skipped like a measured one, here and outside CI mode.

### What CI records per commit

CI-owned runs are never deleted: runs of every commit CI benchmarked are kept, also after their PR is closed (merged or not). `bench_targets` records what each commit was benchmarked for: one row per main commit, and one per PR and head with the PR's number (a push to a PR adds a head; earlier heads stay). `closed_at` marks the targets of a closed PR; the dashboards show them as `PR #<number> (closed)`. Whether the PR was merged is not recorded, since the Helium workflow does not pass it on. Everything is driven by the GitHub workflow, nothing is run by hand:

- `bench --ci` on a push to main registers the pushed commit as a main target; on a PR (`--pr <number>`), its head as a target of that PR, and reopens the PR's targets if it was closed (GitHub benchmarks a reopened PR). Targets registered this way have no `main_position`.
- When a PR is closed (merged or not), `runner close-pr --pr <number>` sets `closed_at` on all its targets. Its runs and targets are kept. With squash and merge the squash commit is a new main commit, which the push to main benchmarks.

```bash
runner close-pr --pr 12
runner sync --config suite.ci.json --pr 12=<head sha> --pr 15=<head sha>
```

- `close-pr` (needs only `DATABASE_URL`) marks a closed PR's targets closed.
- `sync` is not part of the workflow. It adds a target for every main commit and every open PR head that has none, so runs from before `bench` registered targets get one. It fetches `main` from `origin` in `helium.crate` (the working tree is not touched) and takes its commits from `helium.start_commit` on, following first parents; the open PRs come from GitHub (`--pr`, one per PR). It sets `main_position` of the main commits, reopens the PRs given and marks every other PR closed, and prints the targeted commits without a `COMPLETE` run, one per line on stdout: main commits oldest first, then PR heads. It deletes nothing, and fails, changing nothing, if the start commit is not on `origin/main`.
- The runner reads and writes `bench_targets.closed_at`. A database created before that column was added needs `ALTER TABLE bench_targets ADD COLUMN IF NOT EXISTS closed_at TIMESTAMPTZ;` before this runner is built.

## Benchmark machine

CI benchmarks run on a self-hosted GitHub Actions runner (label `bench`) that runs in a container next to Postgres and Grafana, so jobs see only the image and its mounts, never the host. `ci-runner/Dockerfile` is its image: Ubuntu, the GitHub runner, rustup with Helium's pinned nightly, a JDK, and Z3 for Silicon. These versions are part of what is measured; change them there deliberately. `compose.ci.yaml` adds it to `compose.yaml`. Use a Linux host: on Windows and macOS, Docker runs inside a VM, which adds noise.

One-time setup:

1. A Helium checkout and a Silicon checkout with its jar built (`sbt assembly`), by default next to this repository (`../helium`, `../silicon`). They are mounted at the paths in `runner/suite.ci.json` (`/opt/bench/...`), Silicon read-only.
2. `.env` next to `compose.yaml` (git-ignored; `.env.example` lists every setting):

   ```
   DATABASE_URL=postgres://bench_ci:<a new password>@postgres:5432/helium_bench
   RUNNER_TOKEN=<registration token>
   # only when the checkouts are elsewhere:
   HELIUM_DIR=/srv/helium
   SILICON_DIR=/srv/silicon
   ```

   The token comes from the Helium repo's Settings > Actions > Runners > New self-hosted runner, and is valid for an hour. It is only needed for the first start, which registers the runner; remove it afterwards. `RUNNER_NAME` (default `bench`) and `RUNNER_URL` (default the Helium repo) can be set there too.
3. Start the database, create the role CI connects as (it can read and write rows, but not change tables), then the runner:

   ```bash
   docker network create net
   docker compose up -d postgres
   docker compose exec -T postgres psql -v ON_ERROR_STOP=1 -U helium -d helium_bench -v password='<the password in DATABASE_URL>' < db/bench_ci_role.sql
   docker compose -f compose.yaml -f compose.ci.yaml up -d --build
   ```

   The runner shares the network `net` with Postgres only. On this machine, pass the same `-f` files to every `docker compose` command, or set `COMPOSE_FILE` in `.env` (see `.env.example`): a plain `docker compose up -d` recreates Postgres without `net`, and CI then fails with "failed to lookup address information".

4. Settings > Actions > Runners shows the runner as Idle.

Volumes keep the registration, the job workspace and the build caches across restarts and image rebuilds. To register again, remove the `runner-home` volume and start with a new `RUNNER_TOKEN`. Register exactly one runner with the label `bench`, so measurements never run in parallel. `cpuset` in `compose.ci.yaml` keeps the benchmarks on fixed cores (4–20); adapt it to the host's cores, or remove it.

## Licence

The repository's own code (runner, generators, dashboards, configuration) is licensed under the Mozilla Public License 2.0, see `LICENSE`. The benchmark programs in `suites/` keep the licences of the code they were derived from, see `suites/README.md`.
