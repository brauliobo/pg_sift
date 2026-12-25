-- Regression for incremental sift_scope refresh under tight maintenance_work_mem:
--   1. Run cuts stay enabled during incremental refresh (b->mask != NULL and
--      b->spec.slice_base > 0), preventing unbounded acc_cx growth and per-granule
--      L1 eviction / L2 spill thrash.
--   2. Build-end L1 coalescing preserves part_gen alignment for SIFT_L1_FULL_SHAPE
--      nodes so same-part-gen fragments from run cuts coalesce without merging
--      across part generations.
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
SET sift.async_maintenance = off;
SET sift.agg_force = on;

CREATE TABLE rc_pairs (
	member_id int NOT NULL,
	scope_key int NOT NULL,
	PRIMARY KEY (member_id, scope_key)
) WITH (autovacuum_enabled = false);

-- 150 keys, 100 members, ~20x fanout
INSERT INTO rc_pairs
SELECT e, 1 + ((e * 13 + k * 7) % 150)
FROM generate_series(1, 100) e, generate_series(0, 19) k
ON CONFLICT DO NOTHING;

CREATE TABLE rc_facts (
	id int NOT NULL,
	member_id int NOT NULL,
	event_day date NOT NULL,
	d1 int NOT NULL,
	d2 int NOT NULL,
	val1 double precision NOT NULL,
	val2 double precision NOT NULL
) WITH (autovacuum_enabled = false);

-- Initial 1 granule (8,000 rows) under normal maintenance_work_mem -> 150 L1 nodes (1/key)
INSERT INTO rc_facts
SELECT g, 1 + ((g - 1) % 100), DATE '2024-01-01' + (g % 365), g % 6, g % 12,
	   (1 + (g % 50))::float8, (1 + (g % 20))::float8
FROM generate_series(1, 8000) g;

SET maintenance_work_mem = '64MB';
CREATE INDEX rc_facts_base ON rc_facts
	USING sift_col (id, member_id, event_day, d1, d2, val1, val2)
	WITH (key_order = 'member_id, event_day', preagg = 'off');

CREATE INDEX rc_scope ON rc_facts USING sift_scope (member_id, event_day)
	WITH (base = 'rc_facts_base', pairs = 'rc_pairs(member_id, scope_key)',
		  dims = 'd1, d2', measures = 'val1, val2', refresh = 'manual');

SELECT 'init_check', count(*) = 0 AS clean FROM sift.check('rc_scope', true);
SELECT 'init_l1', nkeys, l1_nodes FROM sift.scope_stats('rc_scope');

-- Delta 1: 2 granules (16,000 rows) refreshed under tight maintenance_work_mem = 1MB
INSERT INTO rc_facts
SELECT 100000 + g, 1 + ((g - 1) % 100), DATE '2025-01-01' + (g % 365), g % 6, g % 12,
	   (1 + (g % 50))::float8, (1 + (g % 20))::float8
FROM generate_series(1, 16000) g;

SELECT status FROM sift.maintain('rc_facts_base'::regclass) \g /dev/null
SET maintenance_work_mem = '1MB';
SELECT 'inc1', status FROM sift.maintain('rc_scope'::regclass);
SELECT 'inc1_check', count(*) = 0 AS clean FROM sift.check('rc_scope', true);
SELECT 'inc1_l1_bounded', nkeys = 150 AND l1_nodes <= 340 AS ok FROM sift.scope_stats('rc_scope');

SELECT 'inc1_parity_all', pg_temp.derived_same(
	'SELECT d1, count(*), round(sum(val1)::numeric, 4), round(sum(val2)::numeric, 4) '
	'FROM rc_facts WHERE member_id IN (SELECT member_id FROM rc_pairs WHERE scope_key = 42) '
	'GROUP BY d1');
SELECT 'inc1_parity_month', pg_temp.derived_same(
	'SELECT d2, count(*), round(sum(val1)::numeric, 4) '
	'FROM rc_facts WHERE member_id IN (SELECT member_id FROM rc_pairs WHERE scope_key = 7) '
	'AND event_day >= DATE ''2025-03-01'' AND event_day < DATE ''2025-04-01'' '
	'GROUP BY d2');

-- Delta 2: another 2 granules in a new part generation under 1MB maintenance_work_mem
INSERT INTO rc_facts
SELECT 200000 + g, 1 + ((g - 1) % 100), DATE '2025-06-01' + (g % 180), g % 6, g % 12,
	   (2 + (g % 40))::float8, (1 + (g % 15))::float8
FROM generate_series(1, 16000) g;

SELECT status FROM sift.maintain('rc_facts_base'::regclass) \g /dev/null
SELECT 'inc2', status FROM sift.maintain('rc_scope'::regclass);
SELECT 'inc2_check', count(*) = 0 AS clean FROM sift.check('rc_scope', true);
SELECT 'inc2_l1_bounded', nkeys = 150 AND l1_nodes <= 490 AS ok FROM sift.scope_stats('rc_scope');
SELECT 'inc2_parity_all', pg_temp.derived_same(
	'SELECT d1, count(*), round(sum(val1)::numeric, 4), round(sum(val2)::numeric, 4) '
	'FROM rc_facts WHERE member_id IN (SELECT member_id FROM rc_pairs WHERE scope_key = 42) '
	'GROUP BY d1');
SELECT 'inc2_parity_day', pg_temp.derived_same(
	'SELECT d1, count(*), round(sum(val1)::numeric, 4) '
	'FROM rc_facts WHERE member_id IN (SELECT member_id FROM rc_pairs WHERE scope_key = 133) '
	'AND event_day >= DATE ''2025-07-05'' AND event_day <= DATE ''2025-07-20'' '
	'GROUP BY d1');

DROP TABLE rc_facts, rc_pairs CASCADE;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
