-- Regression for Format 2.5 native v3 partition cubes across SEC_SCOPE_DELTA_JOURNAL
-- writes, merges, compaction under tight maintenance_work_mem (run cuts), and
-- subsequent L2 merge:
--   1. A single-part key promoted to multi-part (SIFT_L2_PART_LOCAL) inside
--      SEC_SCOPE_DELTA_JOURNAL must emit SEC_SCOPE_KEY_PART_ROUTE + SEC_SCOPE_PART_CUBES.
--   2. Compacting delta_overlay back into the base SCT2 ver 6 tree must preserve
--      native v3 partition cubes for untouched overlay keys so a subsequent refresh
--      touching that key never fails with "scope join L2 merge: damaged native v3
--      partition cubes".
--   3. Touching a key already present in delta_overlay during compaction must plan
--      and join against delta_overlay rather than the stale base root (no lost rows).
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

CREATE TABLE v3dj_pairs (
	member_id int NOT NULL,
	scope_key int NOT NULL,
	PRIMARY KEY (member_id, scope_key)
) WITH (autovacuum_enabled = false);

-- 100 keys: all in P1 (1..100); keys 50 and 60 also span P2 (150, 160) and P3 (250, 260);
-- keys 1..30 also span P3 (201..230).
INSERT INTO v3dj_pairs SELECT k, k FROM generate_series(1, 100) k;
INSERT INTO v3dj_pairs VALUES (150, 50), (250, 50), (160, 60), (260, 60);
INSERT INTO v3dj_pairs SELECT 200 + k, k FROM generate_series(1, 30) k;

CREATE TABLE v3dj_facts (
	id int NOT NULL,
	member_id int NOT NULL,
	event_day date NOT NULL,
	d1 int NOT NULL,
	d2 int NOT NULL,
	val1 double precision NOT NULL,
	val2 double precision NOT NULL
) WITH (autovacuum_enabled = false);

SET maintenance_work_mem = '64MB';
CREATE INDEX v3dj_col ON v3dj_facts
	USING sift_col (id, member_id, event_day, d1, d2, val1, val2)
	WITH (key_order = 'member_id, event_day', preagg = 'off');

SELECT 'split', sift._test_f2_split_many('v3dj_col', 1, NULL, 2, 100) = 2;

-- Batch 1: populate P1 (members 1..100) + anchor rows in P2 and P3 so all 3 parts exist
INSERT INTO v3dj_facts
SELECT g, 1 + ((g - 1) % 100), DATE '2024-01-01' + (g % 30), g % 4, g % 8,
	   (1 + (g % 10))::float8, (1 + (g % 5))::float8
FROM generate_series(1, 5000) g;
INSERT INTO v3dj_facts VALUES
	(90001, 199, DATE '2024-01-01', 0, 0, 1.0, 1.0),
	(90002, 299, DATE '2024-01-01', 0, 0, 1.0, 1.0);
SELECT bool_or(sift._test_f2_slab_flush('v3dj_col', part_id, key_lo))
FROM sift._test_f2_partitions('v3dj_col') WHERE has_slab \g /dev/null

CREATE INDEX v3dj_scope ON v3dj_facts USING sift_scope (member_id, event_day)
	WITH (base = 'v3dj_col', pairs = 'v3dj_pairs(member_id, scope_key)',
		  dims = 'd1, d2', measures = 'val1, val2', refresh = 'manual');

SELECT 'init_check', count(*) = 0 AS clean FROM sift.check('v3dj_scope', true);

-- Batch 2: small delta (key 50 in P2, 1% < 15%) -> SEC_SCOPE_DELTA_JOURNAL promotes key 50 to SIFT_L2_PART_LOCAL
INSERT INTO v3dj_facts
SELECT 100000 + g, 150, DATE '2024-02-01' + (g % 28), g % 4, g % 8,
	   (2 + (g % 10))::float8, (1 + (g % 7))::float8
FROM generate_series(1, 200) g;
SELECT bool_or(sift._test_f2_slab_flush('v3dj_col', part_id, key_lo))
FROM sift._test_f2_partitions('v3dj_col') WHERE has_slab \g /dev/null

SET maintenance_work_mem = '1MB';
SELECT 'b2_dj1', status FROM sift.maintain('v3dj_scope'::regclass);
SELECT 'b2_check', count(*) = 0 AS clean FROM sift.check('v3dj_scope', true);
SELECT 'b2_parity_k50', pg_temp.derived_same(
	'SELECT d1, count(*), round(sum(val1)::numeric, 4), round(sum(val2)::numeric, 4) '
	'FROM v3dj_facts WHERE member_id IN (SELECT member_id FROM v3dj_pairs WHERE scope_key = 50) '
	'GROUP BY d1');

-- Batch 3: second small delta (key 60 in P2) -> merges into delta journal preserving key 50's part_cubes
INSERT INTO v3dj_facts
SELECT 150000 + g, 160, DATE '2024-02-10' + (g % 18), g % 4, g % 8,
	   (3 + (g % 10))::float8, (2 + (g % 5))::float8
FROM generate_series(1, 200) g;
SELECT bool_or(sift._test_f2_slab_flush('v3dj_col', part_id, key_lo))
FROM sift._test_f2_partitions('v3dj_col') WHERE has_slab \g /dev/null

SELECT 'b3_dj2', status FROM sift.maintain('v3dj_scope'::regclass);
SELECT 'b3_check', count(*) = 0 AS clean FROM sift.check('v3dj_scope', true);
SELECT 'b3_parity_k50_k60', pg_temp.derived_same(
	'SELECT p.scope_key, f.d1, count(*), round(sum(f.val1)::numeric, 4) '
	'FROM v3dj_facts f JOIN v3dj_pairs p ON p.member_id = f.member_id '
	'WHERE p.scope_key IN (50, 60) GROUP BY p.scope_key, f.d1');

-- Batch 4: 30% dirty keys (1..30 in P3) under 1MB maintenance_work_mem -> compacts delta_overlay
-- and must emit native v3 part_cubes for untouched overlay keys 50 and 60
INSERT INTO v3dj_facts
SELECT 200000 + g, 201 + ((g - 1) % 30), DATE '2024-03-01' + (g % 30), g % 4, g % 8,
	   (1 + (g % 12))::float8, (1 + (g % 6))::float8
FROM generate_series(1, 4000) g;
SELECT bool_or(sift._test_f2_slab_flush('v3dj_col', part_id, key_lo))
FROM sift._test_f2_partitions('v3dj_col') WHERE has_slab \g /dev/null

SELECT 'b4_compact', status FROM sift.maintain('v3dj_scope'::regclass);
SELECT 'b4_check', count(*) = 0 AS clean FROM sift.check('v3dj_scope', true);
SELECT 'b4_v3_routes_exact',
	   part_local_keys = 32 AND key_route_bytes = 32 + 32 * 2 * 24 AS ok
FROM sift._test_f2_scope_v3_info('v3dj_scope'::regclass, 0);

-- Batch 5: touch key 50 in P3 -> triggers scope join L2 merge over native v3 partition cubes
INSERT INTO v3dj_facts
SELECT 300000 + g, 250, DATE '2024-04-01' + (g % 30), g % 4, g % 8,
	   (4 + (g % 10))::float8, (2 + (g % 6))::float8
FROM generate_series(1, 200) g;
SELECT bool_or(sift._test_f2_slab_flush('v3dj_col', part_id, key_lo))
FROM sift._test_f2_partitions('v3dj_col') WHERE has_slab \g /dev/null

SELECT 'b5_l2_merge', status FROM sift.maintain('v3dj_scope'::regclass);
SELECT 'b5_check', count(*) = 0 AS clean FROM sift.check('v3dj_scope', true);

-- Batch 6: touch key 50 AGAIN while already in delta_overlay -> compacts using overlay (no lost rows)
INSERT INTO v3dj_facts
SELECT 400000 + g, 250, DATE '2024-05-01' + (g % 30), g % 4, g % 8,
	   (5 + (g % 10))::float8, (3 + (g % 6))::float8
FROM generate_series(1, 200) g;
SELECT bool_or(sift._test_f2_slab_flush('v3dj_col', part_id, key_lo))
FROM sift._test_f2_partitions('v3dj_col') WHERE has_slab \g /dev/null

SELECT 'b6_recompact', status FROM sift.maintain('v3dj_scope'::regclass);
SELECT 'b6_check', count(*) = 0 AS clean FROM sift.check('v3dj_scope', true);
SELECT 'b6_parity_all', pg_temp.derived_same(
	'SELECT d1, count(*), round(sum(val1)::numeric, 4), round(sum(val2)::numeric, 4) '
	'FROM v3dj_facts WHERE member_id IN (SELECT member_id FROM v3dj_pairs WHERE scope_key = 50) '
	'GROUP BY d1');
SELECT 'b6_parity_month', pg_temp.derived_same(
	'SELECT d2, count(*), round(sum(val1)::numeric, 4) '
	'FROM v3dj_facts WHERE member_id IN (SELECT member_id FROM v3dj_pairs WHERE scope_key = 50) '
	'AND event_day >= DATE ''2024-04-01'' AND event_day < DATE ''2024-05-01'' '
	'GROUP BY d2');
SELECT 'b6_parity_day', pg_temp.derived_same(
	'SELECT count(*), round(sum(val1)::numeric, 4) '
	'FROM v3dj_facts WHERE member_id IN (SELECT member_id FROM v3dj_pairs WHERE scope_key = 50) '
	'AND event_day >= DATE ''2024-05-05'' AND event_day <= DATE ''2024-05-20''');

DROP TABLE v3dj_facts, v3dj_pairs CASCADE;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
