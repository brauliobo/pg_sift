-- Pillar 4: Parallel SBBF SIP Layer A granule pruning + mixed-type JSONB SEC_VARIANT_EXC parity
-- Covers BOTH exact (<= 64 dim keys) and SBBF bloom (> 64 dim keys) joins on BOTH sift_col and
-- sift_table (Format 2.0, 106,496 rows = 13 granules), with SEC_VARIANT_EXC (string/object/array/
-- bool/non-object in a numeric JSONB path) isolated in 2 of 13 granules so clean granules still prune.
\set ON_ERROR_STOP on
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET jit = off;
SET max_parallel_workers_per_gather = 2;
SET max_parallel_maintenance_workers = 0;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;

CREATE TABLE dims (
    id int PRIMARY KEY,
    label text NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO dims
SELECT i, 'd' || (i % 5)
FROM generate_series(1, 500) i;

-- 13 granules of 8,192 rows = 106,496 rows:
--   dim_id increases monotonically across granules [1..500]
--   granules 0 and 12 ONLY contain SEC_VARIANT_EXC in metrics.score (string, object, array, bool, non-object)
--   granules 1..11 are 100% clean float8 metrics.score and MUST prune under both exact and SBBF bloom SIP.
CREATE TABLE facts (
    id int NOT NULL,
    dim_id int NOT NULL,
    val1 int NOT NULL,
    metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT
    i,
    1 + ((i - 1) * 500) / 106496,
    (i * 7) % 1000,
    CASE
        WHEN ((i - 1) / 8192) IN (0, 12) AND i % 13 = 0 THEN jsonb_build_object('score', 'bad_str', 'tier', 'exc')
        WHEN ((i - 1) / 8192) IN (0, 12) AND i % 13 = 1 THEN jsonb_build_object('score', '{"nested":1}'::jsonb, 'tier', 'exc')
        WHEN ((i - 1) / 8192) IN (0, 12) AND i % 13 = 2 THEN jsonb_build_object('score', '[1,2,3]'::jsonb, 'tier', 'exc')
        WHEN ((i - 1) / 8192) IN (0, 12) AND i % 13 = 3 THEN jsonb_build_object('score', true, 'tier', 'exc')
        WHEN ((i - 1) / 8192) IN (0, 12) AND i % 13 = 4 THEN '42'::jsonb
        ELSE jsonb_build_object('score', ((i * 17) % 500) + ((i % 8) * 0.125), 'tier', 't' || lpad(((i - 1) / 8192)::text, 2, '0'))
    END
-- 13 granules x 8192 rows required to verify clean-granule parallel SBBF SIP pruning alongside 2 SEC_VARIANT_EXC granules
FROM generate_series(1, 106496) i;

CREATE INDEX facts_col ON facts USING sift_col (id, dim_id, val1, metrics)
    WITH (key_order = 'dim_id', paths = 'metrics.score float8, metrics.tier text');

CREATE TABLE facts_tbl (
    id int NOT NULL,
    dim_id int NOT NULL,
    val1 int NOT NULL,
    metrics jsonb NOT NULL
) USING sift_table WITH (autovacuum_enabled = false);

SELECT sift.table_set_paths('facts_tbl', 'metrics', 'metrics.score float8, metrics.tier text');
INSERT INTO facts_tbl SELECT * FROM facts;

VACUUM (FREEZE, ANALYZE) dims, facts, facts_tbl;

CREATE FUNCTION par_sip_check(label text, q text, min_pruned int DEFAULT 9)
RETURNS TABLE(
    case_name text,
    gather_ok boolean,
    sip_ok boolean,
    pruned_ok boolean,
    rows_before_lt_total boolean,
    parity_ok boolean,
    nonempty boolean
) LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    sip_node jsonb;
    workers_launched int;
    pruned bigint;
    rows_in bigint;
    res_cnt bigint;
    diff_cnt bigint;
BEGIN
    SET LOCAL enable_seqscan = off;
    SET LOCAL enable_indexscan = off;
    SET LOCAL enable_indexonlyscan = off;
    SET LOCAL enable_bitmapscan = off;

    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;

    SELECT coalesce((p->>'Workers Launched')::int, 0) INTO workers_launched
    FROM jsonb_path_query(j, 'strict $.**') p
    WHERE jsonb_typeof(p) = 'object' AND p->>'Node Type' = 'Gather'
    LIMIT 1;

    SELECT p INTO sip_node
    FROM jsonb_path_query(j, 'strict $.**') p
    WHERE jsonb_typeof(p) = 'object' AND p->>'Custom Plan Provider' = 'Sift Join Filter'
    LIMIT 1;

    pruned := coalesce((sip_node->>'Granules Pruned')::bigint, 0);
    rows_in := coalesce((sip_node->>'Rows Before Join Filter')::bigint, 106496);

    EXECUTE 'CREATE TEMP TABLE _sift_res ON COMMIT DROP AS ' || q;
    EXECUTE 'SELECT count(*) FROM _sift_res' INTO res_cnt;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL enable_seqscan = on;
    SET LOCAL max_parallel_workers_per_gather = 0;
    EXECUTE 'CREATE TEMP TABLE _pg_res ON COMMIT DROP AS ' || q;
    RESET max_parallel_workers_per_gather;
    RESET sift.enable_agg;

    SELECT count(*) INTO diff_cnt FROM (
        (TABLE _sift_res EXCEPT ALL TABLE _pg_res)
        UNION ALL
        (TABLE _pg_res EXCEPT ALL TABLE _sift_res)
    ) d;

    DROP TABLE _sift_res, _pg_res;

    case_name := label;
    gather_ok := coalesce(workers_launched, 0) >= 1;
    sip_ok := sip_node IS NOT NULL AND coalesce((sip_node->>'Parallel Aware')::boolean, false);
    pruned_ok := pruned >= min_pruned;
    rows_before_lt_total := rows_in < 106496;
    parity_ok := diff_cnt = 0;
    nonempty := res_cnt > 0;
    RETURN NEXT;
END;
$$;

-- 1. Exact mode SIP (<= 64 dim keys: 20 keys hitting granule 0 with SEC_VARIANT_EXC; clean granules 1..11 prune!)
SELECT * FROM par_sip_check(
    'col_exact_exc',
    $q$
    SELECT f.id, d.label, f.metrics->>'score' AS sc, f.val1
    FROM facts f
    JOIN dims d ON d.id = f.dim_id
    WHERE d.id <= 20
    $q$,
    10
);

SELECT * FROM par_sip_check(
    'tbl_exact_exc',
    $q$
    SELECT f.id, d.label, f.metrics->>'score' AS sc, f.val1
    FROM facts_tbl f
    JOIN dims d ON d.id = f.dim_id
    WHERE d.id <= 20
    $q$,
    10
);

-- 2. SBBF bloom mode SIP (> 64 dim keys: 71 keys at [1..35] U [465..500] so min..max=[1..500] spans all granules;
--    ONLY SBBF prunes middle clean granules 1..11 despite SEC_VARIANT_EXC in granules 0 and 12!)
SELECT * FROM par_sip_check(
    'col_bloom_exc',
    $q$
    SELECT f.id, d.label, f.metrics->>'score' AS sc, f.val1
    FROM facts f
    JOIN dims d ON d.id = f.dim_id
    WHERE d.id <= 35 OR d.id >= 465
    $q$,
    9
);

SELECT * FROM par_sip_check(
    'tbl_bloom_exc',
    $q$
    SELECT f.id, d.label, f.metrics->>'score' AS sc, f.val1
    FROM facts_tbl f
    JOIN dims d ON d.id = f.dim_id
    WHERE d.id <= 35 OR d.id >= 465
    $q$,
    9
);

-- 3. A numeric JSONB predicate over the mixed-type SEC_VARIANT_EXC column: its cast may raise (a number past float8, 1e400, behind the
--    jsonb_typeof guard), and PostgreSQL tests it on every fact row, so no join filter prunes the rows ahead of it: parity, no SIP. The plan is then
--    PostgreSQL's own, whose parallel choice under the disabled scans differs by major (disable_cost on 17), so no Gather is asserted
SELECT case_name, NOT sip_ok AS sip_refused, parity_ok, nonempty FROM par_sip_check(
    'col_bloom_jsonb_pred',
    $q$
    SELECT f.id, d.label, (f.metrics->>'score')::float8 AS sc
    FROM facts f
    JOIN dims d ON d.id = f.dim_id
    WHERE (d.id <= 35 OR d.id >= 465)
      AND jsonb_typeof(f.metrics->'score') = 'number'
      AND (f.metrics->>'score')::float8 > 250
    $q$,
    9
);

SELECT case_name, NOT sip_ok AS sip_refused, parity_ok, nonempty FROM par_sip_check(
    'tbl_bloom_jsonb_pred',
    $q$
    SELECT f.id, d.label, (f.metrics->>'score')::float8 AS sc
    FROM facts_tbl f
    JOIN dims d ON d.id = f.dim_id
    WHERE (d.id <= 35 OR d.id >= 465)
      AND jsonb_typeof(f.metrics->'score') = 'number'
      AND (f.metrics->>'score')::float8 > 250
    $q$,
    9
);

DROP FUNCTION par_sip_check(text, text, int);
DROP TABLE facts_tbl, facts, dims;
