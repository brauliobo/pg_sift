-- Format 2.1 WAL-logged Wide Column-Stream Parts scale-law test:
-- 200-column wide sift_table querying 3 cols vs 20 cols verifies:
--   1. Parts are stored as Format 2.1 WAL-logged wide parts (hdr_version = 2, fmt21_flags & 1 = 1)
--      and the relation metapage advertises SIFT_F21_WIDE_PARTS (compat_flags & (1 << 8) != 0).
--   2. Querying 3 columns opens & reads strictly O(3) contiguous column streams, touching far fewer
--      compressed bytes, 64 KB blocks, and PG shared buffers than 20 columns (and NOT O(200)).
--   3. Exact answers and sift.check() = 0.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
\set VERBOSITY terse
SET sift.format_version = '2.1';
SET max_parallel_workers_per_gather = 0;

CREATE FUNCTION wide_io_stats(reset bool)
RETURNS TABLE(blocks_read int8, disk_bytes_read int8, raw_bytes_served int8, streams_opened int8,
              cache_hits int8, cache_misses int8)
AS 'pg_sift', 'sift_test_wide_io_stats' LANGUAGE C STRICT;

CREATE FUNCTION wide_part_bytes(rel regclass) RETURNS int8
AS 'pg_sift', 'sift_test_wide_part_bytes' LANGUAGE C STRICT;

CREATE FUNCTION meta_compat_flags(rel regclass) RETURNS int8
AS 'pg_sift', 'sift_test_meta_compat_flags' LANGUAGE C STRICT;

-- Build a 200-column wide table (id + c1..c199) using sift_table
DO $$
DECLARE
	cols text := 'id int PRIMARY KEY';
	vals text := 'i';
	k int;
BEGIN
	FOR k IN 1..199 LOOP
		cols := cols || format(', c%s int NOT NULL', k);
		vals := vals || format(', ((i * %s) %% 10000) + %s', (k % 19) + 1, k);
	END LOOP;
	EXECUTE format('CREATE TABLE facts_wide (%s) USING sift_table', cols);
	EXECUTE format('INSERT INTO facts_wide SELECT %s FROM generate_series(1, 4000) i', vals);
END $$;

SELECT sift.promote('facts_wide') >= 0 AS promoted;
ANALYZE facts_wide;
-- Warm planner / relcache metadata once before measuring 3-col vs 20-col projection I/O
SELECT count(*) FROM facts_wide WHERE id > 0;

SELECT major, minor, (meta_compat_flags('facts_wide') & 256) = 256 AS has_f21_wide_compat
FROM sift.index_format('facts_wide');
SELECT count(*) > 0 AS has_wide_parts,
       bool_and(hdr_version = 2 AND (fmt21_flags & 1) = 1 AND desc_f21) AS all_wide_21
FROM sift._test_f2_part_versions('facts_wide');
SELECT wide_part_bytes('facts_wide') > 0 AS has_wide_extents;

-- Measure wide column-stream I/O and PG buffer touches for 3-col vs 20-col projection
CREATE FUNCTION measure_wide_query(q text)
RETURNS TABLE(sum_val int8, streams_opened int8, disk_bytes int8, blocks_read int8, pg_shared_blocks int8)
LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
	io record;
BEGIN
	PERFORM * FROM wide_io_stats(true);
	EXECUTE q INTO sum_val;
	SELECT * INTO io FROM wide_io_stats(false);
	streams_opened := io.streams_opened;
	disk_bytes := io.disk_bytes_read;
	blocks_read := io.blocks_read;

	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO j;
	pg_shared_blocks := coalesce(
		((j->0->'Plan'->>'Shared Hit Blocks')::int8 + (j->0->'Plan'->>'Shared Read Blocks')::int8),
		0);
	RETURN NEXT;
END $$;

WITH
q3 AS MATERIALIZED (
	SELECT * FROM measure_wide_query(
		'SELECT sum(c1::int8 + c2 + c3) FROM facts_wide WHERE id > 0')
),
q20 AS MATERIALIZED (
	SELECT * FROM measure_wide_query(
		'SELECT sum(c1::int8 + c2 + c3 + c4 + c5 + c6 + c7 + c8 + c9 + c10 + c11 + c12 + c13 + c14 + c15 + c16 + c17 + c18 + c19 + c20) FROM facts_wide WHERE id > 0')
)
SELECT
	q3.sum_val = (SELECT sum(((i * 2) % 10000 + 1)::int8 + ((i * 3) % 10000 + 2) + ((i * 4) % 10000 + 3)) FROM generate_series(1, 4000) i) AS q3_exact,
	q3.streams_opened > 0 AND q3.streams_opened < 40 AS q3_streams_bounded,
	q20.streams_opened > q3.streams_opened AND q20.streams_opened < 100 AS q20_scales_with_projected_cols,
	q3.disk_bytes > 0 AND q20.disk_bytes > q3.disk_bytes * 3 AS disk_io_scales_with_projected_cols,
	q3.blocks_read > 0 AND q20.blocks_read > q3.blocks_read AS blocks_scale_with_projected_cols,
	q3.pg_shared_blocks > 0 AND q20.pg_shared_blocks > q3.pg_shared_blocks * 2 AS pg_blocks_scale_with_projected_cols
FROM q3, q20;

-- Point / range filter on a wide table also reads exact results
SELECT count(*), sum(c50::int8 + c150) FROM facts_wide WHERE id BETWEEN 1001 AND 2000;
SELECT count(*) AS check_errors FROM sift.check('facts_wide');

DROP TABLE facts_wide;
DROP FUNCTION measure_wide_query(text);
DROP FUNCTION meta_compat_flags(regclass);
DROP FUNCTION wide_part_bytes(regclass);
DROP FUNCTION wide_io_stats(bool);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
