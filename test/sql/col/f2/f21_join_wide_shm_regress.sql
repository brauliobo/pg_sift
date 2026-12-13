-- Format 2.1 fast regression covering:
--   (a) sift_agg_join_path_info over CustomPath / GatherPath outer children under
--       sift.agg_force = on (cassert-safe serial & parallel Sift Hash Join + Batch Aggregate).
--   (b) Format 2.1 wide-part (>= 32 cols) multi-part sift_shm_block_cache reuse
--       (unique header_blk key preventing cross-part granule-0 corruption), sift_part_read_tids,
--       CREATE INDEX CONCURRENTLY, and scope refresh with sift.check() = 0 and 0 EXCEPT ALL diff.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.format_version = '2.1';
SET sift.async_maintenance = off;
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE FUNCTION wide_io_stats(reset bool)
RETURNS TABLE(blocks_read int8, disk_bytes_read int8, raw_bytes_served int8, streams_opened int8,
              cache_hits int8, cache_misses int8)
AS 'pg_sift', 'sift_test_wide_io_stats' LANGUAGE C STRICT;

CREATE FUNCTION assert_parity(label text, q text)
RETURNS TABLE(case_name text, diff_rows bigint) LANGUAGE plpgsql AS $$
BEGIN
	case_name := label;
	EXECUTE 'CREATE TEMP TABLE _p_on AS ' || q;
	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('sift.enable_col_scan', 'off', true);
	PERFORM set_config('enable_indexscan', 'off', true);
	PERFORM set_config('enable_bitmapscan', 'off', true);
	PERFORM set_config('enable_indexonlyscan', 'off', true);
	EXECUTE 'CREATE TEMP TABLE _p_off AS ' || q;
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('sift.enable_col_scan', 'on', true);
	PERFORM set_config('enable_indexscan', 'on', true);
	PERFORM set_config('enable_bitmapscan', 'on', true);
	PERFORM set_config('enable_indexonlyscan', 'on', true);
	SELECT count(*) INTO diff_rows FROM (
		(SELECT * FROM _p_on EXCEPT ALL SELECT * FROM _p_off)
		UNION ALL
		(SELECT * FROM _p_off EXCEPT ALL SELECT * FROM _p_on)
	) d;
	DROP TABLE _p_on, _p_off;
	RETURN NEXT;
END $$;

-- ============================================================================
-- (a) sift_agg_join_path_info over CustomPath / GatherPath outer children
-- ============================================================================
CREATE TABLE dims (
	id int PRIMARY KEY,
	region text NOT NULL,
	tier int NOT NULL
);
INSERT INTO dims SELECT i, 'reg_' || (i % 5), i % 3 FROM generate_series(1, 40) i;
ANALYZE dims;

CREATE TABLE entities (
	id int PRIMARY KEY,
	dim_id int NOT NULL,
	label text NOT NULL
);
INSERT INTO entities SELECT i, 1 + (i % 40), 'ent_' || i FROM generate_series(1, 200) i;
CREATE INDEX entities_col ON entities USING sift_col (id, dim_id, label);
VACUUM ANALYZE entities;

CREATE TABLE facts_join (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	dim_id int NOT NULL,
	event_date date NOT NULL,
	metrics int NOT NULL
) USING sift_table;
INSERT INTO facts_join
SELECT i, 1 + (i % 200), 1 + (i % 40), date '2025-01-01' + (i % 60), (i * 13) % 500
FROM generate_series(1, 6000) i;
SELECT sift.promote('facts_join') >= 0 AS facts_join_promoted;
ANALYZE facts_join;

-- Exercise CustomPath + GatherPath outer children of Sift Hash Join under agg_force = on
SET sift.agg_force = on;
SET max_parallel_workers_per_gather = 0;
SELECT * FROM assert_parity(
	'join_serial_3way',
	$q$SELECT d.region, e.dim_id, count(*), sum(f.metrics)
	   FROM facts_join f
	   JOIN entities e ON e.id = f.entity_id
	   JOIN dims d ON d.id = e.dim_id
	   WHERE f.metrics > 50
	   GROUP BY d.region, e.dim_id$q$
);

SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SELECT * FROM assert_parity(
	'join_parallel_3way',
	$q$SELECT d.region, count(*), sum(f.metrics)
	   FROM facts_join f
	   JOIN entities e ON e.id = f.entity_id
	   JOIN dims d ON d.id = f.dim_id
	   WHERE f.event_date >= date '2025-01-15'
	   GROUP BY d.region$q$
);
RESET min_parallel_table_scan_size;
RESET parallel_tuple_cost;
RESET parallel_setup_cost;
RESET max_parallel_workers_per_gather;
RESET sift.agg_force;

-- ============================================================================
-- (b) Format 2.1 multi-part wide (40-col) SHM block cache + CIC + scope refresh
-- ============================================================================
DO $$
DECLARE
	cols text := 'id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL';
	k int;
BEGIN
	FOR k IN 1..37 LOOP
		cols := cols || format(', m%s int NOT NULL', k);
	END LOOP;
	EXECUTE format('CREATE TABLE facts_wide (%s) USING sift_table', cols);
	EXECUTE format('CREATE TABLE facts_cic (%s)', cols);
END $$;

-- Load 3 separate promoted wide parts into facts_wide so multiple wide parts share the same rel/stream/block indices
DO $$
DECLARE
	vals text := 'i, 1 + (i % 60), date ''2025-01-01'' + (i % 90)';
	k int;
BEGIN
	FOR k IN 1..37 LOOP
		vals := vals || format(', ((i * %s) %% 1000) + %s', (k % 11) + 1, k);
	END LOOP;
	EXECUTE format('INSERT INTO facts_wide SELECT %s FROM generate_series(1, 2000) i', vals);
END $$;
SELECT sift.promote('facts_wide') >= 0 AS p1_promoted;

DO $$
DECLARE
	vals text := 'i, 1 + (i % 60), date ''2025-01-01'' + (i % 90)';
	k int;
BEGIN
	FOR k IN 1..37 LOOP
		vals := vals || format(', ((i * %s) %% 1000) + %s', (k % 11) + 1, k + 10);
	END LOOP;
	EXECUTE format('INSERT INTO facts_wide SELECT %s FROM generate_series(2001, 4000) i', vals);
END $$;
SELECT sift.promote('facts_wide') >= 0 AS p2_promoted;

DO $$
DECLARE
	vals text := 'i, 1 + (i % 60), date ''2025-01-01'' + (i % 90)';
	k int;
BEGIN
	FOR k IN 1..37 LOOP
		vals := vals || format(', ((i * %s) %% 1000) + %s', (k % 11) + 1, k + 20);
	END LOOP;
	EXECUTE format('INSERT INTO facts_wide SELECT %s FROM generate_series(4001, 6000) i', vals);
END $$;
SELECT sift.promote('facts_wide') >= 0 AS p3_promoted;
ANALYZE facts_wide;

SELECT count(*) >= 2 AS has_multi_wide_parts,
       bool_and(hdr_version = 2 AND (fmt21_flags & 1) = 1 AND desc_f21) AS all_parts_wide_21
FROM sift._test_f2_part_versions('facts_wide');

-- Repeated scans across all 3 wide parts must reuse the backend-local wide-block cache with 0 granule-0 corruption
SELECT * FROM wide_io_stats(true) \gset
SELECT count(*), sum(m1::int8 + m18 + m37) FROM facts_wide WHERE entity_id BETWEEN 1 AND 30;
SELECT count(*), sum(m1::int8 + m18 + m37) FROM facts_wide WHERE entity_id BETWEEN 1 AND 30;
SELECT cache_hits > 0 AS wide_cache_hit FROM wide_io_stats(false);

SELECT * FROM assert_parity(
	'wide_multipart_agg',
	$q$SELECT entity_id % 10 AS g, count(*), sum(m1::int8 + m12 + m37)
	   FROM facts_wide
	   WHERE event_date >= date '2025-01-20'
	   GROUP BY entity_id % 10$q$
);
SELECT count(*) AS wide_tbl_check_errors FROM sift.check('facts_wide');

-- Format 2.1 wide sift_col + CREATE INDEX CONCURRENTLY + scope refresh + sift_part_read_tids
CREATE TABLE entity_groups (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
);
INSERT INTO entity_groups
SELECT e, 1 + (e % 6) FROM generate_series(1, 60) e;

DO $$
DECLARE
	vals text := 'i, 1 + (i % 60), date ''2025-01-01'' + (i % 90)';
	k int;
BEGIN
	FOR k IN 1..37 LOOP
		vals := vals || format(', ((i * %s) %% 1000) + %s', (k % 13) + 1, k);
	END LOOP;
	EXECUTE format('INSERT INTO facts_cic SELECT %s FROM generate_series(1, 3000) i', vals);
END $$;
VACUUM ANALYZE facts_cic, entity_groups;

CREATE INDEX CONCURRENTLY facts_cic_col ON facts_cic USING sift_col (
	id, entity_id, event_date,
	m1, m2, m3, m4, m5, m6, m7, m8, m9, m10,
	m11, m12, m13, m14, m15, m16, m17, m18, m19, m20,
	m21, m22, m23, m24, m25, m26, m27, m28, m29
) WITH (scope = 'g: entity_id -> entity_groups(entity_id, group_id)', track_changes = 'ctid');

-- Append second batch + mutate scope membership + promote & maintain (exercises wide sift_part_read_tids + scope refresh)
INSERT INTO entity_groups VALUES (1, 7), (2, 7), (3, 7);
DO $$
DECLARE
	vals text := 'i, 1 + (i % 60), date ''2025-02-01'' + (i % 60)';
	k int;
BEGIN
	FOR k IN 1..37 LOOP
		vals := vals || format(', ((i * %s) %% 1000) + %s', (k % 13) + 1, k);
	END LOOP;
	EXECUTE format('INSERT INTO facts_cic SELECT %s FROM generate_series(3001, 4500) i', vals);
END $$;
DELETE FROM facts_cic WHERE id % 19 = 0;
SELECT sift.promote('facts_cic_col') >= 0 AS cic_promoted;
SELECT sift.maintain('facts_cic_col') IS NOT NULL AS cic_maintained;

SELECT count(*) >= 1 AS cic_has_wide_parts,
       bool_and(hdr_version = 2 AND (fmt21_flags & 1) = 1 AND desc_f21) AS cic_all_wide_21
FROM sift._test_f2_part_versions('facts_cic_col');

SELECT * FROM assert_parity(
	'wide_cic_scope_group',
	$q$SELECT eg.group_id, count(*), sum(f.m1::int8 + f.m20 + f.m29)
	   FROM facts_cic f
	   JOIN entity_groups eg ON eg.entity_id = f.entity_id
	   WHERE eg.group_id IN (1, 3, 7)
	   GROUP BY eg.group_id$q$
);
SELECT count(*) AS cic_check_errors FROM sift.check('facts_cic_col', true);

DROP TABLE facts_cic, entity_groups, facts_wide, facts_join, entities, dims CASCADE;
DROP FUNCTION assert_parity(text, text);
DROP FUNCTION wide_io_stats(bool);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
