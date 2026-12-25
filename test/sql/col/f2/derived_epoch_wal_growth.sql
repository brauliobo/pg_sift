\set ON_ERROR_STOP 1
\pset pager off

-- Refresh WAL for derived epoch pages must not grow with total part count.
-- Compare 100 parts (1 epoch page) vs 600 parts (3 epoch pages at EPOCH_CAP=254)
-- for sift_preagg (part and granule) and sift_proj.

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE ep_sm (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamp,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = off);

CREATE TABLE ep_lg (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamp,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = off);

INSERT INTO ep_sm
SELECT (b - 1) * 10 + i, 1 + (i % 10), DATE '2020-01-01' + b, NULL,
       jsonb_build_object('m', jsonb_build_object('s1', i))
FROM generate_series(1, 100) b, generate_series(1, 10) i;

INSERT INTO ep_lg
SELECT (b - 1) * 10 + i, 1 + (i % 10), DATE '2020-01-01' + b, NULL,
       jsonb_build_object('m', jsonb_build_object('s1', i))
FROM generate_series(1, 600) b, generate_series(1, 10) i;

VACUUM (FREEZE, ANALYZE) ep_sm, ep_lg;

CREATE INDEX ep_sm_col ON ep_sm USING sift_col (id, entity_id, ts, deleted_at, doc)
WITH (key_order = 'ts, id', time_slice = 'day', paths = 'doc.m.* float8', preagg = 'off');

CREATE INDEX ep_lg_col ON ep_lg USING sift_col (id, entity_id, ts, deleted_at, doc)
WITH (key_order = 'ts, id', time_slice = 'day', paths = 'doc.m.* float8', preagg = 'off');

CREATE INDEX ep_sm_pa_part ON ep_sm USING sift_preagg (entity_id, date_trunc('month', ts::timestamp))
WITH (unnest = 'doc.m.*', measures = 'avg(value), count(value)', granularity = 'part', refresh = 'manual')
WHERE deleted_at IS NULL;

CREATE INDEX ep_lg_pa_part ON ep_lg USING sift_preagg (entity_id, date_trunc('month', ts::timestamp))
WITH (unnest = 'doc.m.*', measures = 'avg(value), count(value)', granularity = 'part', refresh = 'manual')
WHERE deleted_at IS NULL;

CREATE INDEX ep_sm_pa_gran ON ep_sm USING sift_preagg (entity_id, date_trunc('month', ts::timestamp))
WITH (unnest = 'doc.m.*', measures = 'avg(value), count(value)', granularity = 'granule', refresh = 'manual')
WHERE deleted_at IS NULL;

CREATE INDEX ep_lg_pa_gran ON ep_lg USING sift_preagg (entity_id, date_trunc('month', ts::timestamp))
WITH (unnest = 'doc.m.*', measures = 'avg(value), count(value)', granularity = 'granule', refresh = 'manual')
WHERE deleted_at IS NULL;

CREATE INDEX ep_sm_proj ON ep_sm USING sift_proj (entity_id, ts)
WHERE deleted_at IS NULL;

CREATE INDEX ep_lg_proj ON ep_lg USING sift_proj (entity_id, ts)
WHERE deleted_at IS NULL;

SELECT count(*) FROM (
    SELECT sift.maintain(idx) FROM unnest(ARRAY[
        'ep_sm_pa_part', 'ep_lg_pa_part',
        'ep_sm_pa_gran', 'ep_lg_pa_gran',
        'ep_sm_proj', 'ep_lg_proj'
    ]) AS idx
) t;

-- Case 1: edit the newest part (1-row DELETE at the tail).
DELETE FROM ep_sm WHERE id = 1000;
DELETE FROM ep_lg WHERE id = 6000;
VACUUM (FREEZE) ep_sm, ep_lg;
SELECT count(*) FROM (
    SELECT sift.maintain('ep_sm_col'), sift.maintain('ep_lg_col')
) t;

DO $$
DECLARE
    pairs text[][] := ARRAY[
        ['ep_sm_pa_part', 'ep_lg_pa_part'],
        ['ep_sm_pa_gran', 'ep_lg_pa_gran'],
        ['ep_sm_proj',    'ep_lg_proj']
    ];
    p_sm json;
    p_lg json;
    sm_wal bigint;
    lg_wal bigint;
    sm_fpi bigint;
    lg_fpi bigint;
    i int;
BEGIN
    FOR i IN 1..array_length(pairs, 1) LOOP
        EXECUTE format('EXPLAIN (ANALYZE, BUFFERS, WAL, FORMAT JSON) SELECT sift.maintain(%L)', pairs[i][1]) INTO p_sm;
        EXECUTE format('EXPLAIN (ANALYZE, BUFFERS, WAL, FORMAT JSON) SELECT sift.maintain(%L)', pairs[i][2]) INTO p_lg;
        sm_wal := (p_sm->0->'Plan'->>'WAL Bytes')::bigint;
        lg_wal := (p_lg->0->'Plan'->>'WAL Bytes')::bigint;
        sm_fpi := (p_sm->0->'Plan'->>'WAL FPI')::bigint;
        lg_fpi := (p_lg->0->'Plan'->>'WAL FPI')::bigint;
        IF lg_wal > sm_wal * 2 + 4096 OR lg_fpi > sm_fpi + 2 THEN
            RAISE EXCEPTION 'tail edit WAL grew with part count for %: lg=% (fpi=%) vs sm=% (fpi=%)',
                pairs[i][2], lg_wal, lg_fpi, sm_wal, sm_fpi;
        END IF;
    END LOOP;
END $$;

-- Case 2: append 1 new part (part count increases).
INSERT INTO ep_sm VALUES (1001, 2, DATE '2020-01-01' + 101, NULL, '{"m":{"s1":5}}'::jsonb);
INSERT INTO ep_lg VALUES (6001, 2, DATE '2020-01-01' + 601, NULL, '{"m":{"s1":5}}'::jsonb);
VACUUM (FREEZE) ep_sm, ep_lg;
SELECT count(*) FROM (
    SELECT sift.maintain('ep_sm_col'), sift.maintain('ep_lg_col')
) t;

DO $$
DECLARE
    pairs text[][] := ARRAY[
        ['ep_sm_pa_part', 'ep_lg_pa_part'],
        ['ep_sm_pa_gran', 'ep_lg_pa_gran'],
        ['ep_sm_proj',    'ep_lg_proj']
    ];
    p_sm json;
    p_lg json;
    sm_wal bigint;
    lg_wal bigint;
    sm_fpi bigint;
    lg_fpi bigint;
    i int;
BEGIN
    FOR i IN 1..array_length(pairs, 1) LOOP
        EXECUTE format('EXPLAIN (ANALYZE, BUFFERS, WAL, FORMAT JSON) SELECT sift.maintain(%L)', pairs[i][1]) INTO p_sm;
        EXECUTE format('EXPLAIN (ANALYZE, BUFFERS, WAL, FORMAT JSON) SELECT sift.maintain(%L)', pairs[i][2]) INTO p_lg;
        sm_wal := (p_sm->0->'Plan'->>'WAL Bytes')::bigint;
        lg_wal := (p_lg->0->'Plan'->>'WAL Bytes')::bigint;
        sm_fpi := (p_sm->0->'Plan'->>'WAL FPI')::bigint;
        lg_fpi := (p_lg->0->'Plan'->>'WAL FPI')::bigint;
        IF lg_wal > sm_wal * 2 + 4096 OR lg_fpi > sm_fpi + 2 THEN
            RAISE EXCEPTION 'append WAL grew with part count for %: lg=% (fpi=%) vs sm=% (fpi=%)',
                pairs[i][2], lg_wal, lg_fpi, sm_wal, sm_fpi;
        END IF;
    END LOOP;
END $$;

-- Case 3: edit an old part (day 1) and verify correctness + sift.check.
DELETE FROM ep_lg WHERE id = 1;
VACUUM (FREEZE) ep_lg;
SELECT (sift.maintain('ep_lg_col')).status;
SELECT (sift.maintain('ep_lg_pa_part')).status;
SELECT (sift.maintain('ep_lg_pa_gran')).status;
SELECT (sift.maintain('ep_lg_proj')).status;

-- Bidirectional EXCEPT ALL parity on large table.
DO $$
DECLARE
    diff_cnt bigint;
BEGIN
    CREATE TEMP TABLE par_on AS
    SELECT entity_id, date_trunc('month', ts::timestamp) AS mo,
           count((doc->'m'->>'s1')::float8) AS cnt,
           round(avg((doc->'m'->>'s1')::float8)::numeric, 6) AS avg_v
    FROM ep_lg
    WHERE deleted_at IS NULL
    GROUP BY 1, 2;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    CREATE TEMP TABLE par_off AS
    SELECT entity_id, date_trunc('month', ts::timestamp) AS mo,
           count((doc->'m'->>'s1')::float8) AS cnt,
           round(avg((doc->'m'->>'s1')::float8)::numeric, 6) AS avg_v
    FROM ep_lg
    WHERE deleted_at IS NULL
    GROUP BY 1, 2;

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM par_on EXCEPT ALL SELECT * FROM par_off)
        UNION ALL
        (SELECT * FROM par_off EXCEPT ALL SELECT * FROM par_on)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'parity mismatch: % rows', diff_cnt;
    END IF;
END $$;

SELECT count(*) AS check_problems
FROM unnest(ARRAY[
    'ep_lg_col', 'ep_lg_pa_part', 'ep_lg_pa_gran', 'ep_lg_proj'
]) AS idx,
LATERAL sift.check(idx) AS c;

DROP TABLE ep_sm, ep_lg CASCADE;
DROP EXTENSION pg_sift;
