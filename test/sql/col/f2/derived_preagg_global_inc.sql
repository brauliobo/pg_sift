\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION dblink;
CREATE EXTENSION pg_walinspect;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_create_format1 = off;
SET sift.enable_agg = on;
SET sift.enable_scan = on;

CREATE SCHEMA derived_preagg_global_inc;
SET search_path = derived_preagg_global_inc, public;

CREATE FUNCTION pg_temp.setup_case5(n int) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
	DROP TABLE IF EXISTS events CASCADE;
	CREATE TABLE events (
		id int PRIMARY KEY,
		tenant_id int NOT NULL,
		grp int NOT NULL,
		y int NOT NULL,
		pad text NOT NULL
	) WITH (autovacuum_enabled = false);
	INSERT INTO events
	SELECT g, 1 + (g % 10), g % 1000, g % 500, md5(g::text) || md5((g * 3)::text)
	FROM generate_series(1, n) g;
	CREATE INDEX events_col ON events USING sift_col (id, tenant_id, grp, y, pad)
		WITH (key_order = 'tenant_id, id', track_changes = 'id');
	CREATE INDEX events_pa ON events USING sift_preagg (tenant_id, grp, y)
		WITH (base = 'events_col', measures = 'count(*), sum(y)', granularity = 'global');
END $$;

CREATE FUNCTION pg_temp.check_case5(lsn0 pg_lsn, lsn1 pg_lsn, r0 bigint, r1 bigint,
	OUT wal_bytes bigint, OUT generic_bytes bigint, OUT rescanned bigint,
	OUT rollups int, OUT clean bool, OUT parity bool)
LANGUAGE plpgsql AS $$
DECLARE
	plan jsonb;
	q text := 'SELECT tenant_id, grp, count(*), sum(y) FROM events GROUP BY tenant_id, grp';
BEGIN
	wal_bytes := pg_wal_lsn_diff(lsn1, lsn0)::bigint;
	SELECT coalesce(sum(record_length), 0)::bigint INTO generic_bytes
	FROM pg_get_wal_records_info(lsn0, lsn1) WHERE resource_manager = 'Generic';
	rescanned := coalesce(r1 - r0, 0);
	clean := pg_temp.derived_clean('events_pa');
	parity := pg_temp.derived_same(q);
	plan := pg_temp.derived_plan(q);
	rollups := coalesce((jsonb_path_query_first(plan, '$.**."Global Rollups Used"') #>> '{}')::int, 0);
END $$;

-- Start both WAL measurements after a checkpoint to compare the same full-page image costs.
-- N = 30k measurement
SELECT pg_temp.setup_case5(30000) \g /dev/null
VACUUM (FREEZE) events;
CREATE TEMP TABLE _fl(x int);
DROP TABLE _fl;
SELECT value AS r0 FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned' \gset c30_
CHECKPOINT;
SELECT pg_current_wal_insert_lsn() AS lsn0 \gset c30_
DELETE FROM events WHERE id = 42;
VACUUM events;
SELECT sift.maintain('events_pa') \g /dev/null
CREATE TEMP TABLE _fl(x int);
DROP TABLE _fl;
SELECT pg_current_wal_insert_lsn() AS lsn1 \gset c30_
SELECT value AS r1 FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned' \gset c30_
SELECT * FROM pg_temp.check_case5(:'c30_lsn0', :'c30_lsn1', :c30_r0, :c30_r1) \gset c30_

-- N = 120k (4x cold data) measurement
SELECT pg_temp.setup_case5(120000) \g /dev/null
VACUUM (FREEZE) events;
CREATE TEMP TABLE _fl(x int);
DROP TABLE _fl;
SELECT value AS r0 FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned' \gset c120_
CHECKPOINT;
SELECT pg_current_wal_insert_lsn() AS lsn0 \gset c120_
DELETE FROM events WHERE id = 42;
VACUUM events;
SELECT sift.maintain('events_pa') \g /dev/null
CREATE TEMP TABLE _fl(x int);
DROP TABLE _fl;
SELECT pg_current_wal_insert_lsn() AS lsn1 \gset c120_
SELECT value AS r1 FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned' \gset c120_
SELECT * FROM pg_temp.check_case5(:'c120_lsn0', :'c120_lsn1', :c120_r0, :c120_r1) \gset c120_

-- 4x cold data keeps O(1) WAL growth <= 1.35x and rescans at most 1 granule (8192 rows).
SELECT 'case5 o1 bounds',
	:'c30_clean'::bool AND :'c120_clean'::bool,
	:'c30_parity'::bool AND :'c120_parity'::bool,
	:c30_rollups = 1 AND :c120_rollups = 1,
	:c30_rescanned <= 8192 AND :c120_rescanned <= 8192,
	:c120_wal_bytes::numeric <= :c30_wal_bytes::numeric * 1.35,
	:c120_generic_bytes::numeric <= :c30_generic_bytes::numeric * 1.35;

-- L0-only flush / non-L1 changes skip ledger rewrite and preserve exact answers.
CREATE TEMP TABLE base_meta AS SELECT manifest_version FROM sift._test_f2_meta('events_col');
CREATE TEMP TABLE pa_meta AS SELECT manifest_version, next_gen FROM sift._test_f2_meta('events_pa');
INSERT INTO events
SELECT 900000 + g, 1 + (g % 10), g % 1000, g % 500, md5(g::text)
FROM generate_series(1, 5) g;
DO $$
DECLARE r record;
BEGIN
	FOR r IN SELECT part_id, key_lo FROM sift._test_f2_partitions('events_col') LOOP
		PERFORM sift._test_f2_slab_flush('events_col', r.part_id, r.key_lo);
		EXIT;
	END LOOP;
END $$;
CREATE TEMP TABLE _fl(x int);
DROP TABLE _fl;
SELECT pg_current_wal_insert_lsn() AS l0_skip_lsn \gset
SELECT 'l0 maintain idle', NOT busy FROM sift.maintain('events_pa');
CREATE TEMP TABLE _fl(x int);
DROP TABLE _fl;
SELECT pg_current_wal_insert_lsn() AS l0_skip_end \gset
SELECT 'l0 skip',
	coalesce(sum(record_length), 0) = 0,
	(SELECT manifest_version FROM sift._test_f2_meta('events_col')) > (SELECT manifest_version FROM base_meta),
	(SELECT (manifest_version, next_gen) FROM sift._test_f2_meta('events_pa')) = (SELECT (manifest_version, next_gen) FROM pa_meta),
	NOT EXISTS (SELECT FROM sift.health('events_pa') WHERE check_name = 'derived_lag'),
	pg_temp.derived_same('SELECT tenant_id, grp, count(*), sum(y) FROM events GROUP BY tenant_id, grp')
FROM pg_get_wal_records_info(:'l0_skip_lsn', :'l0_skip_end')
WHERE resource_manager = 'Generic';

-- Repeatable-read snapshot parity across unsettled and settled DVs, updates, and inserts.
SELECT dblink_connect('rr', format('dbname=%L user=%L port=%L host=%L',
	current_database(), current_user, current_setting('port'), split_part(current_setting('unix_socket_directories'), ',', 1))) \g /dev/null
SELECT dblink_exec('rr', 'BEGIN ISOLATION LEVEL REPEATABLE READ') \g /dev/null
SELECT cnt AS rr_cnt_before, y AS rr_sum_before
FROM dblink('rr', 'SELECT count(*)::bigint, sum(y)::bigint FROM derived_preagg_global_inc.events') AS t(cnt bigint, y bigint) \gset
DELETE FROM events WHERE id = 102;
SELECT 'unsettled dv parity',
	pg_temp.derived_same('SELECT tenant_id, grp, count(*), sum(y) FROM events GROUP BY tenant_id, grp');
VACUUM events;
SELECT NOT busy AS post_dv_maintain_idle FROM sift.maintain('events_pa') \g /dev/null
INSERT INTO events
SELECT 1000000 + g, 1 + (g % 10), g % 1000, g % 500, md5(g::text)
FROM generate_series(1, 2000) g;
VACUUM events;
SELECT NOT busy AS post_insert_maintain_idle FROM sift.maintain('events_pa') \g /dev/null
SELECT 'settled dv + insert global rollup',
	pg_temp.derived_same('SELECT tenant_id, grp, count(*), sum(y) FROM events GROUP BY tenant_id, grp'),
	pg_temp.derived_clean('events_col', 'events_pa'),
	coalesce((jsonb_path_query_first(
		pg_temp.derived_plan('SELECT tenant_id, grp, count(*), sum(y) FROM events GROUP BY tenant_id, grp'),
		'$.**."Global Rollups Used"') #>> '{}')::int, 0) = 1;
UPDATE events SET pad = 'hot' WHERE id = 100;
UPDATE events SET y = y + 1000 WHERE id = 101;
SELECT 'unsettled update + hot parity',
	pg_temp.derived_same('SELECT tenant_id, grp, count(*), sum(y) FROM events GROUP BY tenant_id, grp');
VACUUM events;
SELECT NOT busy AS post_update_maintain_idle FROM sift.maintain('events_pa') \g /dev/null
SELECT 'settled update + hot parity',
	pg_temp.derived_same('SELECT tenant_id, grp, count(*), sum(y) FROM events GROUP BY tenant_id, grp'),
	pg_temp.derived_clean('events_col', 'events_pa');
SELECT 'repeatable read preserved',
	cnt = :rr_cnt_before AND y = :rr_sum_before
FROM dblink('rr', 'SELECT count(*)::bigint, sum(y)::bigint FROM derived_preagg_global_inc.events') AS t(cnt bigint, y bigint);
SELECT dblink_exec('rr', 'COMMIT') \g /dev/null
SELECT dblink_disconnect('rr') \g /dev/null

-- Consecutive settled DV batches on a partial rollup rescan only newly dirty granules.
SET sift.test_limits = 'f2_granule_rows=128';
CREATE TABLE items (
	id int PRIMARY KEY,
	bucket timestamp NOT NULL,
	y int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO items
SELECT i, timestamp '2025-01-01 00:30:00' + (i % 7) * interval '2 hours', i % 2
FROM generate_series(1, 12000) i;
VACUUM (FREEZE) items;
CREATE INDEX items_col ON items USING sift_col (id, bucket, y)
	WITH (key_order = 'id', track_changes = 'id', preagg = 'off');
CREATE INDEX items_pa ON items USING sift_preagg (date_trunc('hour', bucket))
	INCLUDE (y) WITH (granularity = 'global') WHERE y = 1;
SELECT $$SELECT date_trunc('hour', bucket), count(*), sum(y) FROM items WHERE y = 1 GROUP BY 1$$ AS pq \gset
SELECT value AS pr0 FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned' \gset
DELETE FROM items WHERE id IN (2, 3, 129);
VACUUM items;
SELECT sift.maintain('items_pa') \g /dev/null
SELECT 'partial dv batch 1', value - :pr0 <= 256, pg_temp.derived_same(:'pq'), pg_temp.derived_clean('items_pa'),
	coalesce((jsonb_path_query_first(pg_temp.derived_plan(:'pq'), '$.**."Global Rollups Used"') #>> '{}')::int, 0) = 1
FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SELECT value AS pr1 FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned' \gset
DELETE FROM items WHERE id IN (4, 5, 131);
VACUUM items;
SELECT sift.maintain('items_pa') \g /dev/null
SELECT 'partial dv batch 2', value - :pr1 <= 256, pg_temp.derived_same(:'pq'), pg_temp.derived_clean('items_pa'),
	coalesce((jsonb_path_query_first(pg_temp.derived_plan(:'pq'), '$.**."Global Rollups Used"') #>> '{}')::int, 0) = 1
FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SELECT value AS pr2 FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned' \gset
DELETE FROM items WHERE id = 501;
VACUUM items;
SELECT sift.maintain('items_pa') \g /dev/null
SELECT 'partial dv batch 3', value - :pr2 <= 128, pg_temp.derived_same(:'pq'), pg_temp.derived_clean('items_pa'),
	coalesce((jsonb_path_query_first(pg_temp.derived_plan(:'pq'), '$.**."Global Rollups Used"') #>> '{}')::int, 0) = 1
FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';

DROP TABLE items, events, base_meta, pa_meta;
DROP SCHEMA derived_preagg_global_inc;
DROP EXTENSION pg_walinspect, dblink, pg_sift_test, pg_sift;
