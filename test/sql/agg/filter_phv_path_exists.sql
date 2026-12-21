-- A pulled-up subquery or CTE that projects jsonb_path_exists(...) into a
-- GROUPING SETS FILTER clause wraps the call in a PlaceHolderVar on PG 18.
-- Non-outer-nulled PHVs unwrap so the path test is collected and compiled on
-- Sift; outer-nulled PHVs keep their NULL semantics.
SET client_min_messages = warning;
SET work_mem = '256MB';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;

CREATE TABLE items (
    id int PRIMARY KEY,
    grp int NOT NULL,
    val int NOT NULL,
    doc jsonb NOT NULL
);

INSERT INTO items (id, grp, val, doc)
SELECT i,
       1 + (i % 5),
       1 + ((i - 1) % 50),
       CASE WHEN i % 3 = 0 THEN '[{"tag":"a"},{"tag":"b"}]'::jsonb
            WHEN i % 3 = 1 THEN '[{"tag":"b"}]'::jsonb
            ELSE '[]'::jsonb END
FROM generate_series(1, 5000) i;

CREATE TABLE holders (
    id int PRIMARY KEY,
    grp int NOT NULL
);
INSERT INTO holders SELECT i, 1 + (i % 5) FROM generate_series(1, 50) i;

CREATE INDEX items_col ON items USING sift_col (id, grp, val, doc)
    WITH (key_order = 'grp, id', paths = 'doc[]{tag text}', preagg = off);

VACUUM ANALYZE items, holders;

CREATE FUNCTION check_phv_shape(name text, q text, want_sift boolean) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    line text;
    plan text := '';
    is_sift boolean;
    diffs int;
    ver int := current_setting('server_version_num')::int;
BEGIN
    SET LOCAL sift.enable_agg = off;
    DROP TABLE IF EXISTS _phv_ref;
    EXECUTE format('CREATE TEMP TABLE _phv_ref AS SELECT to_jsonb(r) AS row FROM (%s) r', q);

    SET LOCAL sift.enable_agg = on;
    FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
        plan := plan || line || E'\n';
    END LOOP;
    is_sift := position('Custom Scan (Sift Aggregate)' IN plan) > 0;

    DROP TABLE IF EXISTS _phv_sift;
    EXECUTE format('CREATE TEMP TABLE _phv_sift AS SELECT to_jsonb(r) AS row FROM (%s) r', q);

    SELECT count(*) INTO diffs FROM (
        (SELECT row FROM _phv_ref EXCEPT ALL SELECT row FROM _phv_sift)
        UNION ALL
        (SELECT row FROM _phv_sift EXCEPT ALL SELECT row FROM _phv_ref)
    ) d;

    IF diffs <> 0 THEN
        RETURN name || ': PARITY DIFF ' || diffs;
    END IF;
    IF want_sift AND ver >= 180000 AND NOT is_sift THEN
        RETURN name || ': EXPECTED SIFT';
    END IF;
    RETURN name || ': ok';
END $$;

SELECT check_phv_shape('flat', $$
    SELECT i.grp,
           count(i.id) AS total_cnt,
           count(i.id) FILTER (WHERE jsonb_path_exists(i.doc, '$[*] ? (@.tag == "a")') IS TRUE) AS has_a,
           count(i.id) FILTER (WHERE jsonb_path_exists(i.doc, '$[*] ? (@.tag != "a")') IS TRUE) AS has_other
    FROM items i
    GROUP BY GROUPING SETS ((i.grp), ())
    ORDER BY i.grp NULLS LAST
$$, true);

SELECT check_phv_shape('subquery', $$
    SELECT t.grp,
           count(t.id) AS total_cnt,
           count(t.id) FILTER (WHERE t.has_a IS TRUE) AS has_a,
           count(t.id) FILTER (WHERE t.has_other IS TRUE) AS has_other
    FROM (
        SELECT i.id, i.grp,
               jsonb_path_exists(i.doc, '$[*] ? (@.tag == "a")') AS has_a,
               jsonb_path_exists(i.doc, '$[*] ? (@.tag != "a")') AS has_other
        FROM items i
    ) t
    GROUP BY GROUPING SETS ((t.grp), ())
    ORDER BY t.grp NULLS LAST
$$, true);

SELECT check_phv_shape('cte', $$
    WITH t AS (
        SELECT i.id, i.grp,
               jsonb_path_exists(i.doc, '$[*] ? (@.tag == "a")') AS has_a,
               jsonb_path_exists(i.doc, '$[*] ? (@.tag != "a")') AS has_other
        FROM items i
    )
    SELECT t.grp,
           count(t.id) AS total_cnt,
           count(t.id) FILTER (WHERE t.has_a IS TRUE) AS has_a,
           count(t.id) FILTER (WHERE t.has_other IS TRUE) AS has_other
    FROM t
    GROUP BY GROUPING SETS ((t.grp), ())
    ORDER BY t.grp NULLS LAST
$$, true);

SELECT check_phv_shape('outer_join_null', $$
    SELECT h.grp,
           count(h.id) AS total_cnt,
           count(h.id) FILTER (WHERE t.has_a IS TRUE) AS has_a,
           count(h.id) FILTER (WHERE t.has_a IS NULL) AS is_null
    FROM holders h
    LEFT JOIN (
        SELECT i.id,
               jsonb_path_exists(i.doc, '$[*] ? (@.tag == "a")') AS has_a
        FROM items i
        WHERE i.val > 40
    ) t ON t.id = h.id
    GROUP BY GROUPING SETS ((h.grp), ())
    ORDER BY h.grp NULLS LAST
$$, false);

DROP FUNCTION check_phv_shape(text, text, boolean);
DROP TABLE holders, items;
