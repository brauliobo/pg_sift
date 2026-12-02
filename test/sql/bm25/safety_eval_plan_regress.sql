-- Regression tests for Batch 20D: C6 (seek_limit leak), C11 (multi-field chr(29) gap overflow),
-- H13 (LIMIT/OFFSET int64 overflow & double->int64 UB), H14 (add_field_name 20-col collision),
-- T4-7 (multi-segment phrase DF ordering), T4-17 (read_semi dedup, >1024 INCLUDE IN-list, match reset).
CREATE EXTENSION pg_sift;

-- 1. C6: statement_timeout inside sift_seek_eq must not leak seek_limit to later queries in the same session.
CREATE TABLE c6_docs (id int PRIMARY KEY, body text, pad text) WITH (autovacuum_enabled = off, fillfactor = 70);
ALTER TABLE c6_docs ALTER COLUMN pad SET STORAGE PLAIN;
INSERT INTO c6_docs
SELECT i,
	CASE
		WHEN i <= 800 THEN repeat('p ', 500) || repeat('q ', 500) || 'a b'
		WHEN i % 3 = 0 THEN 'a b'
		ELSE 'zzz'
	END,
	repeat('x', 1600)
FROM generate_series(1, 3000) i;
CREATE INDEX c6_idx ON c6_docs USING sift (body);
VACUUM ANALYZE c6_docs;

SELECT count(DISTINCT (ctid::text::point)[0]::int / 256) >= 4 AS has_multi_sb,
	count(*) FILTER (WHERE body @@> 'a AND b') AS expected_ab
FROM c6_docs;

-- Warm up, then trigger statement_timeout inside sift_seek_eq (ranked optional phrase evaluation).
SELECT count(*) >= 0 AS warmed
FROM (SELECT id FROM c6_docs WHERE body @@> 'a OR "p q"' ORDER BY sift.score(ctid) DESC LIMIT 5) t;

\set VERBOSITY sqlstate
BEGIN;
SET LOCAL statement_timeout = '1ms';
SELECT id FROM c6_docs WHERE body @@> 'a OR "p q"' ORDER BY sift.score(ctid) DESC LIMIT 5;
ROLLBACK;
\set VERBOSITY default

-- Follow-up normal query in the same session must return all matches across all superblocks.
SELECT count(*) AS after_timeout_ab FROM c6_docs WHERE body @@> 'a AND b';
DROP TABLE c6_docs;

-- 2. C11: 40k chr(29) multi-field doc must not overflow position gaps or corrupt stored positions.
CREATE TABLE c11_docs (id int PRIMARY KEY, title text, body text);
INSERT INTO c11_docs VALUES
	(1, 'brown', repeat('x ' || chr(29), 40000) || 'quick brown'),
	(2, 'alpha', 'beta gamma');
CREATE INDEX c11_idx ON c11_docs USING sift (title, body);
VACUUM ANALYZE c11_docs;

SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET enable_indexscan = off;
SELECT id FROM c11_docs WHERE sift.sections(title, body) @@> '"quick brown"' ORDER BY id;
SELECT id FROM c11_docs WHERE sift.sections(title, body) @@> '"brown x"' ORDER BY id;
RESET enable_indexscan;
RESET enable_bitmapscan;
RESET enable_seqscan;
SELECT sift.verify('c11_idx');
DROP TABLE c11_docs;

-- 3. H13: OFFSET 10 LIMIT 9223372036854775807 (query_limit double->int64 & generic limit_hint int64 overflow).
CREATE TABLE h13_docs (id int PRIMARY KEY, body text);
INSERT INTO h13_docs SELECT i, 'alpha item' || i FROM generate_series(1, 25) i;
CREATE INDEX h13_idx ON h13_docs USING sift (body);
VACUUM ANALYZE h13_docs;

SELECT count(*) AS direct_rows FROM (
	SELECT id FROM h13_docs WHERE body @@> 'alpha' ORDER BY sift.score(ctid) DESC OFFSET 10 LIMIT 9223372036854775807
) t;
SELECT count(*) AS tie_rows FROM (
	SELECT id FROM h13_docs WHERE body @@> 'alpha' ORDER BY sift.score(ctid) DESC, id OFFSET 10 LIMIT 9223372036854775807
) t;

CREATE FUNCTION explain_limit_hint(q text, do_analyze boolean) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
	l text;
	opts text := CASE WHEN do_analyze THEN 'ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF' ELSE 'COSTS OFF' END;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (' || opts || ') ' || q LOOP
		IF l ~ 'Candidate Limit Hint: ([0-9]+)' THEN
			RETURN substring(l from 'Candidate Limit Hint: ([0-9]+)')::bigint;
		END IF;
	END LOOP;
	RETURN -1;
END $$;

SELECT explain_limit_hint(
	'SELECT id FROM h13_docs WHERE body @@> ''alpha'' ORDER BY sift.score(ctid) DESC OFFSET 10 LIMIT 9223372036854775807',
	false
) > 0 AS direct_hint_ok;

SET plan_cache_mode = force_generic_plan;
PREPARE h13_gen(bigint, bigint) AS
	SELECT id FROM h13_docs WHERE body @@> 'alpha' ORDER BY sift.score(ctid) DESC LIMIT $1 OFFSET $2;
SELECT explain_limit_hint('EXECUTE h13_gen(10, 9223372036854775807)', true) AS generic_hint_clamped;
DEALLOCATE h13_gen;
RESET plan_cache_mode;
DROP FUNCTION explain_limit_hint(text, boolean);
DROP TABLE h13_docs;

-- 4. T4-7: multi-segment phrase query with skewed per-segment DF ordering.
CREATE TABLE t47_docs (id int PRIMARY KEY, body text);
INSERT INTO t47_docs VALUES
	(1, 'rare common'),
	(2, 'common solo');
CREATE INDEX t47_idx ON t47_docs USING sift (body);
SELECT sift.promote('t47_idx') >= 0 AS promoted_seg0;
INSERT INTO t47_docs SELECT i, CASE WHEN i = 100 THEN 'rare common' ELSE 'rare filler' || i END FROM generate_series(10, 210) i;
SELECT sift.promote('t47_idx') >= 0 AS promoted_seg1;
SELECT id FROM t47_docs WHERE body @@> '"rare common"' ORDER BY id;
SELECT sift.verify('t47_idx');
DROP TABLE t47_docs;

-- 5. T4-17: read_semi duplicate-heavy dim (> SIFT_SEMI_MAX_SET rows, 5 distinct keys) & > 1024 INCLUDE IN-list.
CREATE TABLE t417_docs (id int PRIMARY KEY, cat int, body text) WITH (autovacuum_enabled = off);
INSERT INTO t417_docs SELECT i, i % 2000, 'alpha word' || (i % 50) FROM generate_series(1, 4000) i;
CREATE INDEX t417_idx ON t417_docs USING sift (body) INCLUDE (cat);
VACUUM ANALYZE t417_docs;

CREATE TABLE t417_dim (k int, ok boolean) WITH (autovacuum_enabled = off);
INSERT INTO t417_dim SELECT i % 5, true FROM generate_series(1, 100) i;
VACUUM ANALYZE t417_dim;

CREATE FUNCTION explain_inc_tests(q text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		IF l ~ 'Included-Column and Join Tests: ([0-9]+)' THEN
			RETURN substring(l from 'Included-Column and Join Tests: ([0-9]+)')::int;
		END IF;
	END LOOP;
	RETURN -1;
END $$;

SET plan_cache_mode = force_generic_plan;
PREPARE t417_semi_q AS
	SELECT d.id FROM t417_docs d JOIN t417_dim x ON d.cat = x.k
	WHERE d.body @@> 'alpha' AND x.ok
	ORDER BY sift.score(d.ctid) DESC LIMIT 5;
SELECT explain_inc_tests('EXECUTE t417_semi_q') AS semi_before_dup;
-- Exceeds SIFT_SEMI_MAX_SET (65536) rows with only 5 distinct keys to prove on-the-fly dedup in read_semi.
INSERT INTO t417_dim SELECT i % 5, true FROM generate_series(1, 66000) i;
SELECT explain_inc_tests('EXECUTE t417_semi_q') AS semi_after_dup;
DEALLOCATE t417_semi_q;
RESET plan_cache_mode;

-- > 1024 INCLUDE IN-list (1500 entries) uses compact payload and pushes to ranker.
DO $$
DECLARE
	arr text;
	ntests int;
BEGIN
	SELECT string_agg(i::text, ',') INTO arr FROM generate_series(1, 1500) i;
	ntests := explain_inc_tests(
		'SELECT id FROM t417_docs WHERE body @@> ''alpha'' AND cat = ANY (ARRAY[' || arr || ']) ORDER BY sift.score(ctid) DESC LIMIT 5'
	);
	IF ntests <> 1 THEN
		RAISE EXCEPTION 'expected 1 pushed INCLUDE IN-list test for 1500 values, got %', ntests;
	END IF;
END $$;
SELECT 'in_list_1500_ok' AS status;

DROP FUNCTION explain_inc_tests(text);
DROP TABLE t417_dim, t417_docs;

-- 6. T4-17: sift_query_match_doc repeated calls reset oversized analyzer buffers (both match & match_any).
CREATE TABLE t417_mem (id int PRIMARY KEY, body text, doc jsonb);
INSERT INTO t417_mem VALUES
	(1, repeat('word ', 300000) || 'needle', jsonb_build_object('t', repeat('word ', 300000) || 'needle')),
	(2, 'small needle', jsonb_build_object('t', 'small needle')),
	(3, 'small miss', jsonb_build_object('t', 'small miss'));
SELECT id,
	(body @@> 'needle') = (id < 3) AS text_ok,
	(doc @@> 'needle') = (id < 3) AS any_ok,
	(SELECT coalesce(sum(used_bytes), 0) < 2097152 FROM pg_backend_memory_contexts WHERE name = 'sift match') AS match_ctx_bounded
FROM t417_mem
ORDER BY id;
DROP TABLE t417_mem;

-- 7. H14: add_field_name 20-col collision cleanly reports field limit without stack overflow.
CREATE TABLE h14_wide (
	f20 text,
	f20_ text,
	f20__ text,
	f20___ text,
	f20____ text,
	f20_____ text,
	f20______ text,
	f20_______ text,
	f20________ text,
	f20_________ text,
	f20__________ text,
	f20___________ text,
	f20____________ text,
	f20_____________ text,
	c15 text,
	c16 text,
	c17 text,
	c18 text,
	c19 text,
	"---" text
);
CREATE INDEX h14_idx ON h14_wide USING sift (
	f20, f20_, f20__, f20___, f20____, f20_____, f20______, f20_______,
	f20________, f20_________, f20__________, f20___________, f20____________, f20_____________,
	c15, c16, c17, c18, c19, "---"
);
DROP TABLE h14_wide;

DROP EXTENSION pg_sift;
