-- cover_semi() must still recognize a sift_scope pairs index when the fact
-- relation has non-empty joininfo (e.g. from joining a VALUES period table),
-- so the unindexed semi-join is folded and the stored summary is kept.
\pset format unaligned
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET sift.parallel_scan = off;
SET work_mem = '64MB';
SET TimeZone = 'UTC';

CREATE TABLE ents (
    id int PRIMARY KEY,
    region text NOT NULL
) WITH (autovacuum_enabled = false);
CREATE TABLE mem1 (
    g_id int NOT NULL,
    entity_id int NOT NULL,
    deleted_at timestamptz,
    PRIMARY KEY (g_id, entity_id)
) WITH (autovacuum_enabled = false);
CREATE TABLE maps (
    src_id int NOT NULL,
    raw_k text NOT NULL,
    out_k1 text,
    out_k2 text,
    PRIMARY KEY (src_id, raw_k)
) WITH (autovacuum_enabled = false);
CREATE TABLE facts (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    src_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO ents
SELECT i, CASE WHEN i <= 150 THEN 'R1' ELSE 'R2' END
FROM generate_series(1, 200) i;

INSERT INTO mem1(g_id, entity_id, deleted_at)
SELECT 10, i, NULL::timestamptz FROM generate_series(1, 150) i
UNION ALL
SELECT 20, i, NULL::timestamptz FROM generate_series(51, 200) i;

INSERT INTO maps
SELECT s, 'k' || k, 'ok1_' || k, 'ok2_' || (k % 2)
FROM generate_series(1, 4) s
CROSS JOIN generate_series(1, 4) k;

INSERT INTO facts
SELECT i,
       ((i - 1) % 200) + 1,
       ((i - 1) % 4) + 1,
       date '2025-01-01' + ((i % 59)::int),
       NULL,
       jsonb_build_object(
           'k1', (5.0 + (i % 5))::float8,
           'k2', (5.5 + (i % 4))::float8,
           'k3', (6.0 + (i % 4))::float8,
           'k4', (6.5 + (i % 4))::float8
       )
FROM generate_series(1, 24000) i;

CREATE UNIQUE INDEX mem1_active_pairs ON mem1(g_id, entity_id) WHERE deleted_at IS NULL;
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, src_id, ts, deleted_at, doc)
    WITH (key_order = 'entity_id, ts', paths = 'doc.* float8', preagg = 'off');
CREATE INDEX scope_a ON facts USING sift_scope (entity_id, ts)
    WITH (base = facts_col,
          pairs = 'mem1(entity_id, g_id) using mem1_active_pairs',
          dims = 'src_id',
          measures = 'src_id, doc.*: [6.0, 8.0]')
    WHERE deleted_at IS NULL;

VACUUM ANALYZE ents, mem1, maps, facts;
SELECT (sift.maintain('facts_col'::regclass)).status AS st_col;
SELECT (sift.maintain('scope_a'::regclass)).status AS st_scope;

DO $$
DECLARE
    q text := $q$
        SELECT p.period,
               coalesce(m.out_k1, r.key) AS k1,
               m.out_k2 AS k2,
               avg((r.value #>> '{}')::float8) AS avg_v,
               count(*)::bigint AS cnt,
               count(*) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0)::bigint AS hi_cnt,
               count(*) FILTER (WHERE (r.value #>> '{}')::float8 < 6.0)::bigint AS lo_cnt
        FROM facts f
        JOIN (VALUES ('p1', date '2025-01-01', date '2025-01-31'),
                     ('p2', date '2025-02-01', date '2025-02-28')) p(period, lo, hi)
          ON f.ts BETWEEN p.lo AND p.hi
        CROSS JOIN LATERAL jsonb_each(f.doc) r
        LEFT JOIN maps m ON m.src_id = f.src_id AND m.raw_k = r.key
        WHERE f.deleted_at IS NULL
          AND f.entity_id IN (SELECT entity_id FROM mem1 WHERE deleted_at IS NULL AND g_id = 10)
          AND f.entity_id IN (SELECT id FROM ents WHERE region = 'R1')
        GROUP BY p.period, coalesce(m.out_k1, r.key), m.out_k2
    $q$;
    line text;
    plan_text text := '';
    diff_cnt bigint;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = off; SET LOCAL sift.enable_scan = off; SET LOCAL sift.enable_col_scan = off';
    EXECUTE 'CREATE TEMP TABLE exp1 ON COMMIT DROP AS ' || q;
    EXECUTE 'SET LOCAL sift.enable_agg = on; SET LOCAL sift.enable_scan = on; SET LOCAL sift.enable_col_scan = on';
    EXECUTE 'CREATE TEMP TABLE act1 ON COMMIT DROP AS ' || q;

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM exp1 EXCEPT ALL SELECT * FROM act1)
        UNION ALL
        (SELECT * FROM act1 EXCEPT ALL SELECT * FROM exp1)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'parity mismatch: diff=%', diff_cnt;
    END IF;

    FOR line IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF) ' || q LOOP
        plan_text := plan_text || line || E'\n';
    END LOOP;
    IF position('Custom Scan (Sift Scope Summary)' in plan_text) = 0 THEN
        RAISE EXCEPTION 'expected Sift Scope Summary, got: %', plan_text;
    END IF;
    IF position('Scope Source: Stored summary' in plan_text) = 0 THEN
        RAISE EXCEPTION 'expected Stored summary source, got: %', plan_text;
    END IF;
    RAISE NOTICE 'cover_semi joininfo ok';
END $$;

DROP TABLE facts, maps, mem1, ents;
