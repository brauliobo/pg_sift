-- Grouped count(*) over BM25 INCLUDE columns (Sift BM25 Count):
-- all-visible 0-heap-check grouped count, NULL group keys, multi-column GROUP BY,
-- residual INCLUDE filters, ORDER BY count(*) DESC LIMIT N, empty results,
-- non-all-visible/dirty rows, open write buffer docs, and phrase queries —
-- all checked against seqscan parity.

CREATE TABLE gc_docs (
	id int PRIMARY KEY,
	k1 int,
	k2 int,
	flag bool,
	extra int,
	body text
);

INSERT INTO gc_docs
SELECT g,
	   CASE WHEN g % 37 = 0 THEN NULL ELSE 1 + (g % 15) END,
	   CASE WHEN g % 23 = 0 THEN NULL ELSE g % 12 END,
	   CASE WHEN g % 19 = 0 THEN NULL ELSE (g % 2 = 0) END,
	   g % 7,
	   CASE WHEN g % 5 = 0 THEN 'beta7 ' ELSE '' END ||
	   CASE WHEN g % 4 = 0 THEN 'alpha ' ELSE 'gamma ' END ||
	   'pad ' || 'u' || (g % 50)
FROM generate_series(1, 6000) g;

INSERT INTO gc_docs VALUES
	(6001, NULL, NULL, NULL, 1, 'beta7 alpha'),
	(6002, NULL, NULL, true, 2, 'beta7 alpha'),
	(6003, 1, NULL, false, 3, 'beta7 alpha'),
	(6004, NULL, 1, true, 4, 'beta7 alpha'),
	(6005, 1, 1, true, 5, NULL);

CREATE INDEX gc_bm25_idx ON gc_docs USING sift (body) INCLUDE (k1, k2, flag) WITH (positions = on);
VACUUM ANALYZE gc_docs;

-- Parity helper: compares query with Sift BM25 Count vs forced seqscan (bidirectional EXCEPT ALL)
CREATE FUNCTION gc_parity(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	diff bigint;
	cnt bigint;
BEGIN
	DROP TABLE IF EXISTS _gc_on, _gc_off;
	EXECUTE 'CREATE TEMP TABLE _gc_on AS SELECT row_to_json(t)::text AS r FROM (' || q || ') t';
	PERFORM set_config('sift.enable_scan', 'off', true);
	PERFORM set_config('enable_indexscan', 'off', true);
	PERFORM set_config('enable_bitmapscan', 'off', true);
	EXECUTE 'CREATE TEMP TABLE _gc_off AS SELECT row_to_json(t)::text AS r FROM (' || q || ') t';
	PERFORM set_config('sift.enable_scan', 'on', true);
	PERFORM set_config('enable_indexscan', 'on', true);
	PERFORM set_config('enable_bitmapscan', 'on', true);
	SELECT count(*) INTO cnt FROM _gc_on;
	SELECT count(*) INTO diff FROM (
		(SELECT r FROM _gc_on EXCEPT ALL SELECT r FROM _gc_off)
		UNION ALL
		(SELECT r FROM _gc_off EXCEPT ALL SELECT r FROM _gc_on)
	) d;
	IF diff <> 0 THEN
		RETURN 'MISMATCH (' || diff || ' rows differ)';
	END IF;
	RETURN cnt || ' rows ok';
END $$;

-- Plan + heap checks helper: returns whether Sift BM25 Count was used and its heap check count
CREATE FUNCTION gc_work(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	line text;
	m text[];
	used_count bool := false;
	heap_checks int := 0;
BEGIN
	FOR line IN EXECUTE 'EXPLAIN (ANALYZE, BUFFERS) ' || q LOOP
		IF line ~ 'Custom Scan \(Sift BM25 Count\)' THEN
			used_count := true;
		END IF;
		IF line ~ '([0-9]+) heap checks' THEN
			m := regexp_match(line, '([0-9]+) heap checks');
			heap_checks := heap_checks + m[1]::int;
		END IF;
	END LOOP;
	RETURN CASE WHEN used_count THEN 'count' ELSE 'other' END || ', heap_checks=' || heap_checks;
END $$;

-- 1. All-visible table: 0 heap checks and exact seqscan parity
SELECT gc_work($$SELECT k2, count(*) FROM gc_docs WHERE body @@> 'beta7' GROUP BY k2$$) AS single_col,
       gc_parity($$SELECT k2, count(*) FROM gc_docs WHERE body @@> 'beta7' GROUP BY k2$$) AS single_parity;

SELECT gc_work($$SELECT k1, k2, count(*) FROM gc_docs WHERE body @@> 'beta7' GROUP BY k1, k2$$) AS multi_col,
       gc_parity($$SELECT k1, k2, count(*) FROM gc_docs WHERE body @@> 'beta7' GROUP BY k1, k2$$) AS multi_parity;

SELECT gc_work($$SELECT flag, count(*) FROM gc_docs WHERE body @@> 'beta7' GROUP BY flag$$) AS bool_col,
       gc_parity($$SELECT flag, count(*) FROM gc_docs WHERE body @@> 'beta7' GROUP BY flag$$) AS bool_parity;

SELECT gc_work($$SELECT k2, count(*) FROM gc_docs WHERE body @@> 'beta7' AND k1 > 7 GROUP BY k2$$) AS filtered,
       gc_parity($$SELECT k2, count(*) FROM gc_docs WHERE body @@> 'beta7' AND k1 > 7 GROUP BY k2$$) AS filtered_parity;

SELECT gc_work($$SELECT k2, count(*) AS cnt FROM gc_docs WHERE body @@> 'beta7' GROUP BY k2 ORDER BY cnt DESC, k2 NULLS LAST LIMIT 5$$) AS topn,
       gc_parity($$SELECT k2, count(*) AS cnt FROM gc_docs WHERE body @@> 'beta7' GROUP BY k2 ORDER BY cnt DESC, k2 NULLS LAST LIMIT 5$$) AS topn_parity;

-- Group key omitted from SELECT list, duplicate GROUP BY key, count(1)
SELECT gc_work($$SELECT count(*) FROM gc_docs WHERE body @@> 'beta7' GROUP BY k2$$) AS hidden_key,
       gc_parity($$SELECT count(*) FROM gc_docs WHERE body @@> 'beta7' GROUP BY k2$$) AS hidden_parity;

SELECT gc_work($$SELECT k2, count(*), count(1) FROM gc_docs WHERE body @@> 'beta7' GROUP BY k2, k2$$) AS dup_key,
       gc_parity($$SELECT k2, count(*), count(1) FROM gc_docs WHERE body @@> 'beta7' GROUP BY k2, k2$$) AS dup_parity;

-- Phrase query with positions = on: also 0 heap checks on all-visible table
SELECT gc_work($$SELECT k2, count(*) FROM gc_docs WHERE body @@> '"beta7 alpha"' GROUP BY k2$$) AS phrase_on,
       gc_parity($$SELECT k2, count(*) FROM gc_docs WHERE body @@> '"beta7 alpha"' GROUP BY k2$$) AS phrase_on_parity;

-- Empty results: 0 rows (not 1 row of 0)
SELECT gc_work($$SELECT k2, count(*) FROM gc_docs WHERE body @@> 'no_such_token_xyz' GROUP BY k2$$) AS empty_q,
       gc_parity($$SELECT k2, count(*) FROM gc_docs WHERE body @@> 'no_such_token_xyz' GROUP BY k2$$) AS empty_parity;

SELECT gc_work($$SELECT k2, count(*) FROM gc_docs WHERE body @@> NULL::text GROUP BY k2$$) AS null_q,
       gc_parity($$SELECT k2, count(*) FROM gc_docs WHERE body @@> NULL::text GROUP BY k2$$) AS null_q_parity;

SELECT gc_work($$SELECT k2, count(*) FROM gc_docs WHERE body @@> 'beta7' AND k1 > 999 GROUP BY k2$$) AS empty_filt,
       gc_parity($$SELECT k2, count(*) FROM gc_docs WHERE body @@> 'beta7' AND k1 > 999 GROUP BY k2$$) AS empty_filt_parity;

-- 2. Non-all-visible / dirty rows + open write buffer docs
DELETE FROM gc_docs WHERE id % 15 = 0;
UPDATE gc_docs SET k2 = CASE WHEN k2 IS NULL THEN 99 ELSE (k2 + 3) % 12 END WHERE id % 29 = 0;
INSERT INTO gc_docs VALUES
	(7001, 5, 1, true, 1, 'beta7 alpha wbuf1'),
	(7002, 5, NULL, false, 2, 'beta7 alpha wbuf2'),
	(7003, NULL, NULL, NULL, 3, 'beta7 gamma wbuf3'),
	(7004, 12, 77, true, 4, 'beta7 alpha wbuf4');

SELECT gc_parity($$SELECT k2, count(*) FROM gc_docs WHERE body @@> 'beta7' GROUP BY k2$$) AS dirty_single,
       gc_parity($$SELECT k1, k2, count(*) FROM gc_docs WHERE body @@> 'beta7' GROUP BY k1, k2$$) AS dirty_multi,
       gc_parity($$SELECT k2, count(*) FROM gc_docs WHERE body @@> 'beta7' AND k1 > 7 GROUP BY k2$$) AS dirty_filt,
       gc_parity($$SELECT k2, count(*) AS cnt FROM gc_docs WHERE body @@> 'beta7' GROUP BY k2 ORDER BY cnt DESC, k2 NULLS LAST LIMIT 5$$) AS dirty_topn,
       gc_parity($$SELECT k2, count(*) FROM gc_docs WHERE body @@> '"beta7 alpha"' GROUP BY k2$$) AS dirty_phrase;

-- Uncommitted and rolled-back DML inside a transaction
BEGIN;
DELETE FROM gc_docs WHERE id BETWEEN 1 AND 500;
INSERT INTO gc_docs VALUES (8001, 2, 88, true, 1, 'beta7 alpha uncommitted');
SELECT gc_parity($$SELECT k2, count(*) FROM gc_docs WHERE body @@> 'beta7' GROUP BY k2$$) AS tx_mid;
SAVEPOINT sp1;
DELETE FROM gc_docs WHERE k2 IS NULL;
SELECT gc_parity($$SELECT k2, count(*) FROM gc_docs WHERE body @@> 'beta7' GROUP BY k2$$) AS tx_sp;
ROLLBACK TO sp1;
SELECT gc_parity($$SELECT k2, count(*) FROM gc_docs WHERE body @@> 'beta7' GROUP BY k2$$) AS tx_rb_sp;
ROLLBACK;
SELECT gc_parity($$SELECT k2, count(*) FROM gc_docs WHERE body @@> 'beta7' GROUP BY k2$$) AS tx_rb;

-- After VACUUM (dirty superblock with dead TIDs cleared, pages back in VM)
VACUUM ANALYZE gc_docs;
SELECT gc_parity($$SELECT k2, count(*) FROM gc_docs WHERE body @@> 'beta7' GROUP BY k2$$) AS post_vac_single,
       gc_parity($$SELECT k1, k2, count(*) FROM gc_docs WHERE body @@> 'beta7' GROUP BY k1, k2$$) AS post_vac_multi;

-- 3. Fallback cases: must not use Sift BM25 Count, must match seqscan parity
SELECT (gc_work($$SELECT extra, count(*) FROM gc_docs WHERE body @@> 'beta7' GROUP BY extra$$) LIKE 'other,%') AS non_inc_fallback,
       gc_parity($$SELECT extra, count(*) FROM gc_docs WHERE body @@> 'beta7' GROUP BY extra$$) AS non_inc_parity;

SELECT (gc_work($$SELECT k2, count(*) FROM gc_docs WHERE body @@> 'beta7' GROUP BY k2 HAVING count(*) > 50$$) LIKE 'other,%') AS having_fallback,
       gc_parity($$SELECT k2, count(*) FROM gc_docs WHERE body @@> 'beta7' GROUP BY k2 HAVING count(*) > 50$$) AS having_parity;

SELECT (gc_work($$SELECT DISTINCT count(*) FROM gc_docs WHERE body @@> 'beta7' GROUP BY k2$$) LIKE 'other,%') AS distinct_fallback,
       gc_parity($$SELECT DISTINCT count(*) FROM gc_docs WHERE body @@> 'beta7' GROUP BY k2$$) AS distinct_parity;

SELECT (gc_work($$SELECT k2, count(*) FROM gc_docs WHERE body @@> 'beta7' GROUP BY GROUPING SETS ((k2), ())$$) LIKE 'other,%') AS gsets_fallback,
       gc_parity($$SELECT k2, count(*) FROM gc_docs WHERE body @@> 'beta7' GROUP BY GROUPING SETS ((k2), ())$$) AS gsets_parity;

-- 4. positions = off: phrase recheck via heap still produces exact parity
DROP INDEX gc_bm25_idx;
CREATE INDEX gc_bm25_idx ON gc_docs USING sift (body) INCLUDE (k1, k2, flag) WITH (positions = off);
VACUUM ANALYZE gc_docs;
SELECT gc_parity($$SELECT k2, count(*) FROM gc_docs WHERE body @@> '"beta7 alpha"' GROUP BY k2$$) AS phrase_off_parity;

DROP TABLE gc_docs;
DROP FUNCTION gc_parity(text), gc_work(text);
