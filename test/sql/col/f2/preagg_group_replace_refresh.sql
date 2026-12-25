\set ON_ERROR_STOP 1
CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE facts (
    id int PRIMARY KEY,
    k1 int NOT NULL,
    ts date NOT NULL,
    doc jsonb NOT NULL
);

INSERT INTO facts
SELECT
    i,
    1 + (i % 5),
    DATE '2025-01-01' + (i % 30),
    jsonb_build_object(
        'g1', jsonb_build_array(
            jsonb_build_object('tag', 'a' || (i % 3), 'val', 10.0 + (i % 5))
        ),
        'g2', jsonb_build_object('x', 5.0 + (i % 4), 'y', 7.0 + (i % 3), 'z', 9.0)
    )
FROM generate_series(1, 500) i;

-- g1[] is the first shredded group of doc; g2.* is a non-first shredded group.
CREATE INDEX facts_col ON facts USING sift_col (id, k1, ts, doc)
    WITH (
        key_order = 'k1, ts',
        paths = 'doc.g1[]{tag astext, val float8}, doc.g2.* float8',
        preagg = 'off',
        track_changes = 'id'
    );
VACUUM (FREEZE, ANALYZE) facts;

CREATE INDEX facts_preagg_g2 ON facts USING sift_preagg (k1)
    WITH (
        base = 'facts_col',
        unnest = 'doc.g2.*',
        measures = 'avg(value), count(value), count(distinct id)',
        granularity = 'granule',
        refresh = 'manual'
    );

CREATE OR REPLACE FUNCTION pg_temp.assert_g2_parity(step text) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    diff_cnt bigint;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    CREATE TEMP TABLE _on ON COMMIT DROP AS
        SELECT k1, kv.key AS k, count(*) AS cnt, count(DISTINCT id) AS cid,
               round(sum((kv.value)::float8)::numeric, 4) AS sv
        FROM facts, jsonb_each_text(doc->'g2') kv
        GROUP BY 1, 2;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    CREATE TEMP TABLE _off ON COMMIT DROP AS
        SELECT k1, kv.key AS k, count(*) AS cnt, count(DISTINCT id) AS cid,
               round(sum((kv.value)::float8)::numeric, 4) AS sv
        FROM facts, jsonb_each_text(doc->'g2') kv
        GROUP BY 1, 2;

    RESET sift.enable_agg;
    RESET sift.enable_scan;
    RESET sift.enable_col_scan;

    SELECT count(*) INTO diff_cnt FROM (
        (TABLE _on EXCEPT ALL TABLE _off)
        UNION ALL
        (TABLE _off EXCEPT ALL TABLE _on)
    ) d;
    DROP TABLE _on, _off;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION '[%] parity mismatch (% rows)', step, diff_cnt;
    END IF;
END $$;

UPDATE facts
SET doc = jsonb_set(doc, '{g2}', '{"x": 5000.0, "y": 6000.0}'::jsonb)
WHERE id BETWEEN 1 AND 10;

SELECT pg_temp.assert_g2_parity('before_maintain');

SELECT busy, status FROM sift.maintain('facts_preagg_g2');
SELECT pg_temp.assert_g2_parity('after_maintain_before_vacuum');

VACUUM (FREEZE) facts;
SELECT busy, status FROM sift.maintain('facts_preagg_g2');
SELECT pg_temp.assert_g2_parity('after_vacuum_maintain');

DROP TABLE facts CASCADE;
DROP EXTENSION pg_sift;
