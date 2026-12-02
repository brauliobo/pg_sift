-- Parallel ranked search with shared-DSA Unit[] & streaming tie-spill under tight work_mem,
-- wide-term (> 16 terms) disjunctive and conjunctive parity, and compact multi-field bimodal gap position blocks.
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
\ir test/common/sql/bm25/plan.sql

-- Part 1 + Part 2: parallel tie-spill + wide (> 16 terms) stream/conjunctive parity
CREATE TABLE rpt (id int PRIMARY KEY, body text, pad text) WITH (autovacuum_enabled = off, fillfactor = 70, parallel_workers = 2);
ALTER TABLE rpt ALTER COLUMN pad SET STORAGE PLAIN;

CREATE FUNCTION rpt_doc(i int) RETURNS text LANGUAGE sql IMMUTABLE AS $$
	SELECT 'tie ' ||
		CASE WHEN i % 3 = 0 THEN
			't01 t02 t03 t04 t05 t06 t07 t08 t09 t10 t11 t12 t13 t14 t15 t16 t17 t18 t19 t20'
		ELSE
			't' || lpad((1 + i % 20)::text, 2, '0') || ' t' || lpad((1 + (i * 7) % 20)::text, 2, '0')
		END ||
		CASE WHEN i % 11 = 0 THEN ' rare' ELSE '' END
$$;

INSERT INTO rpt SELECT i, rpt_doc(i), repeat('x', 1500) FROM generate_series(1, 2000) i;
CREATE INDEX rpt_idx ON rpt USING sift (body) WITH (write_buffer_limit = 64);
SELECT sift.promote('rpt_idx') IS NOT NULL AS promoted;
INSERT INTO rpt SELECT i, rpt_doc(i), repeat('x', 1500) FROM generate_series(2001, 2400) i;
DELETE FROM rpt WHERE id % 13 = 0;
UPDATE rpt SET body = body || ' hot' WHERE id % 17 = 0;
ANALYZE rpt;

CREATE FUNCTION run_mode(q text, k int, mode text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	PERFORM set_config('work_mem', '64kB', true);
	PERFORM set_config('sift.parallel_scan', 'on', true);
	PERFORM set_config('max_parallel_workers_per_gather', CASE WHEN mode LIKE 'par%' THEN '2' ELSE '0' END, true);
	PERFORM set_config('parallel_setup_cost', '0', true);
	PERFORM set_config('parallel_tuple_cost', '0', true);
	PERFORM set_config('min_parallel_index_scan_size', '0', true);
	PERFORM set_config('parallel_leader_participation', (mode <> 'par_workers')::text, true);
	EXECUTE format('SELECT md5(string_agg(id::text, '','')) || '':'' || count(*)::text FROM (SELECT id FROM rpt WHERE body @@> %L ORDER BY sift.score(ctid) DESC, id LIMIT %s) t', q, k) INTO r;
	RETURN r;
END $$ SET work_mem = '64kB';

CREATE FUNCTION run_all(q text, k int) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	PERFORM set_config('work_mem', '4MB', true);
	PERFORM set_config('max_parallel_workers_per_gather', '0', true);
	EXECUTE format('SELECT md5(string_agg(id::text, '','')) || '':'' || count(*)::text FROM (SELECT id FROM (SELECT id, sift.score(ctid) AS s FROM rpt WHERE body @@> %L) a ORDER BY s DESC, id LIMIT %s) t', q, k) INTO r;
	RETURN r;
END $$;

SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_index_scan_size = 0;
SELECT sift_plan('SELECT id FROM rpt WHERE body @@> ''tie'' ORDER BY sift.score(ctid) DESC, id LIMIT 10') LIKE '%Gather Merge%' AS parallel_plan;
RESET max_parallel_workers_per_gather;
RESET parallel_setup_cost;
RESET parallel_tuple_cost;
RESET min_parallel_index_scan_size;

-- Tight work_mem parallel tie parity (serial, leader+workers, workers-only vs full sort)
SELECT q, k,
	run_mode(q, k, 'ser') = run_all(q, k) AS ser_ok,
	run_mode(q, k, 'par') = run_all(q, k) AS par_ok,
	run_mode(q, k, 'par_workers') = run_all(q, k) AS workers_ok
FROM unnest(ARRAY['tie', 'tie OR hot', 't01 AND t02']) q, unnest(ARRAY[10, 400, 2200]) k
ORDER BY 1, 2;

-- Wide-term (> 16 leaves) disjunctive and conjunctive parity across modes
SELECT q_label, k,
	run_mode(q, k, 'ser') = run_all(q, k) AS ser_ok,
	run_mode(q, k, 'par') = run_all(q, k) AS par_ok
FROM (VALUES
	('wide_or_20', 't01 OR t02 OR t03 OR t04 OR t05 OR t06 OR t07 OR t08 OR t09 OR t10 OR t11 OR t12 OR t13 OR t14 OR t15 OR t16 OR t17 OR t18 OR t19 OR t20'),
	('wide_and_20', 't01 AND t02 AND t03 AND t04 AND t05 AND t06 AND t07 AND t08 AND t09 AND t10 AND t11 AND t12 AND t13 AND t14 AND t15 AND t16 AND t17 AND t18 AND t19 AND t20')
) qs(q_label, q), unnest(ARRAY[10, 100]) k
ORDER BY 1, 2;

-- Part 3: multi-field bimodal gap position blocks stay compact vs format 3 with exact phrase parity
CREATE TABLE mf (id int PRIMARY KEY,
	f1 text, f2 text, f3 text, f4 text, f5 text, f6 text, f7 text,
	f8 text, f9 text, f10 text, f11 text, f12 text, f13 text, f14 text) WITH (autovacuum_enabled = off);
INSERT INTO mf
SELECT g,
	'bim ' || 'z' || g, 'u' || g || 'a', 'u' || g || 'b', 'u' || g || 'c',
	'u' || g || 'd', 'u' || g || 'e', 'u' || g || 'f', 'u' || g || 'h',
	'u' || g || 'i', 'u' || g || 'j', 'u' || g || 'k', 'u' || g || 'l',
	'u' || g || 'm', 'bim ' || 'w' || g
FROM generate_series(1, 200) g;
CREATE TABLE mf3 AS SELECT * FROM mf ORDER BY id;
CREATE TABLE mf4 AS SELECT * FROM mf ORDER BY id;
CREATE TABLE mfo AS SELECT * FROM mf ORDER BY id;

SET sift.grouped_min_df = 50;
SET sift.test_segfmt = 3;
CREATE INDEX mf3_idx ON mf3 USING sift (f1, f2, f3, f4, f5, f6, f7, f8, f9, f10, f11, f12, f13, f14);
SET sift.test_segfmt = 4;
CREATE INDEX mf4_idx ON mf4 USING sift (f1, f2, f3, f4, f5, f6, f7, f8, f9, f10, f11, f12, f13, f14);
CREATE INDEX mfo_idx ON mfo USING sift (f1, f2, f3, f4, f5, f6, f7, f8, f9, f10, f11, f12, f13, f14) WITH (positions = off);
RESET sift.test_segfmt;
RESET sift.grouped_min_df;

SELECT sift.verify('mf4_idx', true) AS verified;
-- Format 4 position stream with raw/LEB128 fallback must not bloat past Format 3 (+ 1 byte/block header)
SELECT (SELECT bytes FROM sift._test_segment_parts('mf4_idx') WHERE part = 'postings: position records') <=
	(SELECT bytes FROM sift._test_segment_parts('mf3_idx') WHERE part = 'postings: position records') + 32 AS bimodal_compact;
SELECT
	(SELECT count(*) FROM mf4 WHERE (f1, f2, f3, f4, f5, f6, f7, f8, f9, f10, f11, f12, f13, f14) @@> '"bim z1"') =
	(SELECT count(*) FROM mfo WHERE (f1, f2, f3, f4, f5, f6, f7, f8, f9, f10, f11, f12, f13, f14) @@> '"bim z1"') AS phrase_f1_ok,
	(SELECT count(*) FROM mf4 WHERE (f1, f2, f3, f4, f5, f6, f7, f8, f9, f10, f11, f12, f13, f14) @@> '"bim w1"') =
	(SELECT count(*) FROM mfo WHERE (f1, f2, f3, f4, f5, f6, f7, f8, f9, f10, f11, f12, f13, f14) @@> '"bim w1"') AS phrase_f14_ok,
	(SELECT count(*) FROM mf4 WHERE (f1, f2, f3, f4, f5, f6, f7, f8, f9, f10, f11, f12, f13, f14) @@> '"z1 u1a"') =
	(SELECT count(*) FROM mfo WHERE (f1, f2, f3, f4, f5, f6, f7, f8, f9, f10, f11, f12, f13, f14) @@> '"z1 u1a"') AS cross_field_blocked;

DROP FUNCTION sift_plan(text), run_mode(text, int, text), run_all(text, int), rpt_doc(int);
DROP TABLE rpt, mf, mf3, mf4, mfo;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
