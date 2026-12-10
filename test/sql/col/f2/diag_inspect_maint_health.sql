-- The diagnostics of Format 2.0. sift.index_size_breakdown and sift.col_sections read the metadata by default and every block with exact => true: both add up to the relation, the
-- streams agree, and the scope summary is split by level, the time strides and the skip indexes apart. The steps of the maintenance note the metapage (sift.status last_maint_at,
-- sift.worker_history) after a VACUUM and after a step of a worker. sift_internal.shrink_detail says what holds the quarantine of the allocator, and sift.health names the session that
-- holds it. sift.health warns when pg_sift is not in shared_preload_libraries (the test cluster does not preload it), lists the retired options of Format 1 that an index of Format 2.0
-- carries, and names no starved workers while sift.async_maintenance is off.
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION dblink;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.test_create_format1 = off;

-- 1. the breakdown of an index with a scope: by default and exact
CREATE TABLE dg_scope (dim_a_id int NOT NULL, tenant_id int NOT NULL, PRIMARY KEY (dim_a_id, tenant_id)) WITH (autovacuum_enabled = false);
INSERT INTO dg_scope SELECT m, 1 + (m * 31 + j * 13) % 40 FROM generate_series(1, 1500) m, generate_series(0, 5) j WHERE j < m % 7;
CREATE TABLE dg (id int PRIMARY KEY, dim_a_id int, created_at timestamptz, kind int NOT NULL, price float8) WITH (autovacuum_enabled = false);
INSERT INTO dg SELECT i, 1 + (i * 7919) % 1500, timestamptz '2026-01-01' + i * interval '7 minutes', i % 7, (i % 50) * 0.5 FROM generate_series(1, 30000) i;
CREATE INDEX dg_idx ON dg USING sift_col (id, dim_a_id, created_at, kind, price) WITH (scope = 'tenant_id: dim_a_id -> dg_scope(dim_a_id, tenant_id)');

CREATE FUNCTION breakdown_parity(rel regclass) RETURNS TABLE (adds_up bool, exact_adds_up bool, streams_agree bool) LANGUAGE sql AS $$
	SELECT sum(f.bytes) = pg_relation_size(rel), sum(e.bytes) = pg_relation_size(rel),
		   bool_and(f.bytes = e.bytes) FILTER (WHERE f.category NOT IN ('granule_exc', 'manifest_meta', 'fsm_free', 'page_slack', 'col_delta', 'scope_meta', 'delvec_penddel', 'l0_slab', 'directories')
											   AND f.category NOT LIKE 'granule\_%')
	FROM sift.index_size_breakdown(rel) f JOIN sift.index_size_breakdown(rel, true) e USING (category)
$$;
SELECT * FROM breakdown_parity('dg_idx');
SELECT category FROM sift.index_size_breakdown('dg_idx') WHERE bytes > 0 AND category ~ '^(scope_|tstride|skip_index)' ORDER BY category;
-- the chunks of the granules: by default each column at its dominant encoding, exact by the encoding of each chunk with the exceptions apart; the sum is the same
SELECT (SELECT sum(bytes) FROM sift.index_size_breakdown('dg_idx') WHERE category LIKE 'granule\_%')
	 = (SELECT sum(bytes) FROM sift.index_size_breakdown('dg_idx', true) WHERE category LIKE 'granule\_%') AS granules_agree;
SELECT sum(bytes) = pg_relation_size('dg_idx') AS sections_add_up, (SELECT sum(bytes) FROM sift.col_sections('dg_idx', true)) = pg_relation_size('dg_idx') AS exact_sections_add_up,
	   count(*) FILTER (WHERE section = 'chunks') AS leaves
FROM sift.col_sections('dg_idx');

-- a sift_table with column deltas: their pages are counted from the manifest
CREATE TABLE dgt (id int8 PRIMARY KEY, v int, pad text) USING sift_table;
INSERT INTO dgt SELECT i, i % 100, md5(i::text) FROM generate_series(1, 3000) i;
VACUUM dgt;
UPDATE dgt SET v = v + 1 WHERE id % 3 = 0;
SELECT * FROM breakdown_parity('dgt');
SELECT bytes > 0 AS col_delta_counted FROM sift.index_size_breakdown('dgt') WHERE category = 'col_delta';

-- 2. the note of the maintenance on the metapage: none after the build, a VACUUM, then a step of a worker
CREATE TABLE dm (id int, v int);
INSERT INTO dm SELECT g, g % 7 FROM generate_series(1, 5000) g;
CREATE INDEX dm_idx ON dm USING sift_col (id, v) WITH (track_changes = 'ctid');
SELECT last_maint_at IS NULL AS none_after_build FROM sift.status('dm_idx');
VACUUM dm;
SELECT s.last_maint_at IS NOT NULL AS noted_by_vacuum, h.last_job, h.failures_total FROM sift.status('dm_idx') s, sift.worker_history('dm_idx') h;
SELECT last_ok AS vacuum_ok FROM sift.worker_history('dm_idx') \gset
-- a VACUUM with nothing to do writes no WAL, not even the note
VACUUM dm;
SELECT last_ok = :'vacuum_ok' AS idle_vacuum_notes_nothing FROM sift.worker_history('dm_idx');
CREATE FUNCTION noted_after(idx regclass, after timestamptz, seconds int) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
	stop timestamptz := clock_timestamp() + make_interval(secs => seconds);
BEGIN
	WHILE clock_timestamp() < stop LOOP
		IF (SELECT last_ok > after FROM sift.worker_history(idx)) THEN RETURN true; END IF;
		PERFORM pg_sleep(0.05);
	END LOOP;
	RETURN false;
END $$;
DELETE FROM dm WHERE id <= 2500;
SET sift.async_maintenance = on;
SELECT sift._test_maint_enqueue('dm_idx', 11) = 'queued' AS queued;
SELECT noted_after('dm_idx', :'vacuum_ok', 30) AS noted_by_worker;
SELECT last_job FROM sift.worker_history('dm_idx');
SELECT running, failures, error_code FROM sift.worker_state('dm_idx');
SET sift.async_maintenance = off;
SELECT count(*) AS queue_rows_with_a_skip FROM sift_internal.maint_queue() WHERE relation = 'dm_idx'::regclass AND last_skip IS NOT NULL;

-- 3. a reader holds the quarantine: shrink_detail says snapshot, sift.health names the backend
CREATE TABLE dq (id int, t text);
-- tail_shrink_blocked fires from 4 MB and 15% of the file free: 300,000 rows of md5 text make an index of about 5 MB whose parts the DELETE frees
INSERT INTO dq SELECT g, md5(g::text) FROM generate_series(1, 300000) g;
CREATE INDEX dq_idx ON dq USING sift_col (id, t);
DELETE FROM dq WHERE id > 1000;
SELECT dblink_connect('dg_reader', format('dbname=%s user=%s', current_database(), current_user));
SELECT dblink_exec('dg_reader', 'BEGIN ISOLATION LEVEL REPEATABLE READ');
SELECT n FROM dblink('dg_reader', 'SELECT count(*) FROM dq WHERE id < 0') AS t(n int8);
VACUUM (TRUNCATE false) dq;
SELECT quarantine_blocks > 0 AS quarantined, quarantine_min_safexid >= horizon_xid AS after_horizon, vacuum_reading, block_cause FROM sift_internal.shrink_detail('dq_idx');
SELECT check_name, severity, regexp_replace(detail, '^.* blocked by backend pid [0-9]+ \(xmin age [0-9]+, idle in transaction since .*\)$', 'blocked by the reader') AS detail,
	   action_sql ~ '^SELECT pg_terminate_backend\([0-9]+\);$' AS names_the_pid
FROM sift.health('dq_idx') WHERE check_name = 'tail_shrink_blocked';
SELECT dblink_exec('dg_reader', 'COMMIT');
SELECT dblink_disconnect('dg_reader');
VACUUM dq;
SELECT quarantine_blocks, block_cause FROM sift_internal.shrink_detail('dq_idx');
SELECT count(*) AS still_blocked FROM sift.health('dq_idx') WHERE check_name = 'tail_shrink_blocked';

-- 4. the checks of the server and of the options
SELECT severity, action_sql ~ '^ALTER SYSTEM SET shared_preload_libraries = .*pg_sift' AS preloads_it FROM sift.health() WHERE check_name = 'shared_preload_missing';
SELECT count(*) AS starved FROM sift.health() WHERE check_name = 'maint_workers_starved';
CREATE INDEX dm_old ON dm USING sift_col (id, v) WITH (cluster_advice = on);
SELECT severity, detail, action_sql FROM sift.health('dm_old') WHERE check_name = 'deprecated_reloptions';
SELECT count(*) AS offered_for_the_plain_index FROM sift.health('dm_idx') WHERE check_name = 'deprecated_reloptions';
CREATE INDEX dm_built ON dm USING sift_col (id, v) WITH (point_tid_columns = 'auto: id');
SELECT count(*) AS offered_for_a_built_choice FROM sift.health('dm_built') WHERE check_name = 'deprecated_reloptions';
SELECT object, detected FROM sift.upgrade_check() WHERE kind = 'option' AND object ~ '\mdm_(old|built)$' ORDER BY 1;

DROP TABLE dg, dg_scope, dgt, dm, dq;
DROP FUNCTION breakdown_parity(regclass);
DROP FUNCTION noted_after(regclass, timestamptz, int);
DROP EXTENSION dblink;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
