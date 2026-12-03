-- Format 2 CIC lifecycle invariants:
-- 1) Fresh CREATE INDEX and CREATE INDEX CONCURRENTLY initialize FSM swept_start != 0
--    so a clean build never triggers a full orphan sweep while holding locks.
-- 2) 0-change CIC Phase 2 triggers zero-recompression fast-flip (last_mode='fast_flip',
--    0 granules/cubes/rows decoded, prebuilt=1/0/0) with bit-exact parity and clean sift.check.
-- 3) CODED_MEM (text member) and MULTISET scopes skip Phase 1 prebuild so Phase 1 never
--    builds a summary that Phase 2 patchable() would unconditionally discard.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.test_create_format1 = off;

CREATE FUNCTION _swept_start(regclass) RETURNS int8
	AS 'pg_sift', 'sift_test_f2_swept_start' LANGUAGE C STRICT;
CREATE FUNCTION _swept_current(regclass) RETURNS bool
	AS 'pg_sift', 'sift_test_f2_swept_current' LANGUAGE C STRICT;
CREATE FUNCTION _tail_held_sre() RETURNS bool
	AS 'pg_sift', 'sift_test_f2_build_tail_held_sre' LANGUAGE C STRICT;
CREATE FUNCTION _fast_flip_stats(reset bool, OUT flips int8, OUT spans_copied int8, OUT bytes_copied int8) RETURNS record
	AS 'pg_sift', 'sift_test_f2_fast_flip_stats' LANGUAGE C STRICT;

CREATE TABLE entity_groups (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);
INSERT INTO entity_groups
SELECT e, 1 + (e * 31 + j * 13) % 24
FROM generate_series(1, 600) e, generate_series(0, 2) j
WHERE j <= e % 3
ON CONFLICT DO NOTHING;

CREATE TABLE facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date timestamptz NOT NULL,
	metrics int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO facts
SELECT i, 1 + (i * 7919) % 600,
       timestamptz '2026-01-01' + i * interval '7 minutes',
       i % 1000
FROM generate_series(1, 24000) i;

-- 1. Fresh non-concurrent build sets swept_start to current server_start (nonzero).
SET max_parallel_maintenance_workers = 0;
SELECT (sift._test_f2_scope_build_stats(true)).last_mode IS NOT NULL AS reset_ref;
CREATE INDEX facts_ref ON facts USING sift_col (id, entity_id, event_date, metrics)
	WITH (scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)', track_changes = 'ctid');
SELECT granules AS ref_granules FROM sift._test_f2_scope_build_stats(true) \gset
SELECT _swept_start('facts_ref') <> 0 AS ref_swept_nonzero,
       _swept_current('facts_ref') AS ref_swept_current;

-- 2. 0-change CIC Phase 2 triggers fast-flip: 0 Phase-2 granules/recompressions, zero-copy in-place flip.
SELECT (_fast_flip_stats(true)).flips >= 0 AS reset_flip_ok;
CREATE INDEX CONCURRENTLY facts_cic ON facts USING sift_col (id, entity_id, event_date, metrics)
	WITH (scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)', track_changes = 'ctid');
SELECT _swept_start('facts_cic') <> 0 AS cic_swept_nonzero,
       _swept_current('facts_cic') AS cic_swept_current,
       NOT _tail_held_sre() AS tail_before_sre;
SELECT last_mode,
       "full" = 0 AND parts = 0 AND dirty = 0 AND combined = 0 AS no_rewrite_refresh,
       granules = :ref_granules AS zero_phase2_granules,
       scope_validated_calls = 1 AS validated_once
FROM sift._test_f2_scope_build_stats(true);
SELECT flips = 1 AND spans_copied = 0 AND bytes_copied = 0 AS zero_copy_inplace_flip
FROM _fast_flip_stats(true);
SELECT substring(sift._test_f2_scope_info('facts_cic', 0) FROM 'prebuilt=[0-9/]+') AS prebuilt_counts,
       sift._test_f2_scope_current('facts_cic', 0) AS scope_current;
-- Compare every key's cubes and top-k rings against non-concurrent build AND heap join.
SELECT (SELECT array_agg(k ORDER BY scope_key) FROM sift._test_f2_scope_keys('facts_cic', 0) k)
     = (SELECT array_agg(k ORDER BY scope_key) FROM sift._test_f2_scope_keys('facts_ref', 0) k) AS bit_exact_keys,
       sift._test_f2_scope_latest('facts_cic', 0, 1, 10)
     = sift._test_f2_scope_latest('facts_ref', 0, 1, 10) AS bit_exact_latest;
SELECT count(*) = 0 AS cube_parity
FROM sift._test_f2_scope_keys('facts_cic', 0) k
FULL JOIN (
	SELECT g.group_id AS scope_key, count(*) AS rows, ARRAY[sum(f.id), sum(f.metrics)]::float8[] AS sums
	FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id
	GROUP BY 1
) b USING (scope_key)
WHERE k.rows IS DISTINCT FROM b.rows OR k.sums IS DISTINCT FROM b.sums;
SELECT count(*) = 0 AS check_clean FROM sift.check('facts_cic', true, 50);

-- 3. CODED_MEM (text member) skips Phase 1 prebuild (built once in Phase 2, not twice).
CREATE TABLE entities_txt (
	entity_code text NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_code, group_id)
) WITH (autovacuum_enabled = false);
INSERT INTO entities_txt
SELECT 'e-' || lpad(e::text, 4, '0'), 1 + e % 12
FROM generate_series(1, 200) e;

CREATE TABLE facts_txt (
	id int PRIMARY KEY,
	entity_code text NOT NULL,
	event_date timestamptz NOT NULL,
	metrics int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO facts_txt
SELECT i, 'e-' || lpad((1 + i % 200)::text, 4, '0'),
       timestamptz '2026-02-01' + i * interval '5 minutes',
       i % 500
FROM generate_series(1, 8000) i;

SET max_parallel_maintenance_workers = 0;
SELECT (sift._test_f2_scope_build_stats(true)).last_mode IS NOT NULL AS reset_txt_ref;
CREATE INDEX facts_txt_ref ON facts_txt USING sift_col (id, entity_code, event_date, metrics)
	WITH (scope = 'group_id: entity_code -> entities_txt(entity_code, group_id)', track_changes = 'ctid');
SELECT granules AS ref_txt_granules FROM sift._test_f2_scope_build_stats(true) \gset

CREATE INDEX CONCURRENTLY facts_txt_cic ON facts_txt USING sift_col (id, entity_code, event_date, metrics)
	WITH (scope = 'group_id: entity_code -> entities_txt(entity_code, group_id)', track_changes = 'ctid');
SELECT granules = :ref_txt_granules AS coded_mem_single_build,
       last_mode = 'build' AS coded_mem_built_once
FROM sift._test_f2_scope_build_stats(true);
SELECT count(*) = 0 AS coded_mem_check_clean FROM sift.check('facts_txt_cic', true, 50);

-- 4. MULTISET (non-unique pairs) skips Phase 1 prebuild (built once in Phase 2, not twice).
CREATE TABLE entity_groups_ms (
	entity_id int NOT NULL,
	group_id int NOT NULL
) WITH (autovacuum_enabled = false);
CREATE INDEX entity_groups_ms_bt ON entity_groups_ms (entity_id, group_id);
INSERT INTO entity_groups_ms
SELECT e, 1 + e % 10 FROM generate_series(1, 200) e
UNION ALL
SELECT e, 1 + e % 10 FROM generate_series(1, 40) e;

CREATE TABLE facts_ms (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date timestamptz NOT NULL,
	metrics int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO facts_ms
SELECT i, 1 + i % 200,
       timestamptz '2026-03-01' + i * interval '5 minutes',
       i % 500
FROM generate_series(1, 8000) i;

SELECT (sift._test_f2_scope_build_stats(true)).last_mode IS NOT NULL AS reset_ms_ref;
CREATE INDEX facts_ms_ref ON facts_ms USING sift_col (id, entity_id, event_date, metrics)
	WITH (scope = 'group_id: entity_id -> entity_groups_ms(entity_id, group_id)', track_changes = 'ctid');
SELECT granules AS ref_ms_granules FROM sift._test_f2_scope_build_stats(true) \gset

CREATE INDEX CONCURRENTLY facts_ms_cic ON facts_ms USING sift_col (id, entity_id, event_date, metrics)
	WITH (scope = 'group_id: entity_id -> entity_groups_ms(entity_id, group_id)', track_changes = 'ctid');
SELECT granules = :ref_ms_granules AS multiset_single_build,
       last_mode = 'build' AS multiset_built_once
FROM sift._test_f2_scope_build_stats(true);
SELECT count(*) = 0 AS multiset_check_clean FROM sift.check('facts_ms_cic', true, 50);
RESET max_parallel_maintenance_workers;

DROP TABLE facts, entity_groups, facts_txt, entities_txt, facts_ms, entity_groups_ms;
DROP FUNCTION _swept_start(regclass), _swept_current(regclass), _tail_held_sre(), _fast_flip_stats(bool);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
