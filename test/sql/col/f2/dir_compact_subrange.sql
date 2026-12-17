\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;
SET sift.test_create_format1 = off;
SET sift.agg_force = on;
SET max_parallel_workers_per_gather = 0;
SET sift.test_limits = 'f2_granule_rows=64';

CREATE FUNCTION pg_temp.exact_parity(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
    diff_cnt bigint;
BEGIN
    EXECUTE format('CREATE TEMP TABLE _sift_accel ON COMMIT DROP AS %s', q);
    SET LOCAL sift.enable_agg = off;
    EXECUTE format('CREATE TEMP TABLE _sift_native ON COMMIT DROP AS %s', q);
    RESET sift.enable_agg;
    EXECUTE 'SELECT count(*) FROM ((TABLE _sift_accel EXCEPT ALL TABLE _sift_native) UNION ALL (TABLE _sift_native EXCEPT ALL TABLE _sift_accel)) d' INTO diff_cnt;
    DROP TABLE _sift_accel, _sift_native;
    RETURN diff_cnt = 0;
END $$;

-- 1. 256-granule sift_table fixture: inherited-DV + folded-CD reuse across packed multi-granule batches
CREATE TABLE facts (id int PRIMARY KEY, grp int, val int, note text) USING sift_table;
INSERT INTO facts SELECT i, i % 16, i % 100, 'init' FROM generate_series(1, 16384) i;
VACUUM (FREEZE, ANALYZE) facts;

SET maintenance_work_mem = '256kB';
CREATE INDEX facts_pa_gran ON facts USING sift_preagg (id) INCLUDE (val)
  WITH (granularity = 'granule', refresh = 'manual');
RESET maintenance_work_mem;

SELECT count(*) > 1 AND count(*) < 256 AS s1_packed_multi_batch
  FROM sift.parts('facts_pa_gran');

-- Settle DV in batch 0 only, maintain (untouched batches reuse with inherited DV metadata),
-- apply relevant CD in a separate batch (granule 100), maintain again, then compact to excise DV + fold CD.
DELETE FROM facts WHERE id BETWEEN 1 AND 12;
SET sift.dead_rewrite_pct = 90;
VACUUM (FREEZE) facts;
RESET sift.dead_rewrite_pct;
SELECT busy FROM sift.maintain('facts_pa_gran');

UPDATE facts SET val = val + 7 WHERE id BETWEEN 6401 AND 6416;
SELECT busy FROM sift.maintain('facts_pa_gran');

SET sift.dead_rewrite_pct = 1;
VACUUM (FREEZE) facts;
RESET sift.dead_rewrite_pct;
SELECT sum(dead_rows) = 0 AS s1_dv_excised FROM sift.parts('facts');

SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('facts_pa_gran');
SELECT bool_and(value = 0) AS s1_folded_zero_rebuild
  FROM sift.stats(local => true)
  WHERE name IN ('base_rows_rescanned', 'base_granules_decoded');
SELECT pg_temp.exact_parity('SELECT id, count(*), sum(val) FROM facts GROUP BY id') AS s1_parity,
       (SELECT count(*) = 0 FROM sift.check('facts_pa_gran')) AS s1_clean;

-- Negative guard: unrefreshed delete before compaction must rescan and stay exact.
DELETE FROM facts WHERE id BETWEEN 500 AND 509;
SET sift.dead_rewrite_pct = 1;
VACUUM (FREEZE) facts;
RESET sift.dead_rewrite_pct;

SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('facts_pa_gran');
SELECT value > 0 AS s1_stale_rescanned
  FROM sift.stats(local => true)
  WHERE name = 'base_rows_rescanned';
SELECT pg_temp.exact_parity('SELECT id, count(*), sum(val) FROM facts GROUP BY id') AS s1_stale_parity,
       (SELECT count(*) = 0 FROM sift.check('facts_pa_gran')) AS s1_stale_clean;
DROP TABLE facts;

-- 2. Subrange compaction merge & multi-hop compaction across interleaved multi-granule packed batches
CREATE TABLE facts (id int, tag text COLLATE "C", val int);
CREATE INDEX facts_col ON facts USING sift_col (id, tag, val)
  WITH (key_order = 'id', preagg = 'off');

-- Three 256-granule parts with interleaved 4-granule key blocks and distinct dictionary tags
-- so multi-hop compaction splits packed batches into subranges and remaps dictionary codes.
INSERT INTO facts
  SELECT ((i - 1) / 256) * 768 + ((i - 1) % 256) + 1, (ARRAY['c1','a1'])[1 + i % 2], i % 97
  FROM generate_series(1, 16384) i;
INSERT INTO facts
  SELECT ((i - 1) / 256) * 768 + 256 + ((i - 1) % 256) + 1, (ARRAY['b2','d2'])[1 + i % 2], (i + 3) % 97
  FROM generate_series(1, 16384) i;
INSERT INTO facts
  SELECT ((i - 1) / 256) * 768 + 512 + ((i - 1) % 256) + 1, (ARRAY['a0','e3'])[1 + i % 2], (i + 7) % 97
  FROM generate_series(1, 16384) i;

SELECT bool_and(done) AND count(*) = 3 AS s2_three_l2_parts
  FROM sift._test_f2_parts('facts_col', 1, NULL) p
  CROSS JOIN LATERAL sift._test_f2_compact('facts_col', 1, NULL, ARRAY[p.part_gen]::bigint[])
  WHERE p.level = 1;

SET maintenance_work_mem = '256kB';
CREATE INDEX facts_pa_gran ON facts USING sift_preagg (id, tag) INCLUDE (val)
  WITH (granularity = 'granule', refresh = 'manual');
RESET maintenance_work_mem;

SELECT count(*) > 3 AND count(*) < 768 AS s2_packed_multi_batch
  FROM sift.parts('facts_pa_gran');

-- Hop 1: compact parts 1 + 2 (interleaved subranges from packed multi-granule batches), do NOT maintain yet.
SELECT done, granules_copied = granules_written AS s2_hop1_exact
  FROM sift._test_f2_compact('facts_col', 1, NULL,
    (SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] FROM (
       SELECT part_gen FROM sift._test_f2_parts('facts_col', 1, NULL) WHERE level = 2 ORDER BY part_gen LIMIT 2
     ) s));

-- Hop 2: compact hop-1 output + part 3 (multi-hop across packed multi-granule batches), then maintain once.
SELECT done, granules_copied = granules_written AS s2_hop2_exact
  FROM sift._test_f2_compact('facts_col', 1, NULL,
    (SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] FROM sift._test_f2_parts('facts_col', 1, NULL) WHERE level = 2));

SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('facts_pa_gran');
SELECT bool_and(value = 0) AS s2_multihop_zero_rebuild
  FROM sift.stats(local => true)
  WHERE name IN ('base_rows_rescanned', 'base_granules_decoded');
SELECT pg_temp.exact_parity('SELECT id, tag, count(*), sum(val) FROM facts GROUP BY id, tag') AS s2_parity,
       (SELECT count(*) = 0 FROM sift.check('facts_pa_gran')) AS s2_clean;
DROP TABLE facts;

DROP EXTENSION pg_sift_test, pg_sift;
