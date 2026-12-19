\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;
SET sift.test_create_format1 = off;
SET sift.agg_force = on;
SET max_parallel_workers_per_gather = 0;
SET sift.test_limits = 'f2_granule_rows=128';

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

CREATE TABLE facts (id int PRIMARY KEY, grp int, val int, note text) USING sift_table;
INSERT INTO facts SELECT i, i % 5, i % 100, 'init' FROM generate_series(1, 1024) i;
VACUUM (FREEZE, ANALYZE) facts;

CREATE INDEX facts_pa_part ON facts USING sift_preagg (grp) INCLUDE (val) WITH (granularity = 'part', refresh = 'manual');
CREATE INDEX facts_pa_gran ON facts USING sift_preagg (grp) INCLUDE (val) WITH (granularity = 'granule', refresh = 'manual');

-- 1. Already-applied folded delta rebases with zero fact decodes (part + granule)
UPDATE facts SET val = val + 10 WHERE id <= 40;
SELECT busy FROM sift.maintain('facts_pa_part');
SELECT busy FROM sift.maintain('facts_pa_gran');

SELECT format_minor >= 3 AND (compat_flags & (1::bigint << 31)) <> 0 AS pa_part_f23_bit31
  FROM sift._test_f2_meta_caps('facts_pa_part');
SELECT format_minor >= 3 AND (compat_flags & (1::bigint << 31)) <> 0 AS pa_gran_f23_bit31
  FROM sift._test_f2_meta_caps('facts_pa_gran');

VACUUM (FREEZE) facts;

SELECT format_minor >= 3 AND (compat_flags & (1::bigint << 31)) <> 0 AS base_f23_bit31
  FROM sift._test_f2_meta_caps('facts');

SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('facts_pa_part');
SELECT bool_and(value = 0) AS folded_part_zero_decode
  FROM sift.stats(local => true)
  WHERE name IN ('base_rows_rescanned', 'base_granules_decoded');

SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('facts_pa_gran');
SELECT bool_and(value = 0) AS folded_gran_zero_decode
  FROM sift.stats(local => true)
  WHERE name IN ('base_rows_rescanned', 'base_granules_decoded');

SELECT pg_temp.exact_parity('SELECT grp, count(*), sum(val) FROM facts GROUP BY grp') AS folded_parity,
       (SELECT count(*) = 0 FROM sift.check('facts_pa_part')) AS folded_part_clean,
       (SELECT count(*) = 0 FROM sift.check('facts_pa_gran')) AS folded_gran_clean;

-- 2. Combined already-applied settled DV + folded delta rebases with zero fact decodes
DELETE FROM facts WHERE id BETWEEN 1 AND 20;
SET sift.dead_rewrite_pct = 90;
VACUUM (FREEZE) facts;
RESET sift.dead_rewrite_pct;
UPDATE facts SET val = val + 25 WHERE id BETWEEN 21 AND 50;
SELECT busy FROM sift.maintain('facts_pa_part');
SELECT busy FROM sift.maintain('facts_pa_gran');

SET sift.dead_rewrite_pct = 1;
VACUUM (FREEZE) facts;
RESET sift.dead_rewrite_pct;

SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('facts_pa_part');
SELECT bool_and(value = 0) AS dv_delta_part_zero_decode
  FROM sift.stats(local => true)
  WHERE name IN ('base_rows_rescanned', 'base_granules_decoded');

SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('facts_pa_gran');
SELECT bool_and(value = 0) AS dv_delta_gran_zero_decode
  FROM sift.stats(local => true)
  WHERE name IN ('base_rows_rescanned', 'base_granules_decoded');

SELECT pg_temp.exact_parity('SELECT grp, count(*), sum(val) FROM facts GROUP BY grp') AS dv_delta_parity,
       (SELECT count(*) = 0 FROM sift.check('facts_pa_part')) AS dv_delta_part_clean,
       (SELECT count(*) = 0 FROM sift.check('facts_pa_gran')) AS dv_delta_gran_clean;

-- 3. Equal-count distinct delta chains (1 record each on same row) never collide
UPDATE facts SET val = 700 WHERE id = 100;
SELECT busy FROM sift.maintain('facts_pa_part');
SELECT busy FROM sift.maintain('facts_pa_gran');
VACUUM (FREEZE) facts;
SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('facts_pa_part');
SELECT bool_and(value = 0) AS chain1_part_zero_decode
  FROM sift.stats(local => true)
  WHERE name IN ('base_rows_rescanned', 'base_granules_decoded');
SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('facts_pa_gran');
SELECT bool_and(value = 0) AS chain1_gran_zero_decode
  FROM sift.stats(local => true)
  WHERE name IN ('base_rows_rescanned', 'base_granules_decoded');

UPDATE facts SET val = 800 WHERE id = 100;
VACUUM (FREEZE) facts;
SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('facts_pa_part');
SELECT value > 0 AS chain2_part_rescanned
  FROM sift.stats(local => true)
  WHERE name = 'base_rows_rescanned';
SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('facts_pa_gran');
SELECT value > 0 AS chain2_gran_rescanned
  FROM sift.stats(local => true)
  WHERE name = 'base_rows_rescanned';

SELECT pg_temp.exact_parity('SELECT grp, count(*), sum(val) FROM facts GROUP BY grp') AS chain2_parity,
       (SELECT count(*) = 0 FROM sift.check('facts_pa_part')) AS chain2_part_clean,
       (SELECT count(*) = 0 FROM sift.check('facts_pa_gran')) AS chain2_gran_clean;

-- 4. Superseded delta on already-applied granule never collides
UPDATE facts SET val = val + 5 WHERE id = 200;
SELECT busy FROM sift.maintain('facts_pa_part');
SELECT busy FROM sift.maintain('facts_pa_gran');
UPDATE facts SET val = val + 13 WHERE id = 200;
VACUUM (FREEZE) facts;
SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('facts_pa_part');
SELECT value > 0 AS superseded_part_rescanned
  FROM sift.stats(local => true)
  WHERE name = 'base_rows_rescanned';
SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('facts_pa_gran');
SELECT value > 0 AS superseded_gran_rescanned
  FROM sift.stats(local => true)
  WHERE name = 'base_rows_rescanned';

SELECT pg_temp.exact_parity('SELECT grp, count(*), sum(val) FROM facts GROUP BY grp') AS superseded_parity,
       (SELECT count(*) = 0 FROM sift.check('facts_pa_part')) AS superseded_part_clean,
       (SELECT count(*) = 0 FROM sift.check('facts_pa_gran')) AS superseded_gran_clean;

-- 5. Orthogonal column delta fold still rebases with zero fact decodes
UPDATE facts SET note = 'ortho' WHERE id BETWEEN 300 AND 350;
VACUUM (FREEZE) facts;
SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('facts_pa_part');
SELECT bool_and(value = 0) AS ortho_part_zero_decode
  FROM sift.stats(local => true)
  WHERE name IN ('base_rows_rescanned', 'base_granules_decoded');
SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('facts_pa_gran');
SELECT bool_and(value = 0) AS ortho_gran_zero_decode
  FROM sift.stats(local => true)
  WHERE name IN ('base_rows_rescanned', 'base_granules_decoded');
SELECT pg_temp.exact_parity('SELECT grp, count(*), sum(val) FROM facts GROUP BY grp') AS ortho_parity;

DROP TABLE facts;

SELECT bool_and(backend_visits > 0) AND count(*) = 12 AS owners
FROM sift._test_phases()
WHERE phase_id = 'col.granule.refresh' AND unit = 'count' AND resource_id IN (
    'append_source.visits',
    'cd_read.visits',
    'compact_build.visits',
    'compact_build_hybrid.visits',
    'find.visits',
    'fold_idx_part_digest.visits',
    'fold_idx_state.visits',
    'fold_part_digest.visits',
    'fold_state.visits',
    'folded_matches.visits',
    'read.visits',
    'serialize.visits');

DROP EXTENSION pg_sift_test, pg_sift;
