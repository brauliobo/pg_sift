-- The state a statement leaves behind when it ends early or runs again: EXPLAIN (SIFT) and sift.explain_refusals that end in an error before any arm is priced, a parallel
-- Sift Aggregate under a LIMIT that a nested loop runs again, a grouped Top-N whose rows go to a sort past work_mem, and the timetz values of the rows a frozen group table spills.
-- Every answer is PostgreSQL's own.
SET client_min_messages = warning;
SET jit = off;
SET sift.test_limits = 'f2_granule_rows=512';

CREATE TABLE ml (id int, k int, g int, tz timetz, txt text, amt int) WITH (autovacuum_enabled = false);
INSERT INTO ml SELECT i, (i * 7919) % 13, i % 4000, ((i % 24) || ':' || (i % 60) || ':00+0' || (i % 9))::timetz, 'row ' || repeat(md5((i % 4000)::text), 3), i % 97
FROM generate_series(1, 20000) i;
CREATE INDEX ml_col ON ml USING sift_col (id, k, g, tz, txt, amt);
VACUUM (FREEZE, ANALYZE) ml;

-- the rows of q under Sift Aggregate and under PostgreSQL's plan: none apart
CREATE FUNCTION apart(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE n bigint;
BEGIN
	EXECUTE format('CREATE TEMP TABLE sift_rows AS %s', q);
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE format('CREATE TEMP TABLE pg_rows AS %s', q);
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE 'SELECT count(*) FROM ((TABLE sift_rows EXCEPT ALL TABLE pg_rows) UNION ALL (TABLE pg_rows EXCEPT ALL TABLE sift_rows)) d' INTO n;
	DROP TABLE sift_rows, pg_rows;
	RETURN n;
END $$;
CREATE FUNCTION plan_of(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; r text := '';
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		r := r || l || E'\n';
	END LOOP;
	RETURN r;
END $$;

-- EXPLAIN (SIFT) that fails on its next option, and sift.explain_refusals set in a savepoint whose statement fails while it is planned: the statements after them plan and answer
SET client_min_messages = notice;
SET sift.explain_refusals = on;
SELECT count(*) FROM (SELECT k, count(*) FROM ml GROUP BY k UNION ALL SELECT g, count(*) FROM generate_series(1, 2) g GROUP BY g) s;
DO $$
BEGIN
	IF current_setting('server_version_num')::int >= 180000 THEN
		BEGIN
			EXECUTE 'EXPLAIN (SIFT, INVALID_OPT) SELECT 1';
			RAISE EXCEPTION 'expected invalid_opt error';
		EXCEPTION WHEN syntax_error THEN
			IF SQLERRM NOT LIKE '%invalid_opt%' THEN
				RAISE;
			END IF;
		END;
	END IF;
END $$;
-- the refusal of the next statement is its notice, not a note of the EXPLAIN that failed
SELECT count(*) FROM (SELECT k, count(*) FROM ml GROUP BY k UNION ALL SELECT g, count(*) FROM generate_series(1, 2) g GROUP BY g) s;
RESET sift.explain_refusals;
SET client_min_messages = warning;
SELECT k, count(*) FROM ml GROUP BY k ORDER BY k LIMIT 3;
SELECT count(*), sum(amt) FROM ml WHERE k = 3;
BEGIN;
SAVEPOINT s;
SET LOCAL sift.explain_refusals = on;
SELECT 1 / 0;
ROLLBACK TO SAVEPOINT s;
SELECT k, count(*) FROM ml GROUP BY k ORDER BY k LIMIT 3;
COMMIT;
SELECT count(*), sum(amt) FROM ml WHERE k = 5;
SELECT g, count(*) FROM ml WHERE g < 3 GROUP BY g ORDER BY g;

-- a parallel Sift Aggregate under a LIMIT, run again for every row of the outer side: the LIMIT shuts the Gather down, so each run sets the parallel scan up anew
SET sift.test_agg_par_min_rows = 0;
SET max_parallel_workers = 8;
SET max_parallel_workers_per_gather = 4;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET enable_material = off;
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SELECT plan_of(q) ~ 'Limit\s+->\s+Subquery Scan on a\s+->\s+Gather' AND plan_of(q) ~ 'Parallel Custom Scan \(Sift Aggregate\)' AS limited_parallel
FROM (VALUES ($$SELECT s.i, (SELECT count(*) FROM (SELECT * FROM (SELECT k, count(*) FROM ml GROUP BY k OFFSET 0) a LIMIT s.i) l) FROM generate_series(1, 4) s(i)$$),
             ($$SELECT s.i, q.n FROM generate_series(1, 4) s(i) CROSS JOIN LATERAL (SELECT count(*) AS n FROM (SELECT * FROM (SELECT k, count(*) FROM ml GROUP BY k OFFSET 0) a LIMIT 2) l WHERE s.i > 0) q$$)) v(q);
SELECT s.i, (SELECT count(*) FROM (SELECT * FROM (SELECT k, count(*) FROM ml GROUP BY k OFFSET 0) a LIMIT s.i) l) AS n FROM generate_series(1, 5) s(i) ORDER BY s.i;
SELECT s.i, q.n FROM generate_series(1, 4) s(i) CROSS JOIN LATERAL (SELECT count(*) AS n FROM (SELECT * FROM (SELECT k, count(*) FROM ml GROUP BY k OFFSET 0) a LIMIT 2) l WHERE s.i > 0) q ORDER BY s.i;
SELECT s.i, (SELECT sum(c) FROM (SELECT * FROM (SELECT k, count(*) AS c FROM ml GROUP BY k OFFSET 0) a LIMIT 13) l) AS n FROM generate_series(1, 3) s(i) ORDER BY s.i;
SET max_parallel_workers = 0;
SELECT s.i, (SELECT count(*) FROM (SELECT * FROM (SELECT k, count(*) FROM ml GROUP BY k OFFSET 0) a LIMIT s.i) l) AS n FROM generate_series(1, 3) s(i) ORDER BY s.i;
RESET max_parallel_workers;
-- a later run with a larger LIMIT: PostgreSQL keeps its workers at the bound of the first, and only workers produce rows here
SET parallel_leader_participation = off;
SELECT s.i, (SELECT count(*) FROM (SELECT * FROM (SELECT g, count(*) FROM ml GROUP BY g OFFSET 0) a LIMIT s.lim) l) AS n
FROM (VALUES (1, 1), (2, 5000), (3, 5000)) s(i, lim) ORDER BY s.i;
RESET parallel_leader_participation;
RESET max_parallel_workers_per_gather;
RESET sift.test_agg_par_min_rows;
RESET enable_material;
RESET enable_hashjoin;
RESET enable_mergejoin;

-- a grouped Top-N whose copies of the text keys pass work_mem: its rows go to a sort
SET max_parallel_workers_per_gather = 0;
SET work_mem = '64kB';
SELECT plan_of(q) ~ 'Group Bound' AS bounded, apart(q) AS topn_apart
FROM (VALUES ($$SELECT txt, count(*) AS n, sum(amt) AS s FROM ml GROUP BY txt ORDER BY count(*) DESC, txt LIMIT 1500$$),
             ($$SELECT g, txt, max(amt) AS m FROM ml GROUP BY g, txt ORDER BY max(amt) DESC, g LIMIT 1200$$)) v(q);
SELECT txt, count(*) AS n FROM ml GROUP BY txt ORDER BY count(*) DESC, txt LIMIT 3;

RESET work_mem;

-- the timetz values of the rows a frozen group table spills (planned at the default work_mem on stale statistics, run at 64kB) come back aligned and equal
RESET sift.test_limits;
CREATE TABLE mz (id int, g int, tz timetz, txt text) WITH (autovacuum_enabled = false);
INSERT INTO mz SELECT i, 1, ((i % 24) || ':' || (i % 60) || ':00+0' || (i % 9))::timetz, 'row ' || md5((i % 4000)::text) || repeat('x', i % 7) FROM generate_series(1, 24000) i;
ANALYZE mz;
UPDATE mz SET g = CASE WHEN id <= 5000 THEN id % 4093 ELSE 5000 END;
CREATE INDEX mz_col ON mz USING sift_col (id, g, tz, txt) WITH (preagg = 'off');
VACUUM (FREEZE) mz;
CREATE FUNCTION frozen_apart(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE n bigint;
BEGIN
	PERFORM set_config('plan_cache_mode', 'force_generic_plan', true);
	EXECUTE 'PREPARE fq AS ' || q;
	EXECUTE 'CREATE TEMP TABLE fq_warm AS EXECUTE fq';
	DROP TABLE fq_warm;
	PERFORM set_config('work_mem', '64kB', true);
	PERFORM set_config('hash_mem_multiplier', '1', true);
	EXECUTE 'CREATE TEMP TABLE sift_rows AS EXECUTE fq';
	DEALLOCATE fq;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE format('CREATE TEMP TABLE pg_rows AS %s', q);
	EXECUTE 'SELECT count(*) FROM ((TABLE sift_rows EXCEPT ALL TABLE pg_rows) UNION ALL (TABLE pg_rows EXCEPT ALL TABLE sift_rows)) d' INTO n;
	DROP TABLE sift_rows, pg_rows;
	RETURN n;
END $$;
SET enable_seqscan = off;
SELECT plan_of(q) ~ 'Custom Scan \(Sift Aggregate\)' AS sift, frozen_apart(q) AS rows_apart
FROM (VALUES ($$SELECT count(*) AS n, md5(string_agg(t, ',' ORDER BY t)) AS tzs FROM (SELECT g, jsonb_agg(tz) AS j FROM mz GROUP BY g) s, jsonb_array_elements_text(s.j) t$$)) v(q);
RESET enable_seqscan;
DROP FUNCTION frozen_apart(text);
DROP TABLE mz;

DROP FUNCTION apart(text);
DROP FUNCTION plan_of(text);
DROP TABLE ml;
