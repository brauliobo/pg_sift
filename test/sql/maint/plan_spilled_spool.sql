-- Regression test: spilled previous.input spool during derived plan must not trigger
-- excessive temp-file read amplification from backward BufFile seeks or redundant DV sweeps.

\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on

CREATE EXTENSION pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.progress_notices = off;

CREATE TABLE facts (
    id bigserial PRIMARY KEY,
    entity_id bigint NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz,
    doc jsonb NOT NULL
);

-- 1,500 daily base parts x 20 rows = 30,000 rows (~576 KB = 72 blocks derived ledger).
INSERT INTO facts (entity_id, ts, doc)
SELECT
    d,
    DATE '2020-01-01' + (d - 1),
    jsonb_build_object('m', jsonb_build_object('a', (r % 10)::float8, 'b', ((r + 3) % 10)::float8))
FROM generate_series(1, 1500) d, generate_series(1, 20) r;

VACUUM (FREEZE, ANALYZE) facts;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, deleted_at, doc)
WITH (
    key_order = 'entity_id, ts',
    time_slice = '1 day',
    compact_l0_threshold = 2,
    paths = 'doc.m.* float8',
    preagg = basic
);

CREATE INDEX preagg_day ON facts USING sift_preagg (entity_id, ts)
WITH (
    base = facts_col,
    unnest = 'doc.m.*',
    measures = 'avg(value), count(distinct id), per_fact',
    granularity = granule,
    refresh = manual
) WHERE deleted_at IS NULL;

-- Attach settled DVs to 1,000 parts.
DELETE FROM facts WHERE id IN (
    SELECT min(id) FROM facts WHERE ts < DATE '2020-01-01' + 1000 GROUP BY ts
);
SELECT sift.maintain('facts_col') \g /dev/null
SELECT sift.maintain('preagg_day') \g /dev/null

-- Add a tiny 20-row fresh delta (1 new L1 base part) and sync once.
INSERT INTO facts (entity_id, ts, doc)
SELECT 9001, DATE '2026-01-01', jsonb_build_object('m', jsonb_build_object('a', 5.0, 'b', 8.0))
FROM generate_series(1, 10);
SELECT sift.maintain('facts_col') \g /dev/null
INSERT INTO facts (entity_id, ts, doc)
SELECT 9001, DATE '2026-01-01', jsonb_build_object('m', jsonb_build_object('a', 6.0, 'b', 9.0))
FROM generate_series(1, 10);
SELECT sift.maintain('facts_col') \g /dev/null
SELECT sift.maintain('preagg_day') \g /dev/null

-- Second tiny 20-row fresh delta (1 new L1 base part).
INSERT INTO facts (entity_id, ts, doc)
SELECT 9002, DATE '2026-01-02', jsonb_build_object('m', jsonb_build_object('a', 5.0, 'b', 8.0))
FROM generate_series(1, 10);
SELECT sift.maintain('facts_col') \g /dev/null
INSERT INTO facts (entity_id, ts, doc)
SELECT 9002, DATE '2026-01-02', jsonb_build_object('m', jsonb_build_object('a', 6.0, 'b', 9.0))
FROM generate_series(1, 10);
SELECT sift.maintain('facts_col') \g /dev/null

-- maintenance_work_mem = '1MB' forces previous.input to spill.
SET maintenance_work_mem = '1MB';

DO $$
DECLARE
    j jsonb;
    temp_read bigint;
    temp_written bigint;
    shared_hit bigint;
    base_pages bigint;
BEGIN
    SELECT relpages INTO base_pages FROM pg_class WHERE oid = 'facts_col'::regclass;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) SELECT * FROM sift.maintain(''preagg_day'')' INTO j;
    temp_read := COALESCE((j->0->'Plan'->>'Temp Read Blocks')::bigint, 0);
    temp_written := COALESCE((j->0->'Plan'->>'Temp Written Blocks')::bigint, 0);
    shared_hit := COALESCE((j->0->'Plan'->>'Shared Hit Blocks')::bigint, 0);

    IF temp_written > 0 AND temp_read > temp_written * 6 THEN
        RAISE EXCEPTION 'plan_spilled_spool_bsearch: temp_read_blks=%, temp_written_blks=%, shared_hit_blks=%',
            temp_read, temp_written, shared_hit;
    END IF;

    IF base_pages > 0 AND shared_hit > base_pages * 2 THEN
        RAISE EXCEPTION 'plan_redundant_dv_sweeps: shared_hit_blks=%, base_pages=% (expected <= %)',
            shared_hit, base_pages, base_pages * 2;
    END IF;
END $$;

-- Parity verification vs sift-off.
BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
CREATE TEMP TABLE res_on ON COMMIT DROP AS
SELECT
    k,
    count(DISTINCT f.id) AS n_facts,
    round(avg(v::float8)::numeric, 6) AS avg_v
FROM facts f
CROSS JOIN LATERAL jsonb_each_text(f.doc->'m') AS kv(k, v)
WHERE f.deleted_at IS NULL
GROUP BY 1
ORDER BY 1;

SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;

CREATE TEMP TABLE res_off ON COMMIT DROP AS
SELECT
    k,
    count(DISTINCT f.id) AS n_facts,
    round(avg(v::float8)::numeric, 6) AS avg_v
FROM facts f
CROSS JOIN LATERAL jsonb_each_text(f.doc->'m') AS kv(k, v)
WHERE f.deleted_at IS NULL
GROUP BY 1
ORDER BY 1;

DO $$
DECLARE
    diffs bigint;
BEGIN
    SELECT count(*) INTO diffs FROM (
        (SELECT * FROM res_on EXCEPT ALL SELECT * FROM res_off)
        UNION ALL
        (SELECT * FROM res_off EXCEPT ALL SELECT * FROM res_on)
    ) d;
    IF diffs <> 0 THEN
        RAISE EXCEPTION 'PARITY MISMATCH: % differing rows', diffs;
    END IF;
END $$;
COMMIT;

SELECT 'ok';

DROP TABLE facts;
DROP EXTENSION pg_sift;
