\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_create_format1 = off;
SET sift.agg_force = on;
CREATE TABLE pairs (member_id int, group_id int, PRIMARY KEY (member_id, group_id));
INSERT INTO pairs SELECT i, i % 4 FROM generate_series(1, 64) i;
CREATE FUNCTION pg_temp.fixture(name text, hot bool) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE promoted bool := NOT hot;
BEGIN
	EXECUTE format('CREATE TABLE %I (id int, member_id int, day date, amount int)', name);
	EXECUTE format('INSERT INTO %I SELECT i, i %% 64 + 1, date ''2025-01-01'', i FROM generate_series(1, 1024) i', name);
	EXECUTE format('CREATE INDEX %I ON %I USING sift_col (id, member_id, day, amount) WITH (key_order = ''member_id,day'', preagg = ''off'')',
		name || '_col', name);
	EXECUTE format('CREATE INDEX %I ON %I USING sift_scope (member_id, day) WITH (base = %L, pairs = ''pairs(member_id, group_id)'', measures = ''amount'', refresh = ''async'')',
		name || '_scope', name, name || '_col');
	IF hot THEN
		promoted := sift._test_f2_l0_hot_promote(name || '_col', false);
	END IF;
	EXECUTE format('INSERT INTO %I SELECT i, i %% 64 + 1, date ''2025-01-02'', i FROM generate_series(1025, 1088) i', name);
	RETURN promoted;
END $$;
SELECT pg_temp.fixture('cold', false), pg_temp.fixture('hot', true);
VACUUM ANALYZE pairs;
SELECT name, has_slab FROM (VALUES ('cold'), ('hot')) v(name), sift._test_f2_partitions(name || '_col') ORDER BY 1;
SELECT sift._test_maint_workers_hold(64) \g /dev/null
SET sift.async_maintenance = on;
SELECT stmt FROM (VALUES ('cold'), ('hot')) v(name), LATERAL unnest(ARRAY[
	format('SELECT %L, ''lag before'', sift_internal.derived_lag(%L) IS NULL', name, name || '_scope'),
	format('SELECT count(*) = 1 AS reset FROM sift._test_maint_rel_stats(%L, true)', name || '_scope'),
	format('SELECT %L, ''flushed'', sift._test_f2_slab_flush(%L, part_id, NULL) FROM sift._test_f2_partitions(%L)', name, name || '_col', name || '_col'),
	format('SELECT %L, ''queued'', enqueued FROM sift._test_maint_rel_stats(%L)', name, name || '_scope'),
	format('SELECT %L, ''maintained'', status FROM sift.maintain(%L)', name, name || '_scope'),
	format('SELECT %L, ''caught up'', sift_internal.derived_lag(%L) IS NULL, pg_temp.derived_same(%L)', name, name || '_scope',
		format('SELECT count(*), sum(amount) FROM %I WHERE member_id IN (SELECT member_id FROM pairs WHERE group_id = 1)', name))
	]) stmt \gexec
SELECT sift._test_maint_workers_hold(0) \g /dev/null
DROP TABLE cold, hot, pairs;
DROP EXTENSION pg_sift_test, pg_sift;
