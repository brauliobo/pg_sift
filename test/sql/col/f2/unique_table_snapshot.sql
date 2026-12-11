-- A unique sift_col index on a sift_table keeps a row an older snapshot still sees after its delete commits.
-- Indexed and sequential scans must return the same rows. A sift_table offers bitmap scans starting in PostgreSQL 18.
CREATE EXTENSION pg_sift;
CREATE EXTENSION dblink;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
\pset tuples_only on
SELECT bitmap, NOT bitmap AS indexscan, CASE WHEN bitmap THEN 'Bitmap Index Scan' ELSE 'Index Scan' END AS scan_node
FROM (SELECT current_setting('server_version_num')::int >= 180000 AS bitmap) AS mode \gset

CREATE TABLE readings (k int, v int) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO readings SELECT i, i FROM generate_series(1, 1500) i;

SELECT dblink_connect('held', format('dbname=%s user=%s', current_database(), current_user));
SELECT dblink_exec('held', 'BEGIN ISOLATION LEVEL REPEATABLE READ');
SELECT n = 1500 AND s = 1125750 AS snapshot_sees_all
FROM dblink('held', 'SELECT count(*)::bigint, sum(v)::bigint FROM readings') AS t(n bigint, s bigint);

DELETE FROM readings WHERE k <= 400;
CREATE UNIQUE INDEX readings_k ON readings USING sift_col (k) WITH (track_changes = off);

SELECT dblink_exec('held', 'SET sift.enable_agg = off');
SELECT dblink_exec('held', 'SET enable_seqscan = off');
SELECT dblink_exec('held', format('SET enable_indexscan = %s', :'indexscan'));
SELECT dblink_exec('held', 'SET enable_indexonlyscan = off');
SELECT dblink_exec('held', format('SET enable_bitmapscan = %s', :'bitmap'));
SELECT bool_or(position('->  ' || :'scan_node' in plan) > 0) AS held_index_scan
FROM dblink('held', $$EXPLAIN (COSTS OFF) SELECT count(*)::bigint, sum(v)::bigint FROM readings WHERE k > 0$$) AS t(plan text);
SELECT n = 1500 AND s = 1125750 AS index_matches_snapshot
FROM dblink('held', 'SELECT count(*)::bigint, sum(v)::bigint FROM readings WHERE k > 0') AS t(n bigint, s bigint);
SELECT dblink_exec('held', 'SET enable_seqscan = on; SET enable_indexscan = off');
SELECT dblink_exec('held', 'SET enable_bitmapscan = off');
SELECT n = 1500 AND s = 1125750 AS seq_matches_snapshot
FROM dblink('held', 'SELECT count(*)::bigint, sum(v)::bigint FROM readings') AS t(n bigint, s bigint);
SELECT dblink_exec('held', 'COMMIT');
SELECT dblink_disconnect('held');

SET sift.enable_agg = off;
SET enable_seqscan = off;
SET enable_indexscan = :indexscan;
SET enable_indexonlyscan = off;
SET enable_bitmapscan = :bitmap;
DO $$
DECLARE plan text := ''; l text;
	node text := CASE WHEN current_setting('enable_bitmapscan')::boolean THEN 'Bitmap Index Scan' ELSE 'Index Scan' END;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) SELECT count(*)::bigint, sum(v)::bigint FROM readings WHERE k > 0' LOOP
		plan := plan || l || E'\n';
	END LOOP;
	IF position('->  ' || node in plan) = 0 THEN
		RAISE EXCEPTION 'expected %, got:%', node, E'\n' || plan;
	END IF;
END $$;
SELECT count(*) = 1100 AND sum(v) = 1045550 AS index_after_delete FROM readings WHERE k > 0;
SET enable_seqscan = on;
SET enable_indexscan = off;
SET enable_bitmapscan = off;
SELECT count(*) = 1100 AND sum(v) = 1045550 AS seq_after_delete FROM readings;
RESET sift.enable_agg;
RESET enable_seqscan;
RESET enable_indexscan;
RESET enable_indexonlyscan;
RESET enable_bitmapscan;

DROP TABLE readings;
DROP EXTENSION dblink;
DROP EXTENSION pg_sift;
