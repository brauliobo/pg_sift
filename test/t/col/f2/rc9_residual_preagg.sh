#!/usr/bin/env bash
. "$SIFT_REPO/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and testing functions'
	exit 0
fi

done_testing
node_init rc9pa 0 "autovacuum = off
sift.async_maintenance = off
sift.enable_agg = on
sift.enable_scan = on
jit = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0
work_mem = '4MB'"
node_start rc9pa || bail "start rc9 preagg server"
sql rc9pa 'CREATE EXTENSION pg_sift_test CASCADE' || bail "install testing functions"

out=$(sql rc9pa <<'SQL' 2>&1
SET client_min_messages = warning;
SET timezone = 'UTC';
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=128';

CREATE TABLE dim_entities (
  entity_id int PRIMARY KEY,
  etype text NOT NULL
) WITH (autovacuum_enabled = false);

CREATE TABLE dim_mappings (
  id int PRIMARY KEY,
  etype text,
  raw_key text,
  mapped_cat text
) WITH (autovacuum_enabled = false);

CREATE TABLE facts (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  val int NOT NULL,
  extra int NOT NULL DEFAULT 0,
  doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX dim_entities_journal ON dim_entities USING sift_col (entity_id, etype) WITH (track_changes = 'entity_id');
CREATE INDEX dim_mappings_journal ON dim_mappings USING sift_col (id, etype) WITH (track_changes = 'id');
CREATE INDEX dim_mappings_key ON dim_mappings (etype, raw_key);

INSERT INTO dim_entities (entity_id, etype)
SELECT g, 't' || ((g - 1) % 4) FROM generate_series(1, 16) g;

INSERT INTO dim_mappings (id, etype, raw_key, mapped_cat)
SELECT (e * 10) + c, 't' || e, 'c' || c, 'mc' || ((e + c) % 4)
FROM generate_series(0, 3) e, generate_series(0, 3) c;

CREATE INDEX facts_col ON facts USING sift_col
  (id, entity_id, event_date, val, extra, doc)
WITH (key_order = 'id',
      paths = 'doc.mapped astext, doc.items[]{key astext, score float8}',
      preagg = 'off',
      track_changes = 'id');

SELECT sift._test_f2_split_many('facts_col', 1, NULL, 3, 512) \g /dev/null

INSERT INTO facts (id, entity_id, event_date, val, extra, doc)
SELECT g,
       1 + (g / 128),
       DATE '2025-01-01' + ((g / 128) % 4) * 31 + (g % 28),
       (g % 50) + 1,
       0,
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('key', 'c' || (g % 4), 'score', (g % 5) + 1.0)
       )) || CASE WHEN g % 256 >= 128 THEN '{"mapped":true}'::jsonb ELSE '{}'::jsonb END
FROM generate_series(0, 2047) g;

SELECT sift._test_f2_stage_flush('facts_col') \g /dev/null
SELECT sift._test_f2_slab_flush('facts_col', part_id, key_lo)
FROM sift._test_f2_partitions('facts_col') \g /dev/null
SELECT sift._test_f2_compact('facts_col', p.part_id, p.key_lo, ARRAY[s.part_gen])
FROM sift._test_f2_partitions('facts_col') p
JOIN sift.parts('facts_col') s ON s.part_id = p.part_id AND s.level = 0 \g /dev/null
VACUUM (FREEZE, ANALYZE) dim_entities, dim_mappings, facts;

CREATE INDEX facts_pa_part ON facts USING sift_preagg
  (entity_id, date_trunc('month', event_date::timestamp)) INCLUDE (val)
WITH (base = 'facts_col', measures = 'count(*), sum(val), avg(val)', granularity = 'part', refresh = 'manual');

SELECT $$entity_id -> dim_entities(entity_id, etype) | dim_mappings(etype, raw_key=key) -> (mapped_cat) where mapped_cat IS NOT NULL bypass doc.mapped$$ AS lookup \gset
CREATE INDEX facts_lookup_pa ON facts USING sift_preagg
  (entity_id)
WITH (base = 'facts_col', unnest = 'doc.items', dims = 'mapped_cat',
      measures = 'avg(score), per_fact',
      granularity = 'granule', refresh = 'manual',
      list_lookup = :'lookup');

CREATE FUNCTION public.except_all_parity(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
  a text[];
  b text[];
  diffs bigint;
BEGIN
  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  EXECUTE format('SELECT ARRAY(SELECT r::text FROM (%s) r)', q) INTO a;
  SET LOCAL sift.enable_agg = off;
  SET LOCAL sift.enable_scan = off;
  EXECUTE format('SELECT ARRAY(SELECT r::text FROM (%s) r)', q) INTO b;
  SELECT count(*) INTO diffs FROM (
    (SELECT x FROM unnest(a) x EXCEPT ALL SELECT x FROM unnest(b) x)
    UNION ALL
    (SELECT x FROM unnest(b) x EXCEPT ALL SELECT x FROM unnest(a) x)
  ) d;
  RETURN cardinality(b) > 0 AND diffs = 0;
END $$;

CREATE FUNCTION public.pa_check(q text, idx text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  j jsonb;
  c jsonb;
BEGIN
  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
  c := jsonb_path_query_first(j, '$.**."Derived Coverage"');
  RETURN concat_ws('|',
    public.except_all_parity(q),
    jsonb_path_query_first(j, '$.**."Derived Index"') #>> '{}',
    coalesce((c->>'Direct Granules')::int, 0) > 0,
    coalesce((c->>'Corrected Granules')::int, 0) > 0,
    c->>'Fallback Reason');
END $$;

CREATE FUNCTION public.lookup_pa_check(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
  j jsonb;
  arms bigint;
  grans bigint;
BEGIN
  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  SET LOCAL sift.agg_force = on;
  SET LOCAL enable_seqscan = off;
  EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
  arms := coalesce((jsonb_path_query_first(j, '$.**."Stored Preaggregate Arms"') #>> '{}')::bigint, 0);
  grans := coalesce((jsonb_path_query_first(j, '$.**."Pre-Aggregated Granules"') #>> '{}')::bigint, 0);
  RETURN concat_ws('|', public.except_all_parity(q), arms > 0, grans >= 12);
END $$;

-- 1) First col-delta update + manual refresh (bakes BATCH_CD into facts_pa_part)
UPDATE facts SET val = val + 10 WHERE id IN (5, 6);
SELECT sift.maintain('facts_pa_part') \g /dev/null

-- 2) Repeated col-delta update on same granule + updated+reassigned+deleted dedup
UPDATE facts SET val = val + 25, entity_id = 2 WHERE id = 5;
UPDATE facts SET val = val + 50 WHERE id = 6;
DELETE FROM facts WHERE id = 6;
UPDATE facts SET val = val + 7 WHERE id = 7;

SELECT 'repeat_cd', public.pa_check(
  $$SELECT entity_id, date_trunc('month', event_date::timestamp), count(*), sum(val), round(avg(val)::numeric, 6) FROM facts GROUP BY 1, 2 ORDER BY 1, 2$$,
  'facts_pa_part');

-- 3) Lookup preagg live stitching: unrelated col-delta + delete in 1 granule keeps clean siblings derived
UPDATE facts SET extra = 99 WHERE id = 200;
DELETE FROM facts WHERE id = 10;

SELECT 'lookup_live', public.lookup_pa_check(
  $$WITH mapped AS NOT MATERIALIZED (
      SELECT f.id, f.entity_id, m.mapped_cat, m.score
      FROM facts f
      JOIN dim_entities e ON e.entity_id = f.entity_id
      JOIN LATERAL (
        SELECT CASE WHEN jsonb_exists(f.doc, 'mapped') THEN it.key ELSE lm.mapped_cat END AS mapped_cat, it.score
        FROM LATERAL (
          SELECT key, score
          FROM jsonb_to_recordset(f.doc -> 'items') r(key text, score float8)
          WHERE score IS NOT NULL
        ) it
        LEFT JOIN LATERAL (
          SELECT mapped_cat
          FROM dim_mappings
          WHERE etype = e.etype AND raw_key = it.key AND mapped_cat IS NOT NULL AND NOT jsonb_exists(f.doc, 'mapped')
          LIMIT 1
        ) lm ON true
      ) m ON true
      WHERE m.mapped_cat IS NOT NULL
    )
    SELECT entity_id, mapped_cat, count(DISTINCT id), round(avg(score)::numeric, 6)
    FROM (SELECT id, entity_id, mapped_cat, avg(score) AS score FROM mapped GROUP BY 1, 2, 3) g
    GROUP BY 1, 2$$);
SQL
) || { diag "$out"; bail "rc9 residual preagg test failed"; }

check "repeated col-delta + dedup stays derived with exact parity" \
	grep -qx 'repeat_cd|t|facts_pa_part|t|t' <<<"$out"
check "lookup preagg keeps clean siblings derived with exact parity" \
	grep -qx 'lookup_live|t|t|t' <<<"$out"
