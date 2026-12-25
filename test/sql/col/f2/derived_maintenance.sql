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
CREATE TABLE events (id bigint PRIMARY KEY, member_id int, day date, amount int) USING sift_table;
SELECT sift._test_f2_split_many('events', 1, NULL, 1, 1000) \g /dev/null
INSERT INTO events SELECT i, i % 64 + 1, date '2025-01-01', i FROM generate_series(1, 2048) i;
VACUUM (FREEZE, ANALYZE) events, pairs;
CREATE INDEX totals ON events USING sift_scope (member_id, day)
	WITH (pairs = 'pairs(member_id, group_id)', measures = 'amount', refresh = 'async');
SELECT $$SELECT count(*), sum(amount) FROM events WHERE member_id IN
	(SELECT member_id FROM pairs WHERE group_id = 1)$$ AS q \gset
CREATE TEMP TABLE original AS SELECT part_gen FROM sift.parts('totals');
SELECT sift._test_maint_workers_hold(64) \g /dev/null
SELECT enqueued FROM sift._test_maint_rel_stats('totals', true) \g /dev/null
SET sift.async_maintenance = on;
SELECT backend_visits AS reads FROM sift._test_phases() WHERE resource_id = 'read_ledger.visits'
	AND phase_id = 'col.derived.stream' \gset
INSERT INTO events VALUES (3000, 1, date '2025-01-01', 17);
SELECT 'queued', enqueued = 1 FROM sift._test_maint_rel_stats('totals');
SELECT 'commit', backend_visits = :reads FROM sift._test_phases()
	WHERE resource_id = 'read_ledger.visits' AND phase_id = 'col.derived.stream';
SELECT * FROM sift.maintain('totals') \gset
SELECT 'reuse', EXISTS (SELECT FROM sift.parts('totals') JOIN original USING (part_gen)), pg_temp.derived_same(:'q');
SELECT 'lag', count(*) = 0 FROM sift.health('totals') WHERE check_name = 'derived_lag';
SET sift.async_maintenance = off;
INSERT INTO events SELECT i, 1, date '2025-01-01', 17 FROM generate_series(3001, 4024) i;
INSERT INTO events VALUES (4025, 1, date '2025-01-01', 17);
SELECT 'hot', count(*) FILTER (WHERE l0_parts > 0 OR has_slab), count(*) FROM sift._test_f2_partitions('events');
SELECT * FROM sift.maintain('totals') \gset
SELECT 'refresh', NOT EXISTS (SELECT FROM sift.parts('totals') JOIN original USING (part_gen)), pg_temp.derived_same(:'q');
SELECT sift._test_maint_workers_hold(0) \g /dev/null
DROP TABLE events, pairs;
CREATE FUNCTION pg_temp.step(regclass, int, int, OUT more bool, OUT bytes bigint, OUT wal bigint, OUT busy bool)
	LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step';
CREATE TABLE samples (id int);
CREATE INDEX sample_idx ON samples USING sift_col (id);
SELECT start AS first FROM sift._test_f2_alloc('sample_idx', 1024) \gset
SELECT start AS pinned FROM sift._test_f2_alloc('sample_idx', 1024) \gset
SELECT sift._test_f2_release('sample_idx', :first + i, 1, 'none') FROM generate_series(0, 1023) i \g /dev/null
SELECT sift._test_f2_release('sample_idx', :pinned, 1024, 'future_blocks') \g /dev/null
SELECT * FROM pg_temp.step('sample_idx', 2, 0) \gset
SELECT 'batch', sift._test_f2_reclaim('sample_idx') = 512;
SELECT backend_visits AS visits FROM sift._test_phases()
	WHERE phase_id = 'core.fsm.directory' AND resource_id = 'fsm_queue_select.visits' \gset
SELECT * FROM pg_temp.step('sample_idx', 2, 0) \gset
SELECT 'pinned', backend_visits = :visits FROM sift._test_phases()
	WHERE phase_id = 'core.fsm.directory' AND resource_id = 'fsm_queue_select.visits';
DROP TABLE samples;
DROP EXTENSION pg_sift_test, pg_sift;
