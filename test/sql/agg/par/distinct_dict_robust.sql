-- COUNT(DISTINCT) of a text column read as dictionary codes (src/agg/dictseen.c) where the plan does not run to its end or runs again: a rescan of the node under a nested loop, a LIMIT, a statement
-- cancelled while a worker waits to enter the scan, a node with no worker launched. After every one the session answers with the heap's own aggregate, and no temporary
-- file or backend of the cancelled statement is left.
CREATE EXTENSION pg_sift;
CREATE EXTENSION dblink;
SET sift.test_limits = 'f2_granule_rows=512';
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET max_parallel_workers = 8;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET sift.test_agg_par_min_rows = 0;
SET max_parallel_workers_per_gather = 4;
CREATE TABLE pr AS
SELECT i, (i * 7919) % 13 AS k, CASE WHEN i % 23 = 0 THEN NULL ELSE 'w' || (i * 7 % 311) END AS tc,
       CASE WHEN i % 17 = 0 THEN NULL WHEN i <= 3000 THEN 'm' || (i * 13 % 57) ELSE 'u' || md5((i % 6001)::text) END AS tm
FROM generate_series(1::int8, 10000::int8) AS i;
CREATE INDEX pr_col ON pr USING sift_col (k, tc, tm);
VACUUM (ANALYZE, FREEZE) pr;
CREATE FUNCTION plan_of(q text) RETURNS jsonb LANGUAGE plpgsql AS $f$
DECLARE j jsonb;
BEGIN
	EXECUTE 'EXPLAIN (COSTS OFF, FORMAT JSON) ' || q INTO j;
	RETURN j;
END $f$;
SELECT plan::text LIKE '%"Node Type": "Gather"%' AS gathers, substring(plan::text from '"Parallel Strategy": "([^"]*)"') AS strategy
FROM plan_of('SELECT count(DISTINCT tc), count(DISTINCT tm) FROM pr') AS plan;
-- a LIMIT without an ORDER BY: the Gather stops reading and the node shuts down with its workers still producing
SELECT count(*) AS limited FROM (SELECT k, count(DISTINCT tc) FROM pr GROUP BY k LIMIT 3) AS q;
SELECT count(*) AS limited FROM (SELECT count(DISTINCT tm) FROM pr LIMIT 1) AS q;
-- a rescan: the node under a nested loop runs once for every row of the outer side, and every run is the whole answer
SET enable_material = off;
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SELECT s.i, q.c, q.c = (SELECT count(DISTINCT tc) FROM pr) AS whole_answer
FROM generate_series(1, 3) AS s(i) JOIN LATERAL (SELECT count(DISTINCT tc) AS c FROM pr WHERE s.i > 0) AS q ON true ORDER BY s.i;
SELECT s.i, q.c, q.m FROM generate_series(1, 3) AS s(i) JOIN LATERAL (SELECT count(DISTINCT tc) AS c, count(DISTINCT tm) AS m FROM pr WHERE k < s.i * 4) AS q ON true ORDER BY s.i;
RESET enable_material;
RESET enable_hashjoin;
RESET enable_mergejoin;
SET sift.enable_agg = off;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE ref_dist AS SELECT count(DISTINCT tc) AS dc, count(DISTINCT tm) AS dm FROM pr;
CREATE TABLE ref_grp AS SELECT k, count(DISTINCT tc) AS dc, count(DISTINCT tm) AS dm FROM pr GROUP BY k;
SELECT * FROM ref_dist;
SET sift.enable_agg = on;
SET max_parallel_workers_per_gather = 4;
-- Cancel the leader only after a worker is waiting at the gate, then run the query again in the same session.
SELECT dblink_connect('gated', format('dbname=%L user=%L port=%L host=%L', current_database(), current_user,
	current_setting('port'), current_setting('unix_socket_directories')));
SELECT dblink_exec('gated', $$LOAD 'pg_sift'; SET sift.test_limits = 'f2_granule_rows=512';
	SET max_parallel_workers = 8; SET parallel_setup_cost = 0; SET parallel_tuple_cost = 0;
	SET min_parallel_table_scan_size = 0; SET sift.test_agg_par_min_rows = 0; SET max_parallel_workers_per_gather = 4;
	SET application_name = 'gated aggregate'$$);
CREATE FUNCTION cancelled_then_sound(q text, ref regclass) RETURNS boolean LANGUAGE plpgsql AS $f$
DECLARE
	leader int;
	deadline timestamptz := clock_timestamp() + interval '10 seconds';
	cancelled boolean;
	n bigint;
BEGIN
	SELECT pid INTO STRICT leader FROM pg_stat_activity WHERE application_name = 'gated aggregate';
	PERFORM pg_advisory_lock(20983, 10);
	PERFORM dblink_exec('gated', format('SET sift.test_par_gate = on; SET work_mem = %L; SET hash_mem_multiplier = %L',
		current_setting('work_mem'), current_setting('hash_mem_multiplier')));
	PERFORM dblink_send_query('gated', 'SELECT md5(string_agg(x::text, '','')) FROM (' || q || ') x');
	WHILE NOT EXISTS (
		SELECT 1 FROM pg_locks l JOIN pg_stat_activity a USING (pid)
		WHERE a.leader_pid = leader AND l.locktype = 'advisory' AND NOT l.granted
		  AND l.classid = 20983 AND l.objid = 10 AND l.objsubid = 2
	) LOOP
		PERFORM pg_stat_clear_snapshot();
		IF clock_timestamp() >= deadline THEN
			PERFORM pg_advisory_unlock(20983, 10);
			RAISE EXCEPTION 'parallel worker did not reach the gate';
		END IF;
	END LOOP;
	PERFORM pg_cancel_backend(leader);
	PERFORM * FROM dblink_get_result('gated', false) AS x(digest text);
	cancelled := dblink_error_message('gated') LIKE '%canceling statement%';
	PERFORM * FROM dblink_get_result('gated', false) AS x(digest text);
	PERFORM pg_advisory_unlock(20983, 10);
	PERFORM dblink_exec('gated', 'SET sift.test_par_gate = off');
	SELECT diff INTO n FROM dblink('gated', format(
		'SELECT count(*) FROM ((SELECT * FROM %1$s EXCEPT ALL (%2$s)) UNION ALL ((%2$s) EXCEPT ALL SELECT * FROM %1$s)) d',
		ref, q)) AS x(diff bigint);
	RETURN cancelled AND n = 0;
END $f$;
SELECT cancelled_then_sound('SELECT count(DISTINCT tc) AS dc, count(DISTINCT tm) AS dm FROM pr', 'ref_dist') AS distinct_sound;
SELECT cancelled_then_sound('SELECT k, count(DISTINCT tc) AS dc, count(DISTINCT tm) AS dm FROM pr GROUP BY k', 'ref_grp') AS grouped_sound;
SET work_mem = '64kB';
SET hash_mem_multiplier = 1;
SELECT cancelled_then_sound('SELECT count(DISTINCT tc) AS dc, count(DISTINCT tm) AS dm FROM pr', 'ref_dist') AS small_budget_sound;
RESET work_mem;
RESET hash_mem_multiplier;
SELECT dblink_disconnect('gated');
-- nothing of a cancelled statement stays: no temporary file, no leftover backend
SELECT count(*) AS temp_files_left FROM pg_ls_tmpdir();
SELECT count(*) AS parallel_workers_left FROM pg_stat_activity WHERE backend_type = 'parallel worker';
-- every worker slot taken: no worker is launched, the leader runs the node alone
SET max_parallel_workers = 0;
CREATE TABLE p0_dist AS SELECT count(DISTINCT tc) AS dc, count(DISTINCT tm) AS dm FROM pr;
SELECT (SELECT count(*) FROM (SELECT * FROM ref_dist EXCEPT ALL SELECT * FROM p0_dist) a) + (SELECT count(*) FROM (SELECT * FROM p0_dist EXCEPT ALL SELECT * FROM ref_dist) b) AS no_worker_diff;
DROP TABLE p0_dist, pr, ref_dist, ref_grp;
DROP FUNCTION cancelled_then_sound(text,regclass), plan_of(text);
DROP EXTENSION dblink;
DROP EXTENSION pg_sift;
