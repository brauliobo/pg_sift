\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

-- Tight maintenance_work_mem build of a granularity=part summary must publish its
-- spilled/merged cube instead of an empty derived_gen=0 record, and later churn
-- plus VACUUM refresh must not quarantine the index.
CREATE TABLE facts (
  id bigint NOT NULL,
  entity_id int NOT NULL,
  ts date NOT NULL,
  deleted_at timestamptz,
  d1 int NOT NULL,
  doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

CREATE TABLE mem1 (entity_id int NOT NULL, scope_a int NOT NULL);
CREATE INDEX mem1_pairs ON mem1 (entity_id, scope_a);
INSERT INTO mem1 SELECT e, (e % 2) + 1 FROM generate_series(1, 200) e;

INSERT INTO facts
SELECT g,
       (g % 200) + 1,
       DATE '2024-01-01' + (g % 365),
       NULL,
       g % 12,
       jsonb_build_object(
         'm', jsonb_build_object(
           'k1', (g % 10)::float8,
           'k2', ((g + 3) % 10)::float8,
           'k3', ((g + 5) % 10)::float8,
           'k4', ((g + 7) % 10)::float8
         )
       )
FROM generate_series(1, 20000) g;

VACUUM facts;

SET maintenance_work_mem = '128kB';

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, deleted_at, d1, doc)
  WITH (key_order='entity_id, ts', paths='doc.m.* float8');

CREATE INDEX preagg_month_part ON facts
  USING sift_preagg (entity_id, date_trunc('month', ts::timestamp), d1)
  WITH (base=facts_col, unnest='doc.m.*', measures='avg(value), count(distinct id)', granularity=part)
  WHERE deleted_at IS NULL;

CREATE INDEX scope_a_idx ON facts USING sift_scope (entity_id, ts)
  WITH (base=facts_col, pairs='mem1(entity_id, scope_a) using mem1_pairs', dims='d1', measures='doc.m.*: [6.0, 8.0]')
  WHERE deleted_at IS NULL;

SELECT 'after_build', state, quarantined, data_bytes > 0, live_rows > 0
FROM sift.status('preagg_month_part');

UPDATE facts
SET d1 = (d1 + 1) % 12,
    doc = jsonb_set(doc, '{m,k1}', to_jsonb(((id + 3) % 10)::float8))
WHERE id % 5 = 0;
DELETE FROM facts WHERE id % 7 = 0;
INSERT INTO facts
SELECT 20000 + g,
       (g % 200) + 1,
       DATE '2024-01-01' + (g % 365),
       NULL,
       g % 12,
       jsonb_build_object(
         'm', jsonb_build_object(
           'k1', (g % 10)::float8,
           'k2', ((g + 3) % 10)::float8,
           'k3', ((g + 5) % 10)::float8,
           'k4', ((g + 7) % 10)::float8
         )
       )
FROM generate_series(1, 3000) g;

VACUUM facts;

SELECT 'after_vacuum', state, quarantined, data_bytes > 0, live_rows > 0
FROM sift.status('preagg_month_part');

BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
SET LOCAL sift.enable_agg = on;
SET LOCAL sift.enable_scan = on;
SET LOCAL sift.enable_col_scan = on;
CREATE TEMP TABLE res_on ON COMMIT DROP AS
SELECT kv.key, date_trunc('month', f.ts::timestamp) AS mo, f.d1,
       count(DISTINCT f.id)::bigint AS cnt,
       round(avg(kv.value::float8)::numeric, 6) AS avg_v
FROM facts f, LATERAL jsonb_each_text(f.doc->'m') kv
WHERE f.deleted_at IS NULL AND f.entity_id <= 5
GROUP BY 1, 2, 3;

SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;
CREATE TEMP TABLE res_off ON COMMIT DROP AS
SELECT kv.key, date_trunc('month', f.ts::timestamp) AS mo, f.d1,
       count(DISTINCT f.id)::bigint AS cnt,
       round(avg(kv.value::float8)::numeric, 6) AS avg_v
FROM facts f, LATERAL jsonb_each_text(f.doc->'m') kv
WHERE f.deleted_at IS NULL AND f.entity_id <= 5
GROUP BY 1, 2, 3;

SELECT 'parity', count(*) = 0
FROM (
  (SELECT * FROM res_on EXCEPT ALL SELECT * FROM res_off)
  UNION ALL
  (SELECT * FROM res_off EXCEPT ALL SELECT * FROM res_on)
) d;
COMMIT;

DROP TABLE facts, mem1;
DROP EXTENSION pg_sift CASCADE;
