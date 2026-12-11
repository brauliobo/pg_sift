# The system columns of the rows of a column group that keeps the version of every row (the directory limit is lowered, a testing setting, so
# that the write buffers of a running transaction are promoted before it ends): xmin and cmin are read from the version section of the group,
# xmax from the tombstones. After the writer committed the rows are unfrozen groups still, and another session reads the writer's xmin (a later
# write may freeze final rows by merging them, so the first transaction's rows are read before it); VACUUM FREEZE follows the same
# horizon as the heap with one row per writer and drops the lock.
# requires: tam gates

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift;
	CREATE TABLE sg (id int, v text) USING sift_table WITH (autovacuum_enabled = false);
	DO $$ BEGIN PERFORM sift.table_set_option('sg', 'write_buffer_limit', '2048'); END $$;
	CREATE TABLE sg_inserters (n int, x xid);
	CREATE FUNCTION sg_expected_xmin(x xid) RETURNS xid LANGUAGE sql VOLATILE AS $$
		SELECT CASE WHEN age(x) > age(relfrozenxid) THEN '2'::xid ELSE x END FROM pg_class WHERE oid = 'sg_inserters'::regclass
	$$;
	CREATE FUNCTION sg_fetch(fetch_all bool) RETURNS TABLE(id int, xmin_ok bool, cmin_ok bool) LANGUAGE plpgsql AS $$
	DECLARE c refcursor := 'c'; r record; want xid;
	BEGIN
		SELECT sg_expected_xmin(x) INTO want FROM sg_inserters WHERE n = 1;
		LOOP
			FETCH c INTO r;
			EXIT WHEN NOT FOUND;
			RETURN QUERY SELECT r.id, r.xmin = want, r.cmin::text = CASE WHEN want = '2'::xid THEN '0' ELSE '1' END;
			EXIT WHEN NOT fetch_all;
		END LOOP;
	END $$;
}

teardown
{
	DROP TABLE sg, sg_inserters;
	DROP FUNCTION sg_expected_xmin(xid), sg_fetch(bool);
}

session writer
setup		{ SET sift.table_max_segments = 16; SET max_parallel_workers_per_gather = 0; }
step wbegin	{ BEGIN; INSERT INTO sg_inserters SELECT 1, pg_current_xact_id()::xid; }
step wins1	{ INSERT INTO sg SELECT x, repeat('x', 1000) || x FROM generate_series(1, 40000) x; }
step wins2	{ INSERT INTO sg SELECT x, repeat('y', 1000) || x FROM generate_series(40001, 80000) x; }
step wgroups	{ SELECT count(*) FILTER (WHERE kind = 'columns') > 0 AS promoted_with_versions FROM sift.table_segments('sg'); }
step wown	{ SELECT (id > 40000) AS second_command, cmin::text AS cmin, count(*) AS n, count(DISTINCT xmin::text) AS xmins,
		bool_and(xmin = pg_current_xact_id()::xid) AS inserter FROM sg GROUP BY 1, 2 ORDER BY 1; }
step wlock	{ SELECT id FROM sg WHERE id = 5 FOR UPDATE; }
step wlocked	{ SELECT count(*) AS n, bool_and(xmax = pg_current_xact_id()::xid) AS locker FROM sg WHERE xmax::text <> '0'; }
step wdel	{ DELETE FROM sg WHERE id = 8; }
step wcommit	{ COMMIT; }
step wmore	{ BEGIN; INSERT INTO sg_inserters SELECT 2, pg_current_xact_id()::xid; INSERT INTO sg SELECT x, repeat('z', 1000) || x FROM generate_series(80001, 90000) x; COMMIT; }
step wupd	{ INSERT INTO sg_inserters SELECT 3, pg_current_xact_id()::xid; UPDATE sg SET v = 'updated' WHERE id = 7; }
step widx	{ CREATE INDEX sg_id_idx ON sg (id); }

session reader
step rinserters	{ SELECT i.n AS inserter, count(*) AS rows, bool_and(g.xmin = i.x) AS xmin_is_inserter
		FROM sg g JOIN sg_inserters i ON i.n = CASE WHEN g.id > 80000 THEN 2 ELSE 1 END GROUP BY 1 ORDER BY 1; }
step rsecond	{ SELECT count(*) AS rows, bool_and(g.xmin = i.x) AS xmin_is_inserter FROM sg g JOIN sg_inserters i ON i.n = 2 WHERE g.id > 80000; }
step rlocker	{ SELECT id, xmax = (SELECT x FROM sg_inserters WHERE n = 1) AS locked_by_first FROM sg WHERE id IN (4, 5, 6) ORDER BY id; }
step rversions	{ SELECT id, xmin = (SELECT x FROM sg_inserters WHERE n = 1) AS first_inserter FROM sg WHERE id IN (6, 7, 8, 9) ORDER BY id; }
step rfrozen	{ WITH expected AS MATERIALIZED (SELECT n, sg_expected_xmin(x) AS x FROM sg_inserters)
		SELECT count(*) AS rows, count(*) FILTER (WHERE sg.xmin = e.x) AS same_freeze
		FROM sg LEFT JOIN expected e ON e.n = CASE WHEN id = 7 THEN 3 WHEN id > 80000 THEN 2 ELSE 1 END; }
step rcur_open	{ BEGIN; SET LOCAL enable_seqscan = off; DECLARE c CURSOR FOR SELECT id, xmin, cmin FROM sg WHERE id IN (1, 2) ORDER BY id; SELECT * FROM sg_fetch(false); }
step rcur_next	{ SELECT * FROM sg_fetch(true); COMMIT; }

session freezer
step vfreeze	{ VACUUM FREEZE sg_inserters, sg; }

permutation wbegin wins1 wins2 wgroups wown wlock wlocked wcommit rinserters rlocker wupd wdel rversions wmore rsecond vfreeze rfrozen rlocker
permutation wbegin wins1 wins2 wgroups wcommit widx rcur_open vfreeze rcur_next
