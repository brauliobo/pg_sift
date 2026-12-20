-- A part whose per_fact rollup holds about one fact a cell stores no rollup cells, so readers read its rows. Merging it
-- with a part that keeps its rollup must leave the merged rollup uncovered, not answer from the other part's cells alone.
\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;
SET sift.agg_force = on;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, body jsonb NOT NULL) WITH (autovacuum_enabled = false);
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, body)
  WITH (key_order = 'id', paths = 'body.items[]{key astext, val float8}', preagg = 'off');
-- Four entities with many facts each: the rollup by entity folds them
INSERT INTO facts SELECT i, i % 4, jsonb_build_object('items', jsonb_build_array(
  jsonb_build_object('key', 'k' || i % 3, 'val', i % 7), jsonb_build_object('key', 'k' || i % 5, 'val', 1)))
FROM generate_series(1, 8192) i;
-- One fact an entity: the rollup would repeat every fact, so the part stores none of its cells
INSERT INTO facts SELECT i, i, jsonb_build_object('items', jsonb_build_array(
  jsonb_build_object('key', 'k' || i % 3, 'val', i % 7), jsonb_build_object('key', 'k' || i % 5, 'val', 1)))
FROM generate_series(100001, 108192) i;
SELECT count(*) = 2 AS two_parts FROM sift._test_f2_parts('facts_col', 1, NULL) WHERE level = 1;

CREATE INDEX facts_pf ON facts USING sift_preagg (entity_id)
  WITH (base = facts_col, unnest = 'body.items', dims = 'key', measures = 'avg(val), count(val), per_fact',
        granularity = 'part', refresh = 'manual');
SELECT busy FROM sift.maintain('facts_pf');

\i test/common/sql/agg/parity_default.sql

SELECT $$WITH pf AS (SELECT f.id, f.entity_id, avg(it.val) v, count(it.val) n
  FROM facts f, LATERAL jsonb_to_recordset(f.body->'items') it(key text, val float8)
  WHERE it.val IS NOT NULL GROUP BY f.id, f.entity_id)
  SELECT entity_id, round(avg(v)::numeric, 6) av, sum(n) tn, count(*) fc FROM pf GROUP BY entity_id$$ AS by_entity \gset

SELECT pg_temp.check_parity(:'by_entity') AS before_merge;

SELECT done FROM sift._test_f2_compact('facts_col', 1, NULL,
  (SELECT array_agg(part_gen ORDER BY part_gen)::bigint[] FROM sift._test_f2_parts('facts_col', 1, NULL) WHERE level = 1));
SELECT sift.stats_reset();
SELECT busy FROM sift.maintain('facts_pf');
SELECT value = 0 AS merged_without_rescan FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SELECT pg_temp.check_parity(:'by_entity') AS after_merge;

DROP TABLE facts;
DROP EXTENSION pg_sift_test, pg_sift;
