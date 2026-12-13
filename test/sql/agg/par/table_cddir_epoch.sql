-- Parallel Sift Aggregate holds the structural reader epoch across morsel execution so concurrent maintenance and VACUUM cannot reclaim and reuse CDDIR pages while participants are paused before or between items.
CREATE EXTENSION dblink;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=512';
SET max_parallel_workers = 8;
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET sift.test_agg_par_min_rows = 0;
SET sift.agg_force = on;

CREATE TABLE tce_tbl (id int, k int, v int, pad text) USING sift_table WITH (autovacuum_enabled = false);
ALTER TABLE tce_tbl ALTER COLUMN pad SET STORAGE PLAIN;
INSERT INTO tce_tbl SELECT g, (g * 7919) % 1000, g % 100, repeat('x', 200) FROM generate_series(1, 4000) g;
SELECT busy FROM sift.table_maintain('tce_tbl');
UPDATE tce_tbl SET v = v + 1, k = k + 2, pad = 'p1_' || repeat(md5(id::text), 15) WHERE id <= 200;
ANALYZE tce_tbl;

CREATE TABLE tce_col_tbl (id int PRIMARY KEY, k int, v int, note text) WITH (autovacuum_enabled = false);
INSERT INTO tce_col_tbl SELECT g, (g * 7919) % 1000, g % 100, repeat('x', 200) FROM generate_series(1, 4000) g;
CREATE INDEX tce_col_idx ON tce_col_tbl USING sift_col (id, k, v, note);
VACUUM (ANALYZE, FREEZE) tce_col_tbl;
UPDATE tce_col_tbl SET note = 'c1_' || repeat(md5(id::text), 15) WHERE id <= 200;
ANALYZE tce_col_tbl;

CREATE FUNCTION tce_start(conn text, tbl text, q text, use_rr bool, OUT parallel bool, OUT expected text)
LANGUAGE plpgsql AS $f$
DECLARE
	leader int;
	deadline timestamptz := clock_timestamp() + interval '15 seconds';
	l text;
BEGIN
	parallel := false;
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		parallel := parallel OR l ~ 'Parallel Custom Scan \(Sift Aggregate\)';
	END LOOP;
	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('max_parallel_workers_per_gather', '0', true);
	EXECUTE 'SELECT string_agg(x::text, '' '') FROM (' || q || ') x' INTO expected;

	PERFORM dblink_connect(conn, format('dbname=%L user=%L port=%L host=%L',
		current_database(), current_user, current_setting('port'), current_setting('unix_socket_directories')));
	PERFORM dblink_exec(conn, format($g$LOAD 'pg_sift';
		SET sift.test_limits = 'f2_granule_rows=512';
		SET max_parallel_workers = 8;
		SET max_parallel_workers_per_gather = 2;
		SET parallel_setup_cost = 0;
		SET parallel_tuple_cost = 0;
		SET min_parallel_table_scan_size = 0;
		SET sift.test_agg_par_min_rows = 0;
		SET sift.agg_force = on;
		SET application_name = %L$g$, conn));
	SELECT pid INTO STRICT leader FROM pg_stat_activity WHERE application_name = conn;
	IF use_rr THEN
		PERFORM dblink_exec(conn, 'BEGIN ISOLATION LEVEL REPEATABLE READ');
		PERFORM * FROM dblink(conn, format('SELECT count(*) FROM %I', tbl)) AS t(c bigint);
	END IF;
	PERFORM pg_advisory_lock(7042);
	PERFORM dblink_exec(conn, 'SET sift.test_item_gate = 7042');
	PERFORM dblink_send_query(conn, 'SELECT string_agg(x::text, '' '') FROM (' || q || ') x');

	WHILE NOT EXISTS (
		SELECT 1 FROM pg_locks l
		JOIN pg_stat_activity a USING (pid)
		WHERE (l.pid = leader OR a.leader_pid = leader)
		  AND l.locktype = 'advisory' AND NOT l.granted
		  AND l.classid = 0 AND l.objid = 7042
	) LOOP
		PERFORM pg_stat_clear_snapshot();
		IF clock_timestamp() >= deadline THEN
			PERFORM pg_advisory_unlock(7042);
			PERFORM dblink_disconnect(conn);
			RAISE EXCEPTION 'parallel aggregate did not reach item gate';
		END IF;
	END LOOP;
END $f$;

CREATE FUNCTION tce_finish(conn text, expected text, use_rr bool) RETURNS bool
LANGUAGE plpgsql AS $f$
DECLARE
	got text;
BEGIN
	PERFORM pg_advisory_unlock(7042);
	SELECT res INTO got FROM dblink_get_result(conn, true) AS t(res text);
	PERFORM * FROM dblink_get_result(conn, true) AS t(res text);
	IF use_rr THEN
		PERFORM dblink_exec(conn, 'COMMIT');
	END IF;
	PERFORM dblink_disconnect(conn);
	RETURN got = expected;
END $f$;

SELECT parallel AS tbl_par, expected AS tbl_exp FROM tce_start('gated_tbl', 'tce_tbl', 'SELECT k % 7, count(*), sum(v) FROM tce_tbl GROUP BY 1 ORDER BY 1', true) \gset
SELECT :'tbl_par'::bool AS tbl_parallel;
SELECT busy FROM sift.table_maintain('tce_tbl');
VACUUM tce_tbl;
UPDATE tce_tbl SET v = v + 100, pad = 'p2_' || repeat(md5(id::text), 15) WHERE id BETWEEN 201 AND 400;
DELETE FROM tce_tbl WHERE id BETWEEN 401 AND 450;
SELECT busy FROM sift.table_maintain('tce_tbl');
VACUUM tce_tbl;
SELECT tce_finish('gated_tbl', :'tbl_exp', true) AS tbl_agree;

SELECT parallel AS rc_par, expected AS rc_exp FROM tce_start('gated_rc', 'tce_tbl', 'SELECT k % 7, count(*), sum(v) FROM tce_tbl GROUP BY 1 ORDER BY 1', false) \gset
SELECT :'rc_par'::bool AS rc_parallel;
SELECT busy FROM sift.table_maintain('tce_tbl');
VACUUM tce_tbl;
UPDATE tce_tbl SET v = v + 50, pad = 'p3_' || repeat(md5(id::text), 15) WHERE id BETWEEN 451 AND 650;
SELECT busy FROM sift.table_maintain('tce_tbl');
VACUUM tce_tbl;
SELECT tce_finish('gated_rc', :'rc_exp', false) AS rc_agree;

SELECT parallel AS col_par, expected AS col_exp FROM tce_start('gated_col', 'tce_col_tbl', 'SELECT k % 7, count(*), sum(v) FROM tce_col_tbl GROUP BY 1 ORDER BY 1', true) \gset
SELECT :'col_par'::bool AS col_parallel;
VACUUM tce_col_tbl;
UPDATE tce_col_tbl SET note = 'c2_' || repeat(md5(id::text), 15) WHERE id BETWEEN 201 AND 400;
VACUUM tce_col_tbl;
SELECT tce_finish('gated_col', :'col_exp', true) AS col_agree;

SELECT count(*) = 0 AS tbl_clean FROM sift.check('tce_tbl'::regclass, true);
SELECT count(*) = 0 AS col_clean FROM sift.check('tce_col_idx'::regclass, true);

DROP FUNCTION tce_start(text, text, text, bool), tce_finish(text, text, bool);
DROP TABLE tce_tbl, tce_col_tbl;
DROP EXTENSION dblink;
