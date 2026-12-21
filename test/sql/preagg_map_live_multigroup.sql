\set ON_ERROR_STOP 1

SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE facts_bloom_mgrp (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    doc jsonb NOT NULL
);

INSERT INTO facts_bloom_mgrp
SELECT
    i,
    1 + (i % 5),
    DATE '2025-01-01' + (i % 30),
    jsonb_build_object(
        'items', jsonb_build_array(
            jsonb_build_object('k1', 'a' || (i % 3), 'val', 10.0 + (i % 5))
        ),
        'm', jsonb_build_object('x', 5.0 + (i % 4), 'y', 7.0 + (i % 3), 'z', 9.0)
    )
FROM generate_series(1, 500) i;

-- doc.items[] is first leaf of doc; doc.m.* is second shredded group of doc.
CREATE INDEX facts_bloom_mgrp_col ON facts_bloom_mgrp USING sift_col (id, entity_id, ts, doc)
    WITH (
        key_order = 'entity_id, ts',
        paths = 'doc.items[]{k1 astext, val float8}, doc.m.* float8',
        preagg = 'off',
        track_changes = 'id'
    );
VACUUM (FREEZE, ANALYZE) facts_bloom_mgrp;

CREATE INDEX preagg_map_mgrp ON facts_bloom_mgrp USING sift_preagg (entity_id)
    WITH (
        base = 'facts_bloom_mgrp_col',
        unnest = 'doc.m.*',
        measures = 'avg(value), count(value), count(distinct id)',
        granularity = 'granule',
        refresh = 'manual'
    );

CREATE OR REPLACE FUNCTION pg_temp.assert_map_parity(tag text) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    diff_cnt bigint;
    sample_diff text;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    CREATE TEMP TABLE _on ON COMMIT DROP AS
        SELECT entity_id, kv.key AS k, count(*) AS cnt, count(DISTINCT id) AS cid,
               round(sum((kv.value)::float8)::numeric, 4) AS sv
        FROM facts_bloom_mgrp, jsonb_each_text(doc->'m') kv
        GROUP BY 1, 2;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    CREATE TEMP TABLE _off ON COMMIT DROP AS
        SELECT entity_id, kv.key AS k, count(*) AS cnt, count(DISTINCT id) AS cid,
               round(sum((kv.value)::float8)::numeric, 4) AS sv
        FROM facts_bloom_mgrp, jsonb_each_text(doc->'m') kv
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
        SELECT string_agg(format('on=%s off=%s', to_jsonb(o), to_jsonb(f)), '; ')
        INTO sample_diff
        FROM (
            SELECT o, f
            FROM _on o FULL OUTER JOIN _off f USING (entity_id, k)
            WHERE o.cnt IS DISTINCT FROM f.cnt OR o.cid IS DISTINCT FROM f.cid OR o.sv IS DISTINCT FROM f.sv
            ORDER BY entity_id, k
            LIMIT 4
        ) s;
        DROP TABLE _on, _off;
        RAISE EXCEPTION '[%] map preagg stale/wrong answer (% rows): %', tag, diff_cnt, sample_diff;
    END IF;
    DROP TABLE _on, _off;
END $$;

UPDATE facts_bloom_mgrp
SET doc = jsonb_set(doc, '{m}', '{"x": 5000.0, "y": 6000.0}'::jsonb)
WHERE id BETWEEN 1 AND 10;

SELECT pg_temp.assert_map_parity('before_maintain');

DROP TABLE facts_bloom_mgrp CASCADE;
