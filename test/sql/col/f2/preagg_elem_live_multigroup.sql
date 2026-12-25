\set ON_ERROR_STOP 1

SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE facts_elem_mgrp (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    doc jsonb NOT NULL
);

INSERT INTO facts_elem_mgrp
SELECT
    i,
    1 + (i % 5),
    DATE '2025-01-01' + (i % 30),
    jsonb_build_object(
        'items', jsonb_build_array(
            jsonb_build_object('k1', 'a' || (i % 3), 'val', 10.0 + (i % 5))
        ),
        'm', jsonb_build_object('x', 5.0 + (i % 4), 'y', 7.0)
    )
FROM generate_series(1, 500) i;

CREATE INDEX facts_elem_mgrp_col ON facts_elem_mgrp USING sift_col (id, entity_id, ts, doc)
    WITH (
        key_order = 'entity_id, ts',
        paths = 'doc.items[]{k1 astext, val float8}, doc.m.* float8',
        preagg = 'off',
        track_changes = 'id'
    );
VACUUM (FREEZE, ANALYZE) facts_elem_mgrp;

CREATE INDEX preagg_elem_mgrp ON facts_elem_mgrp USING sift_preagg (entity_id)
    WITH (
        base = 'facts_elem_mgrp_col',
        unnest = 'doc.items',
        dims = 'k1',
        measures = 'avg(val), count(val), per_fact',
        granularity = 'granule',
        refresh = 'manual'
    );

CREATE OR REPLACE FUNCTION pg_temp.assert_elem_parity(tag text) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    diff_cnt bigint;
    sample_diff text;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    CREATE TEMP TABLE _on ON COMMIT DROP AS
        SELECT entity_id, elem->>'k1' AS k1, count(*) AS cnt, round(sum((elem->>'val')::float8)::numeric, 6) AS sv
        FROM facts_elem_mgrp, jsonb_array_elements(doc->'items') elem
        GROUP BY 1, 2;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    CREATE TEMP TABLE _off ON COMMIT DROP AS
        SELECT entity_id, elem->>'k1' AS k1, count(*) AS cnt, round(sum((elem->>'val')::float8)::numeric, 6) AS sv
        FROM facts_elem_mgrp, jsonb_array_elements(doc->'items') elem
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
            FROM _on o FULL OUTER JOIN _off f USING (entity_id, k1)
            WHERE o.cnt IS DISTINCT FROM f.cnt OR o.sv IS DISTINCT FROM f.sv
            ORDER BY entity_id, k1
            LIMIT 5
        ) s;
        DROP TABLE _on, _off;
        RAISE EXCEPTION '[%] element preagg live overlay parity mismatch (% rows): %', tag, diff_cnt, sample_diff;
    END IF;
    DROP TABLE _on, _off;
END $$;

-- 1 element in doc.items, 2 keys in doc.m
UPDATE facts_elem_mgrp
SET doc = jsonb_set(doc, '{items}', '[{"k1": "a0", "val": 999.0}]'::jsonb)
WHERE id = 11;
SELECT pg_temp.assert_elem_parity('case1_1elem_2keys');

-- 3 elements in doc.items, 1 key in doc.m
UPDATE facts_elem_mgrp
SET doc = '{"items": [{"k1": "a0", "val": 100.0}, {"k1": "a1", "val": 200.0}, {"k1": "a2", "val": 300.0}], "m": {"x": 1.0}}'::jsonb
WHERE id = 16;
SELECT pg_temp.assert_elem_parity('case2_3elems_1key');

-- 2 elements in doc.items, 3 keys in doc.m
UPDATE facts_elem_mgrp
SET doc = '{"items": [{"k1": "a0", "val": 11.0}, {"k1": "a1", "val": 22.0}], "m": {"x": 1.0, "y": 2.0, "z": 3.0}}'::jsonb
WHERE id = 26;
SELECT pg_temp.assert_elem_parity('case3_2elems_3keys');

-- unrelated group update only
UPDATE facts_elem_mgrp
SET doc = jsonb_set(doc, '{m,x}', '42.0'::jsonb)
WHERE id = 21;
SELECT pg_temp.assert_elem_parity('case4_unrelated_group');

SELECT sift.maintain('facts_elem_mgrp_col'::regclass);
SELECT pg_temp.assert_elem_parity('after_maintain');

DROP TABLE facts_elem_mgrp CASCADE;

-- Partial element preagg: updating an excluded row must not inject elements.
CREATE TABLE facts_elem_partial_pred (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    deleted_at timestamp,
    doc jsonb NOT NULL
);

INSERT INTO facts_elem_partial_pred
SELECT
    i,
    1 + (i % 5),
    CASE WHEN i <= 10 THEN TIMESTAMP '2025-01-02 00:00:00' ELSE NULL END,
    jsonb_build_object(
        'items', jsonb_build_array(
            jsonb_build_object('k1', 'a' || (i % 3), 'val', 10.0 + (i % 5))
        )
    )
FROM generate_series(1, 500) i;

CREATE INDEX facts_elem_partial_pred_col ON facts_elem_partial_pred
    USING sift_col (id, entity_id, deleted_at, doc)
    WITH (
        key_order = 'entity_id',
        paths = 'doc.items[]{k1 astext, val float8}',
        preagg = 'off',
        track_changes = 'id'
    );
VACUUM (FREEZE, ANALYZE) facts_elem_partial_pred;

CREATE INDEX preagg_elem_partial_pred ON facts_elem_partial_pred
    USING sift_preagg (entity_id)
    WITH (
        base = 'facts_elem_partial_pred_col',
        unnest = 'doc.items',
        dims = 'k1',
        measures = 'avg(val), count(val), per_fact',
        granularity = 'granule',
        refresh = 'manual'
    ) WHERE deleted_at IS NULL;

CREATE OR REPLACE FUNCTION pg_temp.assert_partial_parity(tag text) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    diff_cnt bigint;
    sample_diff text;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    CREATE TEMP TABLE _on ON COMMIT DROP AS
        SELECT entity_id, elem->>'k1' AS k1, count(*) AS cnt, round(sum((elem->>'val')::float8)::numeric, 6) AS sv
        FROM facts_elem_partial_pred, jsonb_array_elements(doc->'items') elem
        WHERE deleted_at IS NULL
        GROUP BY 1, 2;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    CREATE TEMP TABLE _off ON COMMIT DROP AS
        SELECT entity_id, elem->>'k1' AS k1, count(*) AS cnt, round(sum((elem->>'val')::float8)::numeric, 6) AS sv
        FROM facts_elem_partial_pred, jsonb_array_elements(doc->'items') elem
        WHERE deleted_at IS NULL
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
            FROM _on o FULL OUTER JOIN _off f USING (entity_id, k1)
            WHERE o.cnt IS DISTINCT FROM f.cnt OR o.sv IS DISTINCT FROM f.sv
            ORDER BY entity_id, k1
            LIMIT 5
        ) s;
        DROP TABLE _on, _off;
        RAISE EXCEPTION '[%] partial element preagg parity mismatch (% rows): %', tag, diff_cnt, sample_diff;
    END IF;
    DROP TABLE _on, _off;
END $$;

UPDATE facts_elem_partial_pred
SET doc = '{"items": [{"k1": "a0", "val": 999.0}]}'::jsonb
WHERE id = 1;
SELECT pg_temp.assert_partial_parity('after_excluded_row_doc_update');

SELECT sift.maintain('facts_elem_partial_pred_col'::regclass);
SELECT pg_temp.assert_partial_parity('partial_after_maintain');

DROP TABLE facts_elem_partial_pred CASCADE;
