-- The operators of Sift Aggregate answer as the normal plan where an earlier version crashed or answered wrongly: a window and a DISTINCT ON that spill to their last level,
-- a prepared plan of a relation whose access method changed, a hybrid scan with a sub-select or a key-set test the query or a view says itself, a window cut by a bound past the
-- int8 range, an OFFSET that is a sub-select or volatile, nodes run again under a LATERAL join, a prepared Sift Sort under other nodes, a key of no column, and a CASE over a domain.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE rw (id int, grp int, ts int, v int, pad text);
INSERT INTO rw SELECT i, i % 997, (i * 31) % 3001, i % 50, repeat('x', 40) || i FROM generate_series(1, 2000) i;
CREATE INDEX rw_col ON rw USING sift_col (grp, ts, id, v, pad) WITH (key_order = 'grp, ts');
-- format 2: the Sift Sort sections push a parameter (v > $1, v > o.x) into the aggregate below
SET sift.test_create_format1 = off;
CREATE TABLE rf (id int, k int, ts int, v int, n int);
INSERT INTO rf SELECT i, 1 + i % 400, (i * 31) % 3001, i % 50, i % 50 - 25 FROM generate_series(1, 4000) i;
CREATE INDEX rf_col ON rf USING sift_col (id, k, ts, v, n);
RESET sift.test_create_format1;
CREATE TABLE rd (k int PRIMARY KEY, tag int);
INSERT INTO rd SELECT i, i % 10 FROM generate_series(1, 400) i;
CREATE TABLE rh (id int, grp int, body text);
INSERT INTO rh SELECT i, CASE WHEN i % 13 = 0 THEN NULL ELSE i % 5 END, concat_ws(' ', CASE WHEN i % 3 = 0 THEN 'apple' END, 'tok' || i % 11) FROM generate_series(1, 3000) i;
CREATE INDEX rh_text ON rh USING sift (body);
CREATE INDEX rh_col ON rh USING sift_col (grp, id);
CREATE TABLE ra (id int, grp int, v int) USING sift_table;
INSERT INTO ra SELECT i, i % 7, i % 50 FROM generate_series(1, 2000) i;
VACUUM ANALYZE rw, rf, rd, rh, ra;
RESET client_min_messages;
SET enable_seqscan = off;

\ir test/common/sql/agg/rows.sql

-- the plan has the node, and its rows are those of the normal plan
CREATE FUNCTION same(q text, node text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text; found bool := false;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		found := found OR l LIKE '%' || node || '%';
	END LOOP;
	RETURN found AND agg_rows(q, true) IS NOT DISTINCT FROM agg_rows(q, false);
END $$;

-- a window and DISTINCT ON spill partitions level by level, the last level sorting its rows (a window over an index of format 1, which regroups its rows, takes Sift Window from 256 kB)
SET work_mem = '256kB';
SELECT same('SELECT grp, id, row_number() OVER (PARTITION BY grp ORDER BY ts) FROM rw', 'Sift Window') AS window_rows;
SET work_mem = '64kB';
SELECT same('SELECT DISTINCT ON (pad) pad, id, ts FROM rw ORDER BY pad, ts', 'Sift Distinct On') AS distinct_on_rows;
RESET work_mem;

-- a plan prepared over a sift_table runs again after the table became a heap
SET plan_cache_mode = force_generic_plan;
PREPARE ra_q AS SELECT grp, sum(v) FROM ra GROUP BY grp ORDER BY grp;
EXECUTE ra_q;
ALTER TABLE ra SET ACCESS METHOD heap;
EXECUTE ra_q;
DEALLOCATE ra_q;
RESET plan_cache_mode;

-- a hybrid scan with a sub-select in its quals, and the test (col = ANY (set)) IS NOT UNKNOWN the query says, which keeps a row of any grp but NULL
SELECT same($q$SELECT count(*) FROM rh WHERE body @@> 'apple' AND (grp = ANY (ARRAY[1, 2])) IS NOT UNKNOWN AND id < COALESCE((SELECT max(id) FROM rh WHERE id < 2000), 1)$q$,
	'Sift Hybrid') AS key_set_test;
SELECT count(*) FROM rh WHERE body @@> 'apple' AND (grp = ANY (ARRAY[1, 2])) IS NOT UNKNOWN AND id < COALESCE((SELECT max(id) FROM rh WHERE id < 2000), 1);
-- the same test in a view, whose stored query has no locations
CREATE VIEW rh_v AS SELECT count(*) FROM rh WHERE body @@> 'apple' AND (grp = ANY (ARRAY[1, 2])) IS NOT UNKNOWN AND id < COALESCE((SELECT max(id) FROM rh WHERE id < 2000), 1);
SELECT same('SELECT * FROM rh_v', 'Sift Hybrid') AS view_key_set_test;
SELECT * FROM rh_v;
SELECT same($q$SELECT count(*) FROM rh WHERE body @@> 'apple' AND id < COALESCE((SELECT max(id) FROM rh WHERE id < 2000), 1) AND grp = ANY (ARRAY(SELECT g FROM generate_series(1, 2) g))$q$,
	'Sift Hybrid') AS sub_select;
SELECT agg_rows($q$SELECT count(*) FROM rh WHERE body @@> 'apple' AND id < 2000 AND id % 4 = (SELECT count(*) FROM rh r2 WHERE r2.id = rh.grp)$q$, true) AS correlated;

-- a bound of the row number below 1 keeps no row, whatever other bound the query has
SELECT q AS query, agg_rows(q, true) IS NOT DISTINCT FROM agg_rows(q, false) AS same, agg_pushed(q) AS pushed
FROM (VALUES ($q$SELECT grp, id FROM (SELECT grp, id, row_number() OVER (PARTITION BY grp ORDER BY ts) rn FROM rw) s WHERE rn < '-9223372036854775808'::bigint AND rn <= 5$q$),
	($q$SELECT grp, id FROM (SELECT grp, id, row_number() OVER (PARTITION BY grp ORDER BY ts) rn FROM rw) s WHERE rn <= '-9223372036854775808'::bigint$q$),
	($q$SELECT grp, id FROM (SELECT grp, id, row_number() OVER (PARTITION BY grp ORDER BY ts) rn FROM rw) s WHERE rn < 1 AND rn <= 5$q$),
	($q$SELECT grp, id FROM (SELECT grp, id, row_number() OVER (PARTITION BY grp ORDER BY ts) rn FROM rw) s WHERE rn < 2$q$)) z(q) ORDER BY 1;
SELECT count(*) FROM (SELECT grp, id, row_number() OVER (PARTITION BY grp ORDER BY ts) rn FROM rw) s WHERE rn < '-9223372036854775808'::bigint AND rn <= 5;

-- an OFFSET that is a sub-select, and a volatile one evaluated once
CREATE SEQUENCE r_seq;
CREATE FUNCTION next_off() RETURNS bigint LANGUAGE sql VOLATILE AS $$ SELECT nextval('r_seq') $$;
SELECT k, sum(v) FROM rf GROUP BY k ORDER BY 2 DESC, k LIMIT 3 OFFSET (SELECT 1);
SELECT id, ts FROM rf ORDER BY ts DESC, id LIMIT 3 OFFSET (SELECT 2);
SELECT id, ts FROM rf ORDER BY ts DESC, id LIMIT 3 OFFSET next_off();
SELECT k, sum(v) FROM rf GROUP BY k ORDER BY 2 DESC, k LIMIT 3 OFFSET next_off();
SELECT currval('r_seq') AS offsets_evaluated;

-- nodes run again for each row of an outer query: the answers of the normal plan, and the memory of the backend after the last run within 8 kB of that after the tenth
CREATE FUNCTION mem(x int) RETURNS bigint LANGUAGE sql VOLATILE AS $$ SELECT sum(total_bytes)::bigint FROM pg_backend_memory_contexts $$;
CREATE FUNCTION outer_rows(n int) RETURNS SETOF int LANGUAGE sql ROWS 1 COST 100000 AS $$ SELECT generate_series(1, n) $$;
SET enable_memoize = off;
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SET enable_material = off;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
SET enable_bitmapscan = off;
SELECT same($q$SELECT o.x, s.c FROM outer_rows(5) o(x), LATERAL (SELECT count(*) c FROM (SELECT f.id FROM rf f JOIN rd d ON d.k = f.k AND d.k < 20 WHERE f.v = o.x OFFSET 0) z) s$q$,
	'Sift Join Filter') AS join_filter_rescan;
RESET enable_indexscan;
RESET enable_indexonlyscan;
RESET enable_bitmapscan;
SELECT max(m) FILTER (WHERE x = 400) - max(m) FILTER (WHERE x = 10) < 8192 AS aggregate_flat
FROM (SELECT o.x, mem(o.x) m FROM outer_rows(400) o(x), LATERAL (SELECT sum(v) c FROM rf WHERE k = o.x) s) q;
SELECT max(m) FILTER (WHERE x = 400) - max(m) FILTER (WHERE x = 10) < 8192 AS ordered_flat
FROM (SELECT o.x, mem(o.x) m FROM outer_rows(400) o(x), LATERAL (SELECT id FROM rf WHERE k = o.x ORDER BY ts DESC, id LIMIT 2) s) q;
SELECT max(m) FILTER (WHERE x = 200) - max(m) FILTER (WHERE x = 10) < 8192 AS sort_flat
FROM (SELECT o.x, mem(o.x) m FROM outer_rows(200) o(x), LATERAL (SELECT count(*) FROM (SELECT k, sum(v) s FROM rf WHERE v > o.x % 3 GROUP BY k, ts ORDER BY s, k OFFSET 0) z) s) q;
SELECT same($q$SELECT o.x, s.k, s.s FROM outer_rows(3) o(x), LATERAL (SELECT k, sum(v) s FROM rf WHERE v > o.x GROUP BY k, ts ORDER BY s, k OFFSET 0) s$q$, 'Sift Sort') AS sort_rescan;
-- a spine joined by a key that reads a value of the outer row
SELECT agg_rows($q$SELECT o.x, s.* FROM generate_series(0, 2) o(x), LATERAL (SELECT sp.label, count(*) c FROM (VALUES (0, 'a'), (1, 'b'), (2, 'c')) sp(i, label)
	JOIN (SELECT k, sum(v) a FROM rf GROUP BY k UNION ALL SELECT NULL::int, sum(v) FROM rf) x ON x.k = sp.i + o.x GROUP BY sp.label) s$q$, true) IS NOT DISTINCT FROM
	agg_rows($q$SELECT o.x, s.* FROM generate_series(0, 2) o(x), LATERAL (SELECT sp.label, count(*) c FROM (VALUES (0, 'a'), (1, 'b'), (2, 'c')) sp(i, label)
	JOIN (SELECT k, sum(v) a FROM rf GROUP BY k UNION ALL SELECT NULL::int, sum(v) FROM rf) x ON x.k = sp.i + o.x GROUP BY sp.label) s$q$, false) AS spine_rescan;
RESET enable_material;
RESET enable_mergejoin;
RESET enable_hashjoin;
RESET enable_memoize;

-- a Sift Sort prepared and run past the generic plan prints its child once
SET plan_cache_mode = force_generic_plan;
PREPARE rs(int) AS SELECT k, sum(v) s FROM rf WHERE v > $1 GROUP BY k, ts ORDER BY s, k;
EXECUTE rs(49); EXECUTE rs(49); EXECUTE rs(49); EXECUTE rs(49); EXECUTE rs(49); EXECUTE rs(49);
CREATE FUNCTION rs_plan() RETURNS SETOF text LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) EXECUTE rs(49)' LOOP RETURN NEXT l; END LOOP;
END $$;
SELECT count(*) FILTER (WHERE l LIKE '%Sift Sort%') AS sorts, count(*) FILTER (WHERE l LIKE '%Sift Aggregate%') AS children FROM rs_plan() l;
DEALLOCATE rs;
RESET plan_cache_mode;

-- a group key of no column, printed by EXPLAIN VERBOSE, and a CASE over a negative constant of a domain over int4
CREATE FUNCTION verbose_plan(q text) RETURNS SETOF text LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (VERBOSE, COSTS OFF) ' || q LOOP RETURN NEXT l; END LOOP;
END $$;
SELECT count(*) > 0 AS verbose FROM verbose_plan('SELECT 1 AS c, count(*) FROM rf GROUP BY 1');
SELECT count(*) > 0 AS verbose FROM verbose_plan('SELECT k, 7 AS c, count(*) FROM rf GROUP BY k, c ORDER BY k LIMIT 3');
-- the columns of a Sift Sort under a subquery scan and an aggregate, named through its child, in a generic plan run past its first executions
SET plan_cache_mode = force_generic_plan;
PREPARE rv(int) AS SELECT z.k, z.s FROM (SELECT k, sum(v) s FROM rf WHERE v > $1 GROUP BY k, ts ORDER BY s, k OFFSET 0) z WHERE z.k % 2 = 0;
PREPARE ra(int) AS SELECT count(*), max(s) FROM (SELECT k, sum(v) s FROM rf WHERE v > $1 GROUP BY k, ts ORDER BY s, k OFFSET 0) z;
SELECT count(*) > 0 AS planned FROM generate_series(1, 6) i, verbose_plan('EXECUTE rv(1)') l, verbose_plan('EXECUTE ra(1)') m;
SELECT l FROM verbose_plan('EXECUTE rv(1)') l WHERE l ~ 'Subquery Scan|Sift Sort|Output|Sort Key|Filter: \(\(z';
SELECT l FROM verbose_plan('EXECUTE ra(1)') l WHERE l ~ '^ *Aggregate$|Sift Sort|Output|Sort Key';
EXECUTE ra(40);
DEALLOCATE rv;
DEALLOCATE ra;
RESET plan_cache_mode;
CREATE DOMAIN d_i4 AS int4;
SELECT q AS query, agg_rows(q, true) IS NOT DISTINCT FROM agg_rows(q, false) AS same, agg_pushed(q) AS pushed
FROM (VALUES ($q$SELECT CASE WHEN n = '-3'::d_i4 THEN 'neg' WHEN n = '-20'::d_i4 THEN 'low' ELSE 'other' END AS c, count(*) FROM rf GROUP BY 1$q$)) z(q);
SELECT CASE WHEN n = '-3'::d_i4 THEN 'neg' WHEN n = '-20'::d_i4 THEN 'low' ELSE 'other' END AS c, count(*) FROM rf GROUP BY 1 ORDER BY 1;

DROP DOMAIN d_i4;
DROP FUNCTION same(text, text), agg_rows(text, bool), agg_pushed(text), next_off(), mem(int), outer_rows(int), rs_plan(), verbose_plan(text);
DROP SEQUENCE r_seq;
DROP VIEW rh_v;
DROP TABLE rw, rf, rd, rh, ra;
