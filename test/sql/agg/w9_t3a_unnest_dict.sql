-- Wave 9 Track 3A (Cluster A): T3-1, T3-2, T3-3, T3-9, T3-12
-- Verifies slice-aware dict materialization, parent dim match retention,
-- multi-dim dict lookup reuse, composite dict miss deduplication, and
-- surviving-parent interval restriction for early element tests.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET enable_bitmapscan = off;
SET jit = off;
SET timezone = 'UTC';
SET work_mem = '32MB';

CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE OR REPLACE FUNCTION pg_temp.check_parity(q text, use_par bool DEFAULT false)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    d int;
BEGIN
    EXECUTE 'DROP TABLE IF EXISTS _sift_res, _pg_res';
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'SET LOCAL sift.parallel_scan = ' || CASE WHEN use_par THEN 'on' ELSE 'off' END;
    EXECUTE 'CREATE TEMP TABLE _sift_res ON COMMIT DROP AS ' || q;

    EXECUTE 'SET LOCAL sift.enable_agg = off';
    EXECUTE 'SET LOCAL enable_seqscan = on';
    EXECUTE 'CREATE TEMP TABLE _pg_res ON COMMIT DROP AS ' || q;

    SELECT count(*) INTO d FROM (
        (SELECT * FROM _sift_res EXCEPT ALL SELECT * FROM _pg_res)
        UNION ALL
        (SELECT * FROM _pg_res EXCEPT ALL SELECT * FROM _sift_res)
    ) x;
    RETURN CASE WHEN d = 0 THEN 'OK' ELSE 'DIFF(' || d || ')' END;
END $$;

CREATE OR REPLACE FUNCTION pg_temp.sift_stat(q text, key text, use_par bool DEFAULT false)
RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    v bigint;
BEGIN
    EXECUTE 'DROP TABLE IF EXISTS _sift_res, _pg_res';
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'SET LOCAL sift.parallel_scan = ' || CASE WHEN use_par THEN 'on' ELSE 'off' END;
    EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, FORMAT JSON) ' || q INTO j;
    WITH RECURSIVE nodes(n) AS (
        SELECT j -> 0 -> 'Plan'
        UNION ALL
        SELECT c FROM nodes, jsonb_array_elements(COALESCE(n -> 'Plans', '[]'::jsonb)) c
    )
    SELECT COALESCE(sum((n -> 'Sift' -> 'Unnest Work' ->> key)::bigint), 0)
    INTO v
    FROM nodes;
    RETURN v;
END $$;

CREATE OR REPLACE FUNCTION pg_temp.sift_grans(q text)
RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    v bigint;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'SET LOCAL sift.parallel_scan = off';
    EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, FORMAT JSON) ' || q INTO j;
    WITH RECURSIVE nodes(n) AS (
        SELECT j -> 0 -> 'Plan'
        UNION ALL
        SELECT c FROM nodes, jsonb_array_elements(COALESCE(n -> 'Plans', '[]'::jsonb)) c
    )
    SELECT COALESCE(sum((n -> 'Sift' -> 'Granules' ->> 'Scanned')::bigint), 0)
    INTO v
    FROM nodes;
    RETURN v;
END $$;

-- ============================================================================
-- T3-1: Whole-granule dict materialization does not repeat per parent batch
-- ============================================================================
CREATE TABLE w9_t3a_t1 (
    id int4 PRIMARY KEY,
    grp int4 NOT NULL,
    attrs jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO w9_t3a_t1
SELECT g,
       g % 16,
       jsonb_build_object(
           'k' || (g % 8), (g % 5) + 1,
           'k' || ((g + 1) % 8), ((g + 1) % 5) + 1,
           'k' || ((g + 2) % 8), ((g + 2) % 5) + 1,
           'k' || ((g + 3) % 8), ((g + 3) % 5) + 1
       )
FROM generate_series(1, 6144) g;

VACUUM (FREEZE, ANALYZE) w9_t3a_t1;
CREATE INDEX w9_t3a_t1_col ON w9_t3a_t1 USING sift_col (id, grp, attrs)
    WITH (paths = 'attrs.* float8');
ANALYZE w9_t3a_t1;

SELECT pg_temp.check_parity($$
    SELECT f.grp, count(*), sum(kv.value::float8)
    FROM w9_t3a_t1 f,
         LATERAL jsonb_each_text(f.attrs) AS kv(key, value)
    WHERE kv.value::float8 >= 2 AND kv.key LIKE 'k%'
    GROUP BY f.grp
$$) AS t3_1_parity;

SELECT (m_all > 0 AND m_all <= 24576) AS t3_1_mat_bounded,
       (m_filt > 0 AND m_filt <= m_all) AS t3_1_mat_filtered_le
FROM (
    SELECT pg_temp.sift_stat($$
        SELECT f.grp, count(*), sum(kv.value::float8)
        FROM w9_t3a_t1 f,
             LATERAL jsonb_each_text(f.attrs) AS kv(key, value)
        WHERE kv.value::float8 >= 2 AND kv.key LIKE 'k%'
        GROUP BY f.grp
    $$, 'Dict Materialized Elements') AS m_all,
    pg_temp.sift_stat($$
        SELECT f.grp, count(*), sum(kv.value::float8)
        FROM w9_t3a_t1 f,
             LATERAL jsonb_each_text(f.attrs) AS kv(key, value)
        WHERE f.grp = 1 AND kv.value::float8 >= 2 AND kv.key LIKE 'k%'
        GROUP BY f.grp
    $$, 'Dict Materialized Elements') AS m_filt
) s;

-- ============================================================================
-- T3-2: Parent dimension matches retained and gathered through expansion
-- ============================================================================
CREATE TABLE w9_t3a_pdim (
    id int4 PRIMARY KEY,
    bucket text NOT NULL
);
INSERT INTO w9_t3a_pdim SELECT i, 'b' || (i % 8) FROM generate_series(1, 64) i;
VACUUM (FREEZE, ANALYZE) w9_t3a_pdim;

CREATE TABLE w9_t3a_p1 (
    id int4 PRIMARY KEY,
    parent_id int4 NOT NULL,
    items jsonb NOT NULL
) WITH (autovacuum_enabled = false);

CREATE TABLE w9_t3a_p32 (
    id int4 PRIMARY KEY,
    parent_id int4 NOT NULL,
    items jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO w9_t3a_p1
SELECT g, (g % 64) + 1,
       jsonb_build_array(jsonb_build_object('code', 'c' || (g % 4), 'val', g % 10))
FROM generate_series(1, 2048) g;

INSERT INTO w9_t3a_p32
SELECT g, (g % 64) + 1,
       (SELECT jsonb_agg(jsonb_build_object('code', 'c' || ((g + i) % 4), 'val', (g + i) % 10))
        FROM generate_series(1, 32) i)
FROM generate_series(1, 2048) g;

VACUUM (FREEZE, ANALYZE) w9_t3a_p1, w9_t3a_p32;
CREATE INDEX w9_t3a_p1_col ON w9_t3a_p1 USING sift_col (id, parent_id, items)
    WITH (paths = 'items[].code astext, items[].val int4');
CREATE INDEX w9_t3a_p32_col ON w9_t3a_p32 USING sift_col (id, parent_id, items)
    WITH (paths = 'items[].code astext, items[].val int4');
ANALYZE w9_t3a_p1, w9_t3a_p32;

SELECT pg_temp.check_parity($$
    SELECT d.bucket, e.code, count(*), sum(e.val)
    FROM w9_t3a_p32 f
    JOIN w9_t3a_pdim d ON d.id = f.parent_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.items) AS e(code text, val int4)
    GROUP BY d.bucket, e.code
$$, false) AS t3_2_inner_serial_parity,
pg_temp.check_parity($$
    SELECT d.bucket, e.code, count(*), sum(e.val)
    FROM w9_t3a_p32 f
    JOIN w9_t3a_pdim d ON d.id = f.parent_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.items) AS e(code text, val int4)
    GROUP BY d.bucket, e.code
$$, true) AS t3_2_inner_par_parity,
pg_temp.check_parity($$
    SELECT d.bucket, e.code, count(*), sum(e.val)
    FROM w9_t3a_p32 f
    LEFT JOIN w9_t3a_pdim d ON d.id = f.parent_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.items) AS e(code text, val int4)
    GROUP BY d.bucket, e.code
$$, false) AS t3_2_left_serial_parity;

SELECT (p1 > 0 AND p32 = p1 AND p32 <= 2048) AS t3_2_inner_scales_with_parents,
       (l1 > 0 AND l32 = l1 AND l32 <= 2048) AS t3_2_left_scales_with_parents
FROM (
    SELECT pg_temp.sift_stat($$
        SELECT d.bucket, e.code, count(*), sum(e.val)
        FROM w9_t3a_p1 f
        JOIN w9_t3a_pdim d ON d.id = f.parent_id
        CROSS JOIN LATERAL jsonb_to_recordset(f.items) AS e(code text, val int4)
        GROUP BY d.bucket, e.code
    $$, 'Dimension Probes') AS p1,
    pg_temp.sift_stat($$
        SELECT d.bucket, e.code, count(*), sum(e.val)
        FROM w9_t3a_p32 f
        JOIN w9_t3a_pdim d ON d.id = f.parent_id
        CROSS JOIN LATERAL jsonb_to_recordset(f.items) AS e(code text, val int4)
        GROUP BY d.bucket, e.code
    $$, 'Dimension Probes') AS p32,
    pg_temp.sift_stat($$
        SELECT d.bucket, e.code, count(*), sum(e.val)
        FROM w9_t3a_p1 f
        LEFT JOIN w9_t3a_pdim d ON d.id = f.parent_id
        CROSS JOIN LATERAL jsonb_to_recordset(f.items) AS e(code text, val int4)
        GROUP BY d.bucket, e.code
    $$, 'Dimension Probes') AS l1,
    pg_temp.sift_stat($$
        SELECT d.bucket, e.code, count(*), sum(e.val)
        FROM w9_t3a_p32 f
        LEFT JOIN w9_t3a_pdim d ON d.id = f.parent_id
        CROSS JOIN LATERAL jsonb_to_recordset(f.items) AS e(code text, val int4)
        GROUP BY d.bucket, e.code
    $$, 'Dimension Probes') AS l32
) s;

-- ============================================================================
-- T3-3 & T3-9: Multi-dim dict lookup reuse & composite dict miss dedup
-- ============================================================================
CREATE TABLE w9_t3a_d1 (k text PRIMARY KEY, grp1 text NOT NULL);
CREATE TABLE w9_t3a_d2 (k text PRIMARY KEY, grp2 text NOT NULL);
CREATE TABLE w9_t3a_d3 (k text PRIMARY KEY, grp3 text NOT NULL);
CREATE TABLE w9_t3a_cdim (tenant_id int4 NOT NULL, k text NOT NULL, label text NOT NULL, PRIMARY KEY (tenant_id, k));

INSERT INTO w9_t3a_d1 SELECT 'k' || i, 'g1_' || (i % 4) FROM generate_series(0, 15) i;
INSERT INTO w9_t3a_d2 SELECT 'k' || i, 'g2_' || (i % 4) FROM generate_series(0, 15) i;
INSERT INTO w9_t3a_d3 SELECT 'k' || i, 'g3_' || (i % 4) FROM generate_series(0, 15) i;
INSERT INTO w9_t3a_cdim
SELECT t, 'k' || i, 'c_' || t || '_' || (i % 4)
FROM generate_series(1, 4) t, generate_series(0, 15) i;

VACUUM (FREEZE, ANALYZE) w9_t3a_d1, w9_t3a_d2, w9_t3a_d3, w9_t3a_cdim;

CREATE TABLE w9_t3a_map (
    id int4 PRIMARY KEY,
    tenant_id int4 NOT NULL,
    attrs jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO w9_t3a_map
SELECT g, (g % 4) + 1,
       (SELECT jsonb_object_agg('k' || ((g + i) % 16), ((g + i) % 10) + 1)
        FROM generate_series(0, 9) i)
FROM generate_series(1, 2048) g;

VACUUM (FREEZE, ANALYZE) w9_t3a_map;
CREATE INDEX w9_t3a_map_col ON w9_t3a_map USING sift_col (id, tenant_id, attrs)
    WITH (paths = 'attrs.* float8', preagg = 'off');
ANALYZE w9_t3a_map;

SELECT pg_temp.check_parity($$
    SELECT d1.grp1, count(*), sum(kv.value::float8)
    FROM w9_t3a_map f
    CROSS JOIN LATERAL jsonb_each_text(f.attrs) AS kv(key, value)
    LEFT JOIN w9_t3a_d1 d1 ON d1.k = kv.key
    GROUP BY d1.grp1
$$, false) AS t3_3_1dim_parity,
pg_temp.check_parity($$
    SELECT d1.grp1, d2.grp2, count(*), sum(kv.value::float8)
    FROM w9_t3a_map f
    CROSS JOIN LATERAL jsonb_each_text(f.attrs) AS kv(key, value)
    LEFT JOIN w9_t3a_d1 d1 ON d1.k = kv.key
    LEFT JOIN w9_t3a_d2 d2 ON d2.k = kv.key
    GROUP BY d1.grp1, d2.grp2
$$, false) AS t3_3_2dim_parity,
pg_temp.check_parity($$
    SELECT d1.grp1, d2.grp2, d3.grp3, count(*), sum(kv.value::float8)
    FROM w9_t3a_map f
    CROSS JOIN LATERAL jsonb_each_text(f.attrs) AS kv(key, value)
    LEFT JOIN w9_t3a_d1 d1 ON d1.k = kv.key
    LEFT JOIN w9_t3a_d2 d2 ON d2.k = kv.key
    LEFT JOIN w9_t3a_d3 d3 ON d3.k = kv.key
    GROUP BY d1.grp1, d2.grp2, d3.grp3
$$, true) AS t3_3_3dim_par_parity;

SELECT (g1 > 0 AND p1 = 16 * g1) AS t3_3_1dim_bounded,
       (p2 = p1 * 2) AS t3_3_2dim_scales_linearly,
       (p3 = p1 * 3) AS t3_3_3dim_scales_linearly
FROM (
    SELECT pg_temp.sift_grans($$
        SELECT d1.grp1, count(*), sum(kv.value::float8)
        FROM w9_t3a_map f
        CROSS JOIN LATERAL jsonb_each_text(f.attrs) AS kv(key, value)
        LEFT JOIN w9_t3a_d1 d1 ON d1.k = kv.key
        GROUP BY d1.grp1
    $$) AS g1,
    pg_temp.sift_stat($$
        SELECT d1.grp1, count(*), sum(kv.value::float8)
        FROM w9_t3a_map f
        CROSS JOIN LATERAL jsonb_each_text(f.attrs) AS kv(key, value)
        LEFT JOIN w9_t3a_d1 d1 ON d1.k = kv.key
        GROUP BY d1.grp1
    $$, 'Dimension Probes') AS p1,
    pg_temp.sift_stat($$
        SELECT d1.grp1, d2.grp2, count(*), sum(kv.value::float8)
        FROM w9_t3a_map f
        CROSS JOIN LATERAL jsonb_each_text(f.attrs) AS kv(key, value)
        LEFT JOIN w9_t3a_d1 d1 ON d1.k = kv.key
        LEFT JOIN w9_t3a_d2 d2 ON d2.k = kv.key
        GROUP BY d1.grp1, d2.grp2
    $$, 'Dimension Probes') AS p2,
    pg_temp.sift_stat($$
        SELECT d1.grp1, d2.grp2, d3.grp3, count(*), sum(kv.value::float8)
        FROM w9_t3a_map f
        CROSS JOIN LATERAL jsonb_each_text(f.attrs) AS kv(key, value)
        LEFT JOIN w9_t3a_d1 d1 ON d1.k = kv.key
        LEFT JOIN w9_t3a_d2 d2 ON d2.k = kv.key
        LEFT JOIN w9_t3a_d3 d3 ON d3.k = kv.key
        GROUP BY d1.grp1, d2.grp2, d3.grp3
    $$, 'Dimension Probes') AS p3
) s;

-- T3-9: Composite dict misses deduplicated within batch (exact 1 probe per distinct (tenant, code) per dict gen)
SELECT pg_temp.check_parity($$
    SELECT c.label, count(*), sum(kv.value::float8)
    FROM w9_t3a_map f
    CROSS JOIN LATERAL jsonb_each_text(f.attrs) AS kv(key, value)
    LEFT JOIN w9_t3a_cdim c ON c.tenant_id = f.tenant_id AND c.k = kv.key
    GROUP BY c.label
$$, false) AS t3_9_parity,
(gc > 0 AND pc = 64 * gc) AS t3_9_dedup_exact
FROM (
    SELECT pg_temp.sift_grans($$
        SELECT c.label, count(*), sum(kv.value::float8)
        FROM w9_t3a_map f
        CROSS JOIN LATERAL jsonb_each_text(f.attrs) AS kv(key, value)
        LEFT JOIN w9_t3a_cdim c ON c.tenant_id = f.tenant_id AND c.k = kv.key
        GROUP BY c.label
    $$) AS gc,
    pg_temp.sift_stat($$
        SELECT c.label, count(*), sum(kv.value::float8)
        FROM w9_t3a_map f
        CROSS JOIN LATERAL jsonb_each_text(f.attrs) AS kv(key, value)
        LEFT JOIN w9_t3a_cdim c ON c.tenant_id = f.tenant_id AND c.k = kv.key
        GROUP BY c.label
    $$, 'Dimension Probes') AS pc
) s;

-- ============================================================================
-- T3-12: Early element tests restrict to surviving parent intervals
-- ============================================================================
CREATE TABLE w9_t3a_xt (
    id int4 PRIMARY KEY,
    grp int4 NOT NULL,
    items jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO w9_t3a_xt
SELECT g,
       g % 32,
       (SELECT jsonb_agg(jsonb_build_object('code', 'e' || ((g + i) % 16), 'val', i))
        FROM generate_series(1, 8) i)
FROM generate_series(1, 4096) g;

VACUUM (FREEZE, ANALYZE) w9_t3a_xt;
CREATE INDEX w9_t3a_xt_col ON w9_t3a_xt USING sift_col (id, grp, items)
    WITH (paths = 'items[].code astext, items[].val int4');
ANALYZE w9_t3a_xt;

SELECT pg_temp.check_parity($$
    SELECT f.grp, count(*)
    FROM w9_t3a_xt f
    WHERE f.grp = 1
      AND EXISTS (SELECT 1 FROM jsonb_to_recordset(f.items) AS e(code text, val int4) WHERE e.code = 'e0')
    GROUP BY f.grp
$$, false) AS t3_12_parity;

SELECT (e_all > 0 AND e_filt > 0 AND e_filt * 4 <= e_all) AS t3_12_scales_with_survivors
FROM (
    SELECT pg_temp.sift_stat($$
        SELECT f.grp, count(*)
        FROM w9_t3a_xt f
        WHERE f.grp >= 0
          AND EXISTS (SELECT 1 FROM jsonb_to_recordset(f.items) AS e(code text, val int4) WHERE e.code = 'e0')
        GROUP BY f.grp
    $$, 'Element Test Elements') AS e_all,
    pg_temp.sift_stat($$
        SELECT f.grp, count(*)
        FROM w9_t3a_xt f
        WHERE f.grp = 1
          AND EXISTS (SELECT 1 FROM jsonb_to_recordset(f.items) AS e(code text, val int4) WHERE e.code = 'e0')
        GROUP BY f.grp
    $$, 'Element Test Elements') AS e_filt
) s;

DROP TABLE w9_t3a_t1, w9_t3a_pdim, w9_t3a_p1, w9_t3a_p32, w9_t3a_d1, w9_t3a_d2, w9_t3a_d3, w9_t3a_cdim, w9_t3a_map, w9_t3a_xt CASCADE;
DROP EXTENSION pg_sift;
