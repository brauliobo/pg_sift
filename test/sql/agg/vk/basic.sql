-- sift.gpu = on against the CPU: every aggregate the Vulkan path may take (docs/GPU.md) must give the rows the CPU gives, and so must the shapes it
-- leaves to the CPU. The test prints only whether the two agree, so it has the same output on a build without the backend, on one without a device, and
-- on one with a device. The WARNINGs of sift.gpu = on (no backend, no device, a device that failed) are not shown.
CREATE EXTENSION pg_sift;
SET client_min_messages = error;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;

CREATE TABLE gx (id int, g int, c text, w int, q int, a bigint, n int, f float8, wide int, tz int, p numeric(12,2)) WITH (autovacuum_enabled = false);
INSERT INTO gx
SELECT i, i % 40, (ARRAY['north', 'south', 'east', 'west', 'centre'])[1 + i % 5], (i * 7919) % 100003 - 50000, (i * 31) % 1000,
       (i::bigint * 1000003) % 5000000000 - 2500000000, CASE WHEN i % 1000 = 0 THEN NULL ELSE i % 9 END, (i % 100) / 8.0,
       i % 100, 7, (((i::bigint * 37) % 1000000) - 500000)::numeric / 100
FROM generate_series(1, 250000) i;
CREATE INDEX gx_col ON gx USING sift_col (id, g, c, w, q, a, n, f, wide, tz, p);
VACUUM (FREEZE, ANALYZE) gx;

-- the same rows with the device on and off, in both directions
CREATE FUNCTION same(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE d bigint;
BEGIN
	SET sift.gpu = on;
	SET sift.gpu_min_rows = 1;
	EXECUTE format('CREATE TEMP TABLE r_on AS SELECT x::text AS r FROM (%s) x', q);
	SET sift.gpu = off;
	EXECUTE format('CREATE TEMP TABLE r_off AS SELECT x::text AS r FROM (%s) x', q);
	RESET sift.gpu;
	RESET sift.gpu_min_rows;
	SELECT count(*) INTO d FROM ((TABLE r_on EXCEPT ALL TABLE r_off) UNION ALL (TABLE r_off EXCEPT ALL TABLE r_on)) x;
	d := d + abs((SELECT count(*) FROM r_on) - (SELECT count(*) FROM r_off));
	DROP TABLE r_on, r_off;
	RETURN d = 0;
END $$;

SHOW sift.gpu;
SHOW sift.gpu_min_rows;
SHOW sift.gpu_cache_mb;
SHOW sift.gpu_device;

-- grouped count and sum of an integer key
SELECT same($$SELECT g, count(*), sum(w), sum(q) FROM gx GROUP BY g$$) AS int_key;
SELECT same($$SELECT g, count(*), sum(w), sum(q) FROM gx WHERE q < 900 GROUP BY g$$) AS int_key_filtered;
SELECT same($$SELECT g, count(*), sum(a) FROM gx GROUP BY g$$) AS bigint_sum;
SELECT same($$SELECT g, avg(w), avg(q), count(*) FROM gx WHERE q > 10 GROUP BY g$$) AS avg_int;
SELECT same($$SELECT g, count(n), sum(n), count(*) FROM gx GROUP BY g$$) AS null_leaf_on_cpu;
SELECT same($$SELECT g, count(*), sum(p), avg(p) FROM gx GROUP BY g$$) AS numeric_sum;
-- a dictionary-coded key
SELECT same($$SELECT c, count(*), sum(w), sum(q) FROM gx WHERE w < 20000 GROUP BY c$$) AS dictionary_key;
SELECT same($$SELECT c, count(*), sum(q) FROM gx WHERE c <> 'west' AND q < 700 GROUP BY c$$) AS dictionary_key_filtered;
-- filtered, ungrouped
SELECT same($$SELECT count(*), sum(w) FROM gx WHERE q >= 100 AND q < 600$$) AS range;
SELECT same($$SELECT count(*), sum(w), sum(q) FROM gx WHERE g = 7 AND w > 0$$) AS equality_and_sign;
SELECT same($$SELECT count(*), sum(a) FROM gx WHERE g = 7 AND w > 0$$) AS bigint_filtered;
SELECT same($$SELECT count(*), sum(w) FROM gx WHERE g <> 7 AND q <= 900 AND w >= -20000 AND id > 1000$$) AS four_predicates;
SELECT same($$SELECT count(*), sum(p), sum(w) FROM gx WHERE p > 100.5 AND p <= 4000.25$$) AS numeric_range;
SELECT same($$SELECT g, count(*), sum(p) FROM gx WHERE p <> 0 AND q >= 10 GROUP BY g$$) AS numeric_ne_grouped;
SELECT same($$SELECT count(*), sum(w) FROM gx WHERE p > -100000 AND q < 500$$) AS numeric_always_true;
SELECT same($$SELECT count(*), sum(q) FROM gx WHERE n IS NOT NULL AND q < 500$$) AS not_null_with_nulls;
SELECT same($$SELECT g, count(*), sum(q) FROM gx WHERE n IS NOT NULL AND w < 20000 GROUP BY g$$) AS not_null_grouped;
SELECT same($$SELECT count(*), sum(w) FROM gx WHERE q > 100000$$) AS none_pass;
SELECT same($$SELECT count(*), sum(w) FROM gx WHERE q > -1$$) AS all_pass;
SELECT same($$SELECT count(*), sum(w), sum(q) FROM gx$$) AS no_filter;
SELECT same($$SELECT count(*), sum(tz), sum(w) FROM gx WHERE tz = 7$$) AS constant_leaf;
SELECT same($$SELECT g, count(*), sum(tz) FROM gx WHERE w < 0 GROUP BY g$$) AS grouped_filtered;
-- one group key of more than 64 values, and shapes the device does not take (the CPU answers, units or the whole query)
SELECT same($$SELECT wide, count(*), sum(w) FROM gx GROUP BY wide$$) AS key_over_64;
SELECT same($$SELECT g, sum(f), avg(f) FROM gx GROUP BY g$$) AS float_sum;
SELECT same($$SELECT g, min(w), max(a), count(*) FROM gx GROUP BY g$$) AS min_max;
SELECT same($$SELECT g, c, count(*), sum(w) FROM gx GROUP BY g, c$$) AS two_keys;
SELECT same($$SELECT g, count(DISTINCT q), sum(w) FROM gx GROUP BY g$$) AS distinct_agg;
SELECT same($$SELECT g, count(*), sum(w) FILTER (WHERE q > 500) FROM gx GROUP BY g$$) AS filtered_agg;
SELECT same($$SELECT count(*), sum(w) FROM gx WHERE g IN (1, 2, 3) OR q = 5$$) AS or_predicate;
SELECT same($$SELECT g, count(*), sum(w + q) FROM gx GROUP BY g$$) AS expression_sum;

SELECT same($$SELECT w, count(*) FROM gx GROUP BY w$$) AS dense_over_65536;
SELECT same($$SELECT w, count(DISTINCT q) FROM gx GROUP BY w$$) AS distinct_over_65536;

-- units with dead rows or pages that are not all-visible are read by the CPU in the same query
UPDATE gx SET w = w + 1, a = a - 5 WHERE id % 97 = 0;
DELETE FROM gx WHERE id % 1013 = 0;
SELECT same($$SELECT g, count(*), sum(w), sum(q) FROM gx WHERE w < 20000 GROUP BY g$$) AS dirty_grouped;
SELECT same($$SELECT count(*), sum(w) FROM gx WHERE q < 500$$) AS dirty_ungrouped;
VACUUM gx;
SELECT same($$SELECT c, count(*), sum(w), sum(q) FROM gx WHERE w < 20000 GROUP BY c$$) AS vacuumed_dictionary;
INSERT INTO gx SELECT 300000 + i, i % 40, 'north', i, i % 1000, i, 1, 1.0, i % 100, 7, i / 4.0 FROM generate_series(1, 5000) i;
SELECT same($$SELECT g, count(*), sum(w) FROM gx WHERE q < 900 GROUP BY g$$) AS write_buffer;

-- the settings
SET sift.gpu = auto;
SELECT count(*), sum(w) = (SELECT sum(w) FROM gx) AS auto_equal FROM gx;
SET sift.gpu = on;
SET sift.gpu_device = 'no such device';
SELECT same($$SELECT g, count(*), sum(w) FROM gx WHERE q < 900 GROUP BY g$$) AS unknown_device;
RESET sift.gpu_device;
SET sift.gpu_cache_mb = 16;
SELECT same($$SELECT g, count(*), sum(w), sum(q), sum(p) FROM gx WHERE w < 20000 GROUP BY g$$) AS small_cache;
RESET sift.gpu_cache_mb;
SET sift.gpu = bogus;
RESET sift.gpu;
-- EXPLAIN works whatever the backend
DO $$ BEGIN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT g, count(*) FROM gx GROUP BY g'; END $$;

DROP FUNCTION same(text);
DROP TABLE gx;
DROP EXTENSION pg_sift;
