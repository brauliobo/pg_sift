\set ECHO none
\set ON_ERROR_STOP on
\pset tuples_only on
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;
SET sift.test_limits = 'f2_granule_rows=64,l0_slab_flush_rows=512';
CREATE TABLE facts (entity_id bigint, event_date date, body text);
CREATE INDEX facts_col ON facts USING sift_col(entity_id, event_date, body) WITH (key_order = 'entity_id', preagg = 'off');
DO $$
BEGIN
 FOR b IN 0..15 LOOP
  FOR c IN 0..1 LOOP
   INSERT INTO facts SELECT (i / 64)*1024 + b*64 + i%64, date '2020-01-01', md5((i+c*10000)::text) FROM generate_series(0,2047) i;
   COMMIT;
  END LOOP;
  PERFORM sift._test_f2_compact('facts_col', 1, NULL, array_agg(part_gen)) FROM sift._test_f2_parts('facts_col',1,NULL) WHERE level=1;
  COMMIT;
 END LOOP;
END $$;
SELECT 'cold', count(*) = 16 AND bool_and(flags & 64 <> 0)
FROM sift._test_f2_parts('facts_col', 1, NULL) WHERE level = 2;
SELECT sift._test_f2_compact_step('facts_col', 1, 2) AS step \gset
SELECT 'pruning', count(*) > 1 FROM sift._test_f2_parts('facts_col', 1, NULL) WHERE level = 2;
SET sift.agg_force = on;
SELECT 'rows', count(*) = 65536 AND sum(entity_id) = 65536::bigint * 32767 / 2 FROM facts;
DROP TABLE facts;
RESET sift.test_limits;
CREATE TABLE facts (entity_id bigint, body text);
INSERT INTO facts SELECT i, md5(i::text) FROM generate_series(1,12288) i;
CREATE INDEX facts_col ON facts USING sift_col(entity_id, body) WITH (key_order = 'entity_id', preagg = 'off');
DO $$
BEGIN
 FOR b IN 0..3 LOOP
  FOR c IN 1..2 LOOP
   INSERT INTO facts SELECT i + least(b,1)*20000, md5(i::text) FROM generate_series(1, CASE WHEN b = 0 THEN 128 ELSE 900 END) i;
   COMMIT;
   PERFORM sift._test_f2_slab_flush('facts_col', 1, NULL);
   COMMIT;
  END LOOP;
  PERFORM sift._test_f2_compact('facts_col', 1, NULL, array_agg(part_gen)) FROM sift._test_f2_parts('facts_col',1,NULL) WHERE level=0;
  COMMIT;
 END LOOP;
END $$;
SELECT part_gen AS original FROM sift._test_f2_parts('facts_col', 1, NULL) WHERE level = 2 \gset
SELECT 'components', count(*) = 4 FROM sift._test_f2_parts('facts_col', 1, NULL) WHERE level = 1;
SELECT sift._test_f2_compact_step('facts_col', 1, 2) AS step \gset
SELECT 'local_cost', count(*) = 3 AND count(*) FILTER (WHERE level = 2) = 2 AND bool_or(part_gen = :original AND level = 2)
FROM sift._test_f2_parts('facts_col', 1, NULL);
SELECT 'rows', count(*) = 17944 AND count(*) FILTER (WHERE entity_id > 20000) = 5400 FROM facts;
DROP TABLE facts;
DROP EXTENSION pg_sift_test, pg_sift;
