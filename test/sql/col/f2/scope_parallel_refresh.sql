\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_limits = 'f2_granule_rows=64';
SET sift.test_scope_no_checkpoint_diff = on;

CREATE TABLE members (member int, grp int, PRIMARY KEY (member, grp));
INSERT INTO members SELECT i, (i - 1) / 4 + 1 FROM generate_series(1, 400) i;

CREATE TABLE events (id int, member int, day date, kind int, score int, active bool)
	WITH (parallel_workers = 2);
CREATE INDEX events_base ON events USING sift_col (id, member, day, kind, score, active)
	WITH (key_order = 'member, day', preagg = 'off', track_changes = 'ctid');
SELECT sift._test_f2_split_many('events_base', 1, NULL, 7, 100) = 7 AS split;
INSERT INTO events
SELECT i, 1 + (i * 37) % 400, date '2025-01-01' + i % 90, i % 3, i % 23, i % 7 <> 0
FROM generate_series(1, 32000) i;
VACUUM (FREEZE, ANALYZE) events, members;

SELECT $$SELECT kind, count(*), sum(score), min(score), max(score) FROM events
WHERE active AND member IN (SELECT member FROM members WHERE grp = 1)
GROUP BY kind$$ AS q,
$$SELECT id, member, day, kind, score FROM events
WHERE active AND member IN (SELECT member FROM members WHERE grp = 1)
ORDER BY day DESC, id DESC LIMIT 16$$ AS top_q \gset

SET maintenance_work_mem = '64MB';
SET temp_file_limit = '32MB';

-- Build initial scope index serially so we test full refresh parallelism independently.
SET max_parallel_maintenance_workers = 0;
CREATE INDEX events_scope ON events USING sift_scope (member, day)
	WITH (base = 'events_base', pairs = 'members(member, grp)', dims = 'kind',
		measures = 'score', ring_cols = 'id, kind, score', topk = '16', refresh = 'manual')
	WHERE active;

-- 1. Full refresh via sift.maintain() with max_parallel_maintenance_workers = 2.
-- Move every member to a different group: the checkpoint diff passes the refresh member limit.
TRUNCATE members;
INSERT INTO members SELECT i, ((i - 1) / 4 + 1) % 100 + 1 FROM generate_series(1, 400) i;
VACUUM (FREEZE, ANALYZE) members;
SET max_parallel_maintenance_workers = 2;
SET sift.test_par_workers = 0;
SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
SELECT busy FROM sift.maintain('events_scope') \gset
SELECT 'parallel full refresh',
	NOT :'busy'::bool,
	current_setting('sift.test_par_workers')::int > 0 AS used_workers,
	s.full > 0 AS full_rebuild,
	s.last_mode = 'parallel' AS par_mode,
	s.merge_peak_bytes BETWEEN 1 AND 64 * 1024 * 1024 AS bounded_mem,
	NOT EXISTS (SELECT FROM pg_ls_tmpdir()) AS tmpdir_clean,
	pg_temp.derived_same(:'q') AS agg_parity,
	pg_temp.derived_same(:'top_q', true) AS topk_parity,
	pg_temp.derived_uses(pg_temp.derived_plan(:'q'), 'events_scope') AS uses_scope
FROM sift._test_f2_scope_build_stats(false) s;

-- Progress telemetry records worker launch and clean phases for the refresh.
SELECT 'parallel progress',
	max(launched) > 0 AS launched_workers,
	bool_or(phase_id = 'scan') AS saw_scan,
	bool_or(phase_id = 'write') AS saw_write,
	bool_or(phase_id = 'publish') AS saw_publish
FROM sift.resource_usage()
WHERE source = 'last' AND scope = 'aggregate';

-- 2. Serial fallback when max_parallel_maintenance_workers = 0.
TRUNCATE members;
INSERT INTO members SELECT i, (i - 1) / 4 + 1 FROM generate_series(1, 400) i;
VACUUM (FREEZE, ANALYZE) members;
SET max_parallel_maintenance_workers = 0;
SET sift.test_par_workers = 0;
SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
SELECT busy FROM sift.maintain('events_scope') \gset
SELECT 'serial fallback',
	NOT :'busy'::bool,
	current_setting('sift.test_par_workers')::int = 0 AS no_workers,
	s.full > 0 AS full_rebuild,
	s.last_mode = 'build' AS serial_mode,
	pg_temp.derived_same(:'q') AS agg_parity,
	pg_temp.derived_same(:'top_q', true) AS topk_parity,
	pg_temp.derived_uses(pg_temp.derived_plan(:'q'), 'events_scope') AS uses_scope
FROM sift._test_f2_scope_build_stats(false) s;

-- 3. Async initial build via sift.maintain() also runs in parallel when workers are available.
CREATE INDEX events_scope_async ON events USING sift_scope (member, day)
	WITH (base = 'events_base', pairs = 'members(member, grp)', dims = 'kind',
		measures = 'score', ring_cols = 'id, kind, score', topk = '16',
		refresh = 'manual', populate = 'async')
	WHERE active;
SET max_parallel_maintenance_workers = 2;
SET sift.test_par_workers = 0;
SELECT last_mode FROM sift._test_f2_scope_build_stats(true) \gset
SELECT busy FROM sift.maintain('events_scope_async') \gset
SELECT 'async initial parallel',
	NOT :'busy'::bool,
	current_setting('sift.test_par_workers')::int > 0 AS used_workers,
	s.last_mode = 'parallel' AS par_mode,
	s.merge_peak_bytes BETWEEN 1 AND 64 * 1024 * 1024 AS bounded_mem,
	NOT EXISTS (SELECT FROM pg_ls_tmpdir()) AS tmpdir_clean,
	pg_temp.derived_same(:'q') AS agg_parity
FROM sift._test_f2_scope_build_stats(false) s;

SELECT 'check',
	NOT EXISTS (SELECT FROM sift.check('events_scope', true)),
	NOT EXISTS (SELECT FROM sift.check('events_scope_async', true));

-- 4. Checkpoint diff reconciliation (with test_scope_no_checkpoint_diff off).
RESET sift.test_scope_no_checkpoint_diff;
TRUNCATE members;
INSERT INTO members SELECT i, ((i - 1) / 4 + 1) % 100 + 1 FROM generate_series(1, 400) i;
VACUUM (FREEZE, ANALYZE) members;
SELECT 'checkpoint diff',
	NOT busy,
	pg_temp.derived_same(:'q') AS agg_parity
FROM sift.maintain('events_scope');

DROP TABLE events, members;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
