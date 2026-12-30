-- Wave 9 Track 3A (Cluster B): T3-5, T3-13, T3-14
-- Verifies dynamic per-fact grouping (>64 groups/fact without discarding scan),
-- parallel streaming across batch boundaries on short and long facts (1 vs 4 workers),
-- and hash/open-addressing per-fact grouping scaling across 8, 32, 64 groups/fact.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET timezone = 'UTC';
SET work_mem = '32MB';

CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TABLE w9_ts_ent (id int PRIMARY KEY, kind text NOT NULL);
INSERT INTO w9_ts_ent VALUES (1, 'a'), (2, 'a'), (3, 'b'), (4, 'b');

CREATE TABLE w9_ts_map (
    id int PRIMARY KEY,
    kind text,
    cat text,
    sub text,
    mcat text,
    msub text,
    UNIQUE (kind, cat, sub)
);
INSERT INTO w9_ts_map
SELECT i,
       CASE WHEN i % 2 = 0 THEN 'a' ELSE 'b' END,
       'c' || (i / 2),
       's' || (i / 2),
       'mc' || (i / 2),
       'ms' || (i / 2)
FROM generate_series(0, 140) i;

VACUUM (FREEZE, ANALYZE) w9_ts_ent, w9_ts_map;
CREATE INDEX w9_ts_ent_j ON w9_ts_ent USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX w9_ts_map_j ON w9_ts_map USING sift_col (id) WITH (track_changes = 'id');

CREATE OR REPLACE FUNCTION pg_temp.stream_parity(q text, threads int)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    d int;
BEGIN
    EXECUTE 'DROP TABLE IF EXISTS _sift_ts, _pg_ts';
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'SET LOCAL sift.parallel_scan = ' || CASE WHEN threads > 1 THEN 'on' ELSE 'off' END;
    EXECUTE 'SET LOCAL max_parallel_workers_per_gather = ' || CASE WHEN threads > 1 THEN (threads - 1)::text ELSE '0' END;
    EXECUTE 'CREATE TEMP TABLE _sift_ts ON COMMIT DROP AS ' || q;

    EXECUTE 'SET LOCAL sift.enable_agg = off';
    EXECUTE 'SET LOCAL enable_seqscan = on';
    EXECUTE 'SET LOCAL max_parallel_workers_per_gather = 0';
    EXECUTE 'CREATE TEMP TABLE _pg_ts ON COMMIT DROP AS ' || q;

    SELECT count(*) INTO d FROM (
        (SELECT * FROM _sift_ts EXCEPT ALL SELECT * FROM _pg_ts)
        UNION ALL
        (SELECT * FROM _pg_ts EXCEPT ALL SELECT * FROM _sift_ts)
    ) x;
    RETURN CASE WHEN d = 0 THEN 'OK' ELSE 'DIFF(' || d || ')' END;
END $$;

CREATE OR REPLACE FUNCTION pg_temp.stream_plan_info(q text, threads int)
RETURNS TABLE (streamed_arms int, par_batches bigint, shared_hits bigint) LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'SET LOCAL sift.parallel_scan = ' || CASE WHEN threads > 1 THEN 'on' ELSE 'off' END;
    EXECUTE 'SET LOCAL max_parallel_workers_per_gather = ' || CASE WHEN threads > 1 THEN (threads - 1)::text ELSE '0' END;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO j;
    RETURN QUERY
    WITH RECURSIVE nodes(n) AS (
        SELECT j -> 0 -> 'Plan'
        UNION ALL
        SELECT c FROM nodes, jsonb_array_elements(COALESCE(n -> 'Plans', '[]'::jsonb)) c
    )
    SELECT COALESCE(max((n ->> 'Streamed Arms')::int), 0),
           COALESCE(max((n ->> 'Parallel Stream Batches')::bigint), 0),
           COALESCE(max((n ->> 'Shared Hit Blocks')::bigint), 0)
    FROM nodes;
END $$;

CREATE OR REPLACE FUNCTION pg_temp.two_arm_query(tbl text) RETURNS text LANGUAGE sql AS $$
SELECT format($q$
WITH periods(period, lo, hi) AS (
    VALUES ('p1', DATE '2025-01-01', DATE '2025-02-15'),
           ('p2', DATE '2025-02-01', DATE '2025-03-31')
),
base AS NOT MATERIALIZED (
    SELECT f.id, f.entity_id, e.kind, f.doc, p.period, f.happened AS bucket
    FROM %I f
    JOIN w9_ts_ent e ON e.id = f.entity_id
    JOIN periods p ON f.happened BETWEEN p.lo AND p.hi
),
mapped AS NOT MATERIALIZED (
    SELECT b.id, b.entity_id, b.period, b.bucket, i.score,
           CASE WHEN b.doc ? 'mapped' THEN i.cat ELSE m.mcat END AS cat,
           CASE WHEN b.doc ? 'mapped' THEN i.sub ELSE m.msub END AS sub
    FROM base b
    CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(cat text, sub text, score float8)
    LEFT JOIN LATERAL (
        SELECT mcat, msub FROM w9_ts_map m
        WHERE m.kind = b.kind AND m.cat = i.cat AND m.sub = i.sub AND m.mcat IS NOT NULL AND NOT (b.doc ? 'mapped')
        LIMIT 1
    ) m ON true
),
arms AS (
    SELECT id, entity_id, period, bucket, cat, sub, avg(score) AS score, count(*) AS n
    FROM mapped WHERE cat IS NOT NULL GROUP BY 1, 2, 3, 4, 5, 6
    UNION ALL
    SELECT id, entity_id, period, bucket, cat, NULL::text AS sub, avg(score) AS score, count(*) AS n
    FROM mapped WHERE cat IS NOT NULL GROUP BY 1, 2, 3, 4, 5
    UNION ALL
    SELECT b.id, b.entity_id, b.period, b.bucket, NULL::text AS cat, NULL::text AS sub, avg(i.score) AS score, count(*) AS n
    FROM base b CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(cat text, sub text, score float8)
    GROUP BY 1, 2, 3, 4
)
SELECT period, bucket, cat, sub, avg(score) AS avg_score, sum(n) AS total_n,
       count(DISTINCT id) AS facts, count(DISTINCT entity_id) AS entities
FROM arms
GROUP BY 1, 2, 3, 4
$q$, tbl)
$$;

-- ============================================================================
-- T3-5: 63, 64, 65 groups on the final fact -> 1 source traversal, no reject
-- ============================================================================
CREATE TABLE w9_t3a_f63 (id bigint PRIMARY KEY, entity_id int4 NOT NULL, happened date NOT NULL, doc jsonb NOT NULL) WITH (autovacuum_enabled = false);
CREATE TABLE w9_t3a_f64 (id bigint PRIMARY KEY, entity_id int4 NOT NULL, happened date NOT NULL, doc jsonb NOT NULL) WITH (autovacuum_enabled = false);
CREATE TABLE w9_t3a_f65 (id bigint PRIMARY KEY, entity_id int4 NOT NULL, happened date NOT NULL, doc jsonb NOT NULL) WITH (autovacuum_enabled = false);

INSERT INTO w9_t3a_f63
SELECT g, 1 + (g % 4), DATE '2025-01-01' + (g % 60),
       jsonb_build_object('items', CASE WHEN g < 2048 THEN
           jsonb_build_array(
               jsonb_build_object('cat', 'c' || (g % 4), 'sub', 's' || (g % 4), 'score', 5.0 + (g % 5)),
               jsonb_build_object('cat', 'c' || ((g + 1) % 4), 'sub', 's' || ((g + 1) % 4), 'score', 6.0 + (g % 5))
           )
       ELSE
           (SELECT jsonb_agg(jsonb_build_object('cat', 'c' || i, 'sub', 's' || i, 'score', (i % 10)::float8 + 1.0))
            FROM generate_series(1, 63) i)
       END)
FROM generate_series(1, 2048) g;

INSERT INTO w9_t3a_f64 SELECT * FROM w9_t3a_f63 WHERE id < 2048;
INSERT INTO w9_t3a_f64
SELECT 2048, 1, DATE '2025-01-01',
       jsonb_build_object('items', (SELECT jsonb_agg(jsonb_build_object('cat', 'c' || i, 'sub', 's' || i, 'score', (i % 10)::float8 + 1.0)) FROM generate_series(1, 64) i));

INSERT INTO w9_t3a_f65 SELECT * FROM w9_t3a_f63 WHERE id < 2048;
INSERT INTO w9_t3a_f65
SELECT 2048, 1, DATE '2025-01-01',
       jsonb_build_object('items', (SELECT jsonb_agg(jsonb_build_object('cat', 'c' || i, 'sub', 's' || i, 'score', (i % 10)::float8 + 1.0)) FROM generate_series(1, 65) i));

VACUUM (FREEZE, ANALYZE) w9_t3a_f63, w9_t3a_f64, w9_t3a_f65;
CREATE INDEX w9_t3a_f63_col ON w9_t3a_f63 USING sift_col (entity_id, happened, id, doc)
    WITH (paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, score float8}',
          list_lookup = 'doc.items: entity_id -> w9_ts_ent(id, kind) | w9_ts_map(kind, cat=cat, sub=sub) -> (mcat, msub) where mcat IS NOT NULL bypass doc.mapped');
CREATE INDEX w9_t3a_f64_col ON w9_t3a_f64 USING sift_col (entity_id, happened, id, doc)
    WITH (paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, score float8}',
          list_lookup = 'doc.items: entity_id -> w9_ts_ent(id, kind) | w9_ts_map(kind, cat=cat, sub=sub) -> (mcat, msub) where mcat IS NOT NULL bypass doc.mapped');
CREATE INDEX w9_t3a_f65_col ON w9_t3a_f65 USING sift_col (entity_id, happened, id, doc)
    WITH (paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, score float8}',
          list_lookup = 'doc.items: entity_id -> w9_ts_ent(id, kind) | w9_ts_map(kind, cat=cat, sub=sub) -> (mcat, msub) where mcat IS NOT NULL bypass doc.mapped');
ANALYZE w9_t3a_f63, w9_t3a_f64, w9_t3a_f65;

SELECT pg_temp.stream_parity(pg_temp.two_arm_query('w9_t3a_f63'), 1) AS t3_5_63_ser,
       pg_temp.stream_parity(pg_temp.two_arm_query('w9_t3a_f64'), 1) AS t3_5_64_ser,
       pg_temp.stream_parity(pg_temp.two_arm_query('w9_t3a_f65'), 1) AS t3_5_65_ser,
       pg_temp.stream_parity(pg_temp.two_arm_query('w9_t3a_f65'), 4) AS t3_5_65_par;

SELECT (i63.streamed_arms = 3 AND i64.streamed_arms = 3 AND i65.streamed_arms = 3 AND i65p.streamed_arms = 3) AS t3_5_all_streamed_1_traversal
FROM pg_temp.stream_plan_info(pg_temp.two_arm_query('w9_t3a_f63'), 1) i63,
     pg_temp.stream_plan_info(pg_temp.two_arm_query('w9_t3a_f64'), 1) i64,
     pg_temp.stream_plan_info(pg_temp.two_arm_query('w9_t3a_f65'), 1) i65,
     pg_temp.stream_plan_info(pg_temp.two_arm_query('w9_t3a_f65'), 4) i65p;

-- ============================================================================
-- T3-13: 1 vs 4 workers on short and long facts (cross-batch complete facts)
-- ============================================================================
CREATE TABLE w9_t3a_short (id bigint PRIMARY KEY, entity_id int4 NOT NULL, happened date NOT NULL, doc jsonb NOT NULL) WITH (autovacuum_enabled = false);
CREATE TABLE w9_t3a_long (id bigint PRIMARY KEY, entity_id int4 NOT NULL, happened date NOT NULL, doc jsonb NOT NULL) WITH (autovacuum_enabled = false);

INSERT INTO w9_t3a_short
SELECT g, 1 + (g % 4), DATE '2025-01-01' + (g % 60),
       jsonb_build_object('items', jsonb_build_array(
           jsonb_build_object('cat', 'c' || (g % 6), 'sub', 's' || (g % 6), 'score', ((g * 3) % 10)::float8 + 1.0),
           jsonb_build_object('cat', 'c' || ((g + 1) % 6), 'sub', 's' || ((g + 1) % 6), 'score', ((g * 7) % 10)::float8 + 1.0)
       ))
FROM generate_series(1, 4096) g;

INSERT INTO w9_t3a_long
SELECT g, 1 + (g % 4), DATE '2025-01-01' + (g % 60),
       jsonb_build_object('items', (
           SELECT jsonb_agg(jsonb_build_object('cat', 'c' || (i % 12), 'sub', 's' || (i % 12), 'score', ((g + i) % 10)::float8 + 1.0))
           FROM generate_series(1, 60) i
       ))
FROM generate_series(1, 256) g;

VACUUM (FREEZE, ANALYZE) w9_t3a_short, w9_t3a_long;
CREATE INDEX w9_t3a_short_col ON w9_t3a_short USING sift_col (entity_id, happened, id, doc)
    WITH (paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, score float8}',
          list_lookup = 'doc.items: entity_id -> w9_ts_ent(id, kind) | w9_ts_map(kind, cat=cat, sub=sub) -> (mcat, msub) where mcat IS NOT NULL bypass doc.mapped');
CREATE INDEX w9_t3a_long_col ON w9_t3a_long USING sift_col (entity_id, happened, id, doc)
    WITH (paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, score float8}',
          list_lookup = 'doc.items: entity_id -> w9_ts_ent(id, kind) | w9_ts_map(kind, cat=cat, sub=sub) -> (mcat, msub) where mcat IS NOT NULL bypass doc.mapped');
ANALYZE w9_t3a_short, w9_t3a_long;

SELECT pg_temp.stream_parity(pg_temp.two_arm_query('w9_t3a_short'), 1) AS t3_13_short_1w,
       pg_temp.stream_parity(pg_temp.two_arm_query('w9_t3a_short'), 4) AS t3_13_short_4w,
       pg_temp.stream_parity(pg_temp.two_arm_query('w9_t3a_long'), 1) AS t3_13_long_1w,
       pg_temp.stream_parity(pg_temp.two_arm_query('w9_t3a_long'), 4) AS t3_13_long_4w;

SELECT (s1.streamed_arms = 3 AND s1.par_batches = 0 AND s4.streamed_arms = 3 AND s4.par_batches > 0) AS t3_13_short_par_active,
       (l1.streamed_arms = 3 AND l1.par_batches = 0 AND l4.streamed_arms = 3 AND l4.par_batches > 0) AS t3_13_long_par_active
FROM pg_temp.stream_plan_info(pg_temp.two_arm_query('w9_t3a_short'), 1) s1,
     pg_temp.stream_plan_info(pg_temp.two_arm_query('w9_t3a_short'), 4) s4,
     pg_temp.stream_plan_info(pg_temp.two_arm_query('w9_t3a_long'), 1) l1,
     pg_temp.stream_plan_info(pg_temp.two_arm_query('w9_t3a_long'), 4) l4;

-- ============================================================================
-- T3-14: Per-fact grouping hash/open-addressing scaling 8, 32, 64 groups/fact
-- ============================================================================
CREATE TABLE w9_t3a_g8 (id bigint PRIMARY KEY, entity_id int4 NOT NULL, happened date NOT NULL, doc jsonb NOT NULL) WITH (autovacuum_enabled = false);
CREATE TABLE w9_t3a_g32 (id bigint PRIMARY KEY, entity_id int4 NOT NULL, happened date NOT NULL, doc jsonb NOT NULL) WITH (autovacuum_enabled = false);
CREATE TABLE w9_t3a_g64 (id bigint PRIMARY KEY, entity_id int4 NOT NULL, happened date NOT NULL, doc jsonb NOT NULL) WITH (autovacuum_enabled = false);

INSERT INTO w9_t3a_g8
SELECT g, 1 + (g % 4), DATE '2025-01-01' + (g % 30),
       jsonb_build_object('items', (SELECT jsonb_agg(jsonb_build_object('cat', 'c' || (i % 8), 'sub', 's' || (i % 8), 'score', ((g + i) % 10)::float8 + 1.0)) FROM generate_series(1, 16) i))
FROM generate_series(1, 256) g;

INSERT INTO w9_t3a_g32
SELECT g, 1 + (g % 4), DATE '2025-01-01' + (g % 30),
       jsonb_build_object('items', (SELECT jsonb_agg(jsonb_build_object('cat', 'c' || (i % 32), 'sub', 's' || (i % 32), 'score', ((g + i) % 10)::float8 + 1.0)) FROM generate_series(1, 64) i))
FROM generate_series(1, 128) g;

INSERT INTO w9_t3a_g64
SELECT g, 1 + (g % 4), DATE '2025-01-01' + (g % 30),
       jsonb_build_object('items', (SELECT jsonb_agg(jsonb_build_object('cat', 'c' || (i % 64), 'sub', 's' || (i % 64), 'score', ((g + i) % 10)::float8 + 1.0)) FROM generate_series(1, 128) i))
FROM generate_series(1, 64) g;

VACUUM (FREEZE, ANALYZE) w9_t3a_g8, w9_t3a_g32, w9_t3a_g64;
CREATE INDEX w9_t3a_g8_col ON w9_t3a_g8 USING sift_col (entity_id, happened, id, doc)
    WITH (paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, score float8}',
          list_lookup = 'doc.items: entity_id -> w9_ts_ent(id, kind) | w9_ts_map(kind, cat=cat, sub=sub) -> (mcat, msub) where mcat IS NOT NULL bypass doc.mapped');
CREATE INDEX w9_t3a_g32_col ON w9_t3a_g32 USING sift_col (entity_id, happened, id, doc)
    WITH (paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, score float8}',
          list_lookup = 'doc.items: entity_id -> w9_ts_ent(id, kind) | w9_ts_map(kind, cat=cat, sub=sub) -> (mcat, msub) where mcat IS NOT NULL bypass doc.mapped');
CREATE INDEX w9_t3a_g64_col ON w9_t3a_g64 USING sift_col (entity_id, happened, id, doc)
    WITH (paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, score float8}',
          list_lookup = 'doc.items: entity_id -> w9_ts_ent(id, kind) | w9_ts_map(kind, cat=cat, sub=sub) -> (mcat, msub) where mcat IS NOT NULL bypass doc.mapped');
ANALYZE w9_t3a_g8, w9_t3a_g32, w9_t3a_g64;

SELECT pg_temp.stream_parity(pg_temp.two_arm_query('w9_t3a_g8'), 1) AS t3_14_g8_ser,
       pg_temp.stream_parity(pg_temp.two_arm_query('w9_t3a_g8'), 4) AS t3_14_g8_par,
       pg_temp.stream_parity(pg_temp.two_arm_query('w9_t3a_g32'), 1) AS t3_14_g32_ser,
       pg_temp.stream_parity(pg_temp.two_arm_query('w9_t3a_g32'), 4) AS t3_14_g32_par,
       pg_temp.stream_parity(pg_temp.two_arm_query('w9_t3a_g64'), 1) AS t3_14_g64_ser,
       pg_temp.stream_parity(pg_temp.two_arm_query('w9_t3a_g64'), 4) AS t3_14_g64_par;

SELECT (g8.streamed_arms = 3 AND g32.streamed_arms = 3 AND g64.streamed_arms = 3) AS t3_14_all_streamed
FROM pg_temp.stream_plan_info(pg_temp.two_arm_query('w9_t3a_g8'), 4) g8,
     pg_temp.stream_plan_info(pg_temp.two_arm_query('w9_t3a_g32'), 4) g32,
     pg_temp.stream_plan_info(pg_temp.two_arm_query('w9_t3a_g64'), 4) g64;

-- A worker thread fails at its first batch: the query ends with an error instead of waiting for that batch, and the session goes on.
CREATE FUNCTION pg_temp.stream_failure(q text, threads int) RETURNS text LANGUAGE plpgsql AS $$
BEGIN
    PERFORM * FROM pg_temp.stream_plan_info(q, threads);
    RETURN 'no error';
EXCEPTION WHEN OTHERS THEN
    RETURN SQLSTATE;
END $$;
SET statement_timeout = '60s';
SET sift.test_stream_worker_fail = on;
SELECT pg_temp.stream_failure(pg_temp.two_arm_query('w9_t3a_short'), 4) AS failed_worker;
RESET sift.test_stream_worker_fail;
RESET statement_timeout;
SELECT pg_temp.stream_parity(pg_temp.two_arm_query('w9_t3a_short'), 4) AS after_the_failure;

DROP TABLE w9_t3a_f63, w9_t3a_f64, w9_t3a_f65, w9_t3a_short, w9_t3a_long, w9_t3a_g8, w9_t3a_g32, w9_t3a_g64, w9_ts_ent, w9_ts_map CASCADE;
DROP EXTENSION pg_sift;
