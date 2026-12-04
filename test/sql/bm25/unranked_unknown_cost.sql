-- A generic plan cannot read its query: an unranked scan of an unknown query fetches the matches of a common query, not the rows the other
-- conditions of the table keep. With a selective btree condition the bitmap plan wins, as for the literal query; without one the scan stays.
-- The rows are those of the literal query in every plan.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

-- 'common' is in 3 of 5 rows; tenant keeps 1 row in 500, cat 1 in 20
CREATE TABLE docs (id int PRIMARY KEY, tenant int, cat int, body text) WITH (autovacuum_enabled = off);
INSERT INTO docs
SELECT i, i % 500, i % 20, CASE WHEN i % 5 < 3 THEN 'common ' ELSE '' END || 'w' || i % 97 || ' filler' || i % 11
FROM generate_series(1, 50000) i;
CREATE INDEX docs_body ON docs USING sift (body);
CREATE INDEX docs_tenant ON docs (tenant);
CREATE INDEX docs_cat ON docs (cat);
ANALYZE docs;

-- the node that reads docs in the plan of the prepared statement, generic or custom
CREATE FUNCTION uq_kind(stmt text, generic boolean) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	l text;
	p text := '';
BEGIN
	PERFORM set_config('plan_cache_mode', CASE WHEN generic THEN 'force_generic_plan' ELSE 'force_custom_plan' END, true);
	EXECUTE format('PREPARE uq_q(text) AS %s', stmt);
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) EXECUTE uq_q(''common'')' LOOP
		p := p || l;
	END LOOP;
	DEALLOCATE uq_q;
	RETURN CASE WHEN p ~ 'Sift BM25' THEN 'bm25' WHEN p ~ 'Bitmap Heap Scan' THEN 'bitmap' WHEN p ~ 'Index' THEN 'index' ELSE 'other' END;
END $$;

-- the sorted ids the prepared statement returns, generic or custom
CREATE FUNCTION uq_ids(stmt text, generic boolean) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	r record;
	t text := '';
BEGIN
	PERFORM set_config('plan_cache_mode', CASE WHEN generic THEN 'force_generic_plan' ELSE 'force_custom_plan' END, true);
	EXECUTE format('PREPARE uq_t(text) AS SELECT array_agg(id ORDER BY id)::text AS ids FROM (%s) s', stmt);
	FOR r IN EXECUTE 'EXECUTE uq_t(''common'')' LOOP
		t := r.ids;
	END LOOP;
	DEALLOCATE uq_t;
	RETURN t;
END $$;

CREATE TABLE uq_stmts (what text PRIMARY KEY, stmt text);
INSERT INTO uq_stmts VALUES
	('1 btree condition', 'SELECT id FROM docs WHERE body @@> $1 AND tenant = 7'),
	('2 btree conditions', 'SELECT id FROM docs WHERE body @@> $1 AND tenant = 7 AND cat = 7'),
	('loose condition', 'SELECT id FROM docs WHERE body @@> $1 AND cat < 19');

SELECT what, uq_kind(stmt, true) AS generic, uq_kind(stmt, false) AS custom FROM uq_stmts ORDER BY what;

-- the same ids in the generic plan, the custom plan, and a plan without the index
SELECT what, uq_ids(stmt, true) = uq_ids(stmt, false) AS generic_is_custom, (SELECT count(*) FROM regexp_split_to_table(uq_ids(stmt, true), ',')) AS n
FROM uq_stmts ORDER BY what;
SET enable_bitmapscan = off;
SET enable_indexscan = off;
SET sift.enable_scan = off;
CREATE TEMP TABLE uq_truth AS SELECT what, uq_ids(stmt, false) AS ids FROM uq_stmts;
RESET sift.enable_scan;
RESET enable_indexscan;
RESET enable_bitmapscan;
SELECT s.what, uq_ids(s.stmt, true) = t.ids AS generic_is_truth FROM uq_stmts s JOIN uq_truth t USING (what) ORDER BY s.what;

DROP TABLE docs, uq_stmts, uq_truth;
DROP FUNCTION uq_kind(text, boolean), uq_ids(text, boolean);
