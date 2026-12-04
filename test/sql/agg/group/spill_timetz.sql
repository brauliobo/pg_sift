-- Groups keyed by a timetz (a generic key: its interner gives the codes the table holds) and a long text, planned at the default work_mem and run at 64kB, serial and parallel. The text keys of a
-- batch are too wide to fold at once: its rows go in slices with a spill between two, which keeps the values the codes of the slices still to come stand for (src/agg/group/spill.c values_reset).
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET jit = off;

CREATE TABLE stz (id int, g int, tz timetz, txt text) WITH (autovacuum_enabled = false);
INSERT INTO stz SELECT i, 1, ((i % 24) || ':' || (i % 60) || ':00+0' || (i % 9))::timetz, 'row ' || md5((i % 4000)::text) || repeat('x', i % 7) FROM generate_series(1, 24000) i;
ANALYZE stz;
UPDATE stz SET g = CASE WHEN id <= 5000 THEN id % 4093 ELSE 5000 END, tz = CASE WHEN id % 31 = 0 THEN NULL ELSE tz END;
CREATE INDEX stz_col ON stz USING sift_col (id, g, tz, txt) WITH (preagg = 'off');
VACUUM (FREEZE) stz;

-- the rows of q run at 64kB from the plan made at the default work_mem, against the normal plan
CREATE FUNCTION apart_at_64kb(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE n bigint;
BEGIN
	IF NOT sift_helpers.plan_pushed(sift_helpers.plan_text(q)) THEN
		RETURN -1;
	END IF;
	PERFORM set_config('plan_cache_mode', 'force_generic_plan', true);
	EXECUTE 'PREPARE stz_q AS ' || q;
	EXECUTE 'CREATE TEMP TABLE stz_warm AS EXECUTE stz_q';
	DROP TABLE stz_warm;
	PERFORM set_config('work_mem', '64kB', true);
	PERFORM set_config('hash_mem_multiplier', '1', true);
	EXECUTE 'CREATE TEMP TABLE sift_rows AS EXECUTE stz_q';
	DEALLOCATE stz_q;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE format('CREATE TEMP TABLE pg_rows AS %s', q);
	n := sift_helpers.table_diff('sift_rows', 'pg_rows');
	DROP TABLE sift_rows, pg_rows;
	RESET plan_cache_mode;
	RESET work_mem;
	RESET hash_mem_multiplier;
	RESET sift.enable_agg;
	RETURN n;
END $$;

CREATE TABLE stz_queries (n int, q text);
INSERT INTO stz_queries VALUES
	(1, 'SELECT g, tz, txt, max(tz) AS m FROM stz GROUP BY g, tz, txt'),
	(2, 'SELECT g, tz, txt, max(tz) AS m, count(*) AS c FROM stz GROUP BY g, tz, txt'),
	(3, 'SELECT g, txt, tz, max(tz) AS m, min(tz) AS lo FROM stz GROUP BY g, txt, tz'),
	(4, 'SELECT tz, txt, max(tz) AS m, min(id) AS lo FROM stz GROUP BY tz, txt');

-- -1: the plan is not Sift Aggregate
SET enable_seqscan = off;
SET max_parallel_workers_per_gather = 0;
SELECT n, apart_at_64kb(q) AS rows_apart FROM stz_queries ORDER BY n;
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_index_scan_size = 0;
SELECT n, apart_at_64kb(q) AS rows_apart FROM stz_queries ORDER BY n;
RESET ALL;

DROP TABLE stz_queries;
DROP FUNCTION apart_at_64kb(text);
DROP TABLE stz;
DROP EXTENSION pg_sift_helpers;
