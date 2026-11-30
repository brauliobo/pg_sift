\pset format unaligned
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_visibility;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=256';
SET sift.async_maintenance = off;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

CREATE TABLE pairs (item_id int NOT NULL, grp_id int NOT NULL, PRIMARY KEY (grp_id, item_id));
INSERT INTO pairs VALUES (1, 1);
INSERT INTO pairs SELECT n, 2 FROM generate_series(2, 51) n;
CREATE TABLE fact (id int NOT NULL, item_id int NOT NULL, ts date NOT NULL, deleted_at date, category int NOT NULL, amount int NOT NULL)
WITH (fillfactor = 64, autovacuum_enabled = false);
INSERT INTO fact SELECT i, 1 + i * 37 % 120, date '2025-01-01' + (i - 1) / 120, NULL, i % 3, i % 17
FROM generate_series(1, 16000) i;
CREATE INDEX fact_item ON fact (item_id, ts, deleted_at);
-- Each build run contains item 1, so the scope overlaps several parts.
SET maintenance_work_mem = '1MB';
CREATE INDEX fact_scope ON fact USING sift_col (item_id, ts, deleted_at, category, amount)
WITH (key_order = 'item_id', scope = 'grp_id: item_id -> pairs(item_id, grp_id)', rollup_columns = 'off');
RESET maintenance_work_mem;
SELECT count(*) > 1 AS multiple_parts FROM sift.col_segments('fact_scope') WHERE units > 0;
VACUUM (FREEZE, ANALYZE) fact, pairs;
-- Update the first 5% of rows, which occupy whole heap pages at this fillfactor.
UPDATE fact SET amount = amount + 1 WHERE id <= 800;

CREATE FUNCTION pg_temp.plan_of(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE plan jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO plan;
	RETURN plan -> 0 -> 'Plan';
END $$;

CREATE FUNCTION pg_temp.rows_of(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE rows jsonb;
BEGIN
	EXECUTE format('SELECT jsonb_agg(r ORDER BY r.item_id) FROM (%s) r', q) INTO rows;
	RETURN rows;
END $$;

\set narrow 'SELECT item_id, count(*), sum(amount) FROM fact JOIN pairs USING (item_id) WHERE grp_id = 1 AND ts = date ''2025-01-02'' AND deleted_at IS NULL GROUP BY item_id'
\set wide 'SELECT item_id, count(*), sum(amount) FROM fact JOIN pairs USING (item_id) WHERE grp_id = 2 GROUP BY item_id'
SELECT pg_temp.plan_of(:'narrow') AS narrow_plan, pg_temp.rows_of(:'narrow') AS narrow_rows \gset
SELECT jsonb_path_exists(:'narrow_plan', 'strict $.** ? (@."Node Type" == "Nested Loop")')
       AND jsonb_path_exists(:'narrow_plan', 'strict $.** ? (@."Index Name" == "fact_item")') AS nested_loop_btree,
       (:'narrow_plan'::jsonb ->> 'Total Cost')::numeric < (SELECT scan_cost FROM sift.explain_why(:'narrow') WHERE arm = 'scope') AS cheaper_than_scope;

-- The wide statement uses the scope router with either worker setting.
SET random_page_cost = 100;
SET seq_page_cost = 1000;
SELECT pg_temp.plan_of(:'wide') AS serial_plan, pg_temp.rows_of(:'wide') AS serial_rows \gset
SET max_parallel_workers_per_gather = 2;
SELECT pg_temp.plan_of(:'wide') AS parallel_plan, pg_temp.rows_of(:'wide') AS parallel_rows \gset
SET sift.enable_agg = off;
SELECT :'narrow_rows'::jsonb = pg_temp.rows_of(:'narrow') AS narrow_parity,
       :'serial_rows'::jsonb = pg_temp.rows_of(:'wide') AS serial_parity,
       :'parallel_rows'::jsonb = pg_temp.rows_of(:'wide') AS parallel_parity;

WITH plans AS (SELECT :'serial_plan'::jsonb AS s, :'parallel_plan'::jsonb AS p), dirty AS (
	SELECT count(*) FILTER (WHERE f.id <= 800) AS updated, count(*) FILTER (WHERE NOT v.all_visible) AS on_dirty_pages
	FROM fact f JOIN pairs USING (item_id)
	JOIN pg_visibility_map('fact') v ON v.blkno = split_part(trim(both '()' from f.ctid::text), ',', 1)::int
	WHERE grp_id = 2
)
SELECT s ->> 'Custom Plan Provider' = 'Sift Scope Scan' AND s ->> 'Scope Source' = 'Member scan' AS serial_scope,
       p ->> 'Custom Plan Provider' = 'Sift Scope Scan' AND p ->> 'Scope Source' = 'Member scan' AS parallel_scope,
       p ->> 'Workers Launched' = '2' AS two_workers,
       (p ->> 'Scope Granules Kept')::int BETWEEN 16 AND (p ->> 'Scope Granules Total')::int - 1 AS routed_work,
       (s ->> 'Rows Checked Against Heap')::int = dirty.updated AS serial_vet,
       (p ->> 'Rows Checked Against Heap')::int = dirty.on_dirty_pages AS parallel_vet
FROM plans, dirty;

DROP TABLE fact, pairs;
DROP EXTENSION pg_visibility;
DROP EXTENSION pg_sift;
