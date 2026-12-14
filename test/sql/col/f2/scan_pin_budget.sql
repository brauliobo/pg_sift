-- Scanning many immutable sift_col parts under tight work_mem must keep idle
-- part pins bounded by the scan pin budget (sift_cache_scan_bytes / 2) rather
-- than accumulating unboundedly under the metadata pin budget.
\pset format unaligned
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

CREATE TABLE spb_t (id int8, grp int, v int8);
CREATE INDEX spb_ix ON spb_t USING sift_col (id, grp, v);

DO $$
DECLARE
	i int;
BEGIN
	FOR i IN 1..160 LOOP
		INSERT INTO spb_t VALUES (i, i % 8, i * 10);
		PERFORM sift._test_f2_stage_flush('spb_ix');
		PERFORM sift._test_f2_slab_flush('spb_ix', part_id, key_lo)
		FROM sift._test_f2_partitions('spb_ix');
	END LOOP;
END $$;

ANALYZE spb_t;

SELECT count(*) >= 160 AS has_many_parts
FROM sift.parts('spb_ix') WHERE kind = 'immutable';

SET work_mem = '512kB';
SET sift.backend_cache_kb = 0;
SET sift.backend_cache_kb = '32MB';

-- Exact SQL answer parity against stock PostgreSQL (sift.enable_agg = off)
SET sift.enable_agg = on;
CREATE TEMP TABLE spb_fast AS
SELECT grp, count(*) AS cnt, sum(v) AS s FROM spb_t GROUP BY grp ORDER BY grp;

SELECT coalesce(sum(total_bytes), 0) <= 512 * 1024 AS pin_bytes_bounded
FROM pg_backend_memory_contexts
WHERE name = 'sift cache f2 part pin';

SET sift.enable_agg = off;
CREATE TEMP TABLE spb_plain AS
SELECT grp, count(*) AS cnt, sum(v) AS s FROM spb_t GROUP BY grp ORDER BY grp;
RESET sift.enable_agg;

SELECT count(*) = 0 AS exact_parity FROM (
	(TABLE spb_fast EXCEPT ALL TABLE spb_plain)
	UNION ALL
	(TABLE spb_plain EXCEPT ALL TABLE spb_fast)
) d;

-- Dropping backend cache evicts all remaining part pins cleanly
SET sift.backend_cache_kb = 0;
SELECT count(*) = 0 AS cache_zero_evicts_all
FROM pg_backend_memory_contexts
WHERE name = 'sift cache f2 part pin';

DROP TABLE spb_t;
RESET sift.backend_cache_kb;
RESET work_mem;
RESET jit;
RESET max_parallel_workers_per_gather;
RESET sift.async_maintenance;
RESET sift.test_create_format1;
RESET client_min_messages;
DROP EXTENSION pg_sift_test, pg_sift;
