\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_limits = 'f2_granule_rows=64';
SET sift.agg_force = on;
CREATE TABLE dim_entities (entity_id int PRIMARY KEY, kind text, updated_at date);
CREATE TABLE dim_mappings (id int PRIMARY KEY, kind text, raw_key text, label text);
CREATE INDEX entities_j ON dim_entities USING sift_col (entity_id) WITH (track_changes='entity_id');
CREATE INDEX mappings_j ON dim_mappings USING sift_col (id) WITH (track_changes='id');
CREATE INDEX mappings_key ON dim_mappings (kind, raw_key);
INSERT INTO dim_entities SELECT i, i::text FROM generate_series(1,4) i;
INSERT INTO dim_mappings SELECT i, i::text, 'k', i::text FROM generate_series(1,4) i;
CREATE TABLE facts (id int PRIMARY KEY, entity_id int, body jsonb);
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, body)
  WITH (key_order = 'id', paths = 'body.items[]{key astext, val float8}', preagg = 'off', track_changes = 'id');
DO $$ BEGIN
  FOR b IN 1..3 LOOP
    INSERT INTO facts SELECT b * 20000 + i, b, '{"items":[{"key":"k","val":1}]}' FROM generate_series(1,8192) i;
    COMMIT;
  END LOOP;
END $$;
VACUUM (FREEZE, ANALYZE) dim_entities, dim_mappings;
SELECT done, rows_out FROM sift._test_f2_parts('facts_col',1,NULL) p
CROSS JOIN LATERAL sift._test_f2_compact('facts_col',1,NULL,ARRAY[p.part_gen]::bigint[]) WHERE p.level=1;
SET maintenance_work_mem = '256kB';
CREATE INDEX facts_pa ON facts USING sift_preagg (entity_id)
  WITH (unnest = 'body.items', dims = 'label', measures = 'avg(val), count(val), per_fact',
        granularity = 'granule', refresh = 'async',
        list_lookup = 'entity_id -> dim_entities(entity_id, kind) | dim_mappings(kind, raw_key=key) -> (label)');
CREATE INDEX facts_sum ON facts USING sift_preagg (id) INCLUDE (entity_id) WITH (granularity = 'granule');
CREATE TEMP VIEW activity AS
  SELECT last_trigger, rebuilt_batches FROM sift.workers WHERE index = 'facts_pa'::regclass;
SELECT $$SELECT m.label, count(*), sum((it->>'val')::float8)
  FROM facts f JOIN dim_entities e USING (entity_id)
  CROSS JOIN LATERAL jsonb_array_elements(body->'items') it
  JOIN dim_mappings m ON m.kind = e.kind AND m.raw_key = it->>'key'
  GROUP BY m.label$$ AS lookup_q \gset
SELECT busy FROM sift.maintain('facts_pa');
SELECT rebuilt_batches AS initial FROM activity \gset
CREATE TEMP TABLE before_edit AS SELECT part_gen FROM sift.parts('facts_pa');
UPDATE dim_entities SET updated_at = DATE '2026-01-01' WHERE entity_id = 1;
SELECT busy FROM sift.maintain('facts_pa');
SELECT rebuilt_batches = :initial AS no_rebuild, pg_temp.derived_same(:'lookup_q') AS exact FROM activity;
SELECT dirty_granules = 0 AS validated,
       NOT EXISTS (TABLE before_edit EXCEPT SELECT part_gen FROM sift.parts('facts_pa')) AS unchanged
FROM sift.status('facts_pa');
DROP TABLE before_edit;
UPDATE dim_entities SET kind = '4' WHERE entity_id = 1;
SELECT busy FROM sift.maintain('facts_pa');
SELECT rebuilt_batches = :initial + 1 AS one_source, pg_temp.derived_same(:'lookup_q') AS exact FROM activity;
CREATE TEMP TABLE payloads AS SELECT part_gen FROM sift.parts('facts_sum');
SELECT count(*) > 3 AS multi_record FROM payloads;
SET maintenance_work_mem = '64MB';
SELECT done, rows_in = rows_out AS complete, granules_copied = granules_written AS copied
FROM sift._test_f2_compact('facts_col',1,NULL,
  (SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] FROM sift._test_f2_parts('facts_col',1,NULL) WHERE level=2));
SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('facts_sum');
SELECT busy FROM sift.maintain('facts_pa');
SELECT value = 0 AS no_rescan FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SELECT NOT EXISTS (TABLE payloads EXCEPT SELECT part_gen FROM sift.parts('facts_sum')) AS retained,
       pg_temp.derived_clean('facts_sum','facts_pa') AS clean,
       pg_temp.derived_same('SELECT id,count(*),sum(entity_id) FROM facts GROUP BY id') AS exact,
       pg_temp.derived_same(:'lookup_q') AS lookup_exact;
CREATE TABLE fact_links (id int, fact_id int);
CREATE INDEX links_col ON fact_links USING sift_col (id, fact_id) WITH (connect='fact_id -> facts(id)');
SELECT lineage IS NOT NULL AS tracked FROM sift.col_connection_state('facts_col');
SELECT sift._test_maint_workers_hold(64) > 0 AS held;
SET sift.async_maintenance = on;
INSERT INTO facts VALUES (1,1,'{"items":[]}');
SELECT last_trigger = 'manual' AS quiet_l0 FROM activity;
UPDATE dim_mappings SET label = 'changed' WHERE id = 4;
SET sift.async_maintenance = off;
SELECT last_trigger = 'lookup_journal' AS journal_wake FROM activity;
SELECT sift._test_maint_workers_hold(0) \g /dev/null
DROP VIEW activity;
DROP TABLE fact_links;
DROP TABLE facts, dim_entities, dim_mappings, payloads;
CREATE TABLE facts (id int, entity_id int);
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id) WITH (key_order='id', preagg='off');
INSERT INTO facts SELECT i, i % 7 FROM generate_series(1,16000) i;
INSERT INTO facts SELECT i, i % 7 FROM generate_series(16001,32000) i;
SET maintenance_work_mem = '256kB';
CREATE INDEX facts_sum ON facts USING sift_preagg (id) INCLUDE (entity_id) WITH (granularity='granule');
SET maintenance_work_mem = '64MB';
SELECT done, rows_in, rows_out FROM sift._test_f2_compact('facts_col',1,NULL,
  (SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] FROM sift._test_f2_parts('facts_col',1,NULL) WHERE level=1));
SELECT (compat_flags & (1 << 24)) <> 0 AS lineage FROM sift._test_f2_meta_caps('facts_col');
SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('facts_sum');
SELECT value = 0 AS no_rescan FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SELECT pg_temp.derived_same('SELECT id, sum(entity_id) FROM facts GROUP BY id') AS exact;
DROP TABLE facts;
CREATE TABLE facts (id int, entity_id int);
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id) WITH (key_order='id', preagg='off');
INSERT INTO facts SELECT i, i % 7 FROM generate_series(1,16000) i;
INSERT INTO facts SELECT i, i % 7 FROM generate_series(16001,32000) i;
CREATE INDEX facts_sum ON facts USING sift_preagg (id) INCLUDE (entity_id) WITH (granularity='granule');
SET sift.test_limits = 'f2_granule_rows=128';
SELECT done FROM sift._test_f2_compact('facts_col',1,NULL,
  (SELECT array_agg(part_gen)::bigint[] FROM sift._test_f2_parts('facts_col',1,NULL) WHERE level=1));
SELECT (compat_flags & (1 << 24)) = 0 AS legacy_layout FROM sift._test_f2_meta_caps('facts_col');
SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('facts_sum');
SELECT value AS recounted FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SELECT pg_temp.derived_clean('facts_sum') AS clean,
       pg_temp.derived_same('SELECT id, sum(entity_id) FROM facts GROUP BY id') AS exact;
DROP TABLE facts;
SELECT bool_and(backend_visits > 0) AND count(*) = 9 AS owners
FROM sift._test_phases()
WHERE phase_id = 'col.derived.lineage' AND unit = 'count' AND resource_id IN (
    'derived_list_refs_match.visits',
    'derived_queue_change.visits',
    'preagg_request_lookup.visits',
    'preagg_validate_lookup.visits',
    'relink_granules.visits',
    'source_granules_match.visits',
    'write_outputs.visits',
    'write_rows.visits',
    'write_side.visits');
DROP EXTENSION pg_sift_test, pg_sift;
