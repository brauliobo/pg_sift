\set ECHO none
-- Planning buffer touches must stay O(1) (no full-ledger walk) on both
-- single-cube and multi-cube derived sift_preagg indexes, with or without
-- a persisted block-0 cost synopsis.
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on

SET client_min_messages = warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname = 'pg_sift') AS needs_extension \gset
\if :needs_extension
CREATE EXTENSION pg_sift;
\endif

SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE FUNCTION pg_temp.derived_diag_work()
RETURNS TABLE(dirty_plan_builds bigint, full_ledger_walks bigint, epoch_pages_read bigint)
AS '$libdir/pg_sift', 'sift_test_derived_diag_work' LANGUAGE C STRICT;

CREATE TABLE plan_io_facts (
    id bigint PRIMARY KEY,
    k1 int NOT NULL,
    k2 int NOT NULL,
    d date NOT NULL,
    val int NOT NULL,
    m jsonb NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX plan_io_col ON plan_io_facts USING sift_col (id, k1, k2, d, val, m)
WITH (
    key_order = 'k1, d',
    paths = 'm.* float8',
    preagg = 'off'
);

CREATE INDEX plan_io_single ON plan_io_facts USING sift_preagg (k1, d) INCLUDE (val)
WITH (
    base = 'plan_io_col',
    granularity = 'granule',
    measures = 'count(*), sum(val)'
);

CREATE INDEX plan_io_multi ON plan_io_facts USING sift_preagg (k1, d, k2)
WITH (
    base = 'plan_io_col',
    unnest = 'm.*',
    measures = 'avg(value), count(distinct id)',
    granularity = 'granule'
);

DO $$
BEGIN
    FOR b IN 0..7 LOOP
        INSERT INTO plan_io_facts (id, k1, k2, d, val, m)
        SELECT (b * 2000 + g)::bigint,
               1 + ((g - 1) % 20),
               1 + ((g - 1) % 4),
               DATE '2025-01-01' + (((b * 4 + (g % 28)) % 90)::int),
               (g % 50) + 1,
               jsonb_build_object('a', 5.0 + ((g % 5)::float8), 'b', 4.0 + ((g % 6)::float8))
        FROM generate_series(1, 2000) g;
        PERFORM sift.maintain('plan_io_col');
        PERFORM sift.maintain('plan_io_single');
        PERFORM sift.maintain('plan_io_multi');
    END LOOP;
END $$;

ANALYZE plan_io_facts;

CREATE FUNCTION pg_temp.check_bounded(label text, q text) RETURNS text
LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    cold_blks int;
    warm_blks int;
    walks bigint;
    diff_cnt bigint;
BEGIN
    /* Reset diagnostic counters before planning */
    PERFORM pg_temp.derived_diag_work();

    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO j;
    cold_blks := COALESCE((j#>>'{0,Planning,Shared Hit Blocks}')::int, 0)
               + COALESCE((j#>>'{0,Planning,Shared Read Blocks}')::int, 0);
    IF NOT jsonb_path_exists(j, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate")') THEN
        RAISE EXCEPTION '% did not use Sift Aggregate', label;
    END IF;

    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO j;
    warm_blks := COALESCE((j#>>'{0,Planning,Shared Hit Blocks}')::int, 0)
               + COALESCE((j#>>'{0,Planning,Shared Read Blocks}')::int, 0);

    SELECT full_ledger_walks INTO walks FROM pg_temp.derived_diag_work();

    IF cold_blks > 160 OR warm_blks > 16 THEN
        RAISE EXCEPTION '% unbounded planning I/O: cold_blks=% warm_blks=%', label, cold_blks, warm_blks;
    END IF;
    IF walks <> 0 THEN
        RAISE EXCEPTION '% triggered % full ledger walks during planning', label, walks;
    END IF;

    EXECUTE 'CREATE TEMP TABLE got AS ' || q;
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'CREATE TEMP TABLE wanted AS ' || q;
    SET LOCAL sift.enable_agg = on;
    SELECT count(*) INTO diff_cnt FROM (
        (TABLE got EXCEPT ALL TABLE wanted)
        UNION ALL
        (TABLE wanted EXCEPT ALL TABLE got)
    ) d;
    DROP TABLE got, wanted;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION '% parity mismatch: % rows', label, diff_cnt;
    END IF;

    RETURN label || ': ok';
END $$;

SELECT pg_temp.check_bounded(
    'single_cube',
    'SELECT k1, count(*), sum(val) FROM plan_io_facts WHERE k1 IN (1, 2) GROUP BY k1'
);

SELECT pg_temp.check_bounded(
    'multi_cube',
    'SELECT r.key, round(avg((r.value #>> ''{}'')::float8)::numeric, 6), count(DISTINCT f.id) '
    'FROM plan_io_facts f CROSS JOIN LATERAL jsonb_each(f.m) r(key, value) '
    'WHERE f.k1 IN (1, 2) GROUP BY r.key'
);

-- Rebuild single-cube and multi-cube indexes and verify cold + warm
-- planning remains O(1) with zero full-ledger walks after relfilenode rotation.
REINDEX INDEX plan_io_single;
REINDEX INDEX plan_io_multi;

SELECT pg_temp.check_bounded(
    'single_cube_rebuilt',
    'SELECT k1, count(*), sum(val) FROM plan_io_facts WHERE k1 IN (3, 4) GROUP BY k1'
);

SELECT pg_temp.check_bounded(
    'multi_cube_rebuilt',
    'SELECT r.key, round(avg((r.value #>> ''{}'')::float8)::numeric, 6), count(DISTINCT f.id) '
    'FROM plan_io_facts f CROSS JOIN LATERAL jsonb_each(f.m) r(key, value) '
    'WHERE f.k1 IN (3, 4) GROUP BY r.key'
);

DROP FUNCTION pg_temp.check_bounded(text, text);
DROP FUNCTION pg_temp.derived_diag_work();
DROP TABLE plan_io_facts;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
