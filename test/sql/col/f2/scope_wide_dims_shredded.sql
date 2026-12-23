-- Regression test: multiple explicit wide dims (> 32 cardinality), including
-- plain text, shredded JSONB scalar text (doc.k), and explicit int dims,
-- across parallel build (direct DSM and SharedFileSet pdict with map measures),
-- incremental refresh past 384 shared dict entries, sift.check, and Sift Scope Summary.
\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 2;
SET min_parallel_table_scan_size = 0;
SET sift.test_limits = 'f2_granule_rows=256';

CREATE SCHEMA scope_wide_dims_shredded;
SET search_path = scope_wide_dims_shredded, public;

CREATE TABLE mem1 (
    ent_id int NOT NULL,
    k_id int NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);

INSERT INTO mem1 (ent_id, k_id, deleted_at)
SELECT g, 1 + (g % 4), NULL::timestamptz
FROM generate_series(1, 200) g;

CREATE UNIQUE INDEX mem1_active ON mem1 (k_id, ent_id) WHERE deleted_at IS NULL;

CREATE TABLE facts (
    id int NOT NULL,
    ent_id int NOT NULL,
    dt date NOT NULL,
    deleted_at timestamptz,
    c1 text NOT NULL,
    k_int int NOT NULL,
    c2 double precision NOT NULL,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = false, parallel_workers = 2);

-- Initial load: 64 plain text c1 values, 64 shredded JSONB doc.k values, 48 int k_int values
INSERT INTO facts (id, ent_id, dt, deleted_at, c1, k_int, c2, doc)
SELECT
    g,
    1 + (g % 200),
    DATE '2026-01-01' + (g % 90),
    NULL::timestamptz,
    'd' || lpad(((g / 4) % 64)::text, 3, '0'),
    100 + ((g / 4) % 48),
    (1 + (g % 10))::float8,
    jsonb_build_object(
        'k', 'j' || lpad((((g / 4) * 7) % 64)::text, 3, '0'),
        'm', jsonb_build_object('s1', (1 + (g % 5))::float8)
    )
FROM generate_series(1, 16000) g;

VACUUM (FREEZE, ANALYZE) mem1, facts;

CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, dt, deleted_at, c1, k_int, c2, doc)
WITH (
    key_order = 'ent_id, dt',
    paths = 'doc.k astext, doc.m.* float8',
    preagg = 'off',
    track_changes = 'ctid'
)
WHERE deleted_at IS NULL;

-- Scope A: parallel build with direct DSM dict sizing (no map measures)
CREATE INDEX scope_a ON facts USING sift_scope (ent_id, dt)
WITH (
    base = col_idx,
    pairs = 'mem1(ent_id, k_id) using mem1_active',
    dims = 'c1, doc.k, k_int',
    measures = 'c2',
    refresh = 'manual'
)
WHERE deleted_at IS NULL;

-- Scope B: parallel build with map measures (exercises MODE_MAPS -> SharedFileSet pdict path)
CREATE INDEX scope_b ON facts USING sift_scope (ent_id, dt)
WITH (
    base = col_idx,
    pairs = 'mem1(ent_id, k_id) using mem1_active',
    dims = 'c1, doc.k',
    measures = 'c2, doc.m.*',
    refresh = 'manual'
)
WHERE deleted_at IS NULL;

CREATE FUNCTION pg_temp.check_summary(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    p jsonb;
    n_sum int;
    n_stored int;
    n_gran int;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO p;
    WITH RECURSIVE nodes(n) AS (
        SELECT p->0->'Plan'
        UNION ALL
        SELECT elem FROM nodes, jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
    )
    SELECT
        count(*) FILTER (WHERE n->>'Custom Plan Provider' = 'Sift Scope Summary'),
        COALESCE(sum((n->>'Stored Summaries Read')::int), 0),
        COALESCE(sum(COALESCE((n->'Sift'->'Granules'->>'Scanned')::int, (n->'Granules'->>'Scanned')::int, 0)), 0)
    INTO n_sum, n_stored, n_gran
    FROM nodes;
    RETURN format('summary=%s stored=%s gran=%s', n_sum >= 1, n_stored >= 1, n_gran = 0);
END $$;

CREATE FUNCTION pg_temp.parity(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    a jsonb;
    b jsonb;
BEGIN
    EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO a;
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO b;
    SET LOCAL sift.enable_agg = on;
    RETURN format('same=%s rows=%s', a IS NOT DISTINCT FROM b, jsonb_array_length(a));
END $$;

SELECT 'init check_a', count(*) FROM sift.check('scope_wide_dims_shredded.scope_a', true);
SELECT 'init check_b', count(*) FROM sift.check('scope_wide_dims_shredded.scope_b', true);

\set q_c1 'SELECT c1, round(avg(c2)::numeric, 6) AS avg_v, count(*) AS n FROM facts WHERE deleted_at IS NULL AND dt >= DATE ''2026-01-01'' AND dt < DATE ''2026-03-01'' AND ent_id IN (SELECT ent_id FROM mem1 WHERE deleted_at IS NULL AND k_id = 1) GROUP BY c1 ORDER BY c1'
\set q_jk 'SELECT (doc ->> ''k'') AS jk, round(avg(c2)::numeric, 6) AS avg_v, count(*) AS n FROM facts WHERE deleted_at IS NULL AND dt >= DATE ''2026-01-01'' AND dt < DATE ''2026-03-01'' AND ent_id IN (SELECT ent_id FROM mem1 WHERE deleted_at IS NULL AND k_id = 1) GROUP BY (doc ->> ''k'') ORDER BY jk'
\set q_ki 'SELECT k_int, round(avg(c2)::numeric, 6) AS avg_v, count(*) AS n FROM facts WHERE deleted_at IS NULL AND dt >= DATE ''2026-01-01'' AND dt < DATE ''2026-03-01'' AND ent_id IN (SELECT ent_id FROM mem1 WHERE deleted_at IS NULL AND k_id = 1) GROUP BY k_int ORDER BY k_int'

SELECT 'init c1', pg_temp.check_summary(:'q_c1'), pg_temp.parity(:'q_c1');
SELECT 'init doc.k', pg_temp.check_summary(:'q_jk'), pg_temp.parity(:'q_jk');
SELECT 'init k_int', pg_temp.check_summary(:'q_ki'), pg_temp.parity(:'q_ki');

-- Incremental refresh: add 160 new c1 values + 160 new doc.k values (total shared dict = 448 > 384!)
INSERT INTO facts (id, ent_id, dt, deleted_at, c1, k_int, c2, doc)
SELECT
    20000 + g,
    1 + (g % 200),
    DATE '2026-01-15' + (g % 30),
    NULL::timestamptz,
    'd' || lpad((64 + (g % 160))::text, 3, '0'),
    100 + (g % 48),
    (2 + (g % 8))::float8,
    jsonb_build_object(
        'k', 'j' || lpad((64 + (g % 160))::text, 3, '0'),
        'm', jsonb_build_object('s1', (2 + (g % 4))::float8)
    )
FROM generate_series(1, 640) g;

SELECT bool_or(sift._test_f2_slab_flush('col_idx', part_id, key_lo)) AS flushed
FROM sift._test_f2_partitions('col_idx') WHERE has_slab;

SELECT sift._test_f2_scope_build_stats(true) IS NOT NULL AS stats_reset;
SELECT sift.maintain('scope_wide_dims_shredded.scope_a') IS NOT NULL AS maintained_a;
SELECT 'inc stats_a', s.full = 0 AS no_full_rebuild, s.parts >= 1 AS inc_parts
FROM sift._test_f2_scope_build_stats(false) s;

SELECT sift._test_f2_scope_build_stats(true) IS NOT NULL AS stats_reset_b;
SELECT sift.maintain('scope_wide_dims_shredded.scope_b') IS NOT NULL AS maintained_b;
SELECT 'inc stats_b', s.full = 0 AS no_full_rebuild, s.parts >= 1 AS inc_parts
FROM sift._test_f2_scope_build_stats(false) s;

SELECT 'inc check_a', count(*) FROM sift.check('scope_wide_dims_shredded.scope_a', true);
SELECT 'inc check_b', count(*) FROM sift.check('scope_wide_dims_shredded.scope_b', true);
SELECT 'inc c1', pg_temp.check_summary(:'q_c1'), pg_temp.parity(:'q_c1');
SELECT 'inc doc.k', pg_temp.check_summary(:'q_jk'), pg_temp.parity(:'q_jk');
SELECT 'inc k_int', pg_temp.check_summary(:'q_ki'), pg_temp.parity(:'q_ki');

RESET sift.test_limits;
RESET min_parallel_table_scan_size;
RESET max_parallel_maintenance_workers;
RESET sift.async_maintenance;
RESET sift.test_create_format1;
DROP SCHEMA scope_wide_dims_shredded CASCADE;
DROP EXTENSION pg_sift_test, pg_sift;
