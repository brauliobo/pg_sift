\set ECHO none
-- Characterize derived preagg settlement across relevant/irrelevant col-delta
-- patches, exact vs unknown status, VACUUM vs VACUUM (FREEZE), and mid-payload
-- delete/yield/resume parity for serial (0 workers) and parallel (2 workers).
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET jit = off;
SET sift.async_maintenance = off;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=64';
SET sift.agg_force = on;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '32MB';
SET maintenance_work_mem = '64MB';

CREATE SCHEMA derived_cd_resume;
SET search_path = derived_cd_resume, public;

CREATE FUNCTION pg_temp.step(regclass, int, int, OUT more bool, OUT bytes bigint, OUT wal bigint, OUT busy bool)
	LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step';

CREATE FUNCTION pg_temp.exact_parity(q text)
RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
	diff_count bigint;
BEGIN
	DROP TABLE IF EXISTS _sift_res, _pg_res;
	CREATE TEMP TABLE _sift_res (row_text text) ON COMMIT DROP;
	CREATE TEMP TABLE _pg_res (row_text text) ON COMMIT DROP;
	SET LOCAL sift.enable_agg = on;
	SET LOCAL sift.enable_scan = on;
	SET LOCAL sift.enable_col_scan = on;
	EXECUTE format('INSERT INTO _sift_res SELECT r::text FROM (%s) r', q);
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_scan = off;
	SET LOCAL sift.enable_col_scan = off;
	EXECUTE format('INSERT INTO _pg_res SELECT r::text FROM (%s) r', q);
	SELECT count(*) INTO diff_count FROM (
		(SELECT row_text FROM _sift_res EXCEPT ALL SELECT row_text FROM _pg_res)
		UNION ALL
		(SELECT row_text FROM _pg_res EXCEPT ALL SELECT row_text FROM _sift_res)
	) d;
	RETURN diff_count = 0 AND (SELECT count(*) FROM _pg_res) > 0;
END $$;

CREATE TABLE facts (
	id bigint PRIMARY KEY,
	tenant_id int NOT NULL,
	category_id int NOT NULL,
	event_date date NOT NULL,
	deleted_at timestamp,
	counter_a int NOT NULL,
	value_num float8 NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX facts_col ON facts
	USING sift_col (id, tenant_id, category_id, event_date, deleted_at, counter_a, value_num)
	WITH (
		key_order = 'id',
		preagg = 'off'
	);

-- Split into 4 base partitions, each with 512 rows (8 granules at 64 rows/granule).
SELECT sift._test_f2_split_many('facts_col', 1, NULL, 3, 1000) \g /dev/null

INSERT INTO facts
SELECT
	p * 1000 + i,
	p + 1,
	1 + (i % 4),
	date '2025-07-01' + (i % 28),
	NULL,
	i,
	(5.0 + (i % 7))::float8
FROM generate_series(0, 3) p CROSS JOIN generate_series(1, 512) i;

VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) facts;

-- Flush and compact L0 into 4 L1 parts with 8 granules each.
SELECT count(*) FROM sift._test_f2_partitions('facts_col') p
WHERE p.has_slab AND sift._test_f2_slab_flush('facts_col', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('facts_col') p
CROSS JOIN LATERAL sift._test_f2_compact('facts_col', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('facts_col', p.part_id, p.key_lo) WHERE level = 0)) c
WHERE c.done \g /dev/null

CREATE INDEX facts_pa ON facts
	USING sift_preagg (tenant_id, category_id)
	WITH (
		base = facts_col,
		measures = 'avg(value_num), count(value_num)',
		granularity = granule,
		refresh = manual
	) WHERE deleted_at IS NULL;

SELECT NOT busy FROM sift.maintain('facts_pa') \g /dev/null

SELECT $$
	SELECT f.tenant_id, f.category_id,
	       round(avg(f.value_num)::numeric, 6) AS avg_val,
	       count(f.value_num) AS cnt
	FROM facts f
	WHERE f.deleted_at IS NULL
	GROUP BY f.tenant_id, f.category_id
$$ AS q_pa \gset

SELECT 'initial',
	(SELECT count(*) FROM sift.parts('facts_col') WHERE level >= 1) >= 4 AS base_parts,
	(SELECT dirty_granules FROM sift.status('facts_pa')) = 0 AS clean_status,
	pg_temp.derived_clean('facts_pa') AS clean_flag,
	pg_temp.exact_parity(:'q_pa') AS parity;

-- =========================================================================
-- Part 1: Irrelevant vs relevant col-delta patches, exact vs unknown status,
--         plain VACUUM settlement vs VACUUM (FREEZE) fold.
-- =========================================================================

-- 1a. Patch an irrelevant column (counter_a is in facts_col, not referenced by facts_pa).
UPDATE facts SET counter_a = -1 WHERE id IN (10, 1010, 2010);

SELECT 'irrel_patch',
	(SELECT dirty_granules FROM sift.status('facts_pa')) = 0 AS zero_dirty,
	pg_temp.exact_parity(:'q_pa') AS parity;

-- 1b. Append a relevant measure patch onto the same already-patched chain.
UPDATE facts SET value_num = 99.0 WHERE id IN (11, 1011);

SELECT dirty_granules AS dg_rel FROM sift.status('facts_pa') \gset
SELECT 'rel_patch_exact',
	:dg_rel > 0 AS has_dirty,
	pg_temp.exact_parity(:'q_pa') AS parity;

-- 1c. Exceed exact_diag_links (512) by lowering granule size estimate: status becomes unknown (NULL).
BEGIN;
SET LOCAL sift.test_limits = 'f2_granule_rows=1';
SELECT 'rel_patch_unknown',
	(SELECT dirty_granules IS NULL FROM sift.status('facts_pa')) AS unknown_dirty;
COMMIT;

-- 1d. Plain VACUUM settles col-delta without rewriting L1/L2, and manual maintain clears dirty_granules.
SELECT string_agg(part_gen::text, ',' ORDER BY part_gen) AS base_gens_before
FROM sift.parts('facts_col') WHERE level >= 1 \gset

VACUUM facts;
SELECT NOT busy FROM sift.maintain('facts_pa') \g /dev/null

SELECT 'after_plain_vacuum',
	(SELECT dirty_granules FROM sift.status('facts_pa')) = 0 AS clean_status,
	pg_temp.derived_clean('facts_pa') AS clean_flag,
	pg_temp.exact_parity(:'q_pa') AS parity;

-- 1e. Append another irrelevant patch on top of a settled chain, then a relevant predicate patch,
--     then VACUUM (FREEZE) which folds col-deltas into new base parts.
UPDATE facts SET counter_a = -2 WHERE id IN (12, 1012);
SELECT 'second_irrel_patch',
	(SELECT dirty_granules FROM sift.status('facts_pa')) = 0 AS zero_dirty;

UPDATE facts SET deleted_at = timestamp '2025-09-01 00:00:00' WHERE id IN (13, 1013);
SELECT 'second_rel_patch',
	(SELECT dirty_granules > 0 FROM sift.status('facts_pa')) AS has_dirty,
	pg_temp.exact_parity(:'q_pa') AS parity;

VACUUM (FREEZE) facts;
SELECT NOT busy FROM sift.maintain('facts_pa') \g /dev/null

SELECT 'after_freeze_vacuum',
	(SELECT dirty_granules FROM sift.status('facts_pa')) = 0 AS clean_status,
	(SELECT count(*) FROM sift.parts('facts_col')
	 WHERE level >= 1 AND NOT (part_gen::text = ANY(string_to_array(:'base_gens_before', ',')))) >= 1 AS base_folded,
	pg_temp.derived_clean('facts_pa') AS clean_flag,
	pg_temp.exact_parity(:'q_pa') AS parity;

-- =========================================================================
-- Part 2: Mid-payload delete, budgeted yield & resume with 0 workers (serial),
--         including newly added work past target_gen during resume.
-- =========================================================================
SET maintenance_work_mem = '256kB';
SET max_parallel_maintenance_workers = 0;

-- Delete rows in the middle granules of multiple parts (shared payloads).
DELETE FROM facts WHERE id BETWEEN 150 AND 160 OR id BETWEEN 1150 AND 1160 OR id BETWEEN 2150 AND 2160;
VACUUM (FREEZE) facts;

SELECT 'serial_dirty_before_step',
	(SELECT dirty_granules > 0 FROM sift.status('facts_pa')) AS has_dirty,
	pg_temp.exact_parity(:'q_pa') AS parity;

-- Step 1: tight budget forces yield mid-part; commit partial progress and check parity.
SELECT more, busy FROM pg_temp.step('facts_pa', 10, 67108863) \gset ser1_
SELECT 'serial_step1_yield',
	:'ser1_more'::bool AS more,
	NOT :'ser1_busy'::bool AS not_busy,
	pg_temp.exact_parity(:'q_pa') AS parity;

-- Insert a new batch past target_gen while resume cursor is active, flush to L1.
INSERT INTO facts
SELECT 4000 + i, 5, 1 + (i % 4), date '2025-08-01' + (i % 28), NULL, i, 11.0::float8
FROM generate_series(1, 256) i;
VACUUM (FREEZE) facts;

-- Drain serial resume to completion, verifying parity at every step.
DO $$
DECLARE
	r record;
	steps int := 0;
	q text := $q$
		SELECT f.tenant_id, f.category_id,
		       round(avg(f.value_num)::numeric, 6) AS avg_val,
		       count(f.value_num) AS cnt
		FROM facts f
		WHERE f.deleted_at IS NULL
		GROUP BY f.tenant_id, f.category_id
	$q$;
BEGIN
	LOOP
		steps := steps + 1;
		SELECT * INTO r FROM pg_temp.step('facts_pa', 10, 67108863);
		COMMIT;
		IF r.busy THEN
			RAISE EXCEPTION 'serial drain unexpected busy at step %', steps;
		END IF;
		IF NOT pg_temp.exact_parity(q) THEN
			RAISE EXCEPTION 'serial drain parity mismatch at step %', steps;
		END IF;
		IF NOT r.more THEN
			EXIT;
		END IF;
		IF steps > 64 THEN
			RAISE EXCEPTION 'serial drain did not converge in 64 steps';
		END IF;
	END LOOP;
	IF steps < 2 THEN
		RAISE EXCEPTION 'expected multi-step serial drain, got %', steps;
	END IF;
END $$;

SELECT 'serial_drained',
	(SELECT dirty_granules FROM sift.status('facts_pa')) = 0 AS clean_status,
	pg_temp.derived_clean('facts_pa') AS clean_flag,
	pg_temp.exact_parity(:'q_pa') AS parity;

-- =========================================================================
-- Part 3: Mid-payload delete, budgeted yield & resume with 2 parallel workers,
--         plus pending work past target_gen.
-- =========================================================================
SET max_parallel_maintenance_workers = 2;
SET maintenance_work_mem = '64kB';

DELETE FROM facts WHERE id BETWEEN 250 AND 260 OR id BETWEEN 1250 AND 1260 OR id BETWEEN 2250 AND 2260 OR id BETWEEN 3250 AND 3260;
VACUUM (FREEZE) facts;

SELECT 'parallel_dirty_before_step',
	pg_temp.derived_clean('facts_pa') AS structurally_clean,
	(SELECT dirty_granules IS NULL OR dirty_granules > 0 FROM sift.status('facts_pa')) AS dirty_or_unknown,
	pg_temp.exact_parity(:'q_pa') AS parity;

-- First step with tight budget: processes part of the dirty work in parallel and yields.
SELECT more, busy FROM pg_temp.step('facts_pa', 10, 67108863) \gset par1_
SELECT 'parallel_step1_yield',
	:'par1_more'::bool AS more,
	NOT :'par1_busy'::bool AS not_busy,
	pg_temp.exact_parity(:'q_pa') AS parity;

-- Add another batch past target_gen while parallel resume is in flight.
INSERT INTO facts
SELECT 5000 + i, 6, 1 + (i % 4), date '2025-08-01' + (i % 28), NULL, i, 13.0::float8
FROM generate_series(1, 256) i;
VACUUM (FREEZE) facts;

-- Drain parallel resume to completion, checking parity at each step.
DO $$
DECLARE
	r record;
	steps int := 0;
	q text := $q$
		SELECT f.tenant_id, f.category_id,
		       round(avg(f.value_num)::numeric, 6) AS avg_val,
		       count(f.value_num) AS cnt
		FROM facts f
		WHERE f.deleted_at IS NULL
		GROUP BY f.tenant_id, f.category_id
	$q$;
BEGIN
	LOOP
		steps := steps + 1;
		SELECT * INTO r FROM pg_temp.step('facts_pa', 10, 67108863);
		COMMIT;
		IF r.busy THEN
			RAISE EXCEPTION 'parallel drain unexpected busy at step %', steps;
		END IF;
		IF NOT pg_temp.exact_parity(q) THEN
			RAISE EXCEPTION 'parallel drain parity mismatch at step %', steps;
		END IF;
		IF NOT r.more THEN
			EXIT;
		END IF;
		IF steps > 64 THEN
			RAISE EXCEPTION 'parallel drain did not converge in 64 steps';
		END IF;
	END LOOP;
	IF steps < 2 THEN
		RAISE EXCEPTION 'expected multi-step parallel drain, got %', steps;
	END IF;
END $$;

SELECT 'parallel_drained',
	(SELECT dirty_granules FROM sift.status('facts_pa')) = 0 AS clean_status,
	pg_temp.derived_clean('facts_pa') AS clean_flag,
	pg_temp.exact_parity(:'q_pa') AS parity;

DROP SCHEMA derived_cd_resume CASCADE;
DROP EXTENSION pg_sift_test, pg_sift;
