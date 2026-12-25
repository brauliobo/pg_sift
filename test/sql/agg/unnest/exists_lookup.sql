-- EXISTS over jsonb_to_recordset with lookup-table filters: JOIN, strict LEFT JOIN, IN (SELECT ...) and = ANY(ARRAY(SELECT ...))
-- rewritten/pushed down to a runtime InitPlan array equality (e.type = ANY($initplan)), with exact PG parity on sift_col (shredded and unshredded) and sift_table.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

\ir test/common/sql/agg/base.sql
\set ECHO none

CREATE COLLATION el_ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);

-- fact table with JSONB events column (sift_table), including NULL doc, empty array, NULL element key, non-array doc
CREATE TABLE elr (id int, grp int, events jsonb) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO elr SELECT i, i % 5, jsonb_build_array(
	jsonb_build_object('type', 'a' || (i % 30), 'score', i % 7),
	jsonb_build_object('type', 'b' || (i % 4), 'score', i % 5))
	FROM generate_series(1, 2000) i;
INSERT INTO elr VALUES
	(2001, 0, NULL),
	(2002, 0, '[]'),
	(2003, 0, '[{"type": null, "score": 1}]'),
	(2004, 1, '[{"type": "A0", "score": 2}]');
VACUUM FULL elr;

-- heap table with sift_col index (shredded)
CREATE TABLE elrh (LIKE elr) WITH (autovacuum_enabled = false);
INSERT INTO elrh SELECT * FROM elr;
CREATE INDEX elrh_col ON elrh USING sift_col (id, grp, events) WITH (paths = 'events[].type text, events[].score int4');

-- heap table with sift_col index (unshredded for events[]: graceful fallback & parity)
CREATE TABLE elru (LIKE elr) WITH (autovacuum_enabled = false);
INSERT INTO elru SELECT * FROM elr;
CREATE INDEX elru_col ON elru USING sift_col (id, grp, events) WITH (paths = 'events.dummy int4');

-- lookup tables
CREATE TABLE lookup_cat (code text NOT NULL, cat_id int NOT NULL);
INSERT INTO lookup_cat VALUES ('a0', 1), ('a1', 1), ('b0', 2), ('b1', 2), ('b2', 2), ('a2', 3);
-- >16 codes to exercise hash-set SiftInSet path
INSERT INTO lookup_cat SELECT 'a' || i, 10 FROM generate_series(0, 24) i;

CREATE TABLE lookup_nulls (code text, cat_id int);
INSERT INTO lookup_nulls VALUES (NULL, 1), ('a0', 1), ('a1', NULL);

CREATE TABLE lookup_empty (code text NOT NULL, cat_id int NOT NULL);

CREATE TABLE lookup_dup (code text NOT NULL, cat_id int NOT NULL);
INSERT INTO lookup_dup VALUES ('a0', 1), ('a0', 1), ('a1', 1);

CREATE TABLE lookup_int (code_id bigint NOT NULL, cat_id int NOT NULL);
INSERT INTO lookup_int VALUES (4, 1), (5, 1), (6, 2);

CREATE TABLE lookup_ci (code text COLLATE el_ci NOT NULL, cat_id int NOT NULL);
INSERT INTO lookup_ci VALUES ('a0', 1);

VACUUM ANALYZE elr, elrh, elru, lookup_cat, lookup_nulls, lookup_empty, lookup_dup, lookup_int, lookup_ci;
SET seq_page_cost = 1000;

-- ===== EXPLAIN proving pushdown =====
CREATE FUNCTION pg_temp.show_plan(q text) RETURNS TABLE("QUERY PLAN" text) LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		"QUERY PLAN" := regexp_replace(l, '(SubPlan|InitPlan) ([a-z]+_)?\d+', '\1', 'g');
		RETURN NEXT;
	END LOOP;
END $$;

-- pattern 1: INNER JOIN
SELECT * FROM pg_temp.show_plan($$SELECT grp, count(*) FROM elr WHERE EXISTS (
	SELECT 1 FROM jsonb_to_recordset(events) e(type text, score int) JOIN lookup_cat l ON l.code = e.type WHERE l.cat_id = 1
) GROUP BY 1$$);

-- pattern 2: strict LEFT JOIN (WHERE on nullable side is strict)
SELECT * FROM pg_temp.show_plan($$SELECT grp, count(*) FROM elrh WHERE EXISTS (
	SELECT 1 FROM jsonb_to_recordset(events) e(type text, score int) LEFT JOIN lookup_cat l ON l.code = e.type WHERE l.cat_id = 1
) GROUP BY 1$$);

-- pattern 3: IN (SELECT ...)
SELECT * FROM pg_temp.show_plan($$SELECT grp, count(*) FROM elr WHERE EXISTS (
	SELECT 1 FROM jsonb_to_recordset(events) e(type text, score int) WHERE e.type IN (SELECT code FROM lookup_cat WHERE cat_id = 1)
) GROUP BY 1$$);

-- pattern 4: = ANY(ARRAY(SELECT ...))
SELECT * FROM pg_temp.show_plan($$SELECT grp, count(*) FROM elrh WHERE EXISTS (
	SELECT 1 FROM jsonb_to_recordset(events) e(type text, score int) WHERE e.type = ANY(ARRAY(SELECT code FROM lookup_cat WHERE cat_id = 1))
) GROUP BY 1$$);

-- ===== PG parity: sift on vs off across sift_table, shredded sift_col, unshredded sift_col =====

CREATE TABLE elrq (n int, sql text);
INSERT INTO elrq VALUES
	-- pattern 1: JOIN
	(1, $$SELECT grp, count(*) FROM %s WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(events) e(type text) JOIN lookup_cat l ON l.code = e.type WHERE l.cat_id = 1) GROUP BY 1$$),
	-- pattern 2: strict LEFT JOIN
	(2, $$SELECT grp, count(*) FROM %s WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(events) e(type text) LEFT JOIN lookup_cat l ON l.code = e.type WHERE l.cat_id = 1) GROUP BY 1$$),
	-- pattern 3: IN (SELECT)
	(3, $$SELECT grp, count(*) FROM %s WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(events) e(type text) WHERE e.type IN (SELECT code FROM lookup_cat WHERE cat_id = 1)) GROUP BY 1$$),
	-- pattern 4: = ANY(ARRAY(SELECT))
	(4, $$SELECT grp, count(*) FROM %s WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(events) e(type text) WHERE e.type = ANY(ARRAY(SELECT code FROM lookup_cat WHERE cat_id = 1))) GROUP BY 1$$),
	-- >16 lookup keys (SiftInSet hash table)
	(5, $$SELECT grp, count(*) FROM %s WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(events) e(type text) JOIN lookup_cat l ON l.code = e.type WHERE l.cat_id = 10) GROUP BY 1$$),
	-- NOT EXISTS
	(6, $$SELECT grp, count(*) FROM %s WHERE NOT EXISTS (SELECT 1 FROM jsonb_to_recordset(events) e(type text) JOIN lookup_cat l ON l.code = e.type WHERE l.cat_id = 1) GROUP BY 1$$),
	-- empty lookup: matches nothing for EXISTS, all rows for NOT EXISTS
	(7, $$SELECT grp, count(*) FROM %s WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(events) e(type text) JOIN lookup_empty l ON l.code = e.type) GROUP BY 1$$),
	(8, $$SELECT grp, count(*) FROM %s WHERE NOT EXISTS (SELECT 1 FROM jsonb_to_recordset(events) e(type text) JOIN lookup_empty l ON l.code = e.type) GROUP BY 1$$),
	-- NULL lookup codes and NULL cat_id
	(9, $$SELECT grp, count(*) FROM %s WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(events) e(type text) JOIN lookup_nulls l ON l.code = e.type WHERE l.cat_id = 1) GROUP BY 1$$),
	(10, $$SELECT grp, count(*) FROM %s WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(events) e(type text) WHERE e.type IN (SELECT code FROM lookup_nulls)) GROUP BY 1$$),
	-- duplicate lookup codes
	(11, $$SELECT grp, count(*) FROM %s WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(events) e(type text) JOIN lookup_dup l ON l.code = e.type WHERE l.cat_id = 1) GROUP BY 1$$),
	-- element + score filter alongside lookup
	(12, $$SELECT grp, count(*) FROM %s WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(events) e(type text, score int) JOIN lookup_cat l ON l.code = e.type WHERE l.cat_id = 1 AND e.score > 3) GROUP BY 1$$),
	-- integer cross-width join key (int4 = int8)
	(13, $$SELECT grp, count(*) FROM %s WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(events) e(score int) JOIN lookup_int l ON l.code_id = e.score WHERE l.cat_id = 1) GROUP BY 1$$),
	-- OR in outer WHERE + outer WHERE combination
	(14, $$SELECT grp, count(*) FROM %s WHERE grp IN (0, 1) AND (EXISTS (SELECT 1 FROM jsonb_to_recordset(events) e(type text) JOIN lookup_cat l ON l.code = e.type WHERE l.cat_id = 1) OR grp = 0) GROUP BY 1$$),
	-- FILTER (WHERE EXISTS ...)
	(15, $$SELECT grp, count(*) FILTER (WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(events) e(type text) JOIN lookup_cat l ON l.code = e.type WHERE l.cat_id = 1)) FROM %s GROUP BY 1$$),
	-- non-strict LEFT JOINs: must keep unmatched rows (refused & PG parity)
	(16, $$SELECT grp, count(*) FROM %s WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(events) e(type text) LEFT JOIN lookup_cat l ON l.code = e.type WHERE l.cat_id IS NULL) GROUP BY 1$$),
	(17, $$SELECT grp, count(*) FROM %s WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(events) e(type text) LEFT JOIN lookup_cat l ON l.code = e.type WHERE COALESCE(l.cat_id, 0) = 0) GROUP BY 1$$),
	(18, $$SELECT grp, count(*) FROM %s WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(events) e(type text, score int) LEFT JOIN lookup_cat l ON l.code = e.type WHERE l.cat_id = 1 OR e.score > 5) GROUP BY 1$$),
	-- nondeterministic collation: refused & PG parity
	(19, $$SELECT grp, count(*) FROM %s WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(events) e(type text) JOIN lookup_ci l ON l.code = e.type WHERE l.cat_id = 1) GROUP BY 1$$),
	-- correlated lookup subquery: refused & PG parity
	(20, $$SELECT grp, count(*) FROM %s f WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(f.events) e(type text) JOIN lookup_cat l ON l.code = e.type WHERE l.cat_id = f.grp + 1) GROUP BY 1$$),
	(21, $$SELECT grp, count(*) FROM %s f WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(f.events) e(type text, score int) JOIN lookup_cat l ON l.code = e.type WHERE l.cat_id = e.score) GROUP BY 1$$),
	-- LEFT JOIN WHERE expressions yielding FALSE (not NULL) when nullable side is NULL: must NOT rewrite & PG parity
	(22, $$SELECT grp, count(*) FROM %s WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(events) e(type text) LEFT JOIN lookup_cat l ON l.code = e.type WHERE (l.cat_id IS NOT NULL) IS FALSE) GROUP BY 1$$),
	(23, $$SELECT grp, count(*) FROM %s WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(events) e(type text) LEFT JOIN lookup_cat l ON l.code = e.type WHERE ((l.cat_id = 1) IS TRUE) IS FALSE) GROUP BY 1$$),
	(24, $$SELECT grp, count(*) FROM %s WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(events) e(type text) LEFT JOIN lookup_cat l ON l.code = e.type WHERE (l.cat_id IS NOT NULL) IS NOT UNKNOWN) GROUP BY 1$$),
	(25, $$SELECT grp, count(*) FROM %s WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(events) e(type text) LEFT JOIN lookup_cat l ON l.code = e.type WHERE (l.cat_id = 1 AND false) IS FALSE) GROUP BY 1$$),
	-- SubLink inside WHERE of EXISTS JOIN referencing lookup table: must NOT rewrite & PG parity
	(26, $$SELECT grp, count(*) FROM %s WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(events) e(type text) JOIN lookup_cat l ON l.code = e.type WHERE EXISTS (SELECT 1 FROM lookup_nulls o WHERE o.cat_id = l.cat_id)) GROUP BY 1$$),
	-- correlated IN (SELECT ...) referencing element column: must NOT rewrite & PG parity
	(27, $$SELECT grp, count(*) FROM %s WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(events) e(type text, score int) WHERE e.type IN (SELECT code FROM lookup_cat WHERE cat_id = e.score)) GROUP BY 1$$),
	-- strict LEFT JOIN with BooleanTest on strictly-NULL expr: pushes down & PG parity
	(28, $$SELECT grp, count(*) FROM %s WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(events) e(type text) LEFT JOIN lookup_cat l ON l.code = e.type WHERE (l.cat_id = 1) IS FALSE) GROUP BY 1$$);

SELECT q.n, t.rel, runq(format(q.sql, t.rel), true) = runq(format(q.sql, t.rel), false) AS same, left(runq(format(q.sql, t.rel), true), 60) AS rows
FROM elrq q, (VALUES ('elr'), ('elrh'), ('elru')) t(rel) ORDER BY 1, 2;

SELECT q.n, t.rel, pushed(format(q.sql, t.rel)) AS pushed
FROM elrq q, (VALUES ('elr'), ('elrh'), ('elru')) t(rel)
WHERE q.n IN (1, 2, 3, 4, 5, 6, 12, 13, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28) ORDER BY 1, 2;
DROP TABLE elrq;

-- ===== raising expressions & volatile refusal =====

-- volatile function in lookup predicates: refuse
SELECT pushed($$SELECT grp, count(*) FROM elrh WHERE EXISTS (
	SELECT 1 FROM jsonb_to_recordset(events) e(type text) JOIN lookup_cat l ON l.code = e.type WHERE l.cat_id = (random() * 3)::int
) GROUP BY 1$$) AS volatile_pushed;

-- raising expression in lookup predicate when fact rows are empty: must NOT push down or raise
CREATE TABLE elr_empty (id int, grp int, events jsonb) USING sift_table WITH (autovacuum_enabled = false);
VACUUM FULL elr_empty;
SELECT pushed($$SELECT grp, count(*) FROM elr_empty WHERE EXISTS (
	SELECT 1 FROM jsonb_to_recordset(events) e(type text) JOIN lookup_cat l ON l.code = e.type WHERE 1 / (l.cat_id - 1) > 0
) GROUP BY 1$$) AS raising_lk_pushed;
SELECT outcome($$SELECT grp, count(*) FROM elr_empty WHERE EXISTS (
	SELECT 1 FROM jsonb_to_recordset(events) e(type text) JOIN lookup_cat l ON l.code = e.type WHERE 1 / (l.cat_id - 1) > 0
) GROUP BY 1$$, true) =
outcome($$SELECT grp, count(*) FROM elr_empty WHERE EXISTS (
	SELECT 1 FROM jsonb_to_recordset(events) e(type text) JOIN lookup_cat l ON l.code = e.type WHERE 1 / (l.cat_id - 1) > 0
) GROUP BY 1$$, false) AS raising_lk_same;
DROP TABLE elr_empty;

-- The lookup scan can evaluate an arithmetic qual before its sibling filter and before reading the empty list.
CREATE TABLE el_empty_lists (id int, items jsonb) WITH (autovacuum_enabled = false);
INSERT INTO el_empty_lists SELECT i, '[]' FROM generate_series(1, 50000) i;
CREATE INDEX ON el_empty_lists USING sift_col (id, items) WITH (paths = 'items[].code text');
CREATE TABLE lookup_overflow (code text, a int);
INSERT INTO lookup_overflow VALUES ('high', 2147483647), ('low', -2147483648), ('ok', 1);
VACUUM (FREEZE, ANALYZE) el_empty_lists, lookup_overflow;

SELECT $$SELECT count(*) AS matched FROM el_empty_lists f WHERE EXISTS (
	SELECT 1 FROM jsonb_to_recordset(f.items) e(code text) JOIN lookup_overflow lk ON lk.code = e.code
	WHERE %s AND lk.a = ANY('{1,1,1,1,1}'::int[])
)$$ AS lookup_qual \gset

\pset format unaligned
SELECT label, runq(q, false) AS pg, runq(q, true) AS sift
FROM (VALUES (1, 'add', 'lk.a + 1 > 0'), (2, 'subtract', 'lk.a - 1 > 0'), (3, 'multiply', 'lk.a * 2 > 0'),
	(4, 'negate', '-lk.a > 0'), (5, 'abs', 'abs(lk.a) > 0')) cases(n, label, qual)
CROSS JOIN LATERAL (SELECT format('SELECT (SELECT count(*) FROM el_empty_lists) AS total, (%s)', format(:'lookup_qual', qual)) AS q) stmt
ORDER BY n;

SELECT format(:'lookup_qual', 'lk.a > 0') AS safe_lookup \gset
SELECT pushed(:'safe_lookup') AS safe_lookup_pushed, runq(:'safe_lookup', true) AS safe_lookup_result;
\pset format aligned
DROP TABLE el_empty_lists, lookup_overflow;

-- raising expression in element predicate: refuse & parity
SELECT pushed($$SELECT grp, count(*) FROM elrh WHERE EXISTS (
	SELECT 1 FROM jsonb_to_recordset(events) e(type text, score int) JOIN lookup_cat l ON l.code = e.type WHERE l.cat_id = 1 AND 1 / e.score > 0
) GROUP BY 1$$) AS raising_el_pushed;
SELECT outcome($$SELECT grp, count(*) FROM elrh WHERE EXISTS (
	SELECT 1 FROM jsonb_to_recordset(events) e(type text, score int) JOIN lookup_cat l ON l.code = e.type WHERE l.cat_id = 1 AND 1 / e.score > 0
) GROUP BY 1$$, true) =
outcome($$SELECT grp, count(*) FROM elrh WHERE EXISTS (
	SELECT 1 FROM jsonb_to_recordset(events) e(type text, score int) JOIN lookup_cat l ON l.code = e.type WHERE l.cat_id = 1 AND 1 / e.score > 0
) GROUP BY 1$$, false) AS raising_el_same;

-- TABLESAMPLE in IN (SELECT ...) / = ANY(ARRAY(SELECT ...)) on 0 fact rows: refuse & no eager error
SELECT t.rel, k.kind,
	pushed(format(k.sql, t.rel)) AS pushed,
	outcome(format(k.sql, t.rel), true) = 'no rows' AS sift_ok,
	outcome(format(k.sql, t.rel), false) = 'no rows' AS pg_ok
FROM (VALUES ('elr'), ('elrh')) t(rel), (VALUES
	('in', $$SELECT grp, count(*) FROM %s WHERE id + grp < 0 AND EXISTS (SELECT 1 FROM jsonb_to_recordset(events) e(type text) WHERE e.type IN (SELECT code FROM lookup_cat TABLESAMPLE SYSTEM (-1))) GROUP BY 1$$),
	('any', $$SELECT grp, count(*) FROM %s WHERE id + grp < 0 AND EXISTS (SELECT 1 FROM jsonb_to_recordset(events) e(type text) WHERE e.type = ANY(ARRAY(SELECT code FROM lookup_cat TABLESAMPLE SYSTEM (-1)))) GROUP BY 1$$),
	('cte_any', $$SELECT grp, count(*) FROM %s WHERE id + grp < 0 AND EXISTS (SELECT 1 FROM jsonb_to_recordset(events) e(type text) WHERE e.type = ANY(ARRAY(WITH s AS (SELECT code FROM lookup_cat TABLESAMPLE SYSTEM (-1)) SELECT code FROM s))) GROUP BY 1$$)
) k(kind, sql) ORDER BY 1, 2;

-- correlated outer LEFT JOIN column inside elem_quals (must preserve outer varnullingrels)
CREATE TABLE el_dim (id int NOT NULL);
INSERT INTO el_dim SELECT i FROM generate_series(1, 1000) i;
VACUUM ANALYZE el_dim;
SELECT t.rel, j.jkind,
	runq(format(j.sql, t.rel), true) = runq(format(j.sql, t.rel), false) AS same,
	runq(format(j.sql, t.rel), true) <> '[]' AS has_rows
FROM (VALUES ('elr'), ('elrh'), ('elru')) t(rel), (VALUES
	('inner', $$SELECT f.grp, count(*) FROM %s f LEFT JOIN (SELECT id, 1 AS one FROM el_dim) d ON d.id = f.id WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(f.events) e(type text) JOIN lookup_cat l ON l.code = e.type WHERE l.cat_id = 1 AND d.one IS NULL) GROUP BY 1$$),
	('left', $$SELECT f.grp, count(*) FROM %s f LEFT JOIN (SELECT id, 1 AS one FROM el_dim) d ON d.id = f.id WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(f.events) e(type text) LEFT JOIN lookup_cat l ON l.code = e.type WHERE l.cat_id = 1 AND d.one IS NULL) GROUP BY 1$$)
) j(jkind, sql) ORDER BY 1, 2;
DROP TABLE el_dim;

-- ===== prepared statements, PARAM_EXTERN, MVCC, and nested-loop rescan =====

-- prepared statement with PARAM_EXTERN inside lookup + generic plan + MVCC update
PREPARE el_prep(int) AS
SELECT grp, count(*) FROM elrh WHERE EXISTS (
	SELECT 1 FROM jsonb_to_recordset(events) e(type text) JOIN lookup_cat l ON l.code = e.type WHERE l.cat_id = $1
) GROUP BY 1 ORDER BY 1;

EXECUTE el_prep(1);
EXECUTE el_prep(2);

SET plan_cache_mode = force_generic_plan;
EXPLAIN (COSTS OFF) EXECUTE el_prep(1);
EXECUTE el_prep(1);
BEGIN;
INSERT INTO lookup_cat VALUES ('a2', 1);
EXECUTE el_prep(1);
ROLLBACK;
EXECUTE el_prep(1);
RESET plan_cache_mode;
DEALLOCATE el_prep;

-- prepared statement with direct PARAM_EXTERN array
PREPARE el_arr(text[]) AS
SELECT grp, count(*) FROM elrh WHERE EXISTS (
	SELECT 1 FROM jsonb_to_recordset(events) e(type text) WHERE e.type = ANY($1)
) GROUP BY 1 ORDER BY 1;
EXECUTE el_arr(ARRAY['a0', 'a1']);
EXECUTE el_arr(ARRAY[]::text[]);
EXECUTE el_arr(NULL::text[]);
DEALLOCATE el_arr;

-- rescan inside nested loop
BEGIN;
SET LOCAL enable_hashjoin = off;
SET LOCAL enable_mergejoin = off;
SET LOCAL enable_material = off;
SELECT o.k, sub.c FROM (VALUES (0), (1), (2)) o(k), LATERAL (
	SELECT count(*) AS c FROM elrh WHERE grp = o.k AND EXISTS (
		SELECT 1 FROM jsonb_to_recordset(events) e(type text) JOIN lookup_cat l ON l.code = e.type WHERE l.cat_id = 1
	)
) sub ORDER BY 1;
ROLLBACK;

-- MVCC: update lookup within a transaction (sift_table & sift_col)
BEGIN;
INSERT INTO lookup_cat VALUES ('a0', 99);
SELECT count(*) FROM elr WHERE EXISTS (
	SELECT 1 FROM jsonb_to_recordset(events) e(type text) JOIN lookup_cat l ON l.code = e.type WHERE l.cat_id = 99
);
SELECT count(*) FROM elrh WHERE EXISTS (
	SELECT 1 FROM jsonb_to_recordset(events) e(type text) JOIN lookup_cat l ON l.code = e.type WHERE l.cat_id = 99
);
ROLLBACK;

-- cleanup
DROP TABLE elr, elrh, elru, lookup_cat, lookup_nulls, lookup_empty, lookup_dup, lookup_int, lookup_ci;
DROP COLLATION el_ci;
DROP FUNCTION outcome(text, bool), runs_in_scan(text), runq(text, bool), pushed(text);
