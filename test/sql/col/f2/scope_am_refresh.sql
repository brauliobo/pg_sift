\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION dblink;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_limits = 'f2_granule_rows=64';

CREATE TABLE scope_members (member int, grp int, PRIMARY KEY (member, grp));
INSERT INTO scope_members SELECT i, (i - 1) / 4 + 1 FROM generate_series(1, 800) i;

CREATE TABLE scope_facts (id int, member int, day date, kind int, score int, active bool)
	WITH (parallel_workers = 2);
CREATE INDEX scope_base ON scope_facts USING sift_col (id, member, day, kind, score, active)
	WITH (key_order = 'member, day', preagg = 'off', track_changes = 'ctid');
SELECT sift._test_f2_split_many('scope_base', 1, NULL, 7, 100) = 7 AS split;
INSERT INTO scope_facts
SELECT i, 1 + (i * 37) % 800, date '2025-01-01' + i % 90, i % 3, i % 23, i % 7 <> 0
FROM generate_series(1, 64000) i; -- A large base makes one dirty part distinguishable from a full scan.
VACUUM (FREEZE, ANALYZE) scope_facts, scope_members;

SELECT $$SELECT kind, count(*), sum(score), min(score), max(score) FROM scope_facts
WHERE active AND member IN (SELECT member FROM scope_members WHERE grp = 1)
GROUP BY kind$$ AS q,
$$SELECT id, member, day, kind, score FROM scope_facts
WHERE active AND member IN (SELECT member FROM scope_members WHERE grp = 1)
ORDER BY day DESC, id DESC LIMIT 16$$ AS top_q \gset

SET maintenance_work_mem = '64MB';
SET temp_file_limit = '32MB';
SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
CREATE INDEX scope_serial ON scope_facts USING sift_scope (member, day)
	WITH (base = 'scope_base', pairs = 'scope_members(member, grp)', dims = 'kind',
		measures = 'score', ring_cols = 'id, kind, score', topk = '16', refresh = 'manual')
	WHERE active;
SELECT row_decodes AS full_decodes FROM sift._test_f2_scope_build_stats(true) \gset
SELECT 'serial', pg_temp.derived_same(:'q'), pg_temp.derived_same(:'top_q', true),
	pg_temp.derived_uses(pg_temp.derived_plan(:'q'), 'scope_serial');
DROP INDEX scope_serial;

SET max_parallel_maintenance_workers = 2;
SET sift.test_par_workers = 0;
CREATE INDEX scope_parallel ON scope_facts USING sift_scope (member, day)
	WITH (base = 'scope_base', pairs = 'scope_members(member, grp)', dims = 'kind',
		measures = 'score', ring_cols = 'id, kind, score', topk = '16', refresh = 'manual')
	WHERE active;
SELECT 'parallel', current_setting('sift.test_par_workers')::int > 0,
	pg_temp.derived_same(:'q'), pg_temp.derived_same(:'top_q', true),
	pg_temp.derived_uses(pg_temp.derived_plan(:'q'), 'scope_parallel'),
	merge_peak_bytes BETWEEN 1 AND 64 * 1024 * 1024,
	NOT EXISTS (SELECT FROM pg_ls_tmpdir())
FROM sift._test_f2_scope_build_stats(false);
\set ON_ERROR_STOP off
SELECT sift._test_f2_scope_refresh('scope_parallel');
SELECT sift._test_f2_scope_refresh('scope_parallel', true);
\set ON_ERROR_STOP on
SELECT 'scope index alive after a wrong refresh', pg_temp.derived_same(:'q');

INSERT INTO scope_facts VALUES (64001, 1, date '2025-01-12', 1, 99, true);
SELECT 'flushed', bool_or(sift._test_f2_slab_flush('scope_base', part_id, key_lo))
FROM sift._test_f2_partitions('scope_base') WHERE has_slab;
SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
SELECT pg_stat_force_next_flush(), pg_stat_clear_snapshot() \g /dev/null
SELECT seq_scan AS scans FROM pg_stat_user_tables WHERE relid = 'scope_facts'::regclass \gset
SELECT plan->>'Shared Read Blocks' AS shared_blks_read, plan->>'Shared Written Blocks' AS shared_blks_written
FROM pg_temp.derived_plan($$SELECT * FROM sift.maintain('scope_parallel')$$) AS plan \gset
SELECT pg_stat_force_next_flush(), pg_stat_clear_snapshot() \g /dev/null
SELECT 'small flush I/O', seq_scan - :scans = 0 AS seq_scan,
	4 * :shared_blks_read < heap_blocks, 4 * :shared_blks_written < heap_blocks
FROM pg_stat_user_tables
CROSS JOIN LATERAL (SELECT pg_relation_size(relid) / current_setting('block_size')::int AS heap_blocks) AS size
WHERE relid = 'scope_facts'::regclass;
SELECT 'small flush', last_mode, s.full = 0, row_decodes * 4 < :full_decodes,
	pg_temp.derived_same(:'q'), pg_temp.derived_uses(pg_temp.derived_plan(:'q'), 'scope_parallel')
FROM sift._test_f2_scope_build_stats(false) s;

UPDATE scope_members SET grp = 1 WHERE member = 6;
DELETE FROM scope_members WHERE member = 2 AND grp = 1;
CREATE FUNCTION pg_temp.budgeted_step(regclass, int, int, OUT more bool, OUT step_bytes bigint, OUT wal_bytes bigint)
	LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step';
SELECT manifest_version AS before_scope FROM sift._test_f2_meta('scope_parallel') \gset
SELECT 'scope deferred', more, step_bytes - wal_bytes = (64 << 20) - 32768
FROM pg_temp.budgeted_step('scope_parallel', 10, (64 << 20) - 32768);
SELECT 'scope unchanged', manifest_version = :before_scope FROM sift._test_f2_meta('scope_parallel');
SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
SELECT step_bytes > wal_bytes AS scope_written FROM pg_temp.budgeted_step('scope_parallel', 10, 0) \gset
SELECT 'scope admitted', manifest_version > :before_scope, :'scope_written'::bool FROM sift._test_f2_meta('scope_parallel');
SELECT 'pair edits', last_mode, s.full = 0, row_decodes * 4 < :full_decodes,
	pg_temp.derived_same(:'q'), pg_temp.derived_same(:'top_q', true),
	pg_temp.derived_uses(pg_temp.derived_plan(:'q'), 'scope_parallel')
FROM sift._test_f2_scope_build_stats(false) s;

DELETE FROM scope_facts WHERE member = 1 AND id < 2000;
SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
SELECT * FROM sift.maintain('scope_parallel') \gset
SELECT 'delete overlay', last_mode, pg_temp.derived_same(:'q')
FROM sift._test_f2_scope_build_stats(false);

WITH gens AS (
	SELECT array_agg(part_gen) AS ids FROM sift._test_f2_parts('scope_base', 1, NULL)
	WHERE key_lo <= 1 AND level > 0
)
SELECT 'compacted', done FROM gens, sift._test_f2_compact('scope_base', 1, NULL, gens.ids);
SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
SELECT * FROM sift.maintain('scope_parallel') \gset
SELECT 'compaction', last_mode, s.full = 0, row_decodes * 4 < :full_decodes,
	pg_temp.derived_same(:'q'), pg_temp.derived_same(:'top_q', true)
FROM sift._test_f2_scope_build_stats(false) s;

SELECT dblink_connect('scope_writer', format('host=%s port=%s dbname=%s user=%s',
	current_setting('unix_socket_directories'), current_setting('port'), current_database(), current_user)) AS connected \gset
BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT count(*) AS old_group_rows FROM scope_facts
WHERE active AND member IN (SELECT member FROM scope_members WHERE grp = 1) \gset
SELECT dblink_exec('scope_writer', 'UPDATE scope_members SET grp = 1 WHERE member = 7') AS written \gset
SELECT busy FROM dblink('scope_writer', $$SELECT busy FROM sift.maintain('scope_parallel')$$) AS r(busy bool) \gset
SELECT 'old snapshot', NOT :'busy'::bool, pg_temp.derived_same(:'q'),
	count(*) = :old_group_rows FROM scope_facts
WHERE active AND member IN (SELECT member FROM scope_members WHERE grp = 1);
COMMIT;
SELECT 'new snapshot', pg_temp.derived_same(:'q'),
	count(*) > :old_group_rows FROM scope_facts
WHERE active AND member IN (SELECT member FROM scope_members WHERE grp = 1);
SELECT dblink_disconnect('scope_writer') AS disconnected \gset

SELECT 'check', NOT EXISTS (SELECT FROM sift.check('scope_parallel', true));

RESET sift.test_limits;
SET max_parallel_maintenance_workers = 0;
CREATE TABLE bridge_members (member_id int, tenant_id int, PRIMARY KEY (member_id, tenant_id));
INSERT INTO bridge_members VALUES (1, 1);
CREATE TABLE bridge_events (member_id int, event_date date, amount int);
INSERT INTO bridge_events SELECT 1, date '2025-01-01' + i, i FROM generate_series(1, 3000) i;
VACUUM (FREEZE, ANALYZE) bridge_events;
CREATE INDEX bridge_base ON bridge_events USING sift_col (member_id, event_date, amount)
	WITH (key_order = 'member_id, event_date', preagg = 'off', track_changes = 'ctid');
CREATE INDEX bridge_scope ON bridge_events USING sift_scope (member_id, event_date)
	WITH (pairs = 'bridge_members(member_id, tenant_id)', measures = 'amount', topk = '32', refresh = 'manual');
CREATE FUNCTION pg_temp.scope_storage(regclass, regclass, regclass, text, text, int, text, bool)
RETURNS jsonb AS 'pg_sift', 'sift_test_scope_storage' LANGUAGE C STRICT;
SELECT part_gen AS old_gen FROM sift.parts('bridge_base') WHERE kind = 'immutable' \gset
DELETE FROM bridge_events WHERE amount <= 1500;
VACUUM bridge_events;
SELECT sift.merge('bridge_base', force => true) \g /dev/null
SELECT 'bridge source retired', NOT EXISTS (SELECT FROM sift.parts('bridge_base') WHERE part_gen = :old_gen);
WITH summary AS MATERIALIZED (
	SELECT pg_temp.scope_storage('bridge_base', 'bridge_scope', 'bridge_scope', '', 'amount', 32, '', false) AS v
)
SELECT 'standalone bridge parity', (v->>'live_rows')::int = n, (v->>'live_sum')::int = total
FROM summary, (SELECT count(*) AS n, sum(amount) AS total FROM bridge_events) heap;
SELECT busy FROM sift.maintain('bridge_scope') \g /dev/null
SELECT 'standalone scope settled', pg_temp.derived_clean('bridge_base', 'bridge_scope');

CREATE INDEX bridge_fused ON bridge_events USING sift_col (member_id, event_date, amount)
	WITH (key_order = 'member_id, event_date', scope = 'tenant_id: member_id -> bridge_members(member_id, tenant_id)',
		preagg = 'off', track_changes = 'ctid');
CREATE FUNCTION pg_temp.scope_stale_chunk_move(regclass) RETURNS boolean
AS 'pg_sift', 'sift_test_scope_stale_chunk_move' LANGUAGE C STRICT;
SELECT 'stale chunk move releases memory', pg_temp.scope_stale_chunk_move('bridge_fused');


CREATE TABLE orders (entity_id int, group_id int, PRIMARY KEY (entity_id, group_id));
INSERT INTO orders VALUES (1, 1);
CREATE TABLE events (entity_id int, event_date date, amount int) USING sift_table;
SELECT sift.table_set_option('events', 'time_slice', 'off') \g /dev/null
INSERT INTO events SELECT 1, date '2025-01-01' + i, i FROM generate_series(1, 6000) i;
VACUUM (FREEZE, ANALYZE) events;
CREATE INDEX events_scope ON events USING sift_scope (entity_id, event_date)
	WITH (pairs = 'orders(entity_id, group_id)', measures = 'amount', topk = '32', refresh = 'manual');
SELECT part_gen AS old_table_gen FROM sift.parts('events') WHERE level >= 2 \gset
DELETE FROM events WHERE amount <= 3000;
VACUUM (FREEZE, ANALYZE, TRUNCATE false) events;
SELECT 'table scope source retired', NOT EXISTS (SELECT FROM sift.parts('events') WHERE part_gen = :old_table_gen);
SELECT sift._test_f2_reclaim('events') \g /dev/null
SELECT 'table scope blocks fenced', pending_blocks > 0 FROM sift.space('events');
WITH summary AS MATERIALIZED (
	SELECT pg_temp.scope_storage('events', 'events_scope', 'events_scope', '', 'amount', 32, '', false) AS v
)
SELECT 'table scope parity', (v->>'live_rows')::int = n, (v->>'live_sum')::int = total
FROM summary, (SELECT count(*) AS n, sum(amount) AS total FROM events) facts;
SELECT busy FROM sift.maintain('events_scope') \g /dev/null
SELECT sift._test_f2_reclaim('events') \g /dev/null
SELECT 'table scope blocks reclaimed', pending_blocks = 0 FROM sift.space('events');

CREATE TABLE event_log (LIKE events) USING sift_table;
SELECT sift.table_set_option('event_log', 'time_slice', 'off') \g /dev/null
INSERT INTO event_log SELECT 1, date '2025-01-01' + i, i FROM generate_series(1, 6000) i;
VACUUM (FREEZE, ANALYZE) event_log;
CREATE INDEX event_log_scope ON event_log USING sift_scope (entity_id, event_date)
	WITH (pairs = 'orders(entity_id, group_id)', measures = 'amount', topk = '32', refresh = 'manual');
SELECT part_gen AS event_log_gen FROM sift.parts('event_log') WHERE level >= 2 \gset
DELETE FROM event_log WHERE amount <= 3000;
SELECT dblink_connect('compactor', format('host=%L port=%L dbname=%L user=%L',
	current_setting('unix_socket_directories'), current_setting('port'), current_database(), current_user)) AS connected \gset
SELECT dblink_exec('compactor', 'SET sift.test_phase_gate = 7600') AS configured \gset
SELECT pg_advisory_lock(7600 + sift._test_phase('SIFT_F2_GATE_COMPACT')) IS NULL AS locked \gset
SELECT dblink_send_query('compactor', 'VACUUM (FREEZE, ANALYZE, TRUNCATE false) event_log') AS sent \gset
DO $$
DECLARE deadline timestamptz := clock_timestamp() + interval '30 seconds';
BEGIN
	WHILE NOT EXISTS (SELECT FROM pg_locks WHERE locktype = 'advisory'
		AND classid = 0 AND objid = 7600 + sift._test_phase('SIFT_F2_GATE_COMPACT') AND objsubid = 1 AND NOT granted) LOOP
		IF clock_timestamp() >= deadline THEN
			RAISE EXCEPTION 'compaction did not reach its gate';
		END IF;
		PERFORM pg_sleep(0.01);
	END LOOP;
END $$;
DELETE FROM event_log WHERE amount BETWEEN 3001 AND 4500;
SELECT pg_advisory_unlock(7600 + sift._test_phase('SIFT_F2_GATE_COMPACT')) AS unlocked \gset
SELECT outcome FROM dblink_get_result('compactor') AS r(outcome text) \gset
SELECT dblink_disconnect('compactor') AS disconnected \gset
SELECT 'concurrent delete source retired', NOT EXISTS (SELECT FROM sift.parts('event_log') WHERE part_gen = :event_log_gen);
SELECT sift._test_f2_reclaim('event_log') \g /dev/null
SELECT 'concurrent delete blocks fenced', pending_blocks > 0 FROM sift.space('event_log');
WITH summary AS MATERIALIZED (
	SELECT pg_temp.scope_storage('event_log', 'event_log_scope', 'event_log_scope', '', 'amount', 32, '', false) AS v
)
SELECT 'concurrent delete scope parity', (v->>'live_rows')::int = n AND n = 1500,
	(v->>'live_sum')::int = total AND total = 7875750
FROM summary, (SELECT count(*) AS n, sum(amount) AS total FROM event_log) facts;
SELECT busy FROM sift.maintain('event_log_scope') \g /dev/null
SELECT 'concurrent delete scope settled', pg_temp.derived_clean('event_log', 'event_log_scope');
SELECT sift._test_f2_reclaim('event_log') \g /dev/null
SELECT 'concurrent delete blocks reclaimed', pending_blocks = 0 FROM sift.space('event_log');
DROP TABLE event_log;

DROP TABLE events, orders;
DROP TABLE bridge_events, bridge_members;
DROP TABLE scope_facts, scope_members;
DROP EXTENSION dblink, pg_sift_test, pg_sift;
