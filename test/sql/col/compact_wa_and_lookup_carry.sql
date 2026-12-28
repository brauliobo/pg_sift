\pset format unaligned
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET sift.test_limits = 'f2_granule_rows=256,compact_l0_max=4';

CREATE TABLE churn (id bigint, payload text);
-- The 25% delete must reclaim at least 4 MB for the L2 dead-byte gate.
INSERT INTO churn SELECT g * 100, encode(sha512(int8send(g)), 'hex') || encode(sha512(int8send(-g)), 'hex')
FROM generate_series(1, 200000) g; -- One L2 part above 16 MB on a 25% delete.
CREATE INDEX churn_i ON churn USING sift_col (id, payload) WITH (key_order = 'id', compression = 'none');
CREATE TEMP TABLE cold AS SELECT part_gen FROM sift._test_f2_parts('churn_i', 1, NULL) WHERE level = 2;
CREATE TEMP TABLE churn_cost (input_bytes bigint, wal_bytes bigint, fan_in int);

CREATE PROCEDURE churn_batches() LANGUAGE plpgsql AS $$
DECLARE
  ingested bigint := 0;
  logged bigint := 0;
  fan_in int := 0;
  start_wal bigint;
  b int;
BEGIN
  FOR b IN 1..20 LOOP
    INSERT INTO churn SELECT (997 * g % 200000 + 1) * 100 + b, repeat(md5((g + b)::text), 4)
      FROM generate_series(1, 128) g;
    COMMIT;
    PERFORM sift._test_f2_slab_flush('churn_i', 1, NULL);
    COMMIT;
    IF b % 4 = 0 THEN
      ingested := ingested + (sift._test_f2_part_bytes('churn_i', 1, NULL))[1];
      start_wal := (sift._test_f2_pack_stats()).wal_bytes;
      WHILE sift._test_f2_compact_step('churn_i', 1, 1) = 'more' LOOP
        COMMIT;
      END LOOP;
      WHILE sift._test_f2_compact_step('churn_i', 1, 2) = 'more' LOOP
        COMMIT;
      END LOOP;
      logged := logged + ((sift._test_f2_pack_stats()).wal_bytes - start_wal);
      SELECT greatest(fan_in, count(*)::int) INTO fan_in
        FROM sift._test_f2_parts('churn_i', 1, NULL) WHERE level = 1;
      COMMIT;
    END IF;
  END LOOP;
  INSERT INTO churn_cost VALUES (ingested, logged, fan_in);
END $$;

SELECT (sift._test_f2_compact_stats(true)).calls = 0 AS clean_counter;
CALL churn_batches();
SELECT (SELECT count(*) FROM cold) > 0
       AND NOT EXISTS (SELECT part_gen FROM cold EXCEPT SELECT part_gen FROM sift._test_f2_parts('churn_i', 1, NULL)) AS cold_l2_untouched,
       fan_in BETWEEN 1 AND 2 AS l1_bounded,
       input_bytes > 0 AND bytes_out BETWEEN 1 AND 2.5 * input_bytes + 256 * 1024 AS object_wa_bounded,
       wal_bytes BETWEEN 1 AND 3 * input_bytes + 1024 * 1024 AS wal_bounded
FROM churn_cost, sift._test_f2_compact_stats();

DELETE FROM churn WHERE id % 400 = 0;
SELECT sift._test_f2_compact_step('churn_i', 1, 2) IN ('done', 'more') AS compacted_dead;
SELECT EXISTS (SELECT part_gen FROM cold EXCEPT SELECT part_gen FROM sift._test_f2_parts('churn_i', 1, NULL)) AS dead_l2_rewritten;
DROP PROCEDURE churn_batches();
DROP TABLE churn;

RESET sift.test_limits;
SET sift.test_limits = 'f2_granule_rows=256';
CREATE FUNCTION pg_temp.derived(regclass)
  RETURNS TABLE(cat text, facts bigint, score double precision, bins int[], current boolean, has_enum boolean)
  AS '$libdir/pg_sift', 'sift_test_derived_list' LANGUAGE C STRICT;

CREATE TABLE entities (id int PRIMARY KEY, kind text);
CREATE TABLE rules (id int PRIMARY KEY, kind text, raw text, mapped text);
CREATE TABLE facts (id bigint, entity_id int, doc jsonb);
INSERT INTO entities VALUES (1, 'retail');
INSERT INTO rules VALUES (1, 'retail', 'a', 'z'), (2, 'retail', 'b', 'a');
CREATE INDEX entity_journal ON entities USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX rule_journal ON rules USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX rule_probe ON rules (kind, raw);
INSERT INTO facts SELECT g, 1, '{"items":[{"raw":"a","amount":5}]}' FROM generate_series(1, 50000) g;
CREATE INDEX facts_i ON facts USING sift_col (id, entity_id, doc) WITH
  (key_order = 'id', paths = 'doc.items[]{raw astext, amount float8}',
   list_lookup = 'doc.items: entity_id -> entities(id, kind) | rules(kind, raw=raw) -> (mapped)');
INSERT INTO facts SELECT g, 1, '{"items":[{"raw":"b","amount":5}]}' FROM generate_series(50001, 100000) g;
SELECT sift._test_f2_slab_flush('facts_i', 1, NULL) AS slab_flushed \gset
SELECT sum(nrows) = 50000 AS flushed FROM sift._test_f2_parts('facts_i', 1, NULL) WHERE level < 2;
SELECT done FROM sift._test_f2_compact('facts_i', 1, NULL,
  (SELECT array_agg(part_gen) FROM sift._test_f2_parts('facts_i', 1, NULL) WHERE level < 2));
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT pg_stat_get_numscans('entities_pkey'::regclass) AS entity_before, pg_stat_get_numscans('rule_probe'::regclass) AS lookup_before \gset
SELECT done, granules_written > 0 AND granules_copied * 100 >= granules_written * 95 AS copied
FROM sift._test_f2_compact('facts_i', 1, NULL, (SELECT array_agg(part_gen) FROM sift._test_f2_parts('facts_i', 1, NULL)));
SELECT pg_stat_force_next_flush();
SELECT pg_stat_clear_snapshot();
SELECT pg_stat_get_numscans('entities_pkey'::regclass) = :entity_before AS no_entity_probes,
       pg_stat_get_numscans('rule_probe'::regclass) = :lookup_before AS no_lookup_probes;
WITH observed AS (
  SELECT cat, sum(facts) AS n FROM pg_temp.derived('facts_i') WHERE current GROUP BY cat
), expected AS (
  SELECT r.mapped AS cat, count(*)::numeric AS n
  FROM facts f CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS i(raw text)
  JOIN entities e ON e.id = f.entity_id JOIN rules r ON r.kind = e.kind AND r.raw = i.raw
  GROUP BY r.mapped
)
SELECT NOT EXISTS ((TABLE observed EXCEPT TABLE expected) UNION ALL (TABLE expected EXCEPT TABLE observed)) AS carry_parity;
SELECT count(*) = 0 AS storage_integrity FROM sift.check('facts_i');
UPDATE rules SET mapped = 'changed' WHERE id = 1;
SELECT NOT bool_or(current) AS journal_invalidates FROM pg_temp.derived('facts_i');
SELECT done FROM sift._test_f2_compact('facts_i', 1, NULL,
  (SELECT array_agg(part_gen) FROM sift._test_f2_parts('facts_i', 1, NULL)), false, true);
SELECT bool_and(current) AND array_agg(DISTINCT cat ORDER BY cat) = ARRAY['a', 'changed'] AND sum(facts) = 100000 AS refreshed
FROM pg_temp.derived('facts_i');
CREATE FUNCTION pg_temp.derived_cubes(regclass)
  RETURNS TABLE(part_gen bigint, granules int, covered int, core boolean, bytes bigint)
  AS '$libdir/pg_sift', 'sift_test_derived_list_cubes' LANGUAGE C STRICT;
CREATE TABLE mixed_facts (id bigint, entity_id int, day date, region text, doc jsonb);
INSERT INTO mixed_facts SELECT g, 1, DATE '2024-01-15', CASE WHEN g % 2 = 0 THEN 'east' ELSE 'west' END,
  '{"items":[{"raw":"a","amount":5}]}' FROM generate_series(1, 12000) g;
CREATE INDEX mixed_i ON mixed_facts USING sift_col (id, entity_id, day, region, doc) WITH
  (key_order = 'id', paths = 'doc.items[]{raw astext, amount float8}', preagg = 'cube(entity_id)',
   list_lookup = 'doc.items: entity_id -> entities(id, kind) | rules(kind, raw=raw) -> (mapped)');
SELECT EXISTS (SELECT FROM pg_temp.derived_cubes('mixed_i') WHERE NOT core AND covered > 0) AS text_dimension_cube;
INSERT INTO mixed_facts SELECT g, 1, DATE '2024-01-15', repeat('x', 1025),
  '{"items":[{"raw":"b","amount":5}]}' FROM generate_series(12001, 12512) g;
SELECT sift._test_f2_slab_flush('mixed_i', 1, NULL) AS mixed_flushed;
SELECT done FROM sift._test_f2_compact('mixed_i', 1, NULL,
  (SELECT array_agg(part_gen) FROM sift._test_f2_parts('mixed_i', 1, NULL)));
SELECT cat, sum(facts) FROM pg_temp.derived('mixed_i') WHERE current GROUP BY cat ORDER BY cat;
SELECT count(*) = 0 AS mixed_integrity FROM sift.check('mixed_i');
DROP TABLE mixed_facts;
DROP TABLE facts, rules, entities;
CREATE EXTENSION dblink;
CREATE TABLE storage_rows (id bigint, payload text);
CREATE INDEX storage_i ON storage_rows USING sift_col (id, payload) WITH (key_order = 'id', compression = 'none');
CREATE TEMP TABLE storage_holes (start bigint, nblocks int);
DO $$
BEGIN
  FOR b IN 1..8 LOOP
    INSERT INTO storage_holes SELECT * FROM sift._test_f2_alloc('storage_i', 32);
    COMMIT;
    INSERT INTO storage_rows SELECT -400 * b - g, repeat(md5((b * 400 + g)::text), 8) FROM generate_series(1, 400) g;
    COMMIT;
    PERFORM sift._test_f2_slab_flush('storage_i', 1, NULL);
    COMMIT;
  END LOOP;
END $$;
INSERT INTO storage_rows SELECT g, repeat(md5(g::text), 4) FROM generate_series(1, 8000) g;
SELECT high_water AS before_reuse FROM sift.space('storage_i') \gset
SELECT count(*) AS holes_released
FROM (SELECT sift._test_f2_release('storage_i', start, nblocks, 'none') FROM storage_holes) h;
SELECT sift._test_f2_reclaim('storage_i') >= (SELECT sum(nblocks) FROM storage_holes) AS reuse_available;
SELECT free_extents >= 8 AND largest_free_extent <= 128 AS fragmented_holes FROM sift.space('storage_i');

CREATE PROCEDURE reuse_batches() LANGUAGE plpgsql AS $$
BEGIN
  FOR b IN 1..12 LOOP
    INSERT INTO storage_rows SELECT 8000 + 256 * b + g, repeat(md5((b * g)::text), 4) FROM generate_series(1, 256) g;
    COMMIT;
    PERFORM sift._test_f2_slab_flush('storage_i', 1, NULL);
    COMMIT;
    PERFORM sift._test_f2_compact_step('storage_i', 1, 1);
    COMMIT;
  END LOOP;
END $$;

CALL reuse_batches();
SELECT high_water = :before_reuse AND relation_blocks <= :before_reuse AS reused_within_high_water
FROM sift.space('storage_i');

SELECT count(DISTINCT h.start) >= 2 AS reused_multiple_holes
FROM storage_holes h JOIN sift.col_extents('storage_i') e
  ON e.first_block < h.start + h.nblocks AND h.start < e.first_block + e.nblocks
WHERE e.what = 'part';

-- Keep the relocation hole reserved until the live parts and deletion vector are above it.
TRUNCATE storage_rows;
SELECT (sift._test_f2_alloc('storage_i', 256)).start AS tail_hole \gset
DO $$
BEGIN
  FOR b IN 1..12 LOOP
    INSERT INTO storage_rows SELECT -256 * b - g, repeat(md5((b * 256 + g)::text), 7)
    FROM generate_series(1, 256) g;
    COMMIT;
    PERFORM sift._test_f2_slab_flush('storage_i', 1, NULL);
    COMMIT;
  END LOOP;
END $$;
INSERT INTO storage_rows SELECT i, repeat(md5(i::text), 7) FROM generate_series(1, 8192) i;
DELETE FROM storage_rows WHERE id BETWEEN 1 AND 6800;
SELECT sift._test_f2_release('storage_i', :tail_hole, 256, 'none') IS NOT NULL AS tail_hole_released;
BEGIN;
SET LOCAL enable_indexscan = off;
SET LOCAL enable_indexonlyscan = off;
SET LOCAL enable_bitmapscan = off;
CREATE TEMP TABLE storage_expected AS SELECT id, payload FROM storage_rows WHERE id >= 1;
COMMIT;
CREATE FUNCTION pg_temp.part_blocks(regclass, bigint, bigint)
  RETURNS TABLE(part_gen bigint, header_block bigint, dv_block bigint)
  AS '$libdir/pg_sift', 'sift_test_f2_part_blocks' LANGUAGE C;
CREATE TEMP TABLE storage_before AS
SELECT * FROM pg_temp.part_blocks('storage_i', 1, NULL) WHERE dv_block IS NOT NULL;
CREATE FUNCTION pg_temp.tail_relocate(regclass, bool) RETURNS bigint
  AS '$libdir/pg_sift', 'sift_test_f2_tail_relocate' LANGUAGE C STRICT;
SELECT dblink_connect('reader', format('dbname=%s port=%s host=%s user=%s', current_database(), current_setting('port'), current_setting('unix_socket_directories'), current_user)) AS connected;
SELECT dblink_exec('reader', 'BEGIN ISOLATION LEVEL REPEATABLE READ') AS reading;
SELECT dblink_exec('reader', 'SET LOCAL enable_seqscan = off') AS scan_index;
SELECT count(*) > 0 AS holds_index
FROM dblink('reader', $$SELECT part_gen FROM sift._test_f2_parts('storage_i', 1, NULL)$$) AS p(part_gen bigint);
SELECT pg_relation_size('storage_i') AS before_move \gset
SELECT pg_temp.tail_relocate('storage_i', true) * current_setting('block_size')::int = :before_move AS reader_prevents_truncate;
SELECT EXISTS (
  SELECT FROM storage_before b JOIN pg_temp.part_blocks('storage_i', 1, NULL) a USING (part_gen)
  WHERE a.header_block <> b.header_block AND a.dv_block < b.dv_block
) AS moved_header_and_dv;
SELECT $$SELECT count(*) AS live, count(*) FILTER (WHERE id BETWEEN 1 AND 6800) AS deleted
         FROM storage_rows WHERE id >= 1$$ AS reader_count_sql \gset
SELECT bool_or(line = 'Custom Scan (Sift Aggregate)') AND bool_or(line = '  Index: storage_i') AS reader_uses_index
FROM dblink('reader', 'EXPLAIN (COSTS OFF) ' || :'reader_count_sql') AS p(line text);
SELECT deleted = 0 AND live = (SELECT count(*) FROM storage_expected) AS reader_dv_correct
FROM dblink('reader', :'reader_count_sql') AS n(live bigint, deleted bigint);
WITH observed AS (
  SELECT * FROM dblink('reader', 'SELECT id, payload FROM storage_rows WHERE id >= 1') AS t(id bigint, payload text)
)
SELECT NOT EXISTS ((TABLE observed EXCEPT ALL TABLE storage_expected) UNION ALL
                   (TABLE storage_expected EXCEPT ALL TABLE observed)) AS reader_correct;
SELECT dblink_exec('reader', 'COMMIT') AS committed;
SELECT dblink_disconnect('reader') AS disconnected;
SELECT done AS dead_part_rewritten
FROM sift._test_f2_compact('storage_i', 1, NULL, (SELECT array_agg(part_gen) FROM storage_before));
SELECT pg_temp.tail_relocate('storage_i', false) * current_setting('block_size')::int * 100 <= :before_move * 35 AS shrank_after_reader;
SELECT count(*) = 0 AS storage_clean FROM sift.check('storage_i');

DROP PROCEDURE reuse_batches();
DROP TABLE storage_rows;
CREATE TABLE routing_rows (id bigint, payload text);
CREATE INDEX routing_i ON routing_rows USING sift_col (id, payload) WITH (key_order = 'id');
SELECT sift._test_maint_workers_hold(256) > 0 AS workers_held;
INSERT INTO routing_rows SELECT g, md5(g::text) FROM generate_series(1, 512) g;
SELECT sift._test_f2_slab_flush('routing_i', 1, NULL) AS routing_flushed;
SELECT part_gen AS normal_l0 FROM sift._test_f2_parts('routing_i', 1, NULL) WHERE level = 0 \gset
SET sift.async_maintenance = on;
DELETE FROM routing_rows WHERE id <= 128;
SET sift.async_maintenance = off;
SELECT job = 'compact_l1' AND priority BETWEEN 1000 AND 9999 AS normal_l1_queued
FROM sift_internal.maint_queue() WHERE relation = 'routing_i'::regclass AND job IN ('compact_l1', 'compact_l2');
SELECT sift._test_f2_compact_step('routing_i', 1, 1) = 'done' AS normal_step;
SELECT count(*) = 1 AND bool_and(level = 1 AND part_gen <> :normal_l0 AND nrows = 384) AS normal_l0_rewritten
FROM sift._test_f2_parts('routing_i', 1, NULL);

CREATE TABLE pressure_rows (id bigint, payload text);
INSERT INTO pressure_rows SELECT g, md5(g::text) FROM generate_series(1, 512) g;
CREATE INDEX pressure_i ON pressure_rows USING sift_col (id, payload) WITH (key_order = 'id');
INSERT INTO pressure_rows SELECT g, md5(g::text) FROM generate_series(513, 1024) g;
SELECT sift._test_f2_slab_flush('pressure_i', 1, NULL) AS pressure_flushed;
SELECT part_gen AS pressure_l0 FROM sift._test_f2_parts('pressure_i', 1, NULL) WHERE level = 0 \gset
SET sift.async_maintenance = on;
DELETE FROM pressure_rows WHERE id BETWEEN 513 AND 640;
SET sift.async_maintenance = off;
SELECT job = 'compact_l1' AND priority BETWEEN 1000 AND 9999 AS pressure_l1_queued
FROM sift_internal.maint_queue() WHERE relation = 'pressure_i'::regclass AND job IN ('compact_l1', 'compact_l2');
SELECT start AS pressure_start FROM sift._test_f2_alloc('pressure_i', 128) \gset
SELECT dblink_connect('pressure_reader', format('dbname=%s port=%s host=%s user=%s', current_database(), current_setting('port'), current_setting('unix_socket_directories'), current_user)) AS connected;
SELECT dblink_exec('pressure_reader', 'BEGIN ISOLATION LEVEL REPEATABLE READ') AS reading;
SELECT x IS NOT NULL AS holds_snapshot FROM dblink('pressure_reader', 'SELECT pg_current_snapshot()::text') AS s(x text);
SELECT sift._test_f2_release('pressure_i', :pressure_start, 128, 'now');
SELECT sift._test_f2_compact_step('pressure_i', 1, 2) = 'deferred' AS pressure_l2_deferred;
SELECT sift._test_f2_compact_step('pressure_i', 1, 1) = 'done' AS pressure_step;
SELECT count(*) FILTER (WHERE level = 0) = 0 AND count(*) FILTER (WHERE level = 1 AND nrows = 384) = 1
       AND count(*) FILTER (WHERE part_gen = :pressure_l0) = 0 AS pressure_l0_rewritten
FROM sift._test_f2_parts('pressure_i', 1, NULL);
SELECT dblink_disconnect('pressure_reader') AS disconnected;
SELECT sift._test_maint_workers_hold(0) AS workers_released;
DROP TABLE routing_rows, pressure_rows;
DROP EXTENSION dblink;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
