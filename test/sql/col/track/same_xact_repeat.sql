-- One transaction updates the same rows of two granules again and again, after its earlier updates have spilled to the column delta chain of the index. Each update looks up the
-- published row in that chain: it reads only the records of the row's granule, the pages and records it reads per lookup stay the same from pass to pass (they do not grow with the
-- changes the transaction made before), and the answers match a table without sift.
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE rep (id int PRIMARY KEY, tenant_id int NOT NULL, counter_a int) WITH (autovacuum_enabled = false, fillfactor = 100);
CREATE TABLE rep_plain (LIKE rep INCLUDING ALL);
INSERT INTO rep SELECT i, i % 10, i FROM generate_series(1, 16384) i;
INSERT INTO rep_plain SELECT * FROM rep;
CREATE INDEX rep_c ON rep USING sift_col (id, tenant_id, counter_a) WITH (track_changes = 'id');
VACUUM (FREEZE, ANALYZE) rep, rep_plain;

CREATE TEMP TABLE passes (pass int, lookups int8, pages int8, records int8, skipped int8, granule int8);
CREATE FUNCTION lookup_work() RETURNS int8[] LANGUAGE sql AS $$
	SELECT ARRAY[max(backend_visits) FILTER (WHERE resource_id = 'col_delta_point.visits'), max(backend_visits) FILTER (WHERE resource_id = 'visit_page.visits'),
	             max(backend_visits) FILTER (WHERE resource_id = 'visit_page.records'), max(backend_visits) FILTER (WHERE resource_id = 'visit_page.batches_skipped'),
	             max(backend_visits) FILTER (WHERE resource_id = 'visit_page.granule_records')]
	FROM sift._test_phases() WHERE phase_id = 'table.delta.lookup' $$;
CREATE FUNCTION pass(n int, q text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE a int8[] := lookup_work(); b int8[];
BEGIN
	EXECUTE format(q, 'rep');
	EXECUTE format(q, 'rep_plain');
	b := lookup_work();
	INSERT INTO passes VALUES (n, b[1] - a[1], b[2] - a[2], b[3] - a[3], b[4] - a[4], b[5] - a[5]);
END $$;

DO $$ BEGIN
	PERFORM pass(0, 'UPDATE %I SET counter_a = counter_a + 1 WHERE id > 8192');
	PERFORM pass(1, 'UPDATE %I SET counter_a = counter_a + 1 WHERE id %% 8192 BETWEEN 1 AND 1024');
	PERFORM pass(2, 'UPDATE %I SET counter_a = counter_a + 2 WHERE id %% 8192 BETWEEN 1 AND 1024');
	PERFORM pass(3, 'UPDATE %I SET counter_a = counter_a + 3 WHERE id %% 8192 BETWEEN 1 AND 1024');
	PERFORM pass(4, 'UPDATE %I SET counter_a = counter_a + 4 WHERE id %% 8192 BETWEEN 1 AND 1024');
END $$;

-- every pass after the initial spill (pass 0 uses the cached remap map while the chain is unindexed, 04da8a5bda) looked rows up in the chain. A lookup by address reads the
-- records of its own granule, and of a batch of another granule only the header it passes the batch over by. From the third pass on every row's earlier update is in the chain,
-- and the next pass reads no more pages or records per lookup than the third.
SELECT bool_and(lookups > 0) FILTER (WHERE pass > 0) AS looked_up,
	bool_and(records <= granule + skipped) AS reads_own_granule,
	max(pages::numeric / lookups) FILTER (WHERE pass > 3) <= 1.1 * max(pages::numeric / lookups) FILTER (WHERE pass = 3) AS pages_per_lookup_flat,
	max(records::numeric / lookups) FILTER (WHERE pass > 3) <= 1.1 * max(records::numeric / lookups) FILTER (WHERE pass = 3) AS records_per_lookup_flat
FROM passes;

-- the answers: the index read without and with sift, against the table without sift
SET sift.enable_agg = on;
CREATE FUNCTION sift_plan(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text; found bool := false;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		found := found OR l ~ 'Custom Scan \(Sift';
	END LOOP;
	RETURN found;
END $$;
SELECT sift_plan('SELECT tenant_id, count(*), sum(counter_a) FROM rep GROUP BY 1') AS read_by_sift;
CREATE TEMP TABLE with_sift AS SELECT tenant_id, count(*) AS n, sum(counter_a) AS s FROM rep GROUP BY 1;
SET sift.enable_agg = off;
SELECT count(*) AS differences FROM (
	(TABLE with_sift EXCEPT ALL SELECT tenant_id, count(*), sum(counter_a) FROM rep_plain GROUP BY 1)
	UNION ALL (SELECT tenant_id, count(*), sum(counter_a) FROM rep GROUP BY 1 EXCEPT ALL SELECT tenant_id, count(*), sum(counter_a) FROM rep_plain GROUP BY 1)) d;
RESET sift.enable_agg;
SELECT count(*) AS problems FROM sift.check('rep_c', true);

DROP FUNCTION pass(int, text);
DROP FUNCTION lookup_work();
DROP FUNCTION sift_plan(text);
DROP TABLE rep, rep_plain;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
