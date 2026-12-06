-- Regression tests for composite-key SEMI/ANTI lookup joins (F4), CoerceViaIO shredded JSONB joins (F5),
-- and single-table EXISTS over jsonb_to_recordset with LEFT JOIN LATERAL (... LIMIT 1) (F6).
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;

\ir test/common/sql/agg/base.sql
\set ECHO none
CREATE FUNCTION plan_has_lookup(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l ~ 'Lookup Joins:' THEN RETURN true; END IF;
	END LOOP;
	RETURN false;
END $$;
\set ECHO all

-- ===== F4: composite-key SEMI / ANTI lookup joins =====
CREATE TABLE sc_fact (id int, a int, b bigint, grp int, nz int, val int) WITH (autovacuum_enabled = false);
INSERT INTO sc_fact
SELECT i, i % 15, (i % 9)::bigint, i % 4, 1 + (i % 5), i % 11
FROM generate_series(1, 1500) i;
INSERT INTO sc_fact VALUES (1501, NULL, 1, 0, 1, 5), (1502, 1, NULL, 1, 1, 5), (1503, NULL, NULL, 2, 1, 5), (1504, 1, 1, 3, 0, 7);
CREATE INDEX sc_fact_col ON sc_fact USING sift_col (id, a, b, grp, nz, val);

CREATE TABLE sc_dim (a int, b int, flag bool, tag text);
INSERT INTO sc_dim VALUES
	(1, 1, true, 'p1'), (1, 1, true, 'p1_dup'),
	(2, 2, true, 'p2'), (3, 3, false, 'p3'),
	(NULL, 1, true, 'n1'), (1, NULL, true, 'n2'), (NULL, NULL, true, 'n3');
CREATE TABLE sc_empty (a int, b int);
VACUUM (FREEZE, ANALYZE) sc_fact;
ANALYZE sc_dim, sc_empty;

EXPLAIN (COSTS OFF)
SELECT grp, count(*), sum(val) FROM sc_fact f
WHERE EXISTS (SELECT 1 FROM sc_dim d WHERE d.a = f.a AND d.b = f.b)
GROUP BY 1 ORDER BY 1;

EXPLAIN (COSTS OFF)
SELECT grp, count(*), sum(val) FROM sc_fact f
WHERE NOT EXISTS (SELECT 1 FROM sc_dim d WHERE d.a = f.a AND d.b = f.b)
GROUP BY 1 ORDER BY 1;

CREATE TABLE sc_f4 (n int, q text);
INSERT INTO sc_f4 VALUES
	(1, $$SELECT grp, count(*), sum(val) FROM sc_fact f WHERE EXISTS (SELECT 1 FROM sc_dim d WHERE d.a = f.a AND d.b = f.b) GROUP BY 1$$),
	(2, $$SELECT grp, count(*), sum(val) FROM sc_fact f WHERE NOT EXISTS (SELECT 1 FROM sc_dim d WHERE d.a = f.a AND d.b = f.b) GROUP BY 1$$),
	(3, $$SELECT grp, count(*) FROM sc_fact f WHERE EXISTS (SELECT 1 FROM sc_dim d WHERE d.a = f.a AND d.b = f.b AND d.flag) GROUP BY 1$$),
	(4, $$SELECT grp, count(*) FROM sc_fact f WHERE EXISTS (SELECT 1 FROM sc_empty d WHERE d.a = f.a AND d.b = f.b) GROUP BY 1$$),
	(5, $$SELECT grp, count(*) FROM sc_fact f WHERE NOT EXISTS (SELECT 1 FROM sc_empty d WHERE d.a = f.a AND d.b = f.b) GROUP BY 1$$),
	(6, $$SELECT DISTINCT grp FROM sc_fact f WHERE EXISTS (SELECT 1 FROM sc_dim d WHERE d.a = f.a AND d.b = f.b)$$),
	(7, $$SELECT DISTINCT grp FROM sc_fact f WHERE NOT EXISTS (SELECT 1 FROM sc_dim d WHERE d.a = f.a AND d.b = f.b)$$);

SELECT n, plan_has_lookup(q) AS lookup, runq(q, true) = runq(q, false) AS same
FROM sc_f4 ORDER BY n;

-- raising fact predicate alongside empty/non-empty composite SEMI & ANTI
SELECT runq($$SELECT grp, count(*) FROM sc_fact f WHERE f.id <= 1503 AND 10 / f.nz > 0 AND EXISTS (SELECT 1 FROM sc_dim d WHERE d.a = f.a AND d.b = f.b) GROUP BY 1$$, true) =
       runq($$SELECT grp, count(*) FROM sc_fact f WHERE f.id <= 1503 AND 10 / f.nz > 0 AND EXISTS (SELECT 1 FROM sc_dim d WHERE d.a = f.a AND d.b = f.b) GROUP BY 1$$, false) AS f4_raise_safe,
       runq($$SELECT grp, count(*) FROM sc_fact f WHERE 10 / f.nz > 0 AND NOT EXISTS (SELECT 1 FROM sc_empty d WHERE d.a = f.a AND d.b = f.b) GROUP BY 1$$, true) =
       runq($$SELECT grp, count(*) FROM sc_fact f WHERE 10 / f.nz > 0 AND NOT EXISTS (SELECT 1 FROM sc_empty d WHERE d.a = f.a AND d.b = f.b) GROUP BY 1$$, false) AS f4_raise_err,
       runq($$SELECT grp, count(*) FROM sc_fact f WHERE EXISTS (SELECT 1 FROM sc_dim d WHERE d.a = f.a AND d.b = f.b AND 10 / (CASE WHEN d.flag THEN 1 ELSE 0 END) > 0) GROUP BY 1$$, true) =
       runq($$SELECT grp, count(*) FROM sc_fact f WHERE EXISTS (SELECT 1 FROM sc_dim d WHERE d.a = f.a AND d.b = f.b AND 10 / (CASE WHEN d.flag THEN 1 ELSE 0 END) > 0) GROUP BY 1$$, false) AS f4_dim_raise,
       runq($$SELECT grp, count(*) FROM sc_fact f WHERE EXISTS (SELECT 1 FROM sc_dim d WHERE d.a = f.a AND d.b = f.b AND random() >= 0) GROUP BY 1$$, true) =
       runq($$SELECT grp, count(*) FROM sc_fact f WHERE EXISTS (SELECT 1 FROM sc_dim d WHERE d.a = f.a AND d.b = f.b AND random() >= 0) GROUP BY 1$$, false) AS f4_dim_volatile;

-- ===== F5: CoerceViaIO shredded JSONB joins ((doc->>'score')::int = l.id) =====
CREATE TABLE sc_jdoc (id int, grp int, ok bool, doc jsonb) WITH (autovacuum_enabled = false);
INSERT INTO sc_jdoc
SELECT i, i % 5, true, jsonb_build_object('score', i % 10)
FROM generate_series(1, 1500) i;
INSERT INTO sc_jdoc VALUES
	(1501, 0, false, '{"score": "bad"}'),
	(1502, 1, false, '{"score": "3.5"}'),
	(1503, 2, false, '{"score": 42.0}'),
	(1504, 3, false, '{"score": "999999999999"}'),
	(1505, 4, true,  '{"score": " 3 "}'),
	(1506, 0, true,  '{"score": null}'),
	(1507, 1, true,  '{}'),
	(1508, 2, true,  NULL);
CREATE INDEX sc_jdoc_col ON sc_jdoc USING sift_col (id, grp, ok, doc) WITH (paths = 'doc.score text');
CREATE TABLE sc_jdoc_int (LIKE sc_jdoc) WITH (autovacuum_enabled = false);
INSERT INTO sc_jdoc_int SELECT * FROM sc_jdoc;
CREATE INDEX sc_jdoc_int_col ON sc_jdoc_int USING sift_col (id, grp, ok, doc) WITH (paths = 'doc.score int4');

CREATE TABLE sc_jdim (id int PRIMARY KEY, grp int, label text);
INSERT INTO sc_jdim SELECT i, i % 5, 'L' || i FROM generate_series(0, 8) i;
CREATE TABLE sc_jdim_nopk (id int, grp int, label text);
INSERT INTO sc_jdim_nopk SELECT * FROM sc_jdim;
VACUUM (FREEZE, ANALYZE) sc_jdoc, sc_jdoc_int;
ANALYZE sc_jdim, sc_jdim_nopk;

EXPLAIN (COSTS OFF)
SELECT l.label, count(*) FROM sc_jdoc f JOIN sc_jdim l ON (f.doc->>'score')::int = l.id
WHERE f.ok GROUP BY 1 ORDER BY 1;

CREATE TABLE sc_f5 (n int, q text);
INSERT INTO sc_f5 VALUES
	(1, $$SELECT l.label, count(*) FROM sc_jdoc f JOIN sc_jdim l ON (f.doc->>'score')::int = l.id WHERE f.ok GROUP BY 1$$),
	(2, $$SELECT l.label, count(*) FROM sc_jdoc f LEFT JOIN sc_jdim l ON (f.doc->>'score')::int = l.id WHERE f.ok GROUP BY 1$$),
	(3, $$SELECT l.label, count(*) FROM sc_jdoc f JOIN sc_jdim l ON (f.doc->>'score')::bigint = l.id AND f.grp = l.grp WHERE f.ok GROUP BY 1$$),
	(4, $$SELECT l.label, count(*) FROM sc_jdoc f JOIN sc_jdim l ON (f.doc->>'score')::int = l.id WHERE l.id < 0 GROUP BY 1$$),
	(5, $$SELECT l.label, count(*) FROM sc_jdoc f JOIN sc_jdim_nopk l ON (f.doc->>'score')::int = l.id WHERE l.id < 0 GROUP BY 1$$),
	(6, $$SELECT l.label, count(*) FROM sc_jdoc f JOIN sc_jdim l ON (f.doc->>'score')::int = l.id GROUP BY 1$$),
	(7, $$SELECT l.label, count(*) FROM sc_jdoc f JOIN sc_jdim l ON (f.doc->>'score')::int = l.id WHERE f.id = 1502 GROUP BY 1$$),
	(8, $$SELECT l.label, count(*) FROM sc_jdoc f JOIN sc_jdim l ON (f.doc->>'score')::int = l.id WHERE f.id = 1503 GROUP BY 1$$),
	(9, $$SELECT l.label, count(*) FROM sc_jdoc f JOIN sc_jdim l ON (f.doc->>'score')::int = l.id WHERE f.id = 1504 GROUP BY 1$$);

SELECT n, plan_has_lookup(q) AS lookup, runq(q, true) = runq(q, false) AS same
FROM sc_f5 ORDER BY n;

-- int4-shredded path: runs in Sift Aggregate on F2 and matches PG on both F2 and F1
SELECT n,
       runq(replace(q, 'sc_jdoc ', 'sc_jdoc_int '), true) = runq(replace(q, 'sc_jdoc ', 'sc_jdoc_int '), false) AS same_int4
FROM sc_f5 ORDER BY n;
DO $do$
BEGIN
	IF current_setting('sift.test_create_format1', true) IS DISTINCT FROM 'on' THEN
		IF NOT plan_has_lookup($$SELECT l.label, count(*) FROM sc_jdoc_int f JOIN sc_jdim l ON (f.doc->>'score')::int = l.id WHERE f.ok GROUP BY 1$$) THEN
			RAISE EXCEPTION 'expected Sift Aggregate lookup join on F2 int4-shredded doc.score';
		END IF;
	END IF;
END $do$;

-- ===== F6: single-table EXISTS over jsonb_to_recordset + LEFT JOIN LATERAL (... LIMIT 1) =====
CREATE TABLE sc_ev (id int, grp int, kind text, nz int, items jsonb) WITH (autovacuum_enabled = false);
INSERT INTO sc_ev
SELECT i, i % 5, CASE WHEN i % 2 = 0 THEN 'a' ELSE 'b' END, 1 + (i % 5),
	CASE WHEN i % 15 = 0 THEN '[]'::jsonb
	     WHEN i % 17 = 0 THEN NULL
	     ELSE jsonb_build_array(
	     	jsonb_build_object('bucket', 'b' || (i % 4), 'v', i % 9),
	     	jsonb_build_object('bucket', 'b' || ((i + 1) % 4), 'v', i % 7))
	END
FROM generate_series(1, 1500) i;
INSERT INTO sc_ev VALUES (1501, 0, 'a', 0, '[{"bucket":"b0","v":5}]'), (1502, 1, 'a', 1, '[{"bucket":null,"v":5}]');
CREATE INDEX sc_ev_col ON sc_ev USING sift_col (id, grp, kind, nz, items) WITH (paths = 'items[]{bucket text, v int4}');

CREATE TABLE sc_ev_empty (LIKE sc_ev) WITH (autovacuum_enabled = false);
CREATE INDEX sc_ev_empty_col ON sc_ev_empty USING sift_col (id, grp, kind, nz, items) WITH (paths = 'items[]{bucket text, v int4}');

CREATE TABLE sc_lk (kind text, bucket text, label text);
INSERT INTO sc_lk VALUES ('a', 'b0', 'hit0'), ('a', 'b0', 'hit0_dup'), ('b', 'b1', 'hit1'), ('a', 'b2', NULL);
CREATE TABLE sc_lk_empty (kind text, bucket text, label text);
VACUUM (FREEZE, ANALYZE) sc_ev, sc_ev_empty;
ANALYZE sc_lk, sc_lk_empty;

EXPLAIN (COSTS OFF)
SELECT f.grp, count(*) FROM sc_ev f
WHERE EXISTS (
	SELECT 1 FROM jsonb_to_recordset(f.items) AS e(bucket text, v int)
	LEFT JOIN LATERAL (SELECT l.label FROM sc_lk l WHERE l.kind = f.kind AND l.bucket = e.bucket ORDER BY l.label LIMIT 1) l ON true
	WHERE e.v >= 3 AND (l.label IS NOT NULL OR e.bucket = 'b3')
) GROUP BY 1 ORDER BY 1;

CREATE TABLE sc_f6 (n int, q text);
INSERT INTO sc_f6 VALUES
	(1, $$SELECT f.grp, count(*) FROM sc_ev f WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(f.items) AS e(bucket text, v int) LEFT JOIN LATERAL (SELECT l.label FROM sc_lk l WHERE l.kind = f.kind AND l.bucket = e.bucket ORDER BY l.label LIMIT 1) l ON true WHERE e.v >= 3 AND (l.label IS NOT NULL OR e.bucket = 'b3')) GROUP BY 1$$),
	(2, $$SELECT f.grp, count(*) FROM sc_ev f WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(f.items) AS e(bucket text, v int) LEFT JOIN LATERAL (SELECT l.label FROM sc_lk l WHERE l.bucket = e.bucket ORDER BY l.label LIMIT 1) l ON true WHERE l.label IS NULL) GROUP BY 1$$),
	(3, $$SELECT f.grp, count(*) FROM sc_ev f WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(f.items) AS e(bucket text, v int) LEFT JOIN LATERAL (SELECT l.label FROM sc_lk_empty l WHERE l.kind = f.kind AND l.bucket = e.bucket LIMIT 1) l ON true WHERE coalesce(l.label, e.bucket) = 'b1') GROUP BY 1$$),
	(4, $$SELECT f.grp, count(*) FROM sc_ev_empty f WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(f.items) AS e(bucket text, v int) LEFT JOIN LATERAL (SELECT l.label FROM sc_lk l WHERE l.kind = f.kind AND l.bucket = e.bucket LIMIT 1) l ON true) GROUP BY 1$$),
	(5, $$SELECT f.grp, count(*) FROM sc_ev f WHERE f.id <= 1500 AND 10 / f.nz > 0 AND EXISTS (SELECT 1 FROM jsonb_to_recordset(f.items) AS e(bucket text, v int) LEFT JOIN LATERAL (SELECT l.label FROM sc_lk l WHERE l.kind = f.kind AND l.bucket = e.bucket LIMIT 1) l ON true WHERE e.v >= 3) GROUP BY 1$$),
	(6, $$SELECT f.grp, count(*) FROM sc_ev f WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(f.items) AS e(bucket text, v int) LEFT JOIN LATERAL (SELECT l.label FROM sc_lk l WHERE l.kind = f.kind AND l.bucket = e.bucket LIMIT 1) l ON true WHERE 10 / e.v > 0) GROUP BY 1$$),
	(7, $$SELECT f.grp, count(*) FROM sc_ev f WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(f.items) AS e(bucket text, v int) LEFT JOIN LATERAL (SELECT l.label FROM sc_lk l WHERE l.kind = f.kind AND l.bucket = e.bucket LIMIT 1) l ON true WHERE random() >= 0) GROUP BY 1$$),
	(8, $$SELECT DISTINCT f.grp FROM sc_ev f WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(f.items) AS e(bucket text, v int) LEFT JOIN LATERAL (SELECT l.label FROM sc_lk l WHERE l.kind = f.kind AND l.bucket = e.bucket LIMIT 1) l ON true WHERE l.label IS NOT NULL)$$),
	(9, $$SELECT f.grp, count(*) FROM sc_ev f WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(f.items) AS e(bucket text, v int) LEFT JOIN LATERAL (SELECT l.label FROM sc_lk l WHERE l.kind = f.kind AND l.bucket = e.bucket AND 10 / (CASE WHEN l.label IS NULL THEN 0 ELSE 1 END) > 0 LIMIT 1) l ON true WHERE e.v = 999) GROUP BY 1$$);

SELECT n, plan_has_lookup(q) AS lookup, runq(q, true) = runq(q, false) AS same
FROM sc_f6 ORDER BY n;

-- prepared statement with PARAM_EXTERN & force_generic_plan
PREPARE f6_prep(text) AS
SELECT f.grp, count(*) FROM sc_ev f
WHERE EXISTS (
	SELECT 1 FROM jsonb_to_recordset(f.items) AS e(bucket text, v int)
	LEFT JOIN LATERAL (SELECT l.label FROM sc_lk l WHERE l.kind = f.kind AND l.bucket = $1 ORDER BY l.label LIMIT 1) l ON true
	WHERE l.label IS NOT NULL
) GROUP BY 1 ORDER BY 1;

SET sift.enable_agg = off;
CREATE TEMP TABLE f6_prep_off AS EXECUTE f6_prep('b0');
RESET sift.enable_agg;
SET plan_cache_mode = force_generic_plan;
CREATE TEMP TABLE f6_prep_on AS EXECUTE f6_prep('b0');
SELECT count(*) AS prep_diff FROM ((TABLE f6_prep_off EXCEPT ALL TABLE f6_prep_on) UNION ALL (TABLE f6_prep_on EXCEPT ALL TABLE f6_prep_off)) d;
EXECUTE f6_prep('absent');
RESET plan_cache_mode;
DROP TABLE f6_prep_off, f6_prep_on;
DEALLOCATE f6_prep;

-- rescan inside nested loop
BEGIN;
SET LOCAL enable_hashjoin = off;
SET LOCAL enable_mergejoin = off;
SET LOCAL enable_material = off;
SELECT o.k, sub.c FROM (VALUES (0), (1), (2)) o(k), LATERAL (
	SELECT count(*) AS c FROM sc_ev f
	WHERE f.grp = o.k AND EXISTS (
		SELECT 1 FROM jsonb_to_recordset(f.items) AS e(bucket text, v int)
		LEFT JOIN LATERAL (SELECT l.label FROM sc_lk l WHERE l.kind = f.kind AND l.bucket = e.bucket LIMIT 1) l ON true
		WHERE l.label IS NOT NULL
	)
) sub ORDER BY 1;
COMMIT;


-- ===== F5-1: empty dimension with unparameterized NestPath (INNER/LEFT/SEMI/ANTI, JSONB & text::int) =====
CREATE TABLE sc_jempty (id int, label text);
CREATE TABLE sc_jstale (id int, label text);
INSERT INTO sc_jstale VALUES (1, 'L1'), (2, 'L2');
CREATE TABLE sc_txt (id int, grp int, ok bool, t text) WITH (autovacuum_enabled = false);
INSERT INTO sc_txt SELECT i, i % 5, true, (i % 10)::text FROM generate_series(1, 1500) i;
INSERT INTO sc_txt VALUES (1501, 0, false, 'bad'), (1502, 1, true, 'bad');
CREATE INDEX sc_txt_col ON sc_txt USING sift_col (id, grp, ok, t);
VACUUM (FREEZE, ANALYZE) sc_txt;
ANALYZE sc_jempty, sc_jstale;
DELETE FROM sc_jstale;

CREATE TABLE sc_f5_1 (n int, q text);
INSERT INTO sc_f5_1 VALUES
	(1, $$SELECT l.label, count(*) FROM sc_jdoc f JOIN sc_jempty l ON (f.doc->>'score')::int = l.id GROUP BY 1$$),
	(2, $$SELECT l.label, count(*) FROM sc_jdoc f LEFT JOIN sc_jempty l ON (f.doc->>'score')::int = l.id GROUP BY 1$$),
	(3, $$SELECT f.grp, count(*) FROM sc_jdoc f WHERE EXISTS (SELECT 1 FROM sc_jempty l WHERE l.id = (f.doc->>'score')::int) GROUP BY 1$$),
	(4, $$SELECT f.grp, count(*) FROM sc_jdoc f WHERE NOT EXISTS (SELECT 1 FROM sc_jempty l WHERE l.id = (f.doc->>'score')::int) GROUP BY 1$$),
	(5, $$SELECT l.label, count(*) FROM sc_txt f JOIN sc_jempty l ON f.t::int = l.id GROUP BY 1$$),
	(6, $$SELECT l.label, count(*) FROM sc_txt f LEFT JOIN sc_jempty l ON f.t::int = l.id GROUP BY 1$$),
	(7, $$SELECT f.grp, count(*) FROM sc_txt f WHERE EXISTS (SELECT 1 FROM sc_jempty l WHERE l.id = f.t::int) GROUP BY 1$$),
	(8, $$SELECT f.grp, count(*) FROM sc_txt f WHERE NOT EXISTS (SELECT 1 FROM sc_jempty l WHERE l.id = f.t::int) GROUP BY 1$$);

BEGIN;
SET LOCAL enable_hashjoin = off;
SET LOCAL enable_mergejoin = off;
SELECT n, plan_has_lookup(q) AS lookup, runq(q, true) = runq(q, false) AS same, left(runq(q, true), 40) AS head
FROM sc_f5_1 ORDER BY n;
COMMIT;

-- Hash Left/Anti Join with stale empty dim still evaluates Hash Cond like PG (raises 22P02)
BEGIN;
SET LOCAL enable_nestloop = off;
SET LOCAL enable_mergejoin = off;
SELECT runq($$SELECT l.label, count(*) FROM sc_jdoc f LEFT JOIN sc_jstale l ON (f.doc->>'score')::int = l.id GROUP BY 1$$, true) =
       runq($$SELECT l.label, count(*) FROM sc_jdoc f LEFT JOIN sc_jstale l ON (f.doc->>'score')::int = l.id GROUP BY 1$$, false) AS f51_hash_left_same,
       runq($$SELECT f.grp, count(*) FROM sc_jdoc f WHERE NOT EXISTS (SELECT 1 FROM sc_jstale l WHERE l.id = (f.doc->>'score')::int) GROUP BY 1$$, true) =
       runq($$SELECT f.grp, count(*) FROM sc_jdoc f WHERE NOT EXISTS (SELECT 1 FROM sc_jstale l WHERE l.id = (f.doc->>'score')::int) GROUP BY 1$$, false) AS f51_hash_anti_same;
COMMIT;

-- ===== F5-2: shredded CoerceViaIO inside short-circuiting CASE/COALESCE/OR/AND =====
CREATE TABLE sc_f5_2 (n int, q text);
INSERT INTO sc_f5_2 VALUES
	(1, $$SELECT l.label, count(*) FROM @ f JOIN sc_jdim l ON l.id = CASE WHEN f.ok THEN (f.doc->>'score')::int ELSE 0 END GROUP BY 1$$),
	(2, $$SELECT l.label, count(*) FROM @ f JOIN sc_jdim l ON l.id = COALESCE(CASE WHEN f.ok THEN 1 END, (f.doc->>'score')::int) GROUP BY 1$$),
	(3, $$SELECT l.label, count(*) FROM @ f LEFT JOIN sc_jdim l ON l.id = f.grp AND (NOT f.ok OR (f.doc->>'score')::int = l.id) GROUP BY 1$$),
	(4, $$SELECT l.label, count(*) FROM @ f LEFT JOIN sc_jdim l ON l.id = f.grp AND CASE WHEN f.ok THEN (f.doc->>'score')::int = l.id ELSE true END GROUP BY 1$$),
	(5, $$SELECT l.label, count(*) FROM @ f LEFT JOIN sc_jdim l ON l.id = f.grp WHERE NOT f.ok OR (f.doc->>'score')::int = l.id GROUP BY 1$$),
	(6, $$SELECT l.label, count(*) FROM @ f LEFT JOIN sc_jdim l ON l.id = f.grp WHERE f.ok AND (f.doc->>'score')::int = l.id GROUP BY 1$$),
	(7, $$SELECT COALESCE(CASE WHEN NOT f.ok THEN 0 END, (f.doc->>'score')::int) AS k, count(*) FROM @ f LEFT JOIN sc_jdim l ON l.id = f.grp GROUP BY 1$$),
	(8, $$SELECT l.label, count(*) FROM @ f LEFT JOIN sc_jdim l ON l.id = f.grp WHERE f.id = 1501 AND (f.ok OR (f.doc->>'score')::int = l.id) GROUP BY 1$$);

SELECT 'text' AS path_kind, n, runq(replace(q, '@', 'sc_jdoc'), true) = runq(replace(q, '@', 'sc_jdoc'), false) AS same
FROM sc_f5_2 ORDER BY n;
SELECT 'int4' AS path_kind, n, runq(replace(q, '@', 'sc_jdoc_int'), true) = runq(replace(q, '@', 'sc_jdoc_int'), false) AS same
FROM sc_f5_2 ORDER BY n;

-- ===== F6-1 & F6-2: simplified INNER lateral lookup & empty lookup in 1-rel EXISTS =====
CREATE TABLE sc_ev_nonarr (LIKE sc_ev) WITH (autovacuum_enabled = false);
INSERT INTO sc_ev_nonarr SELECT * FROM sc_ev WHERE id <= 1500;
INSERT INTO sc_ev_nonarr VALUES (1503, 0, 'a', 1, '7');
CREATE INDEX sc_ev_nonarr_col ON sc_ev_nonarr USING sift_col (id, grp, kind, nz, items) WITH (paths = 'items[]{bucket text, v int4}');

CREATE TABLE sc_ev_badcast (LIKE sc_ev) WITH (autovacuum_enabled = false);
INSERT INTO sc_ev_badcast SELECT * FROM sc_ev WHERE id <= 1500;
INSERT INTO sc_ev_badcast VALUES (1504, 0, 'a', 1, '[{"bucket":"b0","v":"bad"}]');
CREATE INDEX sc_ev_badcast_col ON sc_ev_badcast USING sift_col (id, grp, kind, nz, items) WITH (paths = 'items[]{bucket text, v int4}');
VACUUM (FREEZE, ANALYZE) sc_ev_nonarr, sc_ev_badcast;

CREATE TABLE sc_f6_err (n int, q text);
INSERT INTO sc_f6_err VALUES
	-- F6-1: GROUP BY and SELECT DISTINCT with WHERE l.label IS NOT NULL (simplified INNER JOIN)
	(1, $$SELECT f.grp, count(*) FROM sc_ev_nonarr f WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(f.items) AS e(bucket text, v int) LEFT JOIN LATERAL (SELECT l.label FROM sc_lk l WHERE l.kind = f.kind AND l.bucket = e.bucket LIMIT 1) l ON true WHERE l.label IS NOT NULL) GROUP BY 1$$),
	(2, $$SELECT DISTINCT f.grp FROM sc_ev_nonarr f WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(f.items) AS e(bucket text, v int) LEFT JOIN LATERAL (SELECT l.label FROM sc_lk l WHERE l.kind = f.kind AND l.bucket = e.bucket LIMIT 1) l ON true WHERE l.label IS NOT NULL)$$),
	(3, $$SELECT f.grp, count(*) FROM sc_ev_badcast f WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(f.items) AS e(bucket text, v int) LEFT JOIN LATERAL (SELECT l.label FROM sc_lk l WHERE l.kind = f.kind AND l.bucket = e.bucket LIMIT 1) l ON true WHERE l.label IS NOT NULL) GROUP BY 1$$),
	(4, $$SELECT DISTINCT f.grp FROM sc_ev_badcast f WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(f.items) AS e(bucket text, v int) LEFT JOIN LATERAL (SELECT l.label FROM sc_lk l WHERE l.kind = f.kind AND l.bucket = e.bucket LIMIT 1) l ON true WHERE l.label IS NOT NULL)$$),
	-- F6-2: empty lookup with raising fact WHERE (22012) and jsonb_to_recordset errors (22023/22P02)
	(5, $$SELECT f.grp, count(*) FROM sc_ev f WHERE 10 / f.nz > 0 AND EXISTS (SELECT 1 FROM jsonb_to_recordset(f.items) AS e(bucket text, v int) LEFT JOIN LATERAL (SELECT l.label FROM sc_lk_empty l WHERE l.kind = f.kind AND l.bucket = e.bucket LIMIT 1) l ON true WHERE l.label IS NOT NULL) GROUP BY 1$$),
	(6, $$SELECT DISTINCT f.grp FROM sc_ev f WHERE 10 / f.nz > 0 AND EXISTS (SELECT 1 FROM jsonb_to_recordset(f.items) AS e(bucket text, v int) LEFT JOIN LATERAL (SELECT l.label FROM sc_lk_empty l WHERE l.kind = f.kind AND l.bucket = e.bucket LIMIT 1) l ON true WHERE l.label IS NOT NULL)$$),
	(7, $$SELECT f.grp, count(*) FROM sc_ev_nonarr f WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(f.items) AS e(bucket text, v int) LEFT JOIN LATERAL (SELECT l.label FROM sc_lk_empty l WHERE l.kind = f.kind AND l.bucket = e.bucket LIMIT 1) l ON true WHERE l.label IS NOT NULL) GROUP BY 1$$),
	(8, $$SELECT f.grp, count(*) FROM sc_ev_badcast f WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(f.items) AS e(bucket text, v int) LEFT JOIN LATERAL (SELECT l.label FROM sc_lk_empty l WHERE l.kind = f.kind AND l.bucket = e.bucket LIMIT 1) l ON true WHERE l.label IS NOT NULL) GROUP BY 1$$);

SELECT n, plan_has_lookup(q) AS lookup, runq(q, true) = runq(q, false) AS same, left(runq(q, true), 45) AS err
FROM sc_f6_err ORDER BY n;

DROP TABLE sc_f4, sc_f5, sc_f5_1, sc_f5_2, sc_f6, sc_f6_err, sc_fact, sc_dim, sc_empty, sc_jdoc, sc_jdoc_int, sc_jdim, sc_jdim_nopk, sc_jempty, sc_jstale, sc_txt, sc_ev, sc_ev_empty, sc_ev_nonarr, sc_ev_badcast, sc_lk, sc_lk_empty;
DROP FUNCTION plan_has_lookup(text), outcome(text, bool), runs_in_scan(text), runq(text, bool), pushed(text);
