-- Hybrid BM25 text search + ORDER BY dt DESC LIMIT K projecting sift.score(ctid) + COUNT(*) OVER () for paginated search results:
-- tests both sift_col and sift_table (key_order = 'dt'), exact COUNT(*) OVER () vs LIMIT K, OFFSET, WITH TIES, NULLs & ties, zero matches, OR refusal, and uncommitted MVCC DML.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE bh_col_t (
	id int PRIMARY KEY,
	dt timestamp,
	grp int NOT NULL,
	body text NOT NULL
);
INSERT INTO bh_col_t
SELECT i,
	CASE WHEN i % 17 = 0 THEN NULL ELSE timestamp '2026-01-01' + ((i % 200) * interval '1 hour') END,
	i % 5,
	concat_ws(' ', CASE WHEN i % 3 = 0 THEN 'alpha' END, CASE WHEN i % 4 = 0 THEN 'beta' END, CASE WHEN i % 10 = 0 THEN 'gamma' END, 'doc' || i)
FROM generate_series(1, 40000) i;

CREATE INDEX bh_text ON bh_col_t USING sift (body);
CREATE INDEX bh_col ON bh_col_t USING sift_col (id, dt, grp) WITH (key_order = 'dt');
VACUUM (FREEZE, ANALYZE) bh_col_t;

CREATE TABLE bh_tbl (LIKE bh_col_t INCLUDING CONSTRAINTS) USING sift_table;
SELECT sift.table_set_option('bh_tbl', 'key_order', 'dt');
INSERT INTO bh_tbl SELECT * FROM bh_col_t;
CREATE INDEX bh_tbl_text ON bh_tbl USING sift (body);
ANALYZE bh_tbl;
SELECT busy FROM sift.table_maintain('bh_tbl') \gset

CREATE FUNCTION bh_check(q text, expect_sift bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	d int;
	c int;
	used bool := false;
	has_agg bool := false;
	l text;
	q_pg text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l ~ 'Custom Scan \(Sift Ordered Scan\)' THEN used := true; END IF;
		IF l ~ 'Aggregates: count\(\*\)' THEN has_agg := true; END IF;
	END LOOP;
	EXECUTE 'CREATE TEMP TABLE _bha AS ' || q;
	q_pg := regexp_replace(q, 'WHERE ', 'WHERE random() < 2 AND ');
	EXECUTE 'CREATE TEMP TABLE _bhb AS ' || q_pg;
	SELECT count(*) INTO c FROM _bha;
	SELECT count(*) INTO d FROM ((TABLE _bha EXCEPT ALL TABLE _bhb) UNION ALL (TABLE _bhb EXCEPT ALL TABLE _bha)) t;
	DROP TABLE _bha, _bhb;
	IF used <> expect_sift THEN
		RETURN format('PLAN_MISMATCH(used=%s expect=%s) rows=%s diff=%s', used, expect_sift, c, d);
	END IF;
	RETURN format('%s agg=%s rows=%s diff=%s', CASE WHEN used THEN 'ordered' ELSE 'other' END, has_agg, c, d);
END $$;

-- 1. Cost model selects Sift Ordered Scan automatically on both sift_col and sift_table
SELECT bh_check(
	'SELECT id, dt, round(sift.score(ctid)::numeric, 5) AS sc, count(*) OVER () AS total FROM bh_col_t WHERE body @@> ''alpha beta'' ORDER BY dt DESC NULLS LAST, id ASC LIMIT 7',
	true
) AS col_auto_nl;

SELECT bh_check(
	'SELECT id, dt, round(sift.score(ctid)::numeric, 5) AS sc, count(*) OVER () AS total FROM bh_tbl WHERE body @@> ''alpha beta'' ORDER BY dt DESC NULLS LAST, id ASC LIMIT 7',
	true
) AS tbl_auto_nl;

-- 2. Structured filter + OFFSET + NULLS FIRST + WITH TIES + zero hits + score inside expression
SET sift.agg_force = on;

SELECT bh_check(
	'SELECT id, dt, round((sift.score(ctid) * 2.0)::numeric, 5) AS sc, count(*) OVER () AS total FROM bh_col_t WHERE body @@> ''alpha beta'' AND grp IN (1, 2) ORDER BY dt DESC NULLS FIRST, id DESC LIMIT 5 OFFSET 10',
	true
) AS col_offset_nf;

SELECT bh_check(
	'SELECT id, dt, round((sift.score(ctid) * 2.0)::numeric, 5) AS sc, count(*) OVER () AS total FROM bh_tbl WHERE body @@> ''alpha beta'' AND grp IN (1, 2) ORDER BY dt DESC NULLS FIRST, id DESC LIMIT 5 OFFSET 10',
	true
) AS tbl_offset_nf;

SELECT bh_check(
	'SELECT id, dt, round(sift.score(ctid)::numeric, 5) AS sc, count(*) OVER () AS total FROM bh_col_t WHERE body @@> ''alpha gamma'' ORDER BY dt DESC FETCH FIRST 5 ROWS WITH TIES',
	true
) AS col_with_ties;

SELECT bh_check(
	'SELECT id, dt, round(sift.score(ctid)::numeric, 5) AS sc, count(*) OVER () AS total FROM bh_tbl WHERE body @@> ''alpha gamma'' ORDER BY dt DESC FETCH FIRST 5 ROWS WITH TIES',
	true
) AS tbl_with_ties;

SELECT bh_check(
	'SELECT id, dt, round(sift.score(ctid)::numeric, 5) AS sc, count(*) OVER () AS total FROM bh_col_t WHERE body @@> ''nosuchterm'' ORDER BY dt DESC LIMIT 5',
	true
) AS zero_matches;

-- Multi-arm OR query cannot compute single sift.score inside scan: safely falls back while keeping exact answer
SELECT bh_check(
	'SELECT id, dt, round(sift.score(ctid)::numeric, 5) AS sc, count(*) OVER () AS total FROM bh_col_t WHERE (body @@> ''alpha'' OR body @@> ''gamma'') ORDER BY dt DESC NULLS LAST, id ASC LIMIT 5',
	false
) AS multi_arm_or_fallback;

-- 3. Uncommitted MVCC inserts, updates, and deletes
BEGIN;
UPDATE bh_col_t SET dt = timestamp '2026-12-31', body = 'alpha beta' WHERE id IN (10, 20, 30);
DELETE FROM bh_col_t WHERE id % 12 = 0 AND id <= 500;
INSERT INTO bh_col_t VALUES (999999, timestamp '2027-01-01', 1, 'alpha beta'), (999998, NULL, 2, 'alpha beta');
UPDATE bh_tbl SET dt = timestamp '2026-12-31', body = 'alpha beta' WHERE id IN (10, 20, 30);
DELETE FROM bh_tbl WHERE id % 12 = 0 AND id <= 500;
INSERT INTO bh_tbl VALUES (999999, timestamp '2027-01-01', 1, 'alpha beta'), (999998, NULL, 2, 'alpha beta');

SELECT bh_check(
	'SELECT id, dt, round(sift.score(ctid)::numeric, 5) AS sc, count(*) OVER () AS total FROM bh_col_t WHERE body @@> ''alpha beta'' AND grp IN (1, 2) ORDER BY dt DESC NULLS FIRST, id DESC LIMIT 10',
	true
) AS col_mvcc;

SELECT bh_check(
	'SELECT id, dt, round(sift.score(ctid)::numeric, 5) AS sc, count(*) OVER () AS total FROM bh_tbl WHERE body @@> ''alpha beta'' AND grp IN (1, 2) ORDER BY dt DESC NULLS FIRST, id DESC LIMIT 10',
	true
) AS tbl_mvcc;
ROLLBACK;

RESET sift.agg_force;
DROP FUNCTION bh_check(text, bool);
DROP TABLE bh_col_t, bh_tbl;
