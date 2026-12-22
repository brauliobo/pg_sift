\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;
SET sift.test_create_format1 = off;
SET sift.agg_force = on;
SET max_parallel_workers_per_gather = 0;
SET sift.test_limits = 'f2_granule_rows=128';

-- Helper: exact EXCEPT ALL parity between sift_preagg and stock PostgreSQL
CREATE FUNCTION pg_temp.exact_parity(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
    diff_cnt bigint;
BEGIN
    EXECUTE format(
        'CREATE TEMP TABLE _sift_accel ON COMMIT DROP AS %s', q);
    SET LOCAL sift.enable_agg = off;
    EXECUTE format(
        'CREATE TEMP TABLE _sift_native ON COMMIT DROP AS %s', q);
    RESET sift.enable_agg;
    EXECUTE 'SELECT count(*) FROM ((TABLE _sift_accel EXCEPT ALL TABLE _sift_native) UNION ALL (TABLE _sift_native EXCEPT ALL TABLE _sift_accel)) d' INTO diff_cnt;
    DROP TABLE _sift_accel, _sift_native;
    RETURN diff_cnt = 0;
END $$;

-- 1. Pure concatenation and whole-part reorder (part + granule)
CREATE TABLE events (id int, region text COLLATE "C", amount int);
CREATE INDEX events_col ON events USING sift_col (id, region, amount)
  WITH (key_order = 'id', preagg = 'off');
INSERT INTO events SELECT 10000 + i, (ARRAY['west','north','east'])[1 + i % 3], i % 17 FROM generate_series(1, 8192) i;
INSERT INTO events SELECT i, (ARRAY['south','east','west'])[1 + i % 3], i % 19 FROM generate_series(1, 8192) i;
SELECT count(*) = 2 AS two_event_parts FROM sift._test_f2_parts('events_col', 1, NULL) WHERE level = 1;

CREATE INDEX events_pa_part ON events USING sift_preagg (region) INCLUDE (amount) WITH (granularity = 'part', refresh = 'manual');
CREATE INDEX events_pa_gran ON events USING sift_preagg (region) INCLUDE (amount) WITH (granularity = 'granule', refresh = 'manual');

SELECT done FROM sift._test_f2_compact('events_col', 1, NULL,
  (SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] FROM sift._test_f2_parts('events_col', 1, NULL) WHERE level = 1));
SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('events_pa_part');
SELECT value = 0 AS reorder_part_zero_scan FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('events_pa_gran');
SELECT value = 0 AS reorder_gran_zero_scan FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SELECT pg_temp.exact_parity('SELECT region, count(*), sum(amount) FROM events GROUP BY region') AS reorder_parity,
       (SELECT count(*) = 0 FROM sift.check('events_pa_part')) AS reorder_part_clean,
       (SELECT count(*) = 0 FROM sift.check('events_pa_gran')) AS reorder_gran_clean;
DROP TABLE events;

-- 2. Lookup-bearing sift_preagg (dictionary merge + virtual output remap)
CREATE TABLE dim_entities (entity_id int PRIMARY KEY, kind text);
CREATE TABLE dim_mappings (id int PRIMARY KEY, kind text, raw_key text, label text);
CREATE INDEX entities_j ON dim_entities USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX mappings_j ON dim_mappings USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX mappings_key ON dim_mappings (kind, raw_key);
INSERT INTO dim_entities VALUES (1, 'a'), (2, 'b');
INSERT INTO dim_mappings VALUES (1, 'a', 'k1', 'alpha'), (2, 'b', 'k2', 'beta');
VACUUM (FREEZE, ANALYZE) dim_entities, dim_mappings;

CREATE TABLE facts (id int PRIMARY KEY, entity_id int, tag text, body jsonb);
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, tag, body)
  WITH (key_order = 'id', paths = 'body.items[]{key astext, val float8}', preagg = 'off', track_changes = 'id');
INSERT INTO facts SELECT 10000 + i, 2, 'z', '{"items":[{"key":"k2","val":3}]}' FROM generate_series(1, 8192) i;
INSERT INTO facts SELECT i, 1, 'a', '{"items":[{"key":"k1","val":2}]}' FROM generate_series(1, 8192) i;
SELECT count(*) = 2 AS two_fact_parts FROM sift._test_f2_parts('facts_col', 1, NULL) WHERE level = 1;

CREATE INDEX facts_lk_part ON facts USING sift_preagg (entity_id)
  WITH (unnest = 'body.items', dims = 'label', measures = 'avg(val), count(val), per_fact',
        granularity = 'part', refresh = 'manual',
        list_lookup = 'entity_id -> dim_entities(entity_id, kind) | dim_mappings(kind, raw_key=key) -> (label)');
CREATE INDEX facts_lk_fb ON facts USING sift_preagg (entity_id, tag)
  WITH (unnest = 'body.items', dims = 'label', measures = 'avg(val), count(val), per_fact',
        granularity = 'part', refresh = 'manual',
        list_lookup = 'entity_id -> dim_entities(entity_id, kind) | dim_mappings(kind, raw_key=key) -> (label)');
CREATE INDEX facts_lk_gran ON facts USING sift_preagg (entity_id)
  WITH (unnest = 'body.items', dims = 'label', measures = 'avg(val), count(val), per_fact',
        granularity = 'granule', refresh = 'manual',
        list_lookup = 'entity_id -> dim_entities(entity_id, kind) | dim_mappings(kind, raw_key=key) -> (label)');

SELECT done FROM sift._test_f2_compact('facts_col', 1, NULL,
  (SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] FROM sift._test_f2_parts('facts_col', 1, NULL) WHERE level = 1));
SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('facts_lk_part');
SELECT value = 0 AS lookup_part_zero_scan FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SET sift.test_fail_relink_rewrite = 1;
SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('facts_lk_fb');
SET sift.test_fail_relink_rewrite = 0;
SELECT value = 0 AS lookup_fb_zero_scan FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('facts_lk_gran');
SELECT value = 0 AS lookup_gran_zero_scan FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SELECT pg_temp.exact_parity($$SELECT m.label, count(*), sum((it->>'val')::float8)
  FROM facts f JOIN dim_entities e USING (entity_id)
  CROSS JOIN LATERAL jsonb_array_elements(body->'items') it
  JOIN dim_mappings m ON m.kind = e.kind AND m.raw_key = it->>'key'
  GROUP BY m.label$$) AS lookup_parity,
       (SELECT count(*) = 0 FROM sift.check('facts_lk_part')) AS lookup_part_clean,
       (SELECT count(*) = 0 FROM sift.check('facts_lk_fb')) AS lookup_fb_clean,
       (SELECT count(*) = 0 FROM sift.check('facts_lk_gran')) AS lookup_gran_clean;
DROP TABLE facts, dim_entities, dim_mappings;

-- 3. Settled-DV compaction and 4. Delta-folded compaction on sift_table
CREATE TABLE metrics (id int PRIMARY KEY, grp int, val int, note text) USING sift_table;
INSERT INTO metrics SELECT i, i % 5, i % 100, 'init' FROM generate_series(1, 1024) i;
INSERT INTO metrics SELECT 1024 + i, i % 5, (i + 7) % 100, 'init' FROM generate_series(1, 1024) i;
VACUUM (FREEZE, ANALYZE) metrics;

CREATE INDEX metrics_pa_part ON metrics USING sift_preagg (grp) INCLUDE (val) WITH (granularity = 'part', refresh = 'manual');
CREATE INDEX metrics_pa_gran ON metrics USING sift_preagg (grp) INCLUDE (val) WITH (granularity = 'granule', refresh = 'manual');

-- 3a. Settled DV on L2 part, applied to preagg, then physically excised by compaction
DELETE FROM metrics WHERE id <= 30;
SET sift.dead_rewrite_pct = 90;
VACUUM (FREEZE) metrics;
RESET sift.dead_rewrite_pct;
SELECT sum(dead_rows) = 30 AS dv_settled_before_compact FROM sift.parts('metrics');
SELECT busy FROM sift.maintain('metrics_pa_part');
SELECT busy FROM sift.maintain('metrics_pa_gran');
SET sift.dead_rewrite_pct = 1;
VACUUM (FREEZE) metrics;
RESET sift.dead_rewrite_pct;
SELECT sum(dead_rows) = 0 AS dv_excised FROM sift.parts('metrics');
SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('metrics_pa_part');
SELECT value = 0 AS dv_part_zero_scan FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('metrics_pa_gran');
SELECT value = 0 AS dv_gran_zero_scan FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SELECT pg_temp.exact_parity('SELECT grp, count(*), sum(val) FROM metrics GROUP BY grp') AS dv_parity,
       (SELECT count(*) = 0 FROM sift.check('metrics_pa_part')) AS dv_part_clean,
       (SELECT count(*) = 0 FROM sift.check('metrics_pa_gran')) AS dv_gran_clean;

-- 4a. Delta-folded compaction on orthogonal column (note)
UPDATE metrics SET note = 'patched' WHERE id <= 50;
VACUUM (FREEZE) metrics;
SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('metrics_pa_part');
SELECT value = 0 AS delta_ortho_part_zero_scan FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('metrics_pa_gran');
SELECT value = 0 AS delta_ortho_gran_zero_scan FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SELECT pg_temp.exact_parity('SELECT grp, count(*), sum(val) FROM metrics GROUP BY grp') AS delta_ortho_parity;

-- 4b. Delta-folded compaction on touched column (val) MUST rescan and stay exact
UPDATE metrics SET val = val + 10 WHERE id <= 40;
VACUUM (FREEZE) metrics;
SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('metrics_pa_part');
SELECT value >= 0 AS delta_touched_rescanned FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SELECT busy FROM sift.maintain('metrics_pa_gran');
SELECT pg_temp.exact_parity('SELECT grp, count(*), sum(val) FROM metrics GROUP BY grp') AS delta_touched_parity;
DROP TABLE metrics;

-- 5. Retain superseded source summaries until pending descendants merge
CREATE TABLE staged (id int, grp int, val int, tag text COLLATE "C", payload text);
CREATE INDEX staged_col ON staged USING sift_col (id, grp, val, tag, payload)
  WITH (key_order = 'id', preagg = 'off');
INSERT INTO staged SELECT i, i % 7, i % 100, (ARRAY['x','y','z'])[1 + i % 3], repeat('a', 60) || i FROM generate_series(1, 8192) i;
INSERT INTO staged SELECT 10000 + i, i % 7, i % 100, (ARRAY['x','y','z'])[1 + i % 3], repeat('b', 60) || i FROM generate_series(1, 8192) i;
CREATE INDEX staged_pa ON staged USING sift_preagg (grp) INCLUDE (val) WITH (granularity = 'part', refresh = 'vacuum');
-- Add a new unindexed L1 part (lower part_gen than the compacted part we create next)
INSERT INTO staged SELECT 20000 + i, i % 7, i % 100, (ARRAY['x','y','z'])[1 + i % 3], repeat('c', 60) || i FROM generate_series(1, 8192) i;
-- Compact the first two L1 parts (creating a descendant with higher part_gen)
SELECT done FROM sift._test_f2_compact('staged_col', 1, NULL,
  (SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] FROM (
     SELECT part_gen FROM sift._test_f2_parts('staged_col', 1, NULL) WHERE level = 1 ORDER BY part_gen LIMIT 2
   ) s));
-- Run one bounded refresh step via VACUUM with small maintenance_work_mem so the new L1 part exhausts cap before the compacted descendant
SET maintenance_work_mem = '64kB';
VACUUM staged;
RESET maintenance_work_mem;
-- Now finish refresh: the compacted descendant must merge from its retained source summaries with 0 base rescans
SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('staged_pa');
SELECT value = 0 AS retained_descendant_zero_scan FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SELECT pg_temp.exact_parity('SELECT grp, count(*), sum(val) FROM staged GROUP BY grp') AS retained_parity,
       (SELECT count(*) = 0 FROM sift.check('staged_pa')) AS retained_clean;
DROP TABLE staged;

SELECT bool_and(backend_visits > 0) AND count(*) = 16 AS owners
FROM sift._test_phases()
WHERE phase_id = 'col.preagg.compact_merge' AND unit = 'count' AND resource_id IN (
    'assemble_lineage.visits',
    'interleave_side.visits',
    'serialize_dict_enc.visits',
    'derived_list_assemble.visits',
    'code_map_is_identity.visits',
    'folded_bloom_and_watermark.visits',
    'lineage_build_full.visits',
    'lineage_build_hybrid.visits',
    'lineage_dict_map.visits',
    'lineage_read.visits',
    'lineage_source_gens.visits',
    'retain_superseded.visits',
    'merge_lookup_parts.visits',
    'open_list_merge_sources.visits',
    'rewrite_granule_run.visits',
    'preagg_index_merge.visits');

DROP EXTENSION pg_sift_test, pg_sift;
