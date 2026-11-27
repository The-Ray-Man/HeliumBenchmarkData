-- The role the CI runner connects as (DATABASE_URL in .env, see README,
-- "Benchmark machine"). It can read, insert and update rows, but not delete
-- them or change tables: the runner never deletes anything, so neither can a
-- job on the benchmark machine.
--
-- Run as the owner of the tables, with the role's password as a psql variable:
--
--   docker compose exec -T postgres psql -v ON_ERROR_STOP=1 -U helium -d helium_bench \
--     -v password='<the password in DATABASE_URL>' < db/bench_ci_role.sql
--
-- Idempotent: running it again sets the password and the grants again.

SELECT format('CREATE ROLE bench_ci LOGIN PASSWORD %L', :'password')
WHERE NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'bench_ci') \gexec
ALTER ROLE bench_ci LOGIN PASSWORD :'password';

GRANT CONNECT ON DATABASE helium_bench TO bench_ci;
GRANT USAGE ON SCHEMA public TO bench_ci;
REVOKE CREATE ON SCHEMA public FROM bench_ci;

GRANT SELECT, INSERT, UPDATE ON ALL TABLES IN SCHEMA public TO bench_ci;
-- The identity columns (`id`) take their values from sequences.
GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA public TO bench_ci;

-- Tables and sequences created later by this owner get the same grants.
ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT SELECT, INSERT, UPDATE ON TABLES TO bench_ci;
ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT USAGE, SELECT ON SEQUENCES TO bench_ci;
