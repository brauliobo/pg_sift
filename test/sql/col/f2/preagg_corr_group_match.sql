\set ON_ERROR_STOP 1
\pset pager off

CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE facts_cgm (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    doc jsonb NOT NULL
);

INSERT INTO facts_cgm
SELECT
    i,
    1 + (i % 5),
    jsonb_build_object(
        'items', jsonb_build_array(
            jsonb_build_object('k1', 'a' || (i % 3), 'val', 10.0 + (i % 5)),
            jsonb_build_object('k1', 'a' || ((i + 1) % 3), 'val', 20.0 + (i % 5))
        ),
        'm', jsonb_build_object('x', 5.0 + (i % 4), 'y', 7.0 + (i % 3), 'z', 9.0)
    )
FROM generate_series(1, 2000) i;

CREATE INDEX facts_cgm_col ON facts_cgm USING sift_col (id, entity_id, doc)
    WITH (
        paths = 'doc.items[]{k1 astext, val float8}, doc.m.* float8',
        preagg = 'off',
        track_changes = 'id'
    );
VACUUM (FREEZE, ANALYZE) facts_cgm;

CREATE INDEX facts_cgm_pa ON facts_cgm USING sift_preagg (entity_id)
    WITH (
        base = 'facts_cgm_col',
        unnest = 'doc.m.*',
        measures = 'avg(value), count(value)',
        granularity = 'part',
        refresh = 'manual'
    );

-- Case 1: first group shrinks 2->1 while target group changes 3->2 (removing 'z').
UPDATE facts_cgm
SET doc = '{"items": [{"k1": "a0", "val": 15.0}], "m": {"x": 8888.0, "y": 9999.0}}'::jsonb
WHERE id = 25;

VACUUM (FREEZE) facts_cgm;
SELECT busy, status FROM sift.maintain('facts_cgm_pa');

-- Case 2: target group updated to empty ({}) while first group stays non-empty.
UPDATE facts_cgm
SET doc = '{"items": [{"k1": "a1", "val": 12.0}], "m": {}}'::jsonb
WHERE id = 30;

VACUUM (FREEZE) facts_cgm;
SELECT busy, status FROM sift.maintain('facts_cgm_pa');

DO $$
DECLARE
    diff_cnt bigint;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    CREATE TEMP TABLE _on ON COMMIT DROP AS
        SELECT entity_id, kv.key AS k, count(*) AS cnt, round(sum((kv.value)::float8)::numeric, 2) AS sv
        FROM facts_cgm, jsonb_each_text(doc->'m') kv
        GROUP BY 1, 2;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    CREATE TEMP TABLE _off ON COMMIT DROP AS
        SELECT entity_id, kv.key AS k, count(*) AS cnt, round(sum((kv.value)::float8)::numeric, 2) AS sv
        FROM facts_cgm, jsonb_each_text(doc->'m') kv
        GROUP BY 1, 2;

    RESET sift.enable_agg;
    RESET sift.enable_scan;
    RESET sift.enable_col_scan;

    SELECT count(*) INTO diff_cnt FROM (
        (TABLE _on EXCEPT ALL TABLE _off)
        UNION ALL
        (TABLE _off EXCEPT ALL TABLE _on)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'preagg corr group match mismatch: % differing rows', diff_cnt;
    END IF;
    DROP TABLE _on, _off;
END $$;

DROP TABLE facts_cgm CASCADE;
DROP EXTENSION pg_sift;
