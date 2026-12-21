-- Verify scope granule routing stays active when col_delta pages touch only
-- non-routing columns (dims/measures), and remains exact when deltas touch
-- routing columns (member, time, or partial-index predicate), both before and
-- after VACUUM folds the delta.

\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET work_mem = '256MB';

CREATE TABLE srcd_mem (
    k1         int NOT NULL,
    entity_id  int NOT NULL,
    deleted_at timestamp
);

CREATE TABLE srcd_map (
    src_id  int NOT NULL,
    src_key text NOT NULL,
    out_k1  text NOT NULL
);

CREATE TABLE srcd_fact (
    id         int NOT NULL,
    entity_id  int NOT NULL,
    src_id     int NOT NULL,
    dim1       text NOT NULL,
    ts         date NOT NULL,
    deleted_at timestamp,
    doc        jsonb NOT NULL
);

-- Each k1 holds 2 widely-spaced entities so zone maps cannot prune the middle
-- granules; scope routing is required to prune most granules.
INSERT INTO srcd_mem (k1, entity_id, deleted_at)
SELECT 1 + ((e - 1) % 50), e, NULL::timestamp
FROM generate_series(1, 100) AS e;

INSERT INTO srcd_map (src_id, src_key, out_k1)
VALUES (1, 'a', 'c1'), (1, 'b', 'c2');

-- 120000 rows span 30 granules across 2 partitions so scope routing prunes most granules.
INSERT INTO srcd_fact (id, entity_id, src_id, dim1, ts, deleted_at, doc)
SELECT
    g,
    1 + ((g - 1) % 100),
    1,
    'd_' || (g % 5),
    DATE '2025-01-01' + ((g - 1) / 100) % 365,
    NULL::timestamp,
    jsonb_build_object('a', 8.0, 'b', 7.0)
FROM generate_series(1, 120000) AS g; -- 120k rows populate multiple scope granules before and after col_delta fold

CREATE UNIQUE INDEX srcd_mem_active_idx ON srcd_mem (k1, entity_id) WHERE deleted_at IS NULL;

SET client_min_messages = warning;
CREATE INDEX srcd_fact_col ON srcd_fact USING sift_col (id, entity_id, src_id, dim1, ts, deleted_at, doc)
WITH (key_order = 'entity_id, ts', paths = 'doc.* float8', track_changes = id);

CREATE INDEX srcd_fact_scope ON srcd_fact USING sift_scope (entity_id, ts)
WITH (
    base = srcd_fact_col,
    pairs = 'srcd_mem(entity_id, k1) using srcd_mem_active_idx',
    dims = 'src_id, dim1',
    measures = 'doc.*: [6.0, 8.0]'
)
WHERE (deleted_at IS NULL);
SET client_min_messages = notice;

VACUUM ANALYZE srcd_mem, srcd_map, srcd_fact;

CREATE OR REPLACE FUNCTION pg_temp.check_route_case(label text, q text, expect_route boolean)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    off_rows jsonb;
    on_rows  jsonb;
    plan     text;
    kept     boolean;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', q) INTO off_rows;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', q) INTO on_rows;

    IF off_rows IS DISTINCT FROM on_rows THEN
        RAISE EXCEPTION '[%] parity mismatch: off=% on=%', label, off_rows, on_rows;
    END IF;

    IF current_setting('server_version_num')::int >= 180000 THEN
        SELECT string_agg(line, E'\n') INTO plan
        FROM pg_temp.explain_sift_lines(q) AS line;
        kept := position('Scope Granules Kept:' IN plan) > 0;
        IF expect_route IS TRUE AND NOT kept THEN
            RAISE EXCEPTION '[%] expected Scope Granules Kept in plan:%', label, E'\n' || plan;
        END IF;
        IF expect_route IS FALSE AND kept THEN
            RAISE EXCEPTION '[%] expected Scope Granules Kept absent from plan:%', label, E'\n' || plan;
        END IF;
    END IF;

    RETURN format('%s: parity=ok', label);
END;
$$;

CREATE OR REPLACE FUNCTION pg_temp.explain_sift_lines(sql_text text)
RETURNS SETOF text LANGUAGE plpgsql AS $$
BEGIN
    RETURN QUERY EXECUTE 'EXPLAIN (ANALYZE, SIFT) ' || sql_text;
END;
$$;

\set q 'SELECT coalesce(m.out_k1, r.key) AS k1, count(DISTINCT f.id) AS cnt, round(avg((r.value #>> ''{}'')::float8)::numeric, 6) AS avg_v FROM srcd_fact f CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value) LEFT JOIN srcd_map m ON m.src_id = f.src_id AND m.src_key = r.key WHERE f.deleted_at IS NULL AND f.ts >= DATE ''2025-01-01'' AND f.ts <= DATE ''2025-12-31'' AND f.entity_id IN (SELECT entity_id FROM srcd_mem WHERE deleted_at IS NULL AND k1 = 1) GROUP BY 1 ORDER BY 1'

SELECT pg_temp.check_route_case('baseline', :'q', true);

-- Unrelated dim update: router must stay active.
UPDATE srcd_fact SET dim1 = 'd_changed' WHERE id = 99;
SELECT pg_temp.check_route_case('after_dim_update', :'q', true);

-- Unrelated measure update: router must stay active.
UPDATE srcd_fact SET doc = jsonb_build_object('a', 6.0, 'b', 7.0) WHERE id = 98;
SELECT pg_temp.check_route_case('after_measure_update', :'q', true);

VACUUM srcd_fact;
SELECT pg_temp.check_route_case('after_vacuum_nonroute', :'q', true);

-- Member column update: move a row from entity 97 (k1=47) into entity 1 (k1=1).
UPDATE srcd_fact SET entity_id = 1 WHERE id = 97;
SELECT pg_temp.check_route_case('after_member_update', :'q', NULL);

-- Time column update: move a row of entity 1 (k1=1) outside the queried span.
UPDATE srcd_fact SET ts = DATE '2024-12-31' WHERE id = 1;
SELECT pg_temp.check_route_case('after_time_update', :'q', NULL);

-- Partial-index predicate column update: soft-delete a row of entity 1 (k1=1).
UPDATE srcd_fact SET deleted_at = TIMESTAMP '2025-06-01 00:00:00' WHERE id = 101;
SELECT pg_temp.check_route_case('after_predicate_update', :'q', false);

VACUUM srcd_fact;
SELECT pg_temp.check_route_case('after_vacuum_route', :'q', false);

DROP TABLE srcd_fact, srcd_map, srcd_mem;
DROP EXTENSION pg_sift;
