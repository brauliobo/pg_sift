-- Track F1: Zero-blackout live overlays, 506-row journal overflow, DUAL_EXCL DV mini-delta cache,
-- compaction zero-blackout, integer L1 member Blooms + ent_route part pruning, and deferred tail scope refresh.
\set ON_ERROR_STOP on
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET TimeZone = 'UTC';
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE FUNCTION f1_exec(q text, OUT bufs bigint, OUT src text) LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO j;
	bufs := coalesce((j->0->'Plan'->>'Shared Hit Blocks')::bigint, 0)
	      + coalesce((j->0->'Plan'->>'Shared Read Blocks')::bigint, 0);
	src := coalesce(
		j->0->'Plan'->>'Scope Source',
		j->0->'Plan'->'Plans'->0->>'Scope Source',
		'none'
	);
END $$;

CREATE FUNCTION f1_parity(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE a jsonb; b jsonb;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE format('SELECT coalesce(jsonb_agg(to_jsonb(r)), ''[]'') FROM (%s) r', q) INTO a;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE format('SELECT coalesce(jsonb_agg(to_jsonb(r)), ''[]'') FROM (%s) r', q) INTO b;
	PERFORM set_config('sift.enable_agg', 'on', true);
	IF a IS DISTINCT FROM b THEN
		RAISE NOTICE 'PARITY MISMATCH: on=% off=%', a, b;
		RETURN false;
	END IF;
	RETURN true;
END $$;

CREATE TABLE unrelated_tick (id int PRIMARY KEY) WITH (autovacuum_enabled = false);

-- ============================================================================
-- 1. A 600-row journal edit retains its records and a 1024-row pair edit refreshes incrementally
-- ============================================================================
CREATE TABLE dims (
	dim_id int PRIMARY KEY,
	cat_a  int NOT NULL,
	cat_b  int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO dims SELECT i, i % 7, i % 5 FROM generate_series(1, 1000) i;

CREATE TABLE dim_facts (
	id     int PRIMARY KEY,
	dim_id int NOT NULL,
	metric int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO dim_facts SELECT i, 1 + (i % 1000), i % 50 FROM generate_series(1, 4000) i;

CREATE INDEX dims_col ON dims USING sift_col (dim_id, cat_a, cat_b);
CREATE INDEX dim_facts_col ON dim_facts USING sift_col (id, dim_id, metric) WITH (connect = 'dim_id -> dims(dim_id)');
VACUUM (FREEZE, ANALYZE) dims, dim_facts;

-- Single-txn 600-row edit (> 506 single-page cap) must keep all 600 records across slots without trimming!
UPDATE dims SET cat_a = (cat_a + 1) % 7 WHERE dim_id <= 600;
SELECT records >= 600 AS f2_journal_kept_600,
       stamp = 'ok' AS f2_journal_not_trimmed,
       (SELECT count(*) = 0 FROM sift.check('dims_col', heapallindexed => true)) AS f2_journal_check_ok,
       f1_parity('SELECT d.cat_a, count(*) AS n, sum(f.metric) AS s FROM dim_facts f JOIN dims d ON d.dim_id = f.dim_id GROUP BY 1 ORDER BY 1') AS f2_journal_parity
FROM sift.col_connection_state('dims_col');

-- 1024-row single-txn entity_groups edit stays incremental (dirty refresh, NOT full rebuild)
CREATE TABLE entity_groups (
	entity_id int NOT NULL,
	group_id  int NOT NULL,
	excl_col  timestamptz
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX entity_groups_pk ON entity_groups (entity_id, group_id) WHERE excl_col IS NULL;

INSERT INTO entity_groups SELECT e, 1 + (e % 12), NULL FROM generate_series(1, 1200) e;

CREATE TABLE facts (
	id         bigint PRIMARY KEY,
	entity_id  int NOT NULL,
	event_date date NOT NULL,
	excl_col   timestamptz,
	metric_a   numeric(12,2) NOT NULL,
	metric_b   float8 NOT NULL,
	metric_c   int NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT i,
       1 + ((i * 7919) % 1200),
       DATE '2024-01-01' + ((i % 400) || ' days')::interval,
       CASE WHEN (i % 20) = 3 THEN TIMESTAMPTZ '2025-01-01 00:00:00+00' ELSE NULL END,
       (((i * 104729) % 100000) / 100.0)::numeric(12,2),
       (((i * 31) % 1000) / 10.0)::float8,
       1 + (i % 20)
FROM generate_series(1::bigint, 12000::bigint) i;

VACUUM (FREEZE, ANALYZE) facts, entity_groups;
CREATE INDEX facts_s ON facts USING sift_col (id, entity_id, event_date, excl_col, metric_a, metric_b, metric_c)
WITH (
	key_order = 'entity_id, event_date',
	scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)',
	track_changes = 'ctid'
);

SELECT (sift._test_f2_scope_build_stats(true))."full" >= 0 AS stats_reset_1;
UPDATE entity_groups SET group_id = 1 + ((group_id + 1) % 12) WHERE entity_id <= 1024;
SELECT sift._test_f2_scope_refresh('facts_s') >= 0 AS refreshed_1024;
SELECT "full" = 0 AS no_full_rebuild_1024,
       dirty >= 1 AS incremental_dirty_1024,
       f1_parity('SELECT eg.group_id, count(*) AS n, sum(f.metric_a) AS s FROM facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id WHERE eg.excl_col IS NULL GROUP BY 1 ORDER BY 1') AS parity_1024
FROM sift._test_f2_scope_build_stats(true);

-- ============================================================================
-- 2. >5,000 pending deletes in other partitions do NOT abort unrelated key queries
-- ============================================================================
CREATE TABLE part_groups (
	entity_id int NOT NULL,
	group_id  int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);
-- Partition 1 holds entities 1..100 (group 1); partitions 2..7 hold entities 1001..6800 (groups 2..7)
INSERT INTO part_groups SELECT e, 1 FROM generate_series(1, 100) e;
INSERT INTO part_groups SELECT e, 2 FROM generate_series(1001, 1800) e;
INSERT INTO part_groups SELECT e, 3 FROM generate_series(2001, 2800) e;
INSERT INTO part_groups SELECT e, 4 FROM generate_series(3001, 3800) e;
INSERT INTO part_groups SELECT e, 5 FROM generate_series(4001, 4800) e;
INSERT INTO part_groups SELECT e, 6 FROM generate_series(5001, 5800) e;
INSERT INTO part_groups SELECT e, 7 FROM generate_series(6001, 6800) e;

CREATE TABLE part_facts (
	id         bigint PRIMARY KEY,
	entity_id  int NOT NULL,
	event_date date NOT NULL,
	metric_a   int NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX part_facts_s ON part_facts USING sift_col (id, entity_id, event_date, metric_a)
WITH (
	key_order = 'entity_id, event_date',
	scope = 'group_id: entity_id -> part_groups(entity_id, group_id)',
	track_changes = 'ctid'
);
-- Split empty index into 7 entity_id partitions: (-inf,1000), [1000,2000), ..., [6000,+inf)
SELECT sift._test_f2_split_many('part_facts_s', 1, NULL, 6, 1000) = 6 AS split_7_parts;

INSERT INTO part_facts SELECT i, 1 + (i % 100), DATE '2025-01-01' + (i % 60), i % 100 FROM generate_series(1, 2000) i;
INSERT INTO part_facts SELECT 10000 + i, 1001 + (i % 800), DATE '2025-01-01' + (i % 60), i % 100 FROM generate_series(1, 2000) i;
INSERT INTO part_facts SELECT 20000 + i, 2001 + (i % 800), DATE '2025-01-01' + (i % 60), i % 100 FROM generate_series(1, 2000) i;
INSERT INTO part_facts SELECT 30000 + i, 3001 + (i % 800), DATE '2025-01-01' + (i % 60), i % 100 FROM generate_series(1, 2000) i;
INSERT INTO part_facts SELECT 40000 + i, 4001 + (i % 800), DATE '2025-01-01' + (i % 60), i % 100 FROM generate_series(1, 2000) i;
INSERT INTO part_facts SELECT 50000 + i, 5001 + (i % 800), DATE '2025-01-01' + (i % 60), i % 100 FROM generate_series(1, 2000) i;
INSERT INTO part_facts SELECT 60000 + i, 6001 + (i % 800), DATE '2025-01-01' + (i % 60), i % 100 FROM generate_series(1, 2000) i;
-- Refresh scope directly WITHOUT merging the 7 partitions
SELECT sift._test_f2_scope_refresh('part_facts_s') >= 0 AS part_facts_scope_ready;
SELECT partitions = 7 AS has_7_partitions FROM sift.status('part_facts_s');

-- Delete 850 rows in EACH of partitions 2..7 (= 5,100 pending deletes total > 4,096 old cap, staying unfolded!)
DELETE FROM part_facts WHERE id BETWEEN 10001 AND 10850;
DELETE FROM part_facts WHERE id BETWEEN 20001 AND 20850;
DELETE FROM part_facts WHERE id BETWEEN 30001 AND 30850;
DELETE FROM part_facts WHERE id BETWEEN 40001 AND 40850;
DELETE FROM part_facts WHERE id BETWEEN 50001 AND 50850;
DELETE FROM part_facts WHERE id BETWEEN 60001 AND 60850;

DO $$
DECLARE
	q text := 'SELECT count(*) AS n, sum(f.metric_a) AS s FROM part_facts f JOIN part_groups pg ON pg.entity_id = f.entity_id WHERE pg.group_id = 1';
	b bigint; s text;
BEGIN
	SELECT bufs, src INTO b, s FROM f1_exec(q);
	IF s <> 'Stored summary' THEN
		RAISE EXCEPTION '5100 pending deletes in other partitions aborted unrelated key: src=% bufs=%', s, b;
	END IF;
	IF NOT f1_parity(q) THEN
		RAISE EXCEPTION '5100 pending deletes parity mismatch';
	END IF;
END $$;
SELECT 'case2_pend_del_ok' AS case2;

-- ============================================================================
-- 3. DUAL_EXCL + excl_col IS NULL hits DV mini-delta cache across keys & xid ticks
-- ============================================================================
-- Fold ~20% deletes into DV on facts_s (2400 rows -> auto-folds into DV without refreshing scope)
DELETE FROM facts WHERE id % 5 = 0;

DO $$
DECLARE
	q1 text := 'SELECT count(*) AS n, sum(f.metric_a) AS s_a, round(avg(f.metric_b)::numeric, 4) AS a_b FROM facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id WHERE eg.group_id = 1 AND eg.excl_col IS NULL AND f.excl_col IS NULL';
	q2 text := 'SELECT count(*) AS n, sum(f.metric_a) AS s_a, round(avg(f.metric_b)::numeric, 4) AS a_b FROM facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id WHERE eg.group_id = 2 AND eg.excl_col IS NULL AND f.excl_col IS NULL';
	c_bufs bigint; w2_bufs bigint;
	c_src text; w2_src text;
BEGIN
	-- Query 1 populates per-part DV mini-delta cache (cold).
	-- Query 2 (different key!) MUST hit DV mini-delta cache!
	SELECT bufs, src INTO c_bufs, c_src FROM f1_exec(q1);
	SELECT bufs, src INTO w2_bufs, w2_src FROM f1_exec(q2);
	PERFORM set_config('test.f1_case3_warm', w2_bufs::text, false);
	IF c_src <> 'Stored summary' OR w2_src <> 'Stored summary' THEN
		RAISE EXCEPTION 'DUAL_EXCL + excl_col IS NULL fell back: q1=% q2=%', c_src, w2_src;
	END IF;
	IF w2_bufs > greatest(c_bufs / 3, 25) THEN
		RAISE EXCEPTION 'DUAL_EXCL + excl_col IS NULL bypassed DV mini-delta cache: cold_q1=% warm_q2=%', c_bufs, w2_bufs;
	END IF;
	IF NOT (f1_parity(q1) AND f1_parity(q2)) THEN
		RAISE EXCEPTION 'DUAL_EXCL + excl_col IS NULL parity mismatch';
	END IF;
END $$;
-- Advance XID in a separate committed transaction so the next read-only query stays MVCC-settled & cacheable
INSERT INTO unrelated_tick VALUES (1);
DO $$
DECLARE
	q3 text := 'SELECT count(*) AS n, sum(f.metric_a) AS s_a, round(avg(f.metric_b)::numeric, 4) AS a_b FROM facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id WHERE eg.group_id = 3 AND eg.excl_col IS NULL AND f.excl_col IS NULL';
	w2_bufs bigint := current_setting('test.f1_case3_warm')::bigint;
	w3_bufs bigint; w3_src text;
BEGIN
	SELECT bufs, src INTO w3_bufs, w3_src FROM f1_exec(q3);
	IF w3_src <> 'Stored summary' OR w3_bufs > greatest(w2_bufs + 4, 25) THEN
		RAISE EXCEPTION 'DUAL_EXCL + excl_col IS NULL missed DV mini-delta cache after xid tick: src=% bufs=% warm=%', w3_src, w3_bufs, w2_bufs;
	END IF;
	IF NOT f1_parity(q3) THEN
		RAISE EXCEPTION 'DUAL_EXCL + excl_col IS NULL post-tick parity mismatch';
	END IF;
END $$;
SELECT 'case3_dual_excl_dv_cache_ok' AS case3;

-- ============================================================================
-- 4. Compaction produces 0 fallback queries (SIFT_MK_COMPACT_PART refreshes scope synchronously)
-- ============================================================================
SET sift.test_limits = 'f2_granule_rows=512';
CREATE TABLE cmp_facts (
	id         bigint PRIMARY KEY,
	entity_id  int NOT NULL,
	event_date date NOT NULL,
	metric_a   int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO cmp_facts SELECT i, 1 + (i % 100), DATE '2025-01-01' + (i % 30), i % 50 FROM generate_series(1, 3000) i;
VACUUM (FREEZE, ANALYZE) cmp_facts;
CREATE INDEX cmp_facts_s ON cmp_facts USING sift_col (id, entity_id, event_date, metric_a)
WITH (
	key_order = 'entity_id, event_date',
	scope = 'group_id: entity_id -> part_groups(entity_id, group_id)',
	track_changes = 'ctid'
);
INSERT INTO cmp_facts SELECT 10000 + i, 1 + (i % 100), DATE '2025-02-01' + (i % 20), i % 50 FROM generate_series(1, 600) i;
SELECT sift.col_maintain('cmp_facts_s') IS NOT NULL AS maint_base;
DELETE FROM cmp_facts WHERE id <= 3000 AND id % 5 < 2;
SET sift.async_maintenance = on;
SELECT sift._test_maint_enqueue('cmp_facts_s', 2) IS NOT NULL AS fold_enq;
SELECT sift._test_maint_enqueue('cmp_facts_s', 3) IS NOT NULL AS compact_enq;
DO $$
DECLARE
	q text := 'SELECT count(*) AS n, sum(f.metric_a) AS s FROM cmp_facts f JOIN part_groups pg ON pg.entity_id = f.entity_id WHERE pg.group_id = 1';
	i int; b bigint; s text; fallbacks int := 0;
BEGIN
	FOR i IN 1..25 LOOP
		SELECT bufs, src INTO b, s FROM f1_exec(q);
		IF s <> 'Stored summary' THEN
			fallbacks := fallbacks + 1;
		END IF;
		IF NOT f1_parity(q) THEN
			RAISE EXCEPTION 'compaction live query parity mismatch at iter %', i;
		END IF;
		EXIT WHEN (SELECT pending FROM sift._test_maint_stats()) = 0 AND i >= 5;
		PERFORM pg_sleep(0.05);
	END LOOP;
	IF fallbacks > 0 THEN
		RAISE EXCEPTION 'compaction caused % fallback queries (scope_abandon fired!)', fallbacks;
	END IF;
END $$;
SET sift.async_maintenance = off;
SELECT 'case4_compaction_zero_blackout_ok' AS case4;

-- ============================================================================
-- 5. 1 integer-member edit without ent_month touches only its owning key/parts
-- ============================================================================
CREATE TABLE dim_groups (
	entity_id int NOT NULL,
	group_id  int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);
-- 12 groups x 50 scattered integer entities each (overlapping [lo, hi] ranges across all 12 groups)
INSERT INTO dim_groups SELECT e, 1 + (e % 12) FROM generate_series(1, 600) e;

CREATE TABLE dim_events (
	id         bigint PRIMARY KEY,
	entity_id  int NOT NULL,
	event_date date NOT NULL,
	dim_flag   bool NOT NULL,
	metric_a   int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO dim_events
SELECT i, 1 + ((i * 37) % 600), DATE '2025-01-01' + ((i % 180) || ' days')::interval, (i % 3 = 0), i % 100
FROM generate_series(1, 12000) i;
VACUUM (FREEZE, ANALYZE) dim_events, dim_groups;

-- key_order = 'event_date, entity_id' (NOT member-ordered!) and dim_flag bool (ndims > 0 -> disables ent_month!)
CREATE INDEX dim_events_s ON dim_events USING sift_col (id, entity_id, event_date, dim_flag, metric_a)
WITH (
	key_order = 'event_date, entity_id',
	scope = 'group_id: entity_id -> dim_groups(entity_id, group_id)',
	track_changes = 'ctid'
);

-- Edit 1 single integer member (entity 12: moves from group 1 to group 2)
UPDATE dim_groups SET group_id = 2 WHERE entity_id = 12 AND group_id = 1;

-- Cold (cache miss!) + warm point queries on BOTH edited group and unrelated group must use Stored summary!
DO $$
DECLARE
	q_edit text := 'SELECT f.dim_flag, count(*) AS n, sum(f.metric_a) AS s FROM dim_events f JOIN dim_groups dg ON dg.entity_id = f.entity_id WHERE dg.group_id = 1 GROUP BY 1 ORDER BY 1';
	q_other text := 'SELECT f.dim_flag, count(*) AS n, sum(f.metric_a) AS s FROM dim_events f JOIN dim_groups dg ON dg.entity_id = f.entity_id WHERE dg.group_id = 5 GROUP BY 1 ORDER BY 1';
	b1 bigint; s1 text; b2 bigint; s2 text; b3 bigint; s3 text;
BEGIN
	SELECT bufs, src INTO b1, s1 FROM f1_exec(q_edit);
	SELECT bufs, src INTO b2, s2 FROM f1_exec(q_edit);
	SELECT bufs, src INTO b3, s3 FROM f1_exec(q_other);
	IF s1 <> 'Stored summary' OR s2 <> 'Stored summary' OR s3 <> 'Stored summary' THEN
		RAISE EXCEPTION '1-member integer edit fell back: cold_edit=% warm_edit=% other=%', s1, s2, s3;
	END IF;
	IF NOT (f1_parity(q_edit) AND f1_parity(q_other)) THEN
		RAISE EXCEPTION '1-member integer edit parity mismatch';
	END IF;
END $$;

-- Refresh after 1 integer-member edit must NOT dirty all 12 keys (integer L1 Blooms!)
SELECT (sift._test_f2_scope_build_stats(true))."full" >= 0 AS stats_reset_5;
SELECT sift._test_f2_scope_refresh('dim_events_s', true) = 1 AS refreshed_5;
SELECT l1_flushes <= 4 AS int_bloom_selective_refresh,
       "full" = 0 AND dirty >= 1 AS int_edit_incremental
FROM sift._test_f2_scope_build_stats(true);
SELECT 'case5_int_edit_overlay_ok' AS case5;

-- ============================================================================
-- 6. Tail relocation defers scope refresh to once after all moves & keeps summary valid
-- ============================================================================
CREATE TABLE tail_facts (
	id         bigint PRIMARY KEY,
	entity_id  int NOT NULL,
	event_date date NOT NULL,
	metric_a   int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO tail_facts SELECT i, 1 + (i % 100), DATE '2025-01-01' + (i % 30), i % 50 FROM generate_series(1, 3000) i;
VACUUM (FREEZE, ANALYZE) tail_facts;
CREATE INDEX tail_facts_s ON tail_facts USING sift_col (id, entity_id, event_date, metric_a)
WITH (
	key_order = 'entity_id, event_date',
	scope = 'group_id: entity_id -> part_groups(entity_id, group_id)',
	track_changes = 'ctid'
);
-- Create multiple parts then delete most of the first part to create low free space for tail relocation
INSERT INTO tail_facts SELECT 10000 + i, 1 + (i % 100), DATE '2025-02-01' + (i % 20), i % 50 FROM generate_series(1, 1000) i;
SELECT sift.col_maintain('tail_facts_s') IS NOT NULL AS tail_maint_1;
INSERT INTO tail_facts SELECT 20000 + i, 1 + (i % 100), DATE '2025-03-01' + (i % 20), i % 50 FROM generate_series(1, 1000) i;
SELECT sift.col_maintain('tail_facts_s') IS NOT NULL AS tail_maint_2;
DELETE FROM tail_facts WHERE id <= 2500;
VACUUM tail_facts;
SELECT (sift._test_f2_scope_build_stats(true))."full" >= 0 AS stats_reset_6;
SELECT sift._test_f2_tail_relocate('tail_facts_s') >= 0 AS tail_relocated;
SELECT ("full" + dirty) <= 1 AS tail_single_scope_refresh,
       (SELECT count(*) = 0 FROM sift.check('tail_facts_s', heapallindexed => true)) AS tail_check_ok,
       f1_parity('SELECT count(*) AS n, sum(f.metric_a) AS s FROM tail_facts f JOIN part_groups pg ON pg.entity_id = f.entity_id WHERE pg.group_id = 1') AS tail_parity
FROM sift._test_f2_scope_build_stats(true);
SELECT 'case6_tail_relocate_ok' AS case6;

-- ============================================================================
-- 7. P0 #1: Compaction bridge with unnamed flushed part preserves exact parity
-- ============================================================================
CREATE TABLE br_facts (
	id         bigint PRIMARY KEY,
	entity_id  int NOT NULL,
	event_date date NOT NULL,
	metric_a   int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO br_facts SELECT i, 1 + (i % 100), DATE '2025-01-01' + (i % 30), i % 50 FROM generate_series(1, 2000) i;
VACUUM (FREEZE, ANALYZE) br_facts;
CREATE INDEX br_facts_s ON br_facts USING sift_col (id, entity_id, event_date, metric_a)
WITH (
	key_order = 'entity_id, event_date',
	scope = 'group_id: entity_id -> part_groups(entity_id, group_id)',
	track_changes = 'ctid'
);
-- Flush a new part NOT named in the scope summary, then delete half the base part and compact both
INSERT INTO br_facts SELECT 10000 + i, 1 + (i % 100), DATE '2025-02-01' + (i % 20), 100 + (i % 50) FROM generate_series(1, 400) i;
SELECT sift._test_f2_slab_flush('br_facts_s', 1, NULL) AS br_flushed;
DELETE FROM br_facts WHERE id <= 1000;
VACUUM br_facts;
SELECT f1_parity('SELECT count(*) AS n, sum(f.metric_a) AS s FROM br_facts f JOIN part_groups pg ON pg.entity_id = f.entity_id WHERE pg.group_id = 1') AS case7_bridge_partial_parity;

-- ============================================================================
-- 8. P0 #2: L0 slab pending deletes outside base time span must not leak
-- ============================================================================
CREATE TABLE slab_facts (
	id         bigint PRIMARY KEY,
	entity_id  int NOT NULL,
	event_date date NOT NULL,
	metric_a   int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO slab_facts SELECT i, 1 + (i % 100), DATE '2024-01-01' + (i % 31), 10 FROM generate_series(1, 1000) i;
VACUUM (FREEZE, ANALYZE) slab_facts;
CREATE INDEX slab_facts_s ON slab_facts USING sift_col (id, entity_id, event_date, metric_a)
WITH (
	key_order = 'entity_id, event_date',
	scope = 'group_id: entity_id -> part_groups(entity_id, group_id)',
	track_changes = 'ctid'
);
-- Insert L0 slab rows in a disjoint future date span, then delete 30 of them (unfolded pending deletes)
INSERT INTO slab_facts SELECT 2000 + i, 1 + (i % 50), DATE '2025-06-15', 777 FROM generate_series(1, 50) i;
DELETE FROM slab_facts WHERE id BETWEEN 2001 AND 2030;
DO $$
DECLARE
	q text := 'SELECT count(*) AS n, coalesce(sum(f.metric_a), 0) AS s FROM slab_facts f JOIN part_groups pg ON pg.entity_id = f.entity_id WHERE pg.group_id = 1 AND f.event_date >= DATE ''2025-06-01'' AND f.event_date <= DATE ''2025-06-30''';
	b bigint; s text; n bigint; sm bigint;
BEGIN
	SELECT bufs, src INTO b, s FROM f1_exec(q);
	IF s <> 'Stored summary' THEN
		RAISE EXCEPTION 'L0 slab disjoint time span fell back: src=% bufs=%', s, b;
	END IF;
	IF NOT f1_parity(q) THEN
		RAISE EXCEPTION 'L0 slab disjoint time span parity mismatch (phantom deleted slab rows)';
	END IF;
	EXECUTE q INTO n, sm;
	IF n <> 20 OR sm <> 15540 THEN
		RAISE EXCEPTION 'L0 slab disjoint time span wrong result: n=% sm=%', n, sm;
	END IF;
END $$;
SELECT 'case8_slab_span_del_ok' AS case8;

-- ============================================================================
-- 9. P0 #3: SEC_SCOPE_MEMBER_KEYS edit with unseen part & absent L2 key
-- ============================================================================
CREATE TABLE mk_groups (
	entity_id int NOT NULL,
	group_id  int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);
INSERT INTO mk_groups SELECT e, 1 + (e % 10) FROM generate_series(1, 200) e;
INSERT INTO mk_groups VALUES (999, 99);

CREATE TABLE mk_events (
	id         bigint PRIMARY KEY,
	entity_id  int NOT NULL,
	event_date date NOT NULL,
	dim_flag   bool NOT NULL,
	metric_a   int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO mk_events
SELECT i, 1 + ((i * 19) % 200), DATE '2025-01-01' + ((i % 90) || ' days')::interval, (i % 2 = 0), i % 100
FROM generate_series(1, 2000) i;
VACUUM (FREEZE, ANALYZE) mk_events, mk_groups;
CREATE INDEX mk_events_s ON mk_events USING sift_col (id, entity_id, event_date, dim_flag, metric_a)
WITH (
	key_order = 'event_date, entity_id',
	scope = 'group_id: entity_id -> mk_groups(entity_id, group_id)',
	track_changes = 'ctid'
);
-- Flush an unseen new part (part_gen > max_part_gen) containing rows for entity 10 AND entity 999
INSERT INTO mk_events
SELECT 10000 + i, 1 + (i % 200), DATE '2025-05-01' + (i % 15), (i % 2 = 0), 500 + (i % 50)
FROM generate_series(1, 300) i;
INSERT INTO mk_events
SELECT 20000 + i, 999, DATE '2025-05-10' + (i % 5), (i % 2 = 0), 333
FROM generate_series(1, 25) i;
SELECT sift._test_f2_slab_flush('mk_events_s', 1, NULL) AS mk_flushed;
-- Edit entity 10 (group 1 -> 2, tests unseen part_gen > max_part_gen under use_member_keys)
UPDATE mk_groups SET group_id = 2 WHERE entity_id = 10 AND group_id = 1;
-- Edit entity 999 (group 99 -> 3, tests absent L2 key fallback when sift_scope_l2_find returns NULL)
UPDATE mk_groups SET group_id = 3 WHERE entity_id = 999 AND group_id = 99;
DO $$
DECLARE
	q1 text := 'SELECT f.dim_flag, count(*) AS n, sum(f.metric_a) AS s FROM mk_events f JOIN mk_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 GROUP BY 1 ORDER BY 1';
	q2 text := 'SELECT f.dim_flag, count(*) AS n, sum(f.metric_a) AS s FROM mk_events f JOIN mk_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 2 GROUP BY 1 ORDER BY 1';
	q3 text := 'SELECT f.dim_flag, count(*) AS n, sum(f.metric_a) AS s FROM mk_events f JOIN mk_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 3 GROUP BY 1 ORDER BY 1';
	q4 text := 'SELECT g.group_id, count(*) AS n, sum(f.metric_a) AS s FROM mk_events f JOIN mk_groups g ON g.entity_id = f.entity_id GROUP BY 1 ORDER BY 1';
	b bigint; s text;
BEGIN
	SELECT bufs, src INTO b, s FROM f1_exec(q1);
	IF s <> 'Stored summary' THEN RAISE EXCEPTION 'mk_events q1 fell back: %', s; END IF;
	SELECT bufs, src INTO b, s FROM f1_exec(q2);
	IF s <> 'Stored summary' THEN RAISE EXCEPTION 'mk_events q2 fell back: %', s; END IF;
	SELECT bufs, src INTO b, s FROM f1_exec(q3);
	IF s <> 'Stored summary' THEN RAISE EXCEPTION 'mk_events q3 fell back: %', s; END IF;
	IF NOT (f1_parity(q1) AND f1_parity(q2) AND f1_parity(q3) AND f1_parity(q4)) THEN
		RAISE EXCEPTION 'SEC_SCOPE_MEMBER_KEYS unseen part / absent L2 key parity mismatch';
	END IF;
END $$;
SELECT 'case9_member_keys_unseen_ok' AS case9;

RESET sift.test_limits;
DROP FUNCTION f1_exec(text), f1_parity(text);
DROP TABLE mk_events, mk_groups, slab_facts, br_facts, tail_facts, dim_events, dim_groups, cmp_facts, part_facts, part_groups, facts, entity_groups, dim_facts, dims, unrelated_tick;
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
