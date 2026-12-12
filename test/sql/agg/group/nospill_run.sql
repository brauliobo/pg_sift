-- The group table of a scan that cannot spill is held in memory: the planner leaves it to the normal plan when the estimate passes
-- hash memory, and the scan raises an error when the table it holds passes the same bytes (the estimate
-- of a plan made on old statistics, or of a prepared plan, is not the table): the statement then runs again as PostgreSQL plans it, unless it
-- is a cursor that fetches some rows. The factor is lowered so that a few thousand groups reach it.
SET max_parallel_workers_per_gather = 0;
SET client_min_messages = warning;

CREATE TABLE events (id int, k1 int, val int);
INSERT INTO events SELECT i, (i * 7919) % 20000, i % 1000 FROM generate_series(1, 40000) i;
CREATE INDEX events_col ON events USING sift_col (id, k1, val);
VACUUM (FREEZE, ANALYZE) events;

SET sift.enable_agg = off;
CREATE TEMP TABLE want AS SELECT k1, bit_or(val) AS b FROM events GROUP BY k1;
RESET sift.enable_agg;

-- a generic aggregate cannot spill; the generic plan is made at the default factor, the table is held under a factor of 0
SET plan_cache_mode = force_generic_plan;
PREPARE q AS SELECT k1, bit_or(val) AS b FROM events GROUP BY k1;
SELECT arm, used, slug FROM sift.explain_why('SELECT k1, bit_or(val) FROM events GROUP BY k1');
DO $$
DECLARE
	trial text;
	doc jsonb;
	node jsonb;
	io jsonb;
BEGIN
	FOREACH trial IN ARRAY ARRAY['cold', 'warm'] LOOP
		EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE got AS EXECUTE q' INTO doc;
		node := doc->0->'Plan';
		io := node->'Sift'->'I/O and Memory';
		IF (node->>'Custom Plan Provider' = 'Sift Aggregate' AND node->>'Strategy' = 'Hashed'
			AND (node->>'Actual Loops')::numeric = 1 AND (node->>'Actual Rows')::numeric = 20000
			AND (io->>'Peak Memory')::bigint BETWEEN 1 AND (io->>'Memory Budget')::bigint
			AND (io->>'Spill Count')::int = 0 AND (io->>'Spill Bytes')::bigint = 0
			AND (node->>'Temp Read Blocks')::bigint = 0 AND (node->>'Temp Written Blocks')::bigint = 0) IS NOT TRUE THEN
			RAISE EXCEPTION '% grouped scan must report its hash window and stay within budget', trial;
		END IF;
		IF EXISTS ((TABLE want EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE want)) THEN
			RAISE EXCEPTION '% grouped scan differs from native groups', trial;
		END IF;
		DROP TABLE got;
	END LOOP;
END $$;

-- the table the scan holds passes the bound: the statement is run again as PostgreSQL plans it, with the rows the heap gives
SET work_mem = '64kB';
SET hash_mem_multiplier = 1;
CREATE TEMP TABLE got AS EXECUTE q;
SELECT count(*) AS groups, (SELECT count(*) FROM ((TABLE want EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE want)) d) AS differ FROM got;

-- a cursor that fetches some of its rows cannot run again: the error names the table
DO $$
DECLARE msg text; hint text;
BEGIN
	RESET work_mem;
	RESET hash_mem_multiplier;
	EXECUTE 'DECLARE c CURSOR FOR SELECT k1, bit_or(val) AS b FROM events GROUP BY k1';
	SET work_mem = '64kB';
	SET hash_mem_multiplier = 1;
	EXECUTE 'FETCH 10 FROM c';
	RAISE NOTICE 'no error';
EXCEPTION WHEN program_limit_exceeded THEN
	GET STACKED DIAGNOSTICS msg = MESSAGE_TEXT, hint = PG_EXCEPTION_HINT;
	RAISE WARNING 'SQLSTATE % names the table: % hint: %', SQLSTATE, msg ~ 'group table of the aggregate holds [0-9]+ kB and cannot spill', hint;
END $$;
RESET work_mem;
RESET hash_mem_multiplier;
DEALLOCATE q;
RESET plan_cache_mode;

DROP TABLE events;
