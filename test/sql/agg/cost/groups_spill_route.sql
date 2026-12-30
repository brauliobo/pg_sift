-- The groups, folds and granules the planner prices. Extended statistics of distinct values cap the groups of keys that depend on each other; the zones of a sparse
-- integer leaf count the values it holds, not every integer of its span; the two-level aggregate pays for the HAVING it tests on each group; a scope routes the facts of
-- a time-sorted index whose members spread over every granule when the rows of its keys reach few of them, and keeps every granule when they reach all; = ANY ($1) stays
-- finite over statistics its zones exceed; a disabled plan of PostgreSQL does not cut a star. A sift_table scan and a join of several indexed tables keep their answers.
-- Every answer equals the plan without the extension's nodes.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.async_maintenance = off;
CREATE EXTENSION pg_sift_test;

CREATE FUNCTION node_cost(q text, node text) RETURNS float8 LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN ' || q LOOP
		IF l ~ node THEN RETURN substring(l from 'cost=[0-9.]+\.\.([0-9.]+)')::float8; END IF;
	END LOOP;
	RETURN NULL;
END $$;
CREATE FUNCTION node_rows(q text, node text) RETURNS float8 LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN ' || q LOOP
		IF l ~ node THEN RETURN substring(l from ' rows=([0-9]+)')::float8; END IF;
	END LOOP;
	RETURN NULL;
END $$;
CREATE FUNCTION parity(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE n bigint;
BEGIN
	EXECUTE format('CREATE TEMP TABLE got AS %s', q);
	SET LOCAL sift.enable_agg = off;
	EXECUTE format('CREATE TEMP TABLE want AS %s', q);
	SET LOCAL sift.enable_agg = on;
	EXECUTE '(SELECT count(*) FROM ((TABLE got EXCEPT ALL TABLE want) UNION ALL (TABLE want EXCEPT ALL TABLE got)) d)' INTO n;
	DROP TABLE got, want;
	RETURN n;
END $$;
-- the share of the granules the aggregate scan priced for the route of its scope (EXPLAIN (SIFT), PostgreSQL 18 and later; 0 before), 1 when it rejected the route
CREATE FUNCTION route_kept(q text) RETURNS float8 LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (SIFT, COSTS OFF) ' || q LOOP
		IF l ~ 'scope_route rejected: (no_card_stats|est_share >= 1|est_share > 0\.60)\)*$' THEN RETURN 1; END IF;
		IF l ~ 'kept_share=' THEN RETURN substring(l from 'kept_share=([0-9.]+)')::float8; END IF;
	END LOOP;
	RETURN NULL;
EXCEPTION WHEN syntax_error THEN
	RETURN 0;
END $$;

-- b follows a: 100 pairs of the two keys, not the 10,000 their counts multiply to
CREATE TABLE gs (id int NOT NULL, a int NOT NULL, b int NOT NULL, v int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO gs SELECT g, g % 100, (g % 100) * 7 % 100, g % 13 FROM generate_series(1, 30000) g;
CREATE INDEX gs_s ON gs USING sift_col (id, a, b, v);
CREATE STATISTICS gs_ab (ndistinct) ON a, b FROM gs;
VACUUM ANALYZE gs;
\set pairs 'SELECT a, b, count(*), sum(v) FROM gs GROUP BY a, b'
EXPLAIN (COSTS OFF) :pairs;
SELECT node_rows(:'pairs', 'Sift Aggregate') BETWEEN 80 AND 130 AS groups_of_statistics, parity(:'pairs') AS diffs;

-- a leaf of multiples of 1000 in the order of the rows, 8 rows each: a value is 8 rows of the one granule whose zone spans it, not a 1000th of a row
CREATE TABLE sp AS SELECT g AS id, (g / 8)::int8 * 1000 AS v FROM generate_series(0, 47999) AS g;
CREATE TABLE sp_cols AS SELECT array_agg(v ORDER BY id) AS v, array_agg(NULL::int8 ORDER BY id) AS nul, array_agg(NULL::bool ORDER BY id) AS nb FROM sp;
SELECT p.pred, (SELECT count(*) FROM sp WHERE v = ANY (string_to_array(split_part(p.pred, ' ', 3), ',')::int8[])) AS actual, round(e.est_rows) AS est
FROM sp_cols c, (VALUES ('c0 = 5000000'), ('c0 in 3000000,5000000')) AS p(pred), LATERAL sift._test_card_est(c.v, c.nul, c.nul, c.nb, c.nb, p.pred) AS e
ORDER BY p.pred;
-- = ANY ($1) over statistics whose distinct values or range the zones exceed (sampled, stale, or a rounding of the share of the range): a zone that spans every value holds one
CREATE TABLE pl_cols AS SELECT array_agg((g % 3)::int8 ORDER BY g) AS c0, array_agg((g % 10)::int8 ORDER BY g) AS c1, array_agg(NULL::bool ORDER BY g) AS nb
FROM generate_series(0, 4095) g;
SELECT p.pred, e.est_rows < 'Infinity' AND e.g_eff < 'Infinity' AS finite, e.g_eff
FROM pl_cols c, (VALUES ('c0 in $'), ('stats c0 1.6 0 2; c0 in $'), ('stats c1 2 0 1; c1 in $')) AS p(pred), LATERAL sift._test_card_est(c.c0, c.c1, c.c1, c.nb, c.nb, p.pred) AS e
ORDER BY p.pred;

-- a two-level aggregate tests its HAVING on each group it folds: a test PostgreSQL prices at 10,000 operators costs the node as it costs the normal plan, which then wins
CREATE TABLE tw (id int PRIMARY KEY, g int, doc jsonb) WITH (autovacuum_enabled = false);
INSERT INTO tw SELECT i, i % 5, jsonb_build_object('parts', jsonb_build_array(jsonb_build_object('k', 'k' || i % 3, 'n', i % 11), jsonb_build_object('k', 'k' || i % 4, 'n', i % 7)))
FROM generate_series(1, 3000) i;
CREATE INDEX tw_col ON tw USING sift_col (id, g, doc) WITH (paths = 'doc.parts[]{k text, n float8}');
VACUUM (FREEZE, ANALYZE) tw;
CREATE FUNCTION slow_ok(float8) RETURNS bool LANGUAGE plpgsql IMMUTABLE PARALLEL SAFE COST 10000 AS $$ BEGIN RETURN $1 IS NOT NULL; END $$;
\set two 'WITH b AS NOT MATERIALIZED (SELECT t.id rid, p.k, p.n FROM tw t, jsonb_to_recordset(t.doc -> ''parts'') p(k text, n float8)) SELECT rid, avg(a) a, count(*) FROM (SELECT rid, k, avg(n) a FROM b GROUP BY rid, k UNION ALL SELECT rid, NULL::text, avg(n) FROM b GROUP BY rid) x GROUP BY rid'
\set two_having :two ' HAVING slow_ok(avg(a))'
EXPLAIN (COSTS OFF) :two;
SELECT (SELECT scan_cost FROM sift.explain_why(:'two_having') WHERE arm = 'two_level') - (SELECT scan_cost FROM sift.explain_why(:'two') WHERE arm = 'two_level') >
       100 * 10000 * current_setting('cpu_operator_cost')::float8 AS having_priced, parity(:'two_having') AS diffs;

-- 120,000 facts in the order of their time (15 granules) whose 2,000 members spread over every granule; key 77 has one member with 3 facts: its route keeps few granules;
-- key 0 has every member: its route is rejected
CREATE TABLE rt_pairs (member_id int NOT NULL, key_id int NOT NULL, PRIMARY KEY (key_id, member_id)) WITH (autovacuum_enabled = false);
INSERT INTO rt_pairs SELECT m, 1 + m % 10 FROM generate_series(1, 2000) m;
INSERT INTO rt_pairs SELECT m, 0 FROM generate_series(1, 2000) m;
INSERT INTO rt_pairs VALUES (9001, 77);
CREATE TABLE rt_facts (id int NOT NULL, member_id int NOT NULL, at timestamp NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = false);
-- 15 granules: the 3 rows of key 77 reach few of them, the rows of a key of 200 members reach all
INSERT INTO rt_facts SELECT g, 1 + (g * 7919) % 2000, timestamp '2025-01-01' + g * interval '1 minute', g % 100 FROM generate_series(1, 120000) g;
INSERT INTO rt_facts SELECT 120000 + g, 9001, timestamp '2025-01-01' + g * 30000 * interval '1 minute', g FROM generate_series(1, 3) g;
CREATE INDEX rt_facts_s ON rt_facts USING sift_col (id, member_id, at, amount) WITH (key_order = 'at', scope = 'key_id: member_id -> rt_pairs(member_id, key_id)');
VACUUM ANALYZE rt_facts, rt_pairs;
\set routed 'SELECT f.amount % 7 r, count(*), sum(f.amount) FROM rt_facts f JOIN rt_pairs p ON p.member_id = f.member_id WHERE p.key_id = 77 AND f.amount > 0 GROUP BY 1'
SELECT route_kept(:'routed') < 0.6 AS route_kept_few, parity(:'routed') AS diffs;
\set unrouted 'SELECT f.amount % 7 r, count(*), sum(f.amount) FROM rt_facts f JOIN rt_pairs p ON p.member_id = f.member_id WHERE p.key_id = 0 AND f.amount = 5 GROUP BY 1'
SELECT route_kept(:'unrouted') = 1 OR current_setting('server_version_num')::int < 180000 AS route_kept_all, parity(:'unrouted') AS diffs;

-- a sift_table read in place of its columns, and a join of three indexed tables whose largest is the fact
CREATE TABLE st (id int NOT NULL, a int NOT NULL, v int NOT NULL) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO st SELECT g, g % 50, g % 1000 FROM generate_series(1, 30000) g;
VACUUM ANALYZE st;
SELECT parity('SELECT a, count(*), sum(v) FROM st WHERE v > 500 GROUP BY a') AS table_diffs;
CREATE TABLE sd (id int PRIMARY KEY, grp int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO sd SELECT g, g % 7 FROM generate_series(0, 99) g;
CREATE INDEX sd_s ON sd USING sift_col (id, grp);
VACUUM ANALYZE sd;
\set star 'SELECT d.grp, s.a, count(*), sum(g.v) FROM gs g JOIN sd d ON d.id = g.a JOIN st s ON s.id = g.id GROUP BY 1, 2'
SELECT parity(:'star') AS star_diffs;

-- 100 facts and a lookup of 200,000 rows: the plan of PostgreSQL that probes the lookup by its key costs less than the lookup reads, so the star of the facts is cut unless that plan
-- is disabled (PostgreSQL 18 and later keep its cost and count it in disabled_nodes), where the star prices as it does with every join of PostgreSQL disabled
CREATE TABLE sf (id int NOT NULL, bid int NOT NULL, v int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO sf SELECT g, g * 97 % 200000, g % 13 FROM generate_series(1, 100) g;
CREATE INDEX sf_s ON sf USING sift_col (id, bid, v);
CREATE TABLE sb (id int PRIMARY KEY, grp int NOT NULL, pad text) WITH (autovacuum_enabled = false);
-- 200,000 rows: fewer cost less to read than the probes of PostgreSQL, so no star competes and a disabled plan has nothing to cut
INSERT INTO sb SELECT g, g % 7, repeat('x', 200) FROM generate_series(0, 199999) g;
VACUUM ANALYZE sf, sb;
\set lookup 'SELECT b.grp, count(*), sum(f.v) FROM sf f JOIN sb b ON b.id = f.bid GROUP BY 1'
SELECT node_cost(:'lookup', 'Sift Aggregate') IS NULL AS pg_probes_lookup;
SET enable_nestloop = off; SET enable_hashjoin = off; SET enable_mergejoin = off;
SELECT node_cost(:'lookup', 'Sift Aggregate') AS star_cost \gset
RESET enable_nestloop; RESET enable_hashjoin; RESET enable_mergejoin;
SET enable_hashagg = off; SET enable_sort = off;
EXPLAIN (COSTS OFF) :lookup;
SELECT node_cost(:'lookup', 'Sift Aggregate') = :star_cost AS star_kept, parity(:'lookup') AS diffs;
RESET enable_hashagg; RESET enable_sort;

DROP TABLE gs, sp, sp_cols, pl_cols, tw, rt_facts, rt_pairs, st, sd, sf, sb;
DROP FUNCTION node_cost(text, text), node_rows(text, text), parity(text), route_kept(text), slow_ok(float8);
DROP EXTENSION pg_sift_test;
