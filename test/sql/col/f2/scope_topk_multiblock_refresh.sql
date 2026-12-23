-- Regression for P0 Format 2.5 sift_scope incremental refresh:
--   XX001: scope ring crosses its key block (sift_scope_topk_read_blocks)
-- Covers:
--   1. Streaming merge refresh when fresh.hdr.nkeys > SIFT_SCOPE_KEY_BLOCK (256)
--      so fresh.topk uses SIFT_SEC_TOPK_BLOCKS (sec_cursor_wrap must not wrap it).
--   2. Fallback rebuild followed by incremental refresh touching > 256 keys.
--   3. Patch refresh (sift_refresh_try_patch) when patched.hdr.nkeys > 256 so
--      sift_scope_topk_append_blocks reads a multi-block pat_topk safely.
\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET TimeZone = 'UTC';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '32MB';
SET sift.async_maintenance = off;
SET sift.agg_force = on;
SET sift.test_limits = 'f2_granule_rows=64';

-- ============================================================================
-- Part 1: 320-key scope (> 256 SIFT_SCOPE_KEY_BLOCK) -> full streaming merge
--         refresh + fallback rebuild -> subsequent incremental refresh
-- ============================================================================
CREATE TABLE mb_pairs (
	member_id int NOT NULL,
	scope_key int NOT NULL,
	PRIMARY KEY (member_id, scope_key)
) WITH (autovacuum_enabled = false);

INSERT INTO mb_pairs
SELECT k, k FROM generate_series(1, 320) k;

CREATE TABLE mb_facts (
	id int NOT NULL,
	member_id int NOT NULL,
	event_day date NOT NULL,
	kind int NOT NULL,
	metric int NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX mb_facts_base ON mb_facts
	USING sift_col (id, member_id, event_day, kind, metric)
	WITH (key_order = 'member_id, event_day', preagg = 'off', track_changes = 'ctid');

INSERT INTO mb_facts
SELECT g, ((g - 1) % 320) + 1, DATE '2025-01-01' + ((g - 1) % 30), g % 4, g % 100
FROM generate_series(1, 960) g;

SELECT status FROM sift.maintain('mb_facts_base'::regclass) \g /dev/null
ANALYZE mb_facts, mb_pairs;

CREATE INDEX mb_scope ON mb_facts USING sift_scope (member_id, event_day)
	WITH (base = 'mb_facts_base', pairs = 'mb_pairs(member_id, scope_key)',
		  dims = 'kind', measures = 'metric', ring_cols = 'id, metric',
		  topk = '16', refresh = 'manual');

CREATE FUNCTION pg_temp.check_mb(label text, k int) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	q_agg text;
	q_top_day text;
	q_top_metric text;
BEGIN
	q_agg := format(
		'SELECT kind, count(*), sum(metric), min(metric), max(metric) '
		'FROM mb_facts WHERE member_id IN (SELECT member_id FROM mb_pairs WHERE scope_key = %s) '
		'GROUP BY kind', k);
	q_top_day := format(
		'SELECT id, member_id, event_day, kind, metric '
		'FROM mb_facts WHERE member_id IN (SELECT member_id FROM mb_pairs WHERE scope_key = %s) '
		'ORDER BY event_day DESC, id DESC LIMIT 8', k);
	q_top_metric := format(
		'SELECT id, member_id, event_day, kind, metric '
		'FROM mb_facts WHERE member_id IN (SELECT member_id FROM mb_pairs WHERE scope_key = %s) '
		'ORDER BY metric DESC, id DESC LIMIT 8', k);
	RETURN format('%s|k=%s|agg=%s|top_day=%s|top_metric=%s',
				  label, k,
				  pg_temp.derived_same(q_agg),
				  pg_temp.derived_same(q_top_day, true),
				  pg_temp.derived_same(q_top_metric, true));
END $$;

SELECT 'init', count(*) = 0 AS check_clean FROM sift.check('mb_scope', true);

-- Refresh 1: touch all 320 keys (> SIFT_SCOPE_KEY_BLOCK = 256) so fresh.topk
-- uses SIFT_SEC_TOPK_BLOCKS and assemble.c enters the streaming merge loop.
INSERT INTO mb_facts
SELECT 10000 + g, ((g - 1) % 320) + 1, DATE '2025-02-01' + ((g - 1) % 28), g % 4, (g % 80) + 20
FROM generate_series(1, 320) g;

SELECT status FROM sift.maintain('mb_facts_base'::regclass) \g /dev/null
SELECT 'inc1', status FROM sift.maintain('mb_scope'::regclass);
SELECT 'inc1_check', count(*) = 0 AS check_clean FROM sift.check('mb_scope', true);
SELECT pg_temp.check_mb('inc1', 1);
SELECT pg_temp.check_mb('inc1', 256);
SELECT pg_temp.check_mb('inc1', 257);
SELECT pg_temp.check_mb('inc1', 320);

-- Force a full rebuild (REINDEX) then run another multi-block incremental refresh
-- touching > 256 keys (mirrors prod fallback rebuild -> incremental refresh).
REINDEX INDEX mb_scope;
SELECT 'reindex_check', count(*) = 0 AS check_clean FROM sift.check('mb_scope', true);

INSERT INTO mb_facts
SELECT 20000 + g, ((g - 1) % 320) + 1, DATE '2025-03-01' + ((g - 1) % 28), (g + 1) % 4, (g % 90) + 50
FROM generate_series(1, 320) g;

SELECT status FROM sift.maintain('mb_facts_base'::regclass) \g /dev/null
SELECT 'inc2', status FROM sift.maintain('mb_scope'::regclass);
SELECT 'inc2_check', count(*) = 0 AS check_clean FROM sift.check('mb_scope', true);
SELECT pg_temp.check_mb('inc2', 1);
SELECT pg_temp.check_mb('inc2', 256);
SELECT pg_temp.check_mb('inc2', 257);
SELECT pg_temp.check_mb('inc2', 320);

-- ============================================================================
-- Part 2: 4300-key scope with 260 dirty keys (> 256, < nkeys/16) to exercise
--         sift_refresh_try_patch -> sift_scope_topk_append_blocks on multi-block pat_topk
-- ============================================================================
CREATE TABLE pat_pairs (
	member_id int NOT NULL,
	scope_key int NOT NULL,
	PRIMARY KEY (member_id, scope_key)
) WITH (autovacuum_enabled = false);

INSERT INTO pat_pairs
SELECT k, k FROM generate_series(1, 4300) k;

CREATE TABLE pat_facts (
	id int NOT NULL,
	member_id int NOT NULL,
	event_day date NOT NULL,
	metric int NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX pat_facts_base ON pat_facts
	USING sift_col (id, member_id, event_day, metric)
	WITH (key_order = 'member_id, event_day', preagg = 'off', track_changes = 'ctid');

INSERT INTO pat_facts
SELECT g, g, DATE '2025-01-01' + (g % 28), g % 100
FROM generate_series(1, 4300) g;

SELECT status FROM sift.maintain('pat_facts_base'::regclass) \g /dev/null
ANALYZE pat_facts, pat_pairs;

CREATE INDEX pat_scope ON pat_facts USING sift_scope (member_id, event_day)
	WITH (base = 'pat_facts_base', pairs = 'pat_pairs(member_id, scope_key)',
		  measures = 'metric', ring_cols = 'id, metric',
		  topk = '8', refresh = 'manual');

INSERT INTO pat_facts
SELECT 50000 + g, g, DATE '2025-02-01' + (g % 28), (g % 50) + 100
FROM generate_series(1, 260) g;

SELECT status FROM sift.maintain('pat_facts_base'::regclass) \g /dev/null
SELECT 'pat_inc', status FROM sift.maintain('pat_scope'::regclass);
SELECT 'pat_check', count(*) = 0 AS check_clean FROM sift.check('pat_scope', true);

SELECT 'pat_parity_k1', pg_temp.derived_same(
	'SELECT id, member_id, event_day, metric FROM pat_facts '
	'WHERE member_id IN (SELECT member_id FROM pat_pairs WHERE scope_key = 1) '
	'ORDER BY event_day DESC, id DESC LIMIT 4', true);
SELECT 'pat_parity_k260', pg_temp.derived_same(
	'SELECT id, member_id, event_day, metric FROM pat_facts '
	'WHERE member_id IN (SELECT member_id FROM pat_pairs WHERE scope_key = 260) '
	'ORDER BY event_day DESC, id DESC LIMIT 4', true);
SELECT 'pat_parity_k4300', pg_temp.derived_same(
	'SELECT id, member_id, event_day, metric FROM pat_facts '
	'WHERE member_id IN (SELECT member_id FROM pat_pairs WHERE scope_key = 4300) '
	'ORDER BY event_day DESC, id DESC LIMIT 4', true);

DROP TABLE pat_facts, pat_pairs, mb_facts, mb_pairs CASCADE;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
