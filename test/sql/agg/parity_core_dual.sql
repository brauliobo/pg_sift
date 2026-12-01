\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_helpers;
SET sift.async_maintenance = off;
CREATE EXTENSION dblink;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET seq_page_cost = 100;

CREATE TABLE fact_heap (id int PRIMARY KEY, k1 int NOT NULL, k2 int, ref_id int, score int) USING heap;
CREATE TABLE fact_col (LIKE fact_heap INCLUDING ALL) USING heap;
CREATE TABLE fact_tbl (LIKE fact_heap INCLUDING ALL) USING sift_table;
CREATE TABLE dim (id int PRIMARY KEY, kind text NOT NULL);
INSERT INTO dim SELECT i, 'k' || i % 3 FROM generate_series(1, 12) i;
INSERT INTO fact_heap
SELECT i, i % 7, nullif(i % 4, 0), i % 16, nullif(i % 29, 0) FROM generate_series(1, 840) i;
INSERT INTO fact_col SELECT * FROM fact_heap;
INSERT INTO fact_tbl SELECT * FROM fact_heap;
CREATE INDEX fact_idx ON fact_col USING sift_col (id, k1, k2, ref_id, score) WITH (key_order = 'k1, id');
VACUUM (FREEZE, ANALYZE) fact_col, fact_tbl, fact_heap, dim;

CREATE FUNCTION pg_temp.core_rows(q text, ordered boolean) RETURNS text LANGUAGE plpgsql AS $$
DECLARE rows text;
BEGIN
	IF NOT ordered THEN RETURN sift_helpers.sorted_rows(q); END IF;
	EXECUTE format('SELECT array_agg(r::text)::text FROM (%s) r', q) INTO rows;
	RETURN rows;
END $$;

CREATE FUNCTION pg_temp.core_same(q text, ordered boolean) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE heap_rows text; col_rows text; tbl_rows text;
BEGIN
	SET LOCAL sift.enable_agg = off;
	heap_rows := pg_temp.core_rows(format(q, 'fact_heap'), ordered);
	SET LOCAL sift.enable_agg = on;
	col_rows := pg_temp.core_rows(format(q, 'fact_col'), ordered);
	tbl_rows := pg_temp.core_rows(format(q, 'fact_tbl'), ordered);
	RETURN heap_rows IS NOT NULL AND heap_rows = col_rows AND heap_rows = tbl_rows;
END $$;

CREATE TEMP TABLE core_cases (name text PRIMARY KEY, q text, ordered boolean DEFAULT false);
INSERT INTO core_cases (name, q) VALUES
	('group', 'SELECT k1, k2, count(*), sum(score) FROM %I GROUP BY k1, k2'),
	('rollup', 'SELECT k1, k2, grouping(k1,k2), count(*), sum(score) FROM %I GROUP BY ROLLUP (k1,k2)'),
	('cube', 'SELECT k1, k2, grouping(k1,k2), count(*), max(score) FROM %I GROUP BY CUBE (k1,k2)'),
	('grouping sets', 'SELECT k1, k2, grouping(k1,k2), count(*) FROM %I GROUP BY GROUPING SETS ((k1,k2), (k2), ())'),
	('distinct/filter/having', 'SELECT k1, count(DISTINCT ref_id), sum(score) FILTER (WHERE k2 = 2) FROM %I GROUP BY k1 HAVING count(DISTINCT score) > 1'),
	('window', 'SELECT id, row_number() OVER w, rank() OVER (PARTITION BY k1 ORDER BY score), lag(score) OVER w FROM %I WINDOW w AS (PARTITION BY k1 ORDER BY score, id)'),
	('inner join', 'SELECT d.kind, f.k1, count(*), sum(f.score) FROM %I f JOIN dim d ON d.id = f.ref_id GROUP BY d.kind, f.k1'),
	('left join', 'SELECT d.kind, count(*), count(d.id) FROM %I f LEFT JOIN dim d ON d.id = f.ref_id GROUP BY d.kind'),
	('semi join', 'SELECT k1, count(*), sum(score) FROM %I f WHERE EXISTS (SELECT 1 FROM dim d WHERE d.id = f.ref_id AND d.kind = ''k1'') GROUP BY k1'),
	('anti join', 'SELECT k1, count(*), sum(score) FROM %I f WHERE NOT EXISTS (SELECT 1 FROM dim d WHERE d.id = f.ref_id) GROUP BY k1'),
	('cte', 'WITH grp AS MATERIALIZED (SELECT k1, k2, sum(score) AS total FROM %I GROUP BY k1, k2) SELECT k1, count(*), sum(total) FROM grp WHERE total > 100 GROUP BY k1');
INSERT INTO core_cases VALUES
	('limit/offset', 'SELECT id, k1, score FROM %I ORDER BY score DESC NULLS LAST, id LIMIT 12 OFFSET 3', true),
	('distinct on', 'SELECT DISTINCT ON (k1) k1, id, score FROM %I ORDER BY k1, score DESC NULLS LAST, id', true);

SELECT name, pg_temp.core_same(q, ordered) AS matching FROM core_cases ORDER BY name;
SELECT sift_helpers.plan_pushed(sift_helpers.plan_text(format(q, 'fact_col'))) AS col_pushdown,
       sift_helpers.plan_pushed(sift_helpers.plan_text(format(q, 'fact_tbl'))) AS tbl_pushdown
FROM core_cases WHERE name = 'group';

CREATE FUNCTION pg_temp.core_edit(new_id int) RETURNS void LANGUAGE plpgsql AS $$
DECLARE fact text;
BEGIN
	FOREACH fact IN ARRAY ARRAY['fact_heap', 'fact_col', 'fact_tbl'] LOOP
		EXECUTE format('INSERT INTO %I VALUES ($1, 1, 2, 3, 97)', fact) USING new_id;
		EXECUTE format('UPDATE %I SET score = score + 100 WHERE id = $1', fact) USING new_id - 1000;
		EXECUTE format('DELETE FROM %I WHERE id = $1', fact) USING new_id - 999;
	END LOOP;
END $$;

SELECT pg_temp.core_edit(1001);
SELECT name, pg_temp.core_same(q, ordered) AS live_matching FROM core_cases ORDER BY name;

\set visibility 'SELECT id, score FROM %I WHERE id IN (1, 2, 3, 1001, 1002)'
SELECT sift_helpers.sorted_rows(format(:'visibility', 'fact_heap')) AS committed_rows \gset
SELECT dblink_connect('reader', format('dbname=%L user=%L port=%L host=%L',
	current_database(), current_user, current_setting('port'), split_part(current_setting('unix_socket_directories'), ',', 1)));
BEGIN;
SELECT pg_temp.core_edit(1002);
SELECT name, pg_temp.core_same(q, ordered) AS uncommitted_matching FROM core_cases ORDER BY name;
SELECT pg_temp.core_same(:'visibility', false) AS writer_matching,
       sift_helpers.sorted_rows(format(:'visibility', 'fact_heap')) <> :'committed_rows' AS writer_sees_changes;
SELECT fact, rows = :'committed_rows' AS reader_sees_committed
FROM (VALUES ('fact_heap'), ('fact_col'), ('fact_tbl')) f(fact)
CROSS JOIN LATERAL dblink('reader', format('SELECT sift_helpers.sorted_rows(%L)', format(:'visibility', fact))) AS reader(rows text)
ORDER BY fact;
ROLLBACK;
SELECT pg_temp.core_same(:'visibility', false) AS rollback_matching,
       sift_helpers.sorted_rows(format(:'visibility', 'fact_heap')) = :'committed_rows' AS writer_sees_rollback;
SELECT dblink_disconnect('reader');

DROP TABLE fact_tbl, fact_col, fact_heap, dim;
DROP EXTENSION dblink, pg_sift_helpers, pg_sift;
