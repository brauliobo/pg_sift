-- EXPLAIN (ANALYZE, SIFT), PostgreSQL 18 and later: what a read of a scope summary did (Scope Summary Work: the cubes of years, months and day blocks it took, the windows it sliced
-- from the rows and why, the reads of the L1 nodes, the pending deletes it placed in granules, the rows the overlay adds and takes out; Scope Caches: the hits and misses of each cache,
-- and the first reason one was not asked), why a Sift Aggregate checked rows against the heap (the heap blocks, the dead rows and the rows of each reason), and what the path of a
-- [cost] refusal was priced from (its cost and the normal plan's, the index, the granules and rows it reads, the shares of the join and of its scope route). Plain EXPLAIN (ANALYZE)
-- prints none of it. PostgreSQL 17 has no extension options for EXPLAIN: explain_sift_telemetry_1.out is the same test where each EXPLAIN (SIFT) says so.
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SELECT sift.version() IS NOT NULL AS loaded;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET TIME ZONE 'UTC';

-- 12 groups of members; 20,000 facts over 600 days, all of them older than the summary
CREATE TABLE membership (dim_a_id int, group_id int, PRIMARY KEY (dim_a_id, group_id));
INSERT INTO membership SELECT m, 1 + (m * 5 + j * 7) % 12 FROM generate_series(1, 300) m, generate_series(0, m % 6) j ON CONFLICT DO NOTHING;
CREATE INDEX membership_journal ON membership USING sift_col (dim_a_id, group_id) WITH (track_changes = 'ctid');
CREATE TABLE facts (id int PRIMARY KEY, dim_a_id int, at timestamptz, v int) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, 1 + (i * 7919) % 320, timestamptz '2025-01-01' + (i % 600) * interval '1 day', i % 10 FROM generate_series(1, 20000) i;
CREATE INDEX facts_col ON facts USING sift_col (id, dim_a_id, at, v)
	WITH (scope = 'group_id: dim_a_id -> membership(dim_a_id, group_id) max_multiplicity(8)');
REINDEX INDEX facts_col;
VACUUM (FREEZE, ANALYZE) facts;
VACUUM (ANALYZE) membership;

-- the lines of the plan that say what sift did, without the counts of PostgreSQL; the costs, and the hits of the chunk cache the earlier statements of the backend warmed, are N
CREATE FUNCTION sift_lines(q text, opts text DEFAULT 'SIFT, ') RETURNS SETOF text LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (' || opts || 'COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		IF l ~ '(Custom Scan \(Sift|Scope Source|Summary Coverage|Scope Summary Work|Scope Caches|rows checked against heap|Heap Checks|Sift Refusal)' THEN
			l := regexp_replace(regexp_replace(btrim(l), ' \(actual .*\)$', ''), 'hot_sub=[0-9]+/[0-9]+', 'hot_sub=N/N');
			RETURN NEXT regexp_replace(l, '(sift_cost|pg_cost)=[0-9]+\.[0-9]+', '\1=N', 'g');
		END IF;
	END LOOP;
EXCEPTION WHEN syntax_error THEN
	RETURN NEXT 'EXPLAIN (SIFT) needs PostgreSQL 18';
END $$;

-- the same in JSON (NULL before PostgreSQL 18)
CREATE FUNCTION sift_json(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE p jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, SIFT, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO p;
	RETURN p;
EXCEPTION WHEN syntax_error THEN
	RETURN NULL;
END $$;

CREATE FUNCTION window_q(lo text, hi text, aggs text DEFAULT 'sum(v)') RETURNS text LANGUAGE sql AS $$
	SELECT format('SELECT count(*), %s FROM facts f WHERE EXISTS (SELECT 1 FROM membership m WHERE m.dim_a_id = f.dim_a_id AND m.group_id = 3) AND f.at >= %L AND f.at < %L', aggs, lo, hi)
$$;

-- the summary as built: a year, two months and the days of the window's last month from the stored cubes; plain EXPLAIN (ANALYZE) says nothing of it
SELECT * FROM sift_lines(window_q('2025-01-01', '2026-03-15'), 'ANALYZE, ');
SELECT * FROM sift_lines(window_q('2025-01-01', '2026-03-15'), 'ANALYZE, SIFT, ');

-- facts inserted (write buffer rows the overlay adds) and deleted (rows of the summary's parts the overlay takes out): the slab and the dead rows are read once, then from the caches
INSERT INTO facts SELECT 20000 + i, 1 + (i * 37) % 320, timestamptz '2026-02-01', 1 FROM generate_series(1, 400) i;
DELETE FROM facts WHERE id % 11 = 0 AND id <= 20000;
SELECT * FROM sift_lines(window_q('2025-01-01', '2026-03-15'), 'ANALYZE, SIFT, ');
SELECT * FROM sift_lines(window_q('2025-01-01', '2026-03-15'), 'ANALYZE, SIFT, ');

-- a window that starts in the middle of a day of a month: a minimum cannot be the month's less the rest, so the window is sliced from the rows
SELECT * FROM sift_lines(window_q('2025-03-05 12:00', '2025-03-20', 'min(v)'), 'ANALYZE, SIFT, ');

-- a transaction that wrote (to another table: a write to the facts would leave the summary for the join): nothing it reads is kept for later statements, the dead rows are read
-- as rows of the parts the summary holds, and the first cache it does not ask says why
CREATE TABLE other (i int);
BEGIN;
INSERT INTO other VALUES (1);
SELECT * FROM sift_lines(window_q('2025-01-01', '2026-03-15'), 'ANALYZE, SIFT, ');
ROLLBACK;

-- a Sift Aggregate over the facts: the rows of the write buffer slab are checked against the heap, by block, and why
SET sift.agg_force = on;
SELECT * FROM sift_lines('SELECT v, count(*) FROM facts GROUP BY v', 'ANALYZE, SIFT, ');
SELECT * FROM sift_lines('SELECT v, count(*) FROM facts GROUP BY v', 'ANALYZE, ');
SELECT jsonb_path_query_first(p, '$.**."Heap Blocks Checked"') AS heap_blocks, jsonb_path_query_first(p, '$.**."Heap Rows Checked For l0_slab"') AS l0_slab_rows,
	jsonb_path_query_first(p, '$.**."Heap Rows Checked For unsettled_inserts"') AS unsettled_rows
FROM sift_json('SELECT v, count(*) FROM facts GROUP BY v') p;
-- the same scan in parallel: the workers' heap blocks, dead rows and reasons add up to the serial ones
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SELECT * FROM sift_lines('SELECT v, count(*) FROM facts GROUP BY v', 'ANALYZE, SIFT, ');
SET max_parallel_workers_per_gather = 0;
RESET sift.agg_force;

-- the aggregate the scope summary was chosen over: its cost and the normal plan's, the index, the granules and rows it reads, the share of the facts the lead key keeps and of the
-- granules it reads; a scope route of the join whose keys hold more of the granules than a route is worth keeps every granule, and says why
SELECT * FROM sift_lines(window_q('2025-01-01', '2026-03-15'));
SELECT * FROM sift_lines('SELECT m.group_id, count(*), sum(v) FROM facts f JOIN membership m ON m.dim_a_id = f.dim_a_id WHERE m.group_id IN (1, 2) GROUP BY m.group_id');
-- sift.explain_why keeps its reason; the costs are its columns
SELECT arm, used, slug, scan_cost > 0 AS scan_cost, normal_cost > 0 AS normal_cost FROM sift.explain_why(window_q('2025-01-01', '2026-03-15')) WHERE arm = 'single';

-- a read of a summary whose window bound is an InitPlan that reads another summary: each node counts its own read, the outer one's not cleared by the inner one
SELECT * FROM sift_lines(window_q('2025-01-01', '2026-03-15') || format('::timestamptz + (SELECT count(*) FROM (%s) s) * interval ''0''', window_q('2025-02-01', '2025-06-15', 'max(v)')),
	'ANALYZE, SIFT, ');

DROP FUNCTION sift_lines(text, text), sift_json(text), window_q(text, text, text);
DROP TABLE facts, membership, other;
