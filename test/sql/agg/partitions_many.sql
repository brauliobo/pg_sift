-- A partitioned table of more than 1024 partitions is one source of Custom Scan (SiftAgg) (docs/AGG.md, "Partitioned tables"): a bound a stable function
-- gives leaves a few of them, the scan opens only those, and a scan of all of them reads one after the other without keeping their pages pinned.
-- Every statement is run with the pushdown and with sift.enable_agg = off: the rows must be the same.
CREATE EXTENSION pg_sift;
SET enable_indexscan = off; SET enable_indexonlyscan = off; SET enable_bitmapscan = off;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 10000; SET random_page_cost = 10000;

CREATE TABLE pm (id int, g int, d date NOT NULL, v int) PARTITION BY RANGE (d);
DO $$
BEGIN
	FOR i IN 0..1199 LOOP
		EXECUTE format('CREATE TABLE pm_%s PARTITION OF pm FOR VALUES FROM (%L) TO (%L) WITH (autovacuum_enabled = false)', i, DATE '2020-01-01' + i, DATE '2020-01-01' + i + 1);
	END LOOP;
END $$;
CREATE TABLE pm_rest PARTITION OF pm DEFAULT WITH (autovacuum_enabled = false);
INSERT INTO pm SELECT i, i % 7, DATE '2019-12-25' + i % 1300, i % 100 FROM generate_series(1, 9000) i;
SET client_min_messages = warning;
CREATE INDEX pm_col ON pm USING sift_col (id, g, d, v);
RESET client_min_messages;
VACUUM (FREEZE, ANALYZE) pm;

CREATE FUNCTION many_scan(stmt text) RETURNS TABLE (scan text, partitions_kept int, partitions_removed int, result_rows bigint, vs_normal_plan bigint) LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	scan := 'normal'; partitions_kept := 0; partitions_removed := 0;
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || stmt LOOP
		IF l ~ 'Custom Scan \(Sift (Aggregate|Ordered Scan|Streaming Aggregate|Two-Level Aggregate|Top-N|Window|Distinct On|Join Filter|Hash Join|As-Of Join|Join Key Aggregate|Scope Scan|Scope Summary)\)' THEN scan := 'SiftAgg'; END IF;
		IF l LIKE '%Partitions Considered:%' THEN partitions_kept := substring(l from 'Partitions Considered: (\d+)$')::int; END IF;
		IF l ~ 'Partitions Removed: (\d+)$' THEN partitions_removed := substring(l from 'Partitions Removed: (\d+)$')::int; END IF;
	END LOOP;
	EXECUTE format('CREATE TEMP TABLE r_on ON COMMIT DROP AS %s', stmt);
	SET LOCAL sift.enable_agg = off;
	EXECUTE format('CREATE TEMP TABLE r_off ON COMMIT DROP AS %s', stmt);
	RESET sift.enable_agg;
	result_rows := (SELECT count(*) FROM r_on);
	vs_normal_plan := (SELECT count(*) FROM ((TABLE r_on EXCEPT TABLE r_off) UNION ALL (TABLE r_off EXCEPT TABLE r_on)) d);
	DROP TABLE r_on, r_off;
	RETURN NEXT;
END $$;

-- all of the partitions, then the stable bounds: one day, a month, none, the default partition alone
SELECT * FROM many_scan('SELECT g, count(*) AS n, sum(v) AS s FROM pm GROUP BY g');
SELECT * FROM many_scan('SELECT g, count(*) AS n, sum(v) AS s FROM pm WHERE d = DATE ''2021-03-03'' + (current_date - current_date) GROUP BY g');
SELECT * FROM many_scan('SELECT g, count(*) AS n, sum(v) AS s FROM pm WHERE d >= DATE ''2021-03-01'' + (current_date - current_date) AND d < DATE ''2021-04-01'' + (current_date - current_date) GROUP BY g');
SELECT * FROM many_scan('SELECT g, count(*) AS n, sum(v) AS s FROM pm WHERE d >= DATE ''2090-01-01'' + (current_date - current_date) GROUP BY g');
SELECT * FROM many_scan('SELECT g, count(*) AS n, sum(v) AS s FROM pm WHERE d < DATE ''2020-01-01'' + (current_date - current_date) GROUP BY g');
-- at the default page costs, partitions of a few rows each: opening 1,200 of them costs the scan more than the normal plan's Append
RESET seq_page_cost; RESET random_page_cost;
SELECT * FROM many_scan('SELECT g, count(*) AS n, sum(v) AS s FROM pm GROUP BY g');
-- ... and the refusal is made before any partition's index is read: the opening alone is dearer than the normal plan
SET cpu_operator_cost = 0.02;
SELECT used, slug, reason ~ '\(opening [0-9]+ partitions costs the scan [0-9.]+, the normal plan [0-9.]+\)$' AS opening_decides
FROM sift.explain_why('SELECT g, count(*) AS n, sum(v) AS s FROM pm GROUP BY g');
RESET cpu_operator_cost;
SET seq_page_cost = 10000; SET random_page_cost = 10000;
-- a generic plan
SET plan_cache_mode = force_generic_plan;
PREPARE pm_d (date[]) AS SELECT g, count(*) AS n, sum(v) AS s FROM pm WHERE d = ANY ($1) GROUP BY g;
SELECT * FROM many_scan('EXECUTE pm_d(ARRAY[DATE ''2020-02-02'', DATE ''2022-06-06'', DATE ''2030-01-01''])');
RESET plan_cache_mode;
-- the join keys name the partitions
CREATE TABLE pm_days (d date);
INSERT INTO pm_days VALUES ('2020-05-05'), ('2023-01-01');
SELECT * FROM many_scan('SELECT p.g, count(*) AS n, sum(p.v) AS s FROM pm p JOIN pm_days x ON x.d = p.d GROUP BY p.g');
-- the workers take the superblocks of the partitions the leader kept
SET parallel_setup_cost = 0; SET parallel_tuple_cost = 0; SET min_parallel_table_scan_size = 0; SET min_parallel_index_scan_size = 0;
SET max_parallel_workers_per_gather = 2;
SELECT * FROM many_scan('SELECT g, count(*) AS n, sum(v) AS s FROM pm GROUP BY g');
SELECT * FROM many_scan('SELECT g, count(*) AS n, sum(v) AS s FROM pm WHERE d >= DATE ''2021-03-01'' + (current_date - current_date) AND d < DATE ''2021-04-01'' + (current_date - current_date) GROUP BY g');
SELECT * FROM many_scan('SELECT p.g, count(*) AS n, sum(p.v) AS s FROM pm p JOIN pm_days x ON x.d = p.d GROUP BY p.g');

-- 100 partitions are one source of the scan, with or without a bound that prunes at run time; the rows are the same
CREATE TABLE pc (id int, g int, d date NOT NULL, v int) PARTITION BY RANGE (d);
DO $$
BEGIN
	FOR i IN 0..99 LOOP
		EXECUTE format('CREATE TABLE pc_%s PARTITION OF pc FOR VALUES FROM (%L) TO (%L) WITH (autovacuum_enabled = false)', i, DATE '2020-01-01' + i, DATE '2020-01-01' + i + 1);
	END LOOP;
END $$;
INSERT INTO pc SELECT i, i % 7, DATE '2020-01-01' + i % 100, i % 100 FROM generate_series(1, 3000) i;
SET client_min_messages = warning;
CREATE INDEX pc_col ON pc USING sift_col (id, g, d, v);
RESET client_min_messages;
VACUUM (FREEZE, ANALYZE) pc;
SELECT * FROM many_scan('SELECT g, count(*) AS n, sum(v) AS s FROM pc GROUP BY g');
SELECT * FROM many_scan('SELECT g, count(*) AS n, sum(v) AS s FROM pc WHERE d >= DATE ''2020-02-01'' + (current_date - current_date) AND d < DATE ''2020-02-04'' + (current_date - current_date) GROUP BY g');
-- the partitions read one after the other into one set of groups keep no state of their own: the 1,201 of pm are read at a small hash memory too
SELECT used, slug FROM sift.explain_why('SELECT g, count(*) AS n, sum(v) AS s FROM pc GROUP BY g') WHERE arm = 'single';
SET work_mem = '1MB';
SELECT used, slug FROM sift.explain_why('SELECT g, count(*) AS n, sum(v) AS s FROM pm GROUP BY g') WHERE arm = 'single';
RESET work_mem;

-- locks: PostgreSQL's planning takes two relation locks for each partition it keeps (its heap and its index), and a plan of the scan takes no
-- more than the normal plan (max_locks_per_transaction needs about 2 x the partitions of the plan; the scan opens the index of the partitions
-- it reads only)
CREATE FUNCTION plan_locks(stmt text, push bool) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	PERFORM set_config('sift.enable_agg', push::text, true);
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || stmt LOOP NULL; END LOOP;
	RETURN (SELECT count(*) FROM pg_locks WHERE pid = pg_backend_pid() AND locktype = 'relation');
END $$;
SELECT plan_locks('SELECT g, count(*) FROM pm GROUP BY g', false) AS n_normal \gset
SELECT plan_locks('SELECT g, count(*) FROM pm GROUP BY g', true) AS n_scan \gset
SELECT :n_normal >= 2 * 1201 AS two_per_partition, :n_scan BETWEEN :n_normal * 0.99 AND :n_normal * 1.01 AS scan_like_normal_plan;
DROP FUNCTION plan_locks(text, bool);

-- a cached generic plan locks again when it runs: the heap of every partition it lists (as the normal plan's), and the index of the partitions it
-- reads only (3 of 1,201 here), not two for each partition
CREATE FUNCTION exec_locks(stmt text) RETURNS bigint LANGUAGE plpgsql AS $$
BEGIN
	EXECUTE 'CREATE TEMP TABLE lk ON COMMIT DROP AS ' || stmt;
	RETURN (SELECT count(*) FROM pg_locks WHERE pid = pg_backend_pid() AND locktype = 'relation');
END $$;
SET plan_cache_mode = force_generic_plan;
PREPARE pm_n (date[]) AS SELECT g, count(*) AS n FROM pm WHERE d = ANY ($1) GROUP BY g;
PREPARE pm_s (date[]) AS SELECT g, count(*) AS n FROM pm WHERE d = ANY ($1) GROUP BY g;
SET sift.enable_agg = off;
EXECUTE pm_n(ARRAY[DATE '2020-02-02', DATE '2020-02-03', DATE '2020-02-04']) \g /dev/null
SET sift.enable_agg = on;
EXECUTE pm_s(ARRAY[DATE '2020-02-02', DATE '2020-02-03', DATE '2020-02-04']) \g /dev/null
SELECT exec_locks('EXECUTE pm_n(ARRAY[DATE ''2020-02-02'', DATE ''2020-02-03'', DATE ''2020-02-04''])') AS n_normal \gset
SELECT exec_locks('EXECUTE pm_s(ARRAY[DATE ''2020-02-02'', DATE ''2020-02-03'', DATE ''2020-02-04''])') AS n_scan \gset
SELECT :n_scan BETWEEN :n_normal * 0.99 AND :n_normal * 1.01 AS scan_like_normal_plan, :n_scan < 1.5 * 1201 AS one_per_partition;
RESET plan_cache_mode;
DEALLOCATE pm_n; DEALLOCATE pm_s;
DROP FUNCTION exec_locks(text);

-- a scan opens the source of each partition once, however many it holds (the index of a partition counts a scan for every open): the superblocks of the
-- partitions are counted from their directories, and a source opens on the copy of its directory when the scan reaches the partition. A new backend: the
-- units an earlier scan of the backend answered are not read again
\c -
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 10000; SET random_page_cost = 10000;
BEGIN;
SELECT count(*) FROM (SELECT g, count(*) AS n FROM pm GROUP BY g) s;
SELECT count(*) AS partitions, sum(n) AS opens, max(n) AS most_opens
FROM (SELECT pg_stat_get_xact_numscans(i.indexrelid) AS n FROM pg_partition_tree('pm') t JOIN pg_index i ON i.indrelid = t.relid WHERE t.isleaf) x;
COMMIT;

-- planning a scan of 500 partitions of three indexes each compiles the statement against each partition in a context of its own: the planner holds a few MB more than
-- the normal plan (21 MB more before), and as little when the last partition misses the index of the template and the scan is refused
CREATE TABLE pi (id int, g int, d int NOT NULL, v int, t text) PARTITION BY RANGE (d);
DO $$
BEGIN
	FOR i IN 0..499 LOOP
		EXECUTE format('CREATE TABLE pi_%s PARTITION OF pi FOR VALUES FROM (%s) TO (%s) WITH (autovacuum_enabled = false)', i, i, i + 1);
	END LOOP;
END $$;
INSERT INTO pi SELECT i, i % 7, i % 500, i % 100, 't' || i % 13 FROM generate_series(1, 5000) i;
SET client_min_messages = warning;
CREATE INDEX pi_a ON pi USING sift_col (id, g, d);
CREATE INDEX pi_b ON pi USING sift_col (g, v);
DO $$
BEGIN
	FOR i IN 0..498 LOOP
		EXECUTE format('CREATE INDEX ON pi_%s USING sift_col (d, v, t)', i);
	END LOOP;
END $$;
RESET client_min_messages;
VACUUM (FREEZE, ANALYZE) pi;
CREATE FUNCTION plan_kb(stmt text, push bool, OUT scan text, OUT kb bigint) LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	PERFORM set_config('sift.enable_agg', push::text, true);
	scan := 'normal';
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF, MEMORY) ' || stmt LOOP
		IF l ~ 'Custom Scan \(Sift (Aggregate|Ordered Scan|Streaming Aggregate|Two-Level Aggregate|Top-N|Window|Distinct On|Join Filter|Hash Join|As-Of Join|Join Key Aggregate|Scope Scan|Scope Summary)\)' THEN scan := 'SiftAgg'; END IF;
		IF l ~ 'Memory: used=\d+kB' THEN kb := substring(l from 'Memory: used=(\d+)kB')::bigint; END IF;
	END LOOP;
END $$;
SELECT s.scan, s.kb - n.kb < 8192 AS under_8mb_more
FROM (VALUES ('SELECT g, count(*), sum(v) FROM pi GROUP BY g'), ('SELECT t, count(*), sum(v) FROM pi GROUP BY t')) q(stmt), plan_kb(q.stmt, true) s, plan_kb(q.stmt, false) n;
DROP FUNCTION plan_kb(text, bool);
DROP TABLE pi;

DROP FUNCTION many_scan(text);
DROP TABLE pm, pm_days, pc;
DROP EXTENSION pg_sift;
