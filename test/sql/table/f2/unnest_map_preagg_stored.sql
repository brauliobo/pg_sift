-- Test that sift_table with a map sift_preagg answers both single-arm and
-- two-level unnest queries from stored preaggregates (not raw base fallback),
-- with bidirectional EXCEPT ALL parity against the heap.
SET client_min_messages = warning;

DROP SCHEMA IF EXISTS unnest_tbl_pa CASCADE;
CREATE SCHEMA unnest_tbl_pa;
SET search_path = unnest_tbl_pa, public;

CREATE TABLE t_heap (
    id int PRIMARY KEY,
    g_id int NOT NULL,
    dt date NOT NULL,
    doc jsonb NOT NULL
);
INSERT INTO t_heap
SELECT g,
       (g % 20) + 1,
       DATE '2025-01-01' + (g % 90),
       jsonb_build_object('m', jsonb_build_object('a' || ((g % 10) + 1), (g % 100)::int))
FROM generate_series(1, 12000) g;
ANALYZE t_heap;

CREATE TABLE t_sift (
    id int PRIMARY KEY,
    g_id int NOT NULL,
    dt date NOT NULL,
    doc jsonb NOT NULL
) USING sift_table;
SELECT sift.table_set_option('unnest_tbl_pa.t_sift', 'paths', 'doc.m.* int4') \g /dev/null
INSERT INTO t_sift SELECT * FROM t_heap;
SELECT * FROM sift.maintain('unnest_tbl_pa.t_sift') \g /dev/null
CREATE INDEX pa_map_tbl ON t_sift USING sift_preagg (g_id, date_trunc('month', dt::timestamp))
  WITH (unnest = 'doc.m.*', measures = 'sum(value), count(value)', granularity = 'granule');
SELECT * FROM sift.maintain('unnest_tbl_pa.pa_map_tbl') \g /dev/null
ANALYZE t_sift;

-- 1. Bidirectional EXCEPT ALL parity against heap for single-arm and two-level
CREATE TEMP TABLE res_one_sift AS
SELECT e.key, sum((e.value)::int) AS s
FROM unnest_tbl_pa.t_sift f, LATERAL jsonb_each_text(f.doc->'m') e
WHERE f.dt >= DATE '2025-01-01' AND f.dt < DATE '2025-02-01'
GROUP BY e.key;

CREATE TEMP TABLE res_one_heap AS
SELECT e.key, sum((e.value)::int) AS s
FROM unnest_tbl_pa.t_heap f, LATERAL jsonb_each_text(f.doc->'m') e
WHERE f.dt >= DATE '2025-01-01' AND f.dt < DATE '2025-02-01'
GROUP BY e.key;

CREATE TEMP TABLE res_two_sift AS
SELECT arm, key, sum(s) AS s
FROM (
    SELECT 'arm1' AS arm, e.key, sum((e.value)::int) AS s
    FROM unnest_tbl_pa.t_sift f, LATERAL jsonb_each_text(f.doc->'m') e
    WHERE f.dt >= DATE '2025-01-01' AND f.dt < DATE '2025-02-01'
    GROUP BY f.id, e.key
    UNION ALL
    SELECT 'arm2' AS arm, e.key, sum((e.value)::int) AS s
    FROM unnest_tbl_pa.t_sift f, LATERAL jsonb_each_text(f.doc->'m') e
    WHERE f.dt >= DATE '2025-02-01' AND f.dt < DATE '2025-03-01'
    GROUP BY f.id, e.key
) u
GROUP BY arm, key;

CREATE TEMP TABLE res_two_heap AS
SELECT arm, key, sum(s) AS s
FROM (
    SELECT 'arm1' AS arm, e.key, sum((e.value)::int) AS s
    FROM unnest_tbl_pa.t_heap f, LATERAL jsonb_each_text(f.doc->'m') e
    WHERE f.dt >= DATE '2025-01-01' AND f.dt < DATE '2025-02-01'
    GROUP BY f.id, e.key
    UNION ALL
    SELECT 'arm2' AS arm, e.key, sum((e.value)::int) AS s
    FROM unnest_tbl_pa.t_heap f, LATERAL jsonb_each_text(f.doc->'m') e
    WHERE f.dt >= DATE '2025-02-01' AND f.dt < DATE '2025-03-01'
    GROUP BY f.id, e.key
) u
GROUP BY arm, key;

SELECT count(*) AS one_diff_sift_minus_heap
FROM (SELECT * FROM res_one_sift EXCEPT ALL SELECT * FROM res_one_heap) x;
SELECT count(*) AS one_diff_heap_minus_sift
FROM (SELECT * FROM res_one_heap EXCEPT ALL SELECT * FROM res_one_sift) x;
SELECT count(*) AS two_diff_sift_minus_heap
FROM (SELECT * FROM res_two_sift EXCEPT ALL SELECT * FROM res_two_heap) x;
SELECT count(*) AS two_diff_heap_minus_sift
FROM (SELECT * FROM res_two_heap EXCEPT ALL SELECT * FROM res_two_sift) x;

-- 2. Both single-arm and two-level must answer from stored pa_map_tbl
DO $$
DECLARE
    line text;
    p_one text := '';
    p_two text := '';
BEGIN
    IF current_setting('server_version_num')::int >= 180000 THEN
        FOR line IN EXECUTE
            'EXPLAIN (ANALYZE, SIFT) SELECT e.key, sum((e.value)::int) FROM unnest_tbl_pa.t_sift f, LATERAL jsonb_each_text(f.doc->''m'') e WHERE f.dt >= DATE ''2025-01-01'' AND f.dt < DATE ''2025-02-01'' GROUP BY e.key'
        LOOP p_one := p_one || line || E'\n'; END LOOP;

        FOR line IN EXECUTE
            'EXPLAIN (ANALYZE, SIFT) SELECT arm, key, sum(s) FROM (SELECT ''arm1'' AS arm, e.key, sum((e.value)::int) AS s FROM unnest_tbl_pa.t_sift f, LATERAL jsonb_each_text(f.doc->''m'') e WHERE f.dt >= DATE ''2025-01-01'' AND f.dt < DATE ''2025-02-01'' GROUP BY f.id, e.key UNION ALL SELECT ''arm2'' AS arm, e.key, sum((e.value)::int) AS s FROM unnest_tbl_pa.t_sift f, LATERAL jsonb_each_text(f.doc->''m'') e WHERE f.dt >= DATE ''2025-02-01'' AND f.dt < DATE ''2025-03-01'' GROUP BY f.id, e.key) u GROUP BY arm, key'
        LOOP p_two := p_two || line || E'\n'; END LOOP;

        IF p_one NOT LIKE '%actual source: pa_map_tbl%' THEN
            RAISE EXCEPTION 'single-arm did not answer from pa_map_tbl: %', p_one;
        END IF;
        IF p_two NOT LIKE '%Stored Preaggregate Arms: 2%' THEN
            RAISE EXCEPTION 'two-level did not answer from stored arms: %', p_two;
        END IF;
    END IF;
    RAISE NOTICE 'stored_ok';
END $$;

DROP SCHEMA unnest_tbl_pa CASCADE;
