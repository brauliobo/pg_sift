-- The pairs of a scope are read from its btree as an index only scan reads them: on the pages the visibility map holds all-visible the index tuple is the pair and the heap is not asked
-- (pg_stat_all_tables.idx_tup_fetch of the scope relation does not grow), on the others the visible row of the HOT chain is. A build of more pairs than its share of maintenance_work_mem
-- probes the btree member by member (Format 2.0), a read of some keys asks it for them; the rows are the join's whatever the map says, under SERIALIZABLE too.
CREATE EXTENSION pg_sift_test;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET client_min_messages = warning;
\ir test/common/sql/col/scope/base.sql

-- 15,000 members of 4 keys each out of 40: 60,000 pairs, more than a build of 1 MB holds
CREATE TABLE pairs (m int NOT NULL, k int NOT NULL, pad text, PRIMARY KEY (m, k)) WITH (autovacuum_enabled = false, fillfactor = 70);
INSERT INTO pairs SELECT m, 1 + (m * 31 + j * 13) % 40, 'x' FROM generate_series(1, 15000) m, generate_series(0, 3) j;
CREATE TABLE facts (id int PRIMARY KEY, m int, v int) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, 1 + (i * 7919) % 15100, i % 10 FROM generate_series(1, 30000) i;
VACUUM (FREEZE, ANALYZE) facts;
ANALYZE pairs;

CREATE FUNCTION fetches() RETURNS bigint LANGUAGE sql AS $$ SELECT idx_tup_fetch FROM pg_stat_all_tables WHERE relid = 'pairs'::regclass $$;
-- the join of one key, of a set of keys and IN of a set: the rows of the scope read against sift.agg_scope off and the plain plan
CREATE FUNCTION reads(OUT n int, OUT same boolean) RETURNS SETOF record LANGUAGE plpgsql AS $$
DECLARE
	k record;
BEGIN
	FOR k IN SELECT * FROM (VALUES (1, '{1}', true), (2, '{7,23}', true), (3, '{2,9,40}', false)) v(n, keys, pairs) LOOP
		SELECT r.same INTO same
		FROM scope_read(CASE WHEN k.pairs
			THEN format('SELECT count(*), sum(v), min(id), max(id) FROM facts f JOIN pairs p ON p.m = f.m WHERE p.k = ANY (%L::int8[])', k.keys)
			ELSE format('SELECT count(*), sum(v), count(DISTINCT m) FROM facts f WHERE f.m IN (SELECT m FROM pairs WHERE k = ANY (%L::int8[]))', k.keys) END) r;
		n := k.n;
		RETURN NEXT;
	END LOOP;
END $$;
SET maintenance_work_mem = '1MB';

-- a build over pages the map does not hold all-visible asks the heap
SELECT pg_stat_force_next_flush();
SELECT fetches() AS f0 \gset
CREATE INDEX facts_col ON facts USING sift_col (id, m, v) WITH (scope = 'k: m -> pairs(m, k) max_multiplicity(8)');
SELECT pg_stat_force_next_flush();
SELECT fetches() > :f0 AS build_asked_heap;
SELECT * FROM reads();

-- all-visible: the build and the reads take the pairs from the btree
VACUUM pairs;
SELECT pg_stat_force_next_flush();
SELECT fetches() AS f0 \gset
REINDEX INDEX facts_col;
SELECT * FROM reads();
SELECT pg_stat_force_next_flush();
SELECT fetches() - :f0 AS heap_fetches_all_visible;

-- HOT chains (the column no index holds), a pair that moves, deleted and inserted pairs: the pages they touch are read from the heap, the rows stay the join's
UPDATE pairs SET pad = 'y' WHERE m % 3 = 0;
UPDATE pairs SET k = 41 WHERE m = 30 AND k = (SELECT min(k) FROM pairs WHERE m = 30);
DELETE FROM pairs WHERE m % 50 = 1;
INSERT INTO pairs SELECT m, 1 + (m * 31 + 3 * 13) % 40, 'z' FROM generate_series(15001, 15100) m;
SELECT * FROM reads();
SELECT pg_stat_force_next_flush();
SELECT fetches() AS f0 \gset
REINDEX INDEX facts_col;
SELECT pg_stat_force_next_flush();
SELECT fetches() > :f0 AS rebuild_asked_heap;
SELECT * FROM reads();
BEGIN ISOLATION LEVEL SERIALIZABLE;
SELECT * FROM reads();
COMMIT;
SELECT sift.col_verify('facts_col', true);

-- VACUUM again: the chains are pruned and the pages all-visible
VACUUM pairs;
SELECT pg_stat_force_next_flush();
SELECT fetches() AS f0 \gset
REINDEX INDEX facts_col;
SELECT * FROM reads();
SELECT pg_stat_force_next_flush();
SELECT fetches() - :f0 AS heap_fetches_all_visible;

RESET maintenance_work_mem;
DROP TABLE facts, pairs;
DROP FUNCTION reads(), fetches();
DROP FUNCTION scope_run(text, text), scope_group_run(text), scope_reason_ok(text), scope_read(text);
DROP EXTENSION pg_sift_test;
