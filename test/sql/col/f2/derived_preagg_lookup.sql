\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
\ir test/common/sql/col/f2/derived_preagg_wal.sql
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';
SET sift.enable_agg = on;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=128';

CREATE TABLE t_entities (entity_id int PRIMARY KEY, etype text NOT NULL);
CREATE TABLE t_group_members (group_id int NOT NULL, entity_id int NOT NULL, deleted_at timestamp);
CREATE UNIQUE INDEX t_group_members_active ON t_group_members (entity_id, group_id) WHERE deleted_at IS NULL;
CREATE TABLE t_lmap (
  id int PRIMARY KEY, etype text, cat text, sub text, mapped_cat text, mapped_sub text, scope_ids int[],
  bad_div int NOT NULL DEFAULT 0
);
CREATE TABLE t_facts (
  id int PRIMARY KEY, entity_id int, event_date date, deleted_at timestamp,
  doc jsonb, source_id int, composition int, metrics jsonb DEFAULT '{"overall": 1, "combined": 2, "k": 3}'
);
CREATE INDEX t_entities_journal ON t_entities USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX t_lmap_journal ON t_lmap USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX t_lmap_key ON t_lmap (etype, cat, sub);

INSERT INTO t_entities VALUES (1, 'a'), (2, 'c'), (3, 'b');
INSERT INTO t_group_members VALUES (10, 1, NULL), (10, 2, NULL), (20, 3, NULL);
INSERT INTO t_lmap VALUES
  (1, 'a', 'x', 'a', 'combined', 'same', NULL),
  (2, 'a', 'y', 'b', 'combined', 'same', '{}'),
  (3, 'a', 'x', 'a', 'excluded', 'other', '{1}'),
  (4, 'a', 'x', 'a', NULL, 'other', '{}'),
  (5, 'b', 'x', 'a', 'alternate', 'same', '{}'),
  (6, 'c', 'x', 'a', 'combined', 'same', '{}'),
  (7, 'c', 'y', 'b', 'combined', 'same', '{}');
INSERT INTO t_facts
SELECT g, CASE WHEN g <= 128 THEN 1 ELSE 2 + g % 2 END, DATE '2025-02-01', NULL,
       CASE WHEN g > 128 AND g % 2 = 1 THEN '{"mapped":true}'::jsonb ELSE '{}'::jsonb END ||
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', 'x', 'sub', 'a', 'pol', 'positive', 'score', CASE WHEN g % 2 = 0 THEN 10 ELSE 9 END),
         jsonb_build_object('cat', 'y', 'sub', 'b', 'pol', 'negative', 'score', 8),
         jsonb_build_object('cat', 'missing', 'sub', 'c', 'pol', 'neutral', 'score', CASE WHEN g % 2 = 0 THEN 0 ELSE 2 END))),
       g % 2, g / 5 % 3
FROM generate_series(1, 768) g;

VACUUM (FREEZE, ANALYZE) t_entities, t_group_members, t_lmap, t_facts;
SELECT $$entity_id -> t_entities(entity_id, etype) | t_lmap(etype, cat=cat, sub=sub) -> (mapped_cat, mapped_sub) where COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND mapped_cat IS NOT NULL bypass doc.mapped$$ AS lookup \gset
CREATE INDEX t_facts_col ON t_facts USING sift_col
  (id, entity_id, event_date, deleted_at, doc, source_id, composition, metrics)
WITH (key_order = 'entity_id, event_date',
      paths = 'metrics.* float8, doc.mapped astext, doc.items[]{cat astext, sub astext, pol astext, score float8}',
      preagg = 'off',
      scope = 'group_id: entity_id -> t_group_members(entity_id, group_id) using t_group_members_active max_multiplicity(3)');

CREATE INDEX t_facts_list ON t_facts USING sift_preagg(entity_id, date_trunc('month', event_date::timestamp))
WITH (unnest = 'doc.items', dims = 'mapped_cat, mapped_sub',
      measures = 'avg(score), count(score), buckets(score, 6, 8), per_fact',
      element_enum = 'pol', granularity = 'granule', list_lookup = :'lookup') WHERE deleted_at IS NULL;
SELECT state, live_rows FROM sift.status('t_facts_list');
SELECT count(*) AS problems FROM sift.check('t_facts_list');
CREATE FUNCTION pg_temp.item_ctes(shared boolean) RETURNS text LANGUAGE sql AS $body$
SELECT format($query$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]')),
                        ('prev', daterange('2025-01-01', '2025-06-30', '[]'))) p(period, rng)
),
all_dates AS (SELECT period FROM periods),
base_facts AS %1$s(
  SELECT f.id, f.entity_id, p.period AS bperiod, e.etype, f.doc, f.source_id, f.composition, %2$s
  FROM t_facts f
  JOIN periods p ON f.event_date <@ p.rng
  JOIN t_entities e ON e.entity_id = f.entity_id
  WHERE f.deleted_at IS NULL
    AND f.entity_id IN (SELECT entity_id FROM t_group_members WHERE deleted_at IS NULL AND group_id = 10)
    AND f.event_date BETWEEN '2025-01-01' AND '2025-12-31'
),
mapped_items AS %3$s(
  SELECT bf.id, bf.entity_id, bf.bperiod, bf.source_id, bf.composition%4$s, mi.cat, mi.sub, mi.pol, mi.score
  FROM base_facts bf
  JOIN LATERAL (
    SELECT CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.src_cat ELSE rm.mapped_cat END AS cat,
           CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.src_sub ELSE rm.mapped_sub END AS sub,
           it.pol, it.score
    FROM LATERAL (
      SELECT cat AS src_cat, sub AS src_sub, pol, score
      FROM jsonb_to_recordset(bf.doc -> 'items') AS it(cat text, sub text, pol text, score float8)
      WHERE it.score IS NOT NULL
    ) it
    LEFT JOIN LATERAL (
      SELECT mapped_cat, mapped_sub
      FROM t_lmap
      WHERE mapped_cat IS NOT NULL AND COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND mapped_cat IS NOT NULL
        AND t_lmap.etype = bf.etype
        AND t_lmap.cat = it.src_cat
        AND t_lmap.sub = it.src_sub
        AND NOT jsonb_exists(bf.doc, 'mapped')
      LIMIT 1
    ) rm ON true
  ) mi ON true
  %5$s
)
$query$,
CASE WHEN NOT shared THEN 'NOT MATERIALIZED ' END,
CASE WHEN shared THEN 'f.metrics' ELSE 'date_trunc(''month'', f.event_date::timestamptz)::date AS month' END,
CASE WHEN shared THEN 'MATERIALIZED ' ELSE 'NOT MATERIALIZED ' END,
CASE WHEN NOT shared THEN ', bf.month' END,
CASE WHEN NOT shared THEN 'WHERE mi.cat IS NOT NULL' END);
$body$;

SELECT pg_temp.item_ctes(false) || $q$
SELECT a.cat, a.sub, ad.period, round(avg(a.score)::numeric,6) AS avg_score, sum(a.n)
FROM all_dates ad LEFT JOIN (
  SELECT id, entity_id, bperiod, cat, sub, avg(score) AS score, count(*) AS n
  FROM mapped_items GROUP BY id, entity_id, bperiod, cat, sub
) a ON a.bperiod=ad.period
GROUP BY 1,2,3 ORDER BY 1,2,3
$q$ AS q \gset

CREATE FUNCTION pg_temp.list_heap_access() RETURNS bigint[] LANGUAGE sql AS $$
  SELECT array_agg(ARRAY[pg_stat_get_xact_tuples_fetched(r), pg_stat_get_xact_tuples_returned(r),
                         pg_stat_get_xact_blocks_fetched(r)] ORDER BY ord)
  FROM unnest(ARRAY['t_facts'::regclass, 't_lmap'::regclass, 't_entities'::regclass]) WITH ORDINALITY t(r, ord)
$$;

CREATE FUNCTION pg_temp.check_list(q text, expected_arms int DEFAULT 1, entity_rows int DEFAULT 0,
                                   OUT parity bool, OUT stored bool, OUT heap_access_ok bool)
LANGUAGE plpgsql AS $$
DECLARE
  plan jsonb;
  pre jsonb;
  reads_before bigint[];
  reads_after bigint[];
  actual text[];
  expected text[];
BEGIN
  SET LOCAL plan_cache_mode = force_generic_plan;
  EXECUTE 'PREPARE preagg_list_test AS ' || q;
  EXECUTE 'EXPLAIN EXECUTE preagg_list_test';
  reads_before := pg_temp.list_heap_access();
  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, COSTS OFF, TIMING OFF, SUMMARY OFF) EXECUTE preagg_list_test' INTO plan;
  reads_after := pg_temp.list_heap_access();
  DEALLOCATE preagg_list_test;
  -- The fact visibility map costs one page probe per stored arm. Cold execution
  -- also builds the entity inner join from one heap page and caches it for the other arms.
  heap_access_ok := reads_after[1:1][1:2] = reads_before[1:1][1:2]
                AND reads_after[1][3] - reads_before[1][3] <= expected_arms
                AND reads_after[2:2] = reads_before[2:2]
                AND reads_after[3][1] = reads_before[3][1]
                AND reads_after[3][2] - reads_before[3][2] = entity_rows
                AND reads_after[3][3] - reads_before[3][3] = least(entity_rows, 1);
  pre := jsonb_path_query_first(plan, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")');
  stored := coalesce((pre->>'Pre-Aggregated Granules')::int, 0) > 0
         AND coalesce((pre->>'Stored Preaggregate Arms')::int, 0) = expected_arms
         AND coalesce((pre->>'Streamed Arms')::int, 0) = 0;
  EXECUTE 'SELECT array_agg(t::text ORDER BY t::text) FROM (' || q || ') t' INTO actual;
  SET LOCAL sift.enable_agg = off;
  EXECUTE 'SELECT array_agg(t::text ORDER BY t::text) FROM (' || q || ') t' INTO expected;
  SET LOCAL sift.enable_agg = on;
  parity := actual IS NOT DISTINCT FROM expected;
END $$;

SELECT replace(pg_temp.item_ctes(false), 'WHERE mi.cat IS NOT NULL', '') || $q$
, arms AS (
  SELECT id, entity_id, bperiod, cat, sub, avg(score) AS score, count(*) FILTER (WHERE pol = 'positive') AS positive
  FROM mapped_items WHERE cat IS NOT NULL GROUP BY 1, 2, 3, 4, 5
  UNION ALL
  SELECT id, entity_id, bperiod, cat, NULL::text, avg(score), count(*) FILTER (WHERE pol = 'positive')
  FROM mapped_items WHERE cat IS NOT NULL GROUP BY 1, 2, 3, 4
  UNION ALL
  SELECT id, entity_id, bperiod, NULL::text, NULL::text, avg(score), count(*) FILTER (WHERE pol = 'positive')
  FROM mapped_items GROUP BY 1, 2, 3
)
SELECT a.cat, a.sub, ad.period, round(avg(a.score)::numeric, 6), sum(a.positive),
       count(DISTINCT a.id), count(DISTINCT a.entity_id),
       count(DISTINCT a.id) FILTER (WHERE a.score < 6),
       count(DISTINCT a.id) FILTER (WHERE a.score >= 8)
FROM all_dates ad LEFT JOIN arms a ON a.bperiod = ad.period
GROUP BY 1, 2, 3 ORDER BY 1, 2, 3
$q$ AS arms_q \gset
SELECT used FROM sift.explain_why(:'arms_q') WHERE arm = 'sift_preagg';
SELECT * FROM pg_temp.check_list(:'arms_q', 3, 3);
SELECT * FROM pg_temp.check_list(:'arms_q', 3);

SELECT * FROM pg_temp.check_list(:'q');
SELECT pg_current_wal_insert_lsn() AS refresh_lsn \gset
SELECT busy FROM sift.maintain('t_facts_list');
INSERT INTO preagg_wal_mark DEFAULT VALUES \g /dev/null
SELECT * FROM pg_temp.preagg_wal_stats('t_facts_list', :'refresh_lsn');
UPDATE t_lmap SET mapped_sub = 'changed' WHERE id = 1;
BEGIN;
SET LOCAL work_mem = '512kB';
SELECT parity FROM pg_temp.check_list(:'q');
UPDATE t_lmap SET mapped_sub = 'revised' WHERE id = 2;
SELECT parity FROM pg_temp.check_list(:'q');
ROLLBACK;
SELECT parity, stored FROM pg_temp.check_list(:'q');
CREATE TEMP TABLE old_list_blocks AS SELECT * FROM pg_temp.preagg_payload_blocks('t_facts_list') AS payload(blk);
CREATE TEMP TABLE old_list_payloads AS SELECT part_gen FROM sift.parts('t_facts_list');
SELECT pg_current_wal_insert_lsn() AS refresh_lsn \gset
SELECT busy FROM sift.maintain('t_facts_list');
INSERT INTO preagg_wal_mark DEFAULT VALUES \g /dev/null
SELECT NOT EXISTS (SELECT FROM pg_temp.preagg_wal_blocks('t_facts_list', :'refresh_lsn') AS written(blk)
                    JOIN old_list_blocks USING (blk)) AS no_previous_payload_writes,
       (SELECT count(*) = 1 FROM (SELECT part_gen FROM sift.parts('t_facts_list') EXCEPT TABLE old_list_payloads) new_payloads)
          AS one_lookup_payload;
SELECT pg_current_wal_insert_lsn() AS refresh_lsn \gset
SELECT busy FROM sift.maintain('t_facts_list');
INSERT INTO preagg_wal_mark DEFAULT VALUES \g /dev/null
SELECT * FROM pg_temp.preagg_wal_stats('t_facts_list', :'refresh_lsn');
DROP TABLE old_list_blocks, old_list_payloads;
SELECT * FROM pg_temp.check_list(:'q');
INSERT INTO t_lmap VALUES (8, 'a', 'missing', 'c', 'new', 'same', '{}');
SELECT parity FROM pg_temp.check_list(:'arms_q', 3);
SELECT busy FROM sift.maintain('t_facts_list');
SELECT * FROM pg_temp.check_list(:'arms_q', 3);
UPDATE t_lmap SET cat = 'other' WHERE id = 8;
SELECT busy FROM sift.maintain('t_facts_list');
SELECT * FROM pg_temp.check_list(:'arms_q', 3);
DELETE FROM t_lmap WHERE id = 8;
SELECT busy FROM sift.maintain('t_facts_list');
SELECT * FROM pg_temp.check_list(:'arms_q', 3);
SELECT count(*) AS lookup_index_dependencies FROM pg_depend
WHERE objid = 't_facts_list'::regclass AND refclassid = 'pg_class'::regclass AND refobjsubid = 0
  AND refobjid IN ('t_entities_pkey'::regclass, 't_entities_journal'::regclass, 't_lmap_journal'::regclass);
BEGIN;
ALTER TABLE t_entities ALTER COLUMN etype TYPE varchar;
ROLLBACK;
BEGIN;
ALTER TABLE t_lmap ALTER COLUMN mapped_sub TYPE varchar;
ROLLBACK;

ALTER INDEX t_facts_list RESET (list_lookup, dims, element_enum);
SELECT count(*) AS lookup_dependencies FROM pg_depend
WHERE objid = 't_facts_list'::regclass AND refclassid = 'pg_class'::regclass
  AND refobjid IN ('t_entities'::regclass, 't_lmap'::regclass, 't_entities_pkey'::regclass,
                   't_entities_journal'::regclass, 't_lmap_journal'::regclass);
SELECT busy FROM sift.maintain('t_facts_list');
SELECT count(*) AS problems FROM sift.check('t_facts_list');
DROP INDEX t_facts_list;

CREATE INDEX t_lmap_partial ON t_lmap (etype, cat, sub) WHERE mapped_cat IS NOT NULL;
CREATE INDEX t_lmap_expression ON t_lmap (etype, lower(cat));
INSERT INTO t_facts
SELECT id + 768 * g, entity_id, event_date, deleted_at, doc, source_id, composition, metrics
FROM t_facts CROSS JOIN generate_series(1, 5) g;
VACUUM (FREEZE, ANALYZE) t_facts;
SELECT count(*) >= 2 AS multiple_base_parts FROM sift.parts('t_facts_col') WHERE kind = 'immutable';
ALTER TABLE t_facts SET (parallel_workers = 2);
SET min_parallel_table_scan_size = 0;
SET max_parallel_maintenance_workers = 2;
SET sift.test_par_workers = 0;
CREATE INDEX t_facts_list ON t_facts USING sift_preagg(entity_id, date_trunc('month', event_date::timestamp))
WITH (unnest = 'doc.items', dims = 'mapped_cat, mapped_sub',
      measures = 'avg(score), count(score), buckets(score, 6, 8), per_fact',
      element_enum = 'pol', granularity = 'granule', list_lookup = :'lookup') WHERE deleted_at IS NULL;
SELECT current_setting('sift.test_par_workers')::int >= 1 AS launched,
       (SELECT count(*) FROM sift.check('t_facts_list')) AS problems;
SELECT parity, stored FROM pg_temp.check_list(:'q');

DROP TABLE t_facts, t_entities, t_lmap, t_group_members;

CREATE TABLE tenants (id int PRIMARY KEY, kind text NOT NULL, updated_at int);
CREATE TABLE category_map (id int PRIMARY KEY, kind text, raw_key text, category text);
CREATE INDEX tenants_col ON tenants USING sift_col (id, kind) WITH (track_changes = 'id');
CREATE INDEX category_map_col ON category_map USING sift_col (id, kind) WITH (track_changes = 'id');
CREATE INDEX category_map_key ON category_map (kind, raw_key);
INSERT INTO tenants VALUES (1, 'a'), (2, 'b');
INSERT INTO category_map VALUES (1, 'a', 'x', 'first'), (2, 'b', 'x', 'second');
CREATE TABLE events (id int PRIMARY KEY, tenant_id int, occurred date, events jsonb, marker numeric(8,2))
WITH (parallel_workers = 2);
INSERT INTO events
SELECT i, 1 + i % 2, DATE '2025-01-01' + (i - 1) / 256,
       jsonb_build_object('items', jsonb_build_array(jsonb_build_object('key', 'x', 'score', i % 13))) ||
       CASE WHEN (i - 1) % 256 >= 128 THEN '{"mapped":true}'::jsonb ELSE '{}'::jsonb END,
       CASE WHEN i = 129 THEN 'NaN'::numeric ELSE 1 END
FROM generate_series(1, 4096) i;
VACUUM (FREEZE, ANALYZE) events, tenants, category_map;
SET max_parallel_maintenance_workers = 0;
CREATE INDEX events_col ON events USING sift_col (occurred, id, tenant_id, events, marker)
WITH (key_order = 'occurred, id', time_slice = '1 day', preagg = 'off',
      paths = 'events.mapped astext, events.items[]{key astext, score float8}');
SELECT count(*) >= 16 AND min(granules) = 2 AS lookup_base_parts FROM sift.parts('events_col') WHERE level > 0;

SELECT $$tenant_id -> tenants(id, kind) | category_map(kind, raw_key=key) -> (category)
  where category IS NOT NULL bypass events.mapped$$ AS events_lookup \gset
BEGIN;
SET LOCAL max_parallel_maintenance_workers = 2;
UPDATE category_map SET category = 'third' WHERE id = 1;
CREATE INDEX events_items_part ON events USING sift_preagg (tenant_id)
WITH (unnest = 'events.items', dims = 'category', measures = 'avg(score), per_fact',
      granularity = 'part', list_lookup = :'events_lookup');
SELECT workers_launched > 0 AS parallel_part_lookup FROM sift._test_build_stats();
CREATE INDEX events_items_granule ON events USING sift_preagg (tenant_id)
WITH (unnest = 'events.items', dims = 'category', measures = 'avg(score), per_fact',
      granularity = 'granule', list_lookup = :'events_lookup');
SELECT workers_launched > 0 AS parallel_granule_lookup FROM sift._test_build_stats();
SELECT $$WITH mapped AS NOT MATERIALIZED (
  SELECT e.id, e.tenant_id, m.category, m.score
  FROM events e JOIN tenants t ON t.id = e.tenant_id
  JOIN LATERAL (
    SELECT CASE WHEN jsonb_exists(e.events, 'mapped') THEN it.key ELSE cm.category END AS category, it.score
    FROM LATERAL (
      SELECT key, score FROM jsonb_to_recordset(e.events->'items') r(key text, score float8) WHERE score IS NOT NULL
    ) it
    LEFT JOIN LATERAL (
      SELECT category FROM category_map
      WHERE kind = t.kind AND raw_key = it.key AND category IS NOT NULL AND NOT jsonb_exists(e.events, 'mapped')
      LIMIT 1
    ) cm ON true
  ) m ON true
  WHERE m.category IS NOT NULL
)
SELECT tenant_id, category, count(DISTINCT id), round(avg(score)::numeric, 6)
FROM (SELECT id, tenant_id, category, avg(score) AS score FROM mapped GROUP BY 1, 2, 3) f
GROUP BY 1, 2$$ AS events_q \gset
SELECT pg_temp.derived_same(:'events_q') AS in_transaction_lookup_parity;
COMMIT;
SELECT count(*) = 16 AND sum(rows) = 4096 AND min(preagg_bytes) > 0 AS part_lookup_populated
FROM sift.parts('events_items_part');
SELECT count(*) AS problems FROM sift.check('events_items_part');
BEGIN;
DROP INDEX events_items_granule;
SELECT pg_temp.derived_same(:'events_q') AND
       pg_temp.derived_plan(:'events_q')->>'Pre-Aggregated Granules' = '32' AS stored_part_lookup_parity;
ROLLBACK;
DROP INDEX events_items_part;
SELECT pg_temp.derived_same(:'events_q') AND
       pg_temp.derived_plan(:'events_q')->>'Pre-Aggregated Granules' = '32' AS stored_granule_lookup_parity;
BEGIN;
SET LOCAL max_parallel_maintenance_workers = 2;
REINDEX INDEX events_items_granule;
SELECT workers_launched > 0 AS parallel_granule_reindex FROM sift._test_build_stats();
COMMIT;
SELECT count(*) = 16 AND sum(rows) = 4096 AND min(preagg_bytes) > 0 AS granule_lookup_populated
FROM sift.parts('events_items_granule');
SELECT count(*) AS problems FROM sift.check('events_items_granule');
SELECT pg_temp.derived_same(:'events_q') AND
       pg_temp.derived_plan(:'events_q')->>'Pre-Aggregated Granules' = '32' AS reindexed_lookup_parity;
BEGIN;
DROP INDEX category_map_key;
UPDATE tenants SET updated_at = 1 WHERE id = 1;
SELECT pg_stat_get_xact_numscans('category_map'::regclass) AS before_scans \gset
SELECT pg_temp.derived_plan(:'events_q')->>'Pre-Aggregated Granules' = '32' AS validated;
SELECT pg_stat_get_xact_numscans('category_map'::regclass) - :before_scans = 0 AS no_lookup_scan;
ROLLBACK;
BEGIN;
DROP INDEX category_map_key;
UPDATE category_map SET category = 'temporary' WHERE id = 1;
UPDATE category_map SET category = 'third' WHERE id = 1;
SELECT pg_stat_get_xact_numscans('category_map'::regclass) AS before_scans \gset
SELECT pg_temp.derived_plan(:'events_q')->>'Pre-Aggregated Granules' = '32' AS validated;
SELECT pg_stat_get_xact_numscans('category_map'::regclass) - :before_scans = 1 AS one_lookup_scan;
ROLLBACK;
INSERT INTO category_map VALUES (3, 'a', 'x', 'duplicate');
SELECT busy FROM sift.maintain('events_items_granule');
SELECT sum(preagg_bytes) AS skipped_lookup_bytes FROM sift.parts('events_items_granule') \gset
DELETE FROM category_map WHERE id = 3;
SELECT sift.stats_reset() \g /dev/null
SELECT busy FROM sift.maintain('events_items_granule');
SELECT value = 16 * 128 AS rescanned_failed_lookup_granules
FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SELECT count(*) = 16 AND sum(granules) = 32 AND sum(preagg_bytes) > 0 AND sum(preagg_bytes) < :skipped_lookup_bytes AS recovered_lookup_payload
FROM sift.parts('events_items_granule');
SELECT pg_temp.derived_same(:'events_q') AND
       pg_temp.derived_plan(:'events_q')->>'Pre-Aggregated Granules' = '32' AS recovered_lookup_parity;
UPDATE category_map SET category = repeat(kind, 16 * 1024 * 1024);
SELECT busy FROM sift.maintain('events_items_granule');
SELECT count(*) AS parts_after_lookup_overflow FROM sift.parts('events_items_granule');
UPDATE category_map SET category = CASE id WHEN 1 THEN 'third' ELSE 'second' END;
SELECT sift.stats_reset() \g /dev/null
SELECT busy FROM sift.maintain('events_items_granule');
SELECT value AS rows_rescanned_after_lookup_overflow
FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
SELECT pg_temp.derived_same(:'events_q') AND
       pg_temp.derived_plan(:'events_q')->>'Pre-Aggregated Granules' = '32' AS lookup_overflow_recovery;
CREATE INDEX events_items_partial ON events USING sift_preagg (tenant_id)
WITH (unnest = 'events.items', dims = 'category', measures = 'avg(score), per_fact',
      granularity = 'granule', list_lookup = :'events_lookup') WHERE marker IS NOT NULL;
SELECT count(*) AS problems FROM sift.check('events_items_partial');
DROP TABLE events, tenants, category_map;

SET max_parallel_maintenance_workers = 0;
CREATE TABLE orders (entity_id int PRIMARY KEY, kind text NOT NULL);
CREATE TABLE items (id int PRIMARY KEY, kind text, raw_key text, label text, state text);
ALTER TABLE items ALTER COLUMN label SET STORAGE PLAIN;
CREATE INDEX orders_col ON orders USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX items_col ON items USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX items_key ON items (lower(state || left('x', 0)), kind, raw_key)
WHERE lower(state || left('x', 0)) IS NOT NULL;
INSERT INTO orders VALUES (1, 'a'), (2, 'b');
INSERT INTO items VALUES (1, 'a', 'x', 'first', 'open'), (2, 'b', 'x', 'second', 'open');
INSERT INTO items
SELECT i, 'a', 'x', repeat('x', 2048), NULL FROM generate_series(3, 4202) i;
SELECT pg_relation_size('items') / current_setting('block_size')::int > 1024 AS large_lookup;

CREATE TABLE facts (id int PRIMARY KEY, entity_id int, event_date date, doc jsonb) WITH (parallel_workers = 2);
INSERT INTO facts
SELECT i, 1 + i % 2, date '2025-01-01' + (i - 1) / 256,
       jsonb_build_object('items', jsonb_build_array(jsonb_build_object('key', 'x', 'score', i % 13)))
FROM generate_series(1, 4096) i;
VACUUM (FREEZE, ANALYZE) facts, orders, items;
CREATE INDEX facts_col ON facts USING sift_col (event_date, id, entity_id, doc)
WITH (key_order = 'event_date, id', time_slice = '1 day', preagg = 'off',
      paths = 'doc.items[]{key astext, score float8}');
SELECT $$entity_id -> orders(entity_id, kind) | items(kind, raw_key=key) -> (label)
        where lower(state || '') = 'open'$$ AS facts_lookup \gset
CREATE INDEX facts_items ON facts USING sift_preagg (entity_id)
WITH (unnest = 'doc.items', dims = 'label', measures = 'avg(score), per_fact',
      granularity = 'granule', list_lookup = :'facts_lookup');
SELECT state = 'ready' AND live_rows = 4096 AS serial_lookup_populated FROM sift.status('facts_items');
CREATE FUNCTION pg_temp.lookup_payloads(regclass) RETURNS TABLE(part_gen bigint, payload bytea)
AS 'pg_sift', 'sift_test_derived_list_payloads' LANGUAGE C STRICT;
SELECT array_agg(payload ORDER BY payload) AS serial_payloads
FROM pg_temp.lookup_payloads('facts_items') \gset
SET max_parallel_maintenance_workers = 2;
REINDEX INDEX facts_items;
SELECT (SELECT workers_launched > 0 FROM sift._test_build_stats()) AS launched,
       state = 'ready' AND live_rows = 4096 AS parallel_lookup_populated
FROM sift.status('facts_items');
SELECT array_agg(payload ORDER BY payload) = :'serial_payloads'::bytea[] AS parallel_payload_parity
FROM pg_temp.lookup_payloads('facts_items');
SET max_parallel_maintenance_workers = 0;

DROP INDEX items_key;
\set SHOW_CONTEXT never
CREATE INDEX facts_items_unusable ON facts USING sift_preagg (entity_id)
WITH (unnest = 'doc.items', dims = 'label', measures = 'avg(score), per_fact',
      granularity = 'granule', list_lookup = :'facts_lookup');
\set SHOW_CONTEXT errors
SELECT to_regclass('facts_items_unusable') IS NULL AS unusable_lookup_rejected;

CREATE TABLE new_facts (LIKE facts);
CREATE INDEX new_facts_col ON new_facts USING sift_col (event_date, id, entity_id, doc)
WITH (key_order = 'event_date, id', time_slice = '1 day', preagg = 'off',
      paths = 'doc.items[]{key astext, score float8}');
SELECT NOT EXISTS (SELECT FROM sift.parts('new_facts_col')) AS empty_base;
\set SHOW_CONTEXT never
CREATE INDEX new_facts_lookup ON new_facts USING sift_preagg (entity_id)
WITH (unnest = 'doc.items', dims = 'label', measures = 'avg(score), per_fact',
      granularity = 'granule', list_lookup = :'facts_lookup');
CREATE INDEX CONCURRENTLY new_facts_concurrent ON new_facts USING sift_preagg (entity_id)
WITH (unnest = 'doc.items', dims = 'label', measures = 'avg(score), per_fact',
      granularity = 'granule', list_lookup = :'facts_lookup');
\set SHOW_CONTEXT errors
SELECT to_regclass('new_facts_lookup') IS NULL AS empty_lookup_rejected;
SELECT NOT indisready AND NOT indisvalid AS concurrent_lookup_rejected
FROM pg_index WHERE indexrelid = 'new_facts_concurrent'::regclass;
DROP INDEX new_facts_concurrent;

INSERT INTO new_facts SELECT * FROM facts WHERE id <= 32;
SELECT sift._test_f2_slab_flush('new_facts_col', part_id, key_lo)
FROM sift._test_f2_partitions('new_facts_col') WHERE has_slab \g /dev/null
SELECT sum(rows) = 32 AND max(level) = 0 AS l0_only FROM sift.parts('new_facts_col');
\set SHOW_CONTEXT never
CREATE INDEX new_facts_l0_lookup ON new_facts USING sift_preagg (entity_id)
WITH (unnest = 'doc.items', dims = 'label', measures = 'avg(score), per_fact',
      granularity = 'granule', list_lookup = :'facts_lookup');
\set SHOW_CONTEXT errors
SELECT to_regclass('new_facts_l0_lookup') IS NULL AS l0_lookup_rejected;

CREATE TABLE empty_facts (LIKE facts);
CREATE INDEX empty_facts_col ON empty_facts USING sift_col (event_date, id, entity_id, doc)
WITH (key_order = 'event_date, id', time_slice = '1 day', preagg = 'off',
      paths = 'doc.items[]{key astext, score float8}');

\set SHOW_CONTEXT never
SELECT format($ddl$CREATE INDEX%s %I ON %I USING sift_preagg (entity_id)
WITH (populate = 'async', unnest = 'doc.items', dims = 'label', measures = 'avg(score), per_fact',
      granularity = 'granule', list_lookup = %L)$ddl$, modifier, base || suffix, base, :'facts_lookup')
FROM (VALUES ('facts'), ('empty_facts'), ('new_facts')) AS bases(base)
CROSS JOIN (VALUES ('', '_items_async'), (' CONCURRENTLY', '_items_async_cic')) AS modes(modifier, suffix)
ORDER BY base, suffix \gexec
\set SHOW_CONTEXT errors
SELECT to_regclass('facts_items_async') IS NULL
   AND to_regclass('empty_facts_items_async') IS NULL
   AND to_regclass('new_facts_items_async') IS NULL AS async_lookup_rejected;
SELECT count(*) = 3 AND bool_and(NOT indisready AND NOT indisvalid) AS concurrent_async_lookup_rejected
FROM pg_index WHERE indexrelid IN ('facts_items_async_cic'::regclass,
    'empty_facts_items_async_cic'::regclass, 'new_facts_items_async_cic'::regclass);
DROP TABLE new_facts, empty_facts;
DROP TABLE facts, orders, items;

CREATE TABLE kind_map (owner_id int PRIMARY KEY, kind text NOT NULL);
CREATE TABLE dim_map (
  id int PRIMARY KEY, kind text, k1 text, k2 text, out_k1 text, out_k2 text, scope_ids int[]
);
CREATE INDEX dim_map_key ON dim_map (kind, k1, k2);
CREATE TABLE lf_facts (
  id int PRIMARY KEY, owner_id int, event_date date, deleted_at timestamp, doc jsonb
);
CREATE INDEX kind_map_journal ON kind_map USING sift_col (owner_id) WITH (track_changes = 'owner_id');
CREATE INDEX dim_map_journal ON dim_map USING sift_col (id) WITH (track_changes = 'id');
INSERT INTO kind_map VALUES (1, 'a');
INSERT INTO dim_map VALUES
  (1, 'a', 'x', 'a', 'm1', 'm2', '{}'),
  (2, 'a', 'y', 'b', 'm1', 'm2', '{}');
INSERT INTO lf_facts
SELECT g, 1, DATE '2025-02-01', NULL,
       CASE WHEN g % 4 = 0 THEN '{"bypass":true}'::jsonb ELSE '{}'::jsonb END ||
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('k1', 'x', 'k2', 'a', 'tag', 'p',
                            'val', CASE WHEN g % 4 = 0 THEN NULL ELSE 10 END),
         jsonb_build_object('k1', 'y', 'k2', 'b', 'tag', 'q', 'val', 8),
         jsonb_build_object('k1', 'z', 'k2', 'c', 'tag', 'r', 'val', 6)))
FROM generate_series(1, 256) g;
VACUUM (FREEZE, ANALYZE) kind_map, dim_map, lf_facts;
CREATE INDEX lf_facts_col ON lf_facts USING sift_col (id, owner_id, event_date, deleted_at, doc)
WITH (key_order = 'owner_id, event_date',
      paths = 'doc.bypass astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
      preagg = 'off');
CREATE INDEX lf_facts_list ON lf_facts USING sift_preagg (owner_id, date_trunc('month', event_date::timestamp))
WITH (unnest = 'doc.items', dims = 'out_k1, out_k2',
      measures = 'avg(val), count(val), buckets(val, 6, 8), per_fact',
      element_enum = 'tag', granularity = 'granule',
      list_lookup = $$owner_id -> kind_map(owner_id, kind) | dim_map(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND out_k1 IS NOT NULL bypass doc.bypass$$)
WHERE deleted_at IS NULL;

CREATE FUNCTION pg_temp.check_lf_case(
  label text, use_filters bool, use_distinct bool, use_nulltest bool,
  OUT name text, OUT parity bool, OUT direct_granules int
) LANGUAGE plpgsql AS $$
DECLARE
  q text;
  plan jsonb;
  sift_node jsonb;
  diff_rows bigint;
BEGIN
  q := format($sql$
    SELECT date_trunc('month', f.event_date::timestamp) AS mo,
           CASE WHEN jsonb_exists(f.doc, 'bypass') THEN it.k1 ELSE rm.out_k1 END AS ok1,
           CASE WHEN jsonb_exists(f.doc, 'bypass') THEN it.k2 ELSE rm.out_k2 END AS ok2,
           round(avg(it.val)::numeric, 4) AS avg_v,
           count(*) AS cnt%s%s
    FROM lf_facts f
    JOIN kind_map e ON e.owner_id = f.owner_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(k1 text, k2 text, tag text, val float8)
    LEFT JOIN LATERAL (
      SELECT out_k1, out_k2 FROM dim_map
      WHERE out_k1 IS NOT NULL AND COALESCE(scope_ids, '{}'::int[]) = '{}'::int[]
        AND dim_map.kind = e.kind AND dim_map.k1 = it.k1 AND dim_map.k2 = it.k2
        AND NOT jsonb_exists(f.doc, 'bypass')
      LIMIT 1
    ) rm ON true
    WHERE f.deleted_at IS NULL
      AND CASE WHEN jsonb_exists(f.doc, 'bypass') THEN it.k1 ELSE rm.out_k1 END IS NOT NULL%s
    GROUP BY 1, 2, 3
  $sql$,
    CASE WHEN use_filters THEN $f$, count(*) FILTER (WHERE it.tag = 'p') AS cnt_p, count(*) FILTER (WHERE it.tag = 'q') AS cnt_q$f$ ELSE '' END,
    CASE WHEN use_distinct THEN ', count(DISTINCT f.id) AS dist_id' ELSE '' END,
    CASE WHEN use_nulltest THEN ' AND it.val IS NOT NULL' ELSE '' END);
  name := label;
  EXECUTE 'SET LOCAL sift.enable_agg = on';
  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q INTO plan;
  sift_node := jsonb_path_query_first(plan, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
  direct_granules := coalesce((sift_node->'Sift'->'Derived Coverage'->>'Direct Granules')::int, 0);
  EXECUTE format($cmp$
    CREATE TEMP TABLE lf_on ON COMMIT DROP AS %s
  $cmp$, q);
  EXECUTE 'SET LOCAL sift.enable_agg = off';
  EXECUTE format($cmp$
    CREATE TEMP TABLE lf_off ON COMMIT DROP AS %s
  $cmp$, q);
  EXECUTE 'SET LOCAL sift.enable_agg = on';
  SELECT count(*) INTO diff_rows FROM (
    (TABLE lf_on EXCEPT ALL TABLE lf_off)
    UNION ALL
    (TABLE lf_off EXCEPT ALL TABLE lf_on)
  ) d;
  parity := diff_rows = 0;
  DROP TABLE lf_on, lf_off;
END $$;

SELECT * FROM pg_temp.check_lf_case('base', false, false, false);
SELECT * FROM pg_temp.check_lf_case('filters', true, false, false);
SELECT * FROM pg_temp.check_lf_case('distinct', false, true, false);
SELECT * FROM pg_temp.check_lf_case('filters_distinct', true, true, false);
SELECT * FROM pg_temp.check_lf_case('nulltest', false, false, true);
SELECT * FROM pg_temp.check_lf_case('filters_nulltest', true, false, true);
SELECT * FROM pg_temp.check_lf_case('distinct_nulltest', false, true, true);
SELECT * FROM pg_temp.check_lf_case('all', true, true, true);
DROP TABLE lf_facts, dim_map, kind_map;

DROP TABLE preagg_wal_mark;
SELECT count(*) = 1 AND bool_and(backend_visits > 0) AS visited FROM sift._test_phases()
WHERE phase_id = 'col.lookup.validation' AND unit = 'count' AND resource_id IN ('validation_cache.visits');
SELECT count(*) = 2 AND min(backend_visits) > 0 AS visited FROM sift._test_phases()
WHERE phase_id = 'col.journal.update' AND unit = 'count' AND resource_id IN ('mvcc_lock.visits', 'f2_journal_unaffected.visits');
DROP EXTENSION pg_sift_test, pg_walinspect;
DROP EXTENSION pg_sift;
