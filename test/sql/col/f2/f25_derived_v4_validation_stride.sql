\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
ALTER SYSTEM SET sift.format_write_ceiling = '2.5';
SELECT pg_reload_conf() \g /dev/null
DO $$
BEGIN
	FOR i IN 1..50 LOOP
		EXIT WHEN current_setting('sift.format_write_ceiling') = '2.5';
		PERFORM pg_sleep(0.02);
	END LOOP;
END;
$$;
SET sift.format_version = '2.5';
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;
SET sift.on_corruption = error;

CREATE FUNCTION pg_temp.v4_state(
	regclass,
	OUT is_v4 bool,
	OUT levels int,
	OUT nleaves int,
	OUT ep_levels int,
	OUT ep_pages int,
	OUT has_digest bool,
	OUT val_cnt int
) RETURNS record AS '$libdir/pg_sift', 'sift_test_derived_v4_state' LANGUAGE C;

-- Multi-level V4 projection with leaf hashes. After a delete and VACUUM,
-- maintenance with 1 MB rewrites the root; the next read must still see it.
CREATE TABLE validation_events (id bigint NOT NULL, dt date NOT NULL, value int NOT NULL) WITH (autovacuum_enabled = off);
INSERT INTO validation_events SELECT d * 16 - i, DATE '2020-01-01' + d, d % 17 FROM generate_series(1, 1366) d, generate_series(0, 15) i;
VACUUM (FREEZE, ANALYZE) validation_events;
CREATE INDEX validation_base ON validation_events USING sift_col (id, dt, value)
	WITH (key_order = 'dt', time_slice = '1 day', preagg = 'off');
CREATE INDEX validation_projection ON validation_events USING sift_proj (value, id) WITH (refresh = 'manual');
SELECT 'built', s.is_v4, s.levels >= 2, s.has_digest, s.val_cnt
FROM pg_temp.v4_state('validation_projection') s;

SET maintenance_work_mem = '1MB';
DELETE FROM validation_events WHERE id = 1;
VACUUM (FREEZE, INDEX_CLEANUP ON) validation_events;
SELECT 'maintain', NOT busy, status FROM sift.maintain('validation_projection');
SELECT 'after', s.is_v4, s.levels >= 2, s.has_digest, s.val_cnt
FROM pg_temp.v4_state('validation_projection') s;
SELECT 'check', count(*) = 0 FROM sift.check('validation_projection', true);
SELECT 'rows', count(*) FROM validation_events;
SELECT 'revalidate', NOT busy, status FROM sift.maintain('validation_projection');
SELECT 'after_revalidate', s.is_v4, s.levels >= 2, s.has_digest
FROM pg_temp.v4_state('validation_projection') s;
SELECT 'check_revalidate', count(*) = 0 FROM sift.check('validation_projection', true);
RESET maintenance_work_mem;
DROP TABLE validation_events;
ALTER SYSTEM RESET sift.format_write_ceiling;
SELECT pg_reload_conf() \g /dev/null
DO $$
BEGIN
	FOR i IN 1..50 LOOP
		EXIT WHEN current_setting('sift.format_write_ceiling') = '2.4';
		PERFORM pg_sleep(0.02);
	END LOOP;
END;
$$;
DROP EXTENSION pg_sift_test, pg_sift;
