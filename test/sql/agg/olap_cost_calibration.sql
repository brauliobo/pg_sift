-- The prices of OLAP statements against what they read. A warm scope summary costs its page reads, as a btree probe does, and its groups follow the keys and months the
-- statement keeps. A partitioned scope priced in a generic plan pays for the share of partitions its parameters keep, and a run whose parameters keep none opens none and answers
-- like the join. Comparisons the statistics of the index describe narrow the granules a scan reads: an integer leaf against a numeric or a cast, a parameter bound on a leaf whose
-- zones follow one another, and the presence of a key of a document. Every answer equals the plan without the extension's nodes.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET TimeZone = 'UTC';
SET sift.async_maintenance = off;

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

-- P0-D1: 40 members in 4 keys, 3 months of facts; member 41 is the only member of key 5 and has 5 facts
CREATE TABLE oc_pairs (member_id int NOT NULL, key_id int NOT NULL, PRIMARY KEY (key_id, member_id)) WITH (autovacuum_enabled = false);
INSERT INTO oc_pairs SELECT m, 1 + m % 4 FROM generate_series(1, 40) m;
INSERT INTO oc_pairs VALUES (41, 5);
CREATE TABLE oc_facts (id int NOT NULL, member_id int NOT NULL, at date NOT NULL, amount numeric(10,2) NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO oc_facts SELECT g, 1 + g % 40, DATE '2025-01-01' + g % 90, g % 100 FROM generate_series(1, 20000) g;
INSERT INTO oc_facts SELECT 20000 + g, 41, DATE '2025-01-01' + g, g FROM generate_series(1, 5) g;
CREATE INDEX ON oc_facts (member_id);
CREATE INDEX ON oc_facts USING sift_col (id, member_id, at, amount) WITH (scope = 'key_id: member_id -> oc_pairs(member_id, key_id)');
VACUUM ANALYZE oc_facts, oc_pairs;

\set all 'SELECT p.key_id, date_trunc(''month'', f.at::timestamp) m, count(*), sum(f.amount) FROM oc_facts f JOIN oc_pairs p ON p.member_id = f.member_id GROUP BY 1, 2'
\set tiny 'SELECT count(*), sum(f.amount) FROM oc_facts f JOIN oc_pairs p ON p.member_id = f.member_id WHERE p.key_id = 5'
EXPLAIN (COSTS OFF) :all;
-- a warm summary is priced as the work of its pages in the buffers, not as nothing, and its groups are the keys times the months the dates span
SELECT node_cost(:'all', 'Sift Scope Summary') >= 1 AS summary_reads_pages, node_rows(:'all', 'Sift Scope Summary') BETWEEN 4 * 3 AND 4 * 4 AS keys_by_months, parity(:'all') AS diffs;
SELECT node_cost(:'tiny', 'Sift Scope Summary') >= 1 AS tiny_summary_reads_pages, parity(:'tiny') AS tiny_diffs;

-- P0-D2: the facts partitioned by month, a scope summary for each partition
CREATE TABLE oc_parts (id int NOT NULL, member_id int NOT NULL, at date NOT NULL, amount numeric(10,2) NOT NULL) PARTITION BY RANGE (at);
CREATE TABLE oc_parts_1 PARTITION OF oc_parts FOR VALUES FROM ('2025-01-01') TO ('2025-02-01') WITH (autovacuum_enabled = false);
CREATE TABLE oc_parts_2 PARTITION OF oc_parts FOR VALUES FROM ('2025-02-01') TO ('2025-03-01') WITH (autovacuum_enabled = false);
CREATE TABLE oc_parts_3 PARTITION OF oc_parts FOR VALUES FROM ('2025-03-01') TO ('2025-04-01') WITH (autovacuum_enabled = false);
INSERT INTO oc_parts SELECT id, member_id, at, amount FROM oc_facts WHERE member_id <= 40;
CREATE INDEX ON oc_parts_1 USING sift_col (id, member_id, at, amount) WITH (scope = 'key_id: member_id -> oc_pairs(member_id, key_id)');
CREATE INDEX ON oc_parts_2 USING sift_col (id, member_id, at, amount) WITH (scope = 'key_id: member_id -> oc_pairs(member_id, key_id)');
CREATE INDEX ON oc_parts_3 USING sift_col (id, member_id, at, amount) WITH (scope = 'key_id: member_id -> oc_pairs(member_id, key_id)');
VACUUM ANALYZE oc_parts;

PREPARE oc_window(date, date) AS SELECT p.key_id, count(*), sum(f.amount) FROM oc_parts f JOIN oc_pairs p ON p.member_id = f.member_id WHERE f.at >= $1 AND f.at < $2 GROUP BY 1 ORDER BY 1;
SET plan_cache_mode = force_generic_plan;
EXPLAIN (COSTS OFF) EXECUTE oc_window('2025-02-01', '2025-03-01');
-- the generic plan is priced for the one partition of the month its parameters keep, as the statement with the month written out, not for all three
SELECT node_cost('EXECUTE oc_window(''2025-02-01'', ''2025-03-01'')', 'Sift Scope Summary') <
       1.5 * node_cost('SELECT p.key_id, count(*), sum(f.amount) FROM oc_parts f JOIN oc_pairs p ON p.member_id = f.member_id WHERE f.at >= ''2025-02-01'' AND f.at < ''2025-03-01'' GROUP BY 1 ORDER BY 1', 'Sift Scope Summary') AS generic_priced_as_one_partition;
EXECUTE oc_window('2025-02-01', '2025-03-01');
-- no partition holds the window: the node opens none and answers no group
SET sift.simd = 'scalar';
EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) EXECUTE oc_window('2030-01-01', '2030-02-01');
RESET sift.simd;
EXECUTE oc_window('2030-01-01', '2030-02-01');
-- ungrouped, a window no partition holds is one row of a zero count
PREPARE oc_total(date, date) AS SELECT count(*), sum(f.amount) FROM oc_parts f JOIN oc_pairs p ON p.member_id = f.member_id WHERE f.at >= $1 AND f.at < $2;
EXECUTE oc_total('2030-01-01', '2030-02-01');
EXECUTE oc_total('2025-02-01', '2025-03-01');
DEALLOCATE oc_total;
RESET plan_cache_mode;
SELECT parity('SELECT count(*), sum(f.amount) FROM oc_parts f JOIN oc_pairs p ON p.member_id = f.member_id WHERE f.at >= ''2030-01-01'' AND f.at < ''2030-02-01''') AS empty_total_diffs;
SELECT parity('SELECT p.key_id, count(*), sum(f.amount) FROM oc_parts f JOIN oc_pairs p ON p.member_id = f.member_id WHERE f.at >= ''2025-02-01'' AND f.at < ''2025-03-01'' GROUP BY 1') AS window_diffs;
DEALLOCATE oc_window;

-- P0-D4: the index keeps its rows in the order of id, the heap in another (PostgreSQL's correlation of seq is about 0); seq follows id, score and label are spread,
-- doc holds the key "rare" on one row in 100
CREATE TABLE oc_wide (id int NOT NULL, grp int NOT NULL, seq int NOT NULL, score float8 NOT NULL, price numeric(10,2) NOT NULL, label text NOT NULL, doc jsonb NOT NULL)
	WITH (autovacuum_enabled = false);
INSERT INTO oc_wide SELECT g, g % 8, g / 2, (g * 7919 % 1000) / 10.0, g % 500, 'l' || (g * 31 % 26), CASE WHEN g % 100 = 0 THEN jsonb_build_object('rare', g, 'n', g % 3) ELSE jsonb_build_object('n', g % 3) END
-- 200000 rows are 25 granules of 8192: enough that a bound leaves a share of them and the decode of the granules outweighs the open of the scan in its price
FROM generate_series(1, 200000) g ORDER BY g * 7919 % 200000;
-- The full scan is the baseline for granule reads, so it must also decode its rows.
CREATE INDEX oc_wide_s ON oc_wide USING sift_col (id, grp, seq, score, price, label, doc)
	WITH (key_order = 'id', paths = 'doc.rare int8, doc.n int8', preagg = 'off');
VACUUM ANALYZE oc_wide;

\set full 'SELECT grp, count(*) FROM oc_wide GROUP BY grp'
\set num_bound 'SELECT grp, count(*) FROM oc_wide WHERE seq > 90000.5 GROUP BY grp'
\set cast_bound 'SELECT grp, count(*) FROM oc_wide WHERE seq::float8 < 5000.5 GROUP BY grp'
-- a numeric constant against an integer leaf, and a cast of the leaf, prune like an integer bound
SELECT node_cost(:'num_bound', 'Sift') < node_cost(:'full', 'Sift') / 2 AS numeric_bound_prunes, parity(:'num_bound') AS diffs;
SELECT node_cost(:'cast_bound', 'Sift') < node_cost(:'full', 'Sift') / 2 AS cast_bound_prunes, parity(:'cast_bound') AS diffs;
-- a parameter bound of a generic plan on seq: the zones of seq follow one another, so the scan reads about the share of rows PostgreSQL's estimate keeps, not every granule
PREPARE oc_param(int) AS SELECT grp, count(*) FROM oc_wide WHERE seq >= $1 GROUP BY grp ORDER BY grp;
SET plan_cache_mode = force_generic_plan;
SELECT node_cost('EXECUTE oc_param(99000)', 'Sift') < node_cost(:'full', 'Sift') AS param_bound_prunes;
EXECUTE oc_param(99000);
RESET plan_cache_mode;
SELECT parity('SELECT grp, count(*) FROM oc_wide WHERE seq >= 99000 GROUP BY grp') AS param_diffs;
DEALLOCATE oc_param;
-- float, numeric and text leaves keep their answers
SELECT parity('SELECT grp, count(*), sum(price) FROM oc_wide WHERE score >= 90.5 AND price < 100.25 AND label >= ''l2'' GROUP BY grp') AS spread_diffs;
-- the presence of a key: the rows a join reads of the table are those of the documents that hold it (2000), or lack it (198000)
CREATE TABLE oc_grp (grp int PRIMARY KEY);
INSERT INTO oc_grp SELECT generate_series(0, 7);
ANALYZE oc_grp;
SELECT q, node_rows(format('SELECT * FROM oc_wide w JOIN oc_grp g USING (grp) WHERE %s', test), 'Join|Nested Loop') BETWEEN rows * 0.8 AND rows * 1.2 AS join_rows_near,
       parity(format('SELECT grp, count(*) FROM oc_wide WHERE %s GROUP BY grp', test)) AS diffs
FROM (VALUES ('has', 'doc ? ''rare''', 2000), ('member', 'doc ->> ''rare'' IS NOT NULL', 2000), ('lacks', 'NOT (doc ? ''rare'')', 198000)) v(q, test, rows) ORDER BY q;

-- the leaf of a key counts as NULL the documents without it: granules where no document holds "half" (ids above 8192), and a key "none" no document holds, are rows that lack it,
-- not none; a timestamp against a timestamptz away from UTC is left to PostgreSQL, whose answer takes the time zone, not read as the same microseconds
CREATE TABLE oc_keyed (id int NOT NULL, grp int NOT NULL, ts timestamp NOT NULL, doc jsonb NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO oc_keyed SELECT g, g % 8, TIMESTAMP '2025-01-01' + g * INTERVAL '10 ms', CASE WHEN g <= 8192 THEN jsonb_build_object('half', g) ELSE '{}' END
FROM generate_series(1, 24576) g ORDER BY g * 7919 % 24576;
CREATE INDEX ON oc_keyed USING sift_col (id, grp, ts, doc) WITH (key_order = 'id', paths = 'doc.half int8, doc.none int8');
VACUUM ANALYZE oc_keyed;
BEGIN;
SET LOCAL TimeZone = 'Asia/Tokyo';
SELECT q, node_rows(format('SELECT * FROM oc_keyed k JOIN oc_grp g USING (grp) WHERE %s', test), 'Join|Nested Loop') BETWEEN rows * 0.8 AND rows * 1.2 AS join_rows_near,
       parity(format('SELECT grp, count(*) FROM oc_keyed WHERE %s GROUP BY grp', test)) AS diffs
FROM (VALUES ('lacks half', 'NOT (doc ? ''half'')', 16384), ('lacks none', 'NOT (doc ? ''none'')', 24576),
             ('ts vs tz', 'ts < ''2025-01-01 01:00:00+09''::timestamptz', 24576)) v(q, test, rows) ORDER BY q;
COMMIT;

DROP TABLE oc_keyed, oc_grp, oc_wide, oc_parts, oc_facts, oc_pairs;
DROP FUNCTION node_cost(text, text), node_rows(text, text), parity(text);
