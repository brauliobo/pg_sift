\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_helpers;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;

CREATE TABLE grp (ref_id int NOT NULL, k1 int NOT NULL, PRIMARY KEY (ref_id, k1));
CREATE TABLE dim_a (k2 int NOT NULL, k1 int NOT NULL, PRIMARY KEY (k2, k1));
CREATE TABLE dim_b (k2 int NOT NULL, ref_id int NOT NULL, PRIMARY KEY (k2, ref_id));
INSERT INTO grp SELECT i, i % 5 FROM generate_series(1, 30) i;
INSERT INTO grp SELECT i, 2 FROM generate_series(5, 30, 5) i;
INSERT INTO grp VALUES (3, 9), (6, 9);
INSERT INTO dim_a VALUES (1, 9), (2, 9), (3, 10);
INSERT INTO dim_b SELECT i % 3 + 1, i FROM generate_series(1, 30) i;

CREATE TABLE fact_heap (id int PRIMARY KEY, ref_id int NOT NULL, ts timestamp NOT NULL, score int, deleted_at timestamp) USING heap;
CREATE TABLE fact_col (LIKE fact_heap INCLUDING ALL) USING heap;
CREATE TABLE fact_tbl (LIKE fact_heap INCLUDING ALL) USING sift_table;
\set scope 'grp: ref_id -> grp(ref_id, k1); grp_two: ref_id -> grp(ref_id, k1) | dim_a(k2, k1) via dim_b(k2, ref_id)'
SELECT sift.table_set_option('fact_tbl', 'key_order', 'ref_id, ts');
INSERT INTO fact_heap
SELECT i, i % 30 + 1, timestamp '2025-01-01' + i * interval '2 hours',
	i % 43, CASE WHEN i % 11 = 0 THEN timestamp '2025-04-20' END
FROM generate_series(1, 1200) i;
INSERT INTO fact_col SELECT * FROM fact_heap;
CREATE INDEX fact_idx ON fact_col USING sift_col (id, ref_id, ts, score, deleted_at)
	WITH (key_order = 'ref_id, ts', scope = :'scope', track_changes = 'ctid');
SELECT sift.table_set_option('fact_tbl', 'scope', :'scope');
INSERT INTO fact_tbl SELECT * FROM fact_heap;
VACUUM (FREEZE, ANALYZE) fact_heap, fact_col, fact_tbl, grp, dim_a, dim_b;

CREATE FUNCTION pg_temp.scope_rows(q text, ordered boolean) RETURNS text LANGUAGE plpgsql AS $$
DECLARE rows text;
BEGIN
	IF NOT ordered THEN RETURN sift_helpers.sorted_rows(q); END IF;
	EXECUTE format('SELECT array_agg(r::text)::text FROM (%s) r', q) INTO rows;
	RETURN rows;
END $$;

CREATE FUNCTION pg_temp.scope_same(q text, ordered boolean) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE heap_rows text;
BEGIN
	SET LOCAL sift.enable_agg = off;
	heap_rows := pg_temp.scope_rows(format(q, 'fact_heap'), ordered);
	SET LOCAL sift.enable_agg = on;
	RETURN heap_rows IS NOT NULL
		AND heap_rows = pg_temp.scope_rows(format(q, 'fact_col'), ordered)
		AND heap_rows = pg_temp.scope_rows(format(q, 'fact_tbl'), ordered);
END $$;

CREATE TEMP TABLE scope_cases (name text PRIMARY KEY, q text, ordered boolean DEFAULT false);
INSERT INTO scope_cases (name, q) VALUES
	('whole scope', $$SELECT count(*), sum(f.score) FROM %I f JOIN grp g USING (ref_id) WHERE g.k1 = 2$$),
	('monthly', $$SELECT date_trunc('month', f.ts), count(*), sum(f.score) FROM %I f JOIN grp g USING (ref_id) WHERE g.k1 = 2 GROUP BY 1$$),
	('window', $$SELECT date_trunc('month', f.ts), count(*), sum(f.score) FROM %I f JOIN grp g USING (ref_id)
		WHERE g.k1 = 2 AND f.ts >= timestamp '2025-02-11' AND f.ts < timestamp '2025-03-18' GROUP BY 1$$),
	('soft delete', $$SELECT count(*), sum(f.score) FROM %I f JOIN grp g USING (ref_id) WHERE g.k1 = 2 AND f.deleted_at IS NULL$$),
	('in', $$SELECT count(*), sum(score) FROM %I WHERE ref_id IN (SELECT ref_id FROM grp WHERE k1 IN (0, 2))$$),
	('exists', $$SELECT count(*), sum(f.score) FROM %I f WHERE EXISTS (SELECT 1 FROM grp g WHERE g.ref_id = f.ref_id AND g.k1 IN (0, 2))$$),
	('pair multiplicity', $$SELECT g.k1, count(*), sum(f.score) FROM %I f JOIN grp g USING (ref_id) WHERE g.k1 IN (0, 2) GROUP BY g.k1$$),
	('two hops', $$SELECT count(*), sum(score) FROM %I WHERE ref_id IN (
		SELECT g.ref_id FROM grp g WHERE g.k1 = 9
		UNION SELECT b.ref_id FROM dim_a a JOIN dim_b b USING (k2) WHERE a.k1 = 9)$$);
INSERT INTO scope_cases VALUES
	('top n', $$SELECT f.ts, f.id FROM %I f JOIN grp g USING (ref_id)
		WHERE g.k1 = 2 AND f.deleted_at IS NULL ORDER BY f.ts DESC LIMIT 9$$, true);

SELECT name, pg_temp.scope_same(q, ordered) AS matching FROM scope_cases ORDER BY name;
SELECT name, sift_helpers.plan_text(format(q, 'fact_col'), true) LIKE '%Scope Source: ' || source || '%' AS col_scope,
       sift_helpers.plan_pushed(sift_helpers.plan_text(format(q, 'fact_tbl'))) AS tbl_pushdown
FROM scope_cases JOIN (VALUES ('whole scope', 'Stored summary'), ('monthly', 'Stored summary'),
	('window', 'Stored summary'), ('top n', 'Stored Top-N'), ('two hops', 'Stored summary')) AS plans(name, source)
USING (name) ORDER BY name;

DO $$
DECLARE fact text;
BEGIN
	FOREACH fact IN ARRAY ARRAY['fact_heap', 'fact_col', 'fact_tbl'] LOOP
		EXECUTE format($q$INSERT INTO %I VALUES
			(1201, 5, '2025-05-02', 100, NULL), (1202, 2, '2025-05-03', 200, NULL)$q$, fact);
		EXECUTE format('DELETE FROM %I WHERE id BETWEEN 1173 AND 1180', fact);
		EXECUTE format($q$UPDATE %I SET deleted_at = timestamp '2025-05-01' WHERE id = 1196$q$, fact);
	END LOOP;
END $$;
INSERT INTO grp VALUES (1, 2);
DELETE FROM grp WHERE ref_id = 5 AND k1 = 2;
UPDATE grp SET k1 = 2 WHERE ref_id = 3 AND k1 = 3;
UPDATE dim_a SET k1 = 9 WHERE k2 = 3 AND k1 = 10;
SELECT name, pg_temp.scope_same(q, ordered) AS overlay_matching FROM scope_cases ORDER BY name;

VACUUM fact_col;
VACUUM fact_tbl;
SELECT name, pg_temp.scope_same(q, ordered) AS refreshed_matching FROM scope_cases ORDER BY name;
SELECT name, sift_helpers.plan_text(format(q, 'fact_col'), true) LIKE '%Scope Source: Stored summary%' AS refreshed_summary
FROM scope_cases WHERE name IN ('whole scope', 'monthly', 'two hops') ORDER BY name;

DROP TABLE fact_tbl, fact_col, fact_heap, grp, dim_a, dim_b;
DROP EXTENSION pg_sift_helpers, pg_sift;
