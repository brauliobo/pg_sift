SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET client_min_messages = warning;

CREATE TABLE clg_facts (
  id bigint NOT NULL,
  entity_id int NOT NULL,
  ts date NOT NULL,
  deleted_at timestamptz,
  d1 int NOT NULL,
  d2 int NOT NULL,
  doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO clg_facts
SELECT g,
       (g % 200) + 1,
       DATE '2024-01-01' + (g % 365),
       NULL,
       g % 12,
       g % 8,
       jsonb_build_object(
         'm', jsonb_build_object(
           'k1', (g % 10)::float8,
           'k2', ((g + 3) % 10)::float8,
           'k3', ((g + 5) % 10)::float8,
           'k4', ((g + 7) % 10)::float8
         ),
         'items', jsonb_build_array(
           jsonb_build_object('k1', 'c' || (g % 20), 'k2', 's' || (g % 40), 'tag', CASE g % 3 WHEN 0 THEN 'p' WHEN 1 THEN 'q' ELSE 'r' END, 'val', (g % 5)::float8),
           jsonb_build_object('k1', 'c' || ((g + 1) % 20), 'k2', 's' || ((g + 5) % 40), 'tag', CASE (g + 1) % 3 WHEN 0 THEN 'p' WHEN 1 THEN 'q' ELSE 'r' END, 'val', ((g + 2) % 5)::float8)
         )
       )
FROM generate_series(1, 30000) g;

VACUUM clg_facts;

SET maintenance_work_mem = '256kB';

CREATE INDEX clg_facts_col ON clg_facts USING sift_col (id, entity_id, ts, deleted_at, d1, d2, doc)
  WITH (key_order='entity_id, ts', paths='doc.m.* float8, doc.items[].k1 text, doc.items[].k2 text, doc.items[].tag text, doc.items[].val float8');

CREATE INDEX clg_preagg_day ON clg_facts USING sift_preagg (entity_id, ts, d1)
  WITH (base=clg_facts_col, unnest='doc.m.*', measures='avg(value), count(distinct id)', granularity=granule)
  WHERE deleted_at IS NULL;

CREATE TEMP TABLE clg_pre AS
SELECT relation::text AS rel, data_bytes, granules
FROM sift.status()
WHERE relation::text = 'clg_facts_col';

UPDATE clg_facts
SET d1 = (d1 + 1) % 12,
    doc = jsonb_set(doc, '{m,k1}', to_jsonb(((id + 3) % 10)::float8))
WHERE id % 5 = 0;
DELETE FROM clg_facts WHERE id % 7 = 0;
INSERT INTO clg_facts
SELECT 30000 + g,
       (g % 200) + 1,
       DATE '2024-01-01' + (g % 365),
       NULL,
       g % 12,
       g % 8,
       jsonb_build_object(
         'm', jsonb_build_object(
           'k1', (g % 10)::float8,
           'k2', ((g + 3) % 10)::float8,
           'k3', ((g + 5) % 10)::float8,
           'k4', ((g + 7) % 10)::float8
         ),
         'items', jsonb_build_array(
           jsonb_build_object('k1', 'c' || (g % 20), 'k2', 's' || (g % 40), 'tag', CASE g % 3 WHEN 0 THEN 'p' WHEN 1 THEN 'q' ELSE 'r' END, 'val', (g % 5)::float8)
         )
       )
FROM generate_series(1, 5000) g;

SELECT status FROM sift.maintain('clg_facts_col');

SET maintenance_work_mem = '64MB';
SELECT status FROM sift.maintain('clg_facts_col');
SELECT txid_current() > 0 AS x1;
SELECT status FROM sift.maintain('clg_facts_col');
SELECT status FROM sift.maintain('clg_preagg_day');

CREATE TEMP TABLE clg_post AS
SELECT relation::text AS rel, data_bytes, granules
FROM sift.status()
WHERE relation::text = 'clg_facts_col';

SELECT (p.granules <= b.granules * 3) AS granules_ok,
       (p.data_bytes <= b.data_bytes * 3) AS data_bytes_ok
FROM clg_pre b
JOIN clg_post p USING (rel);

BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
SET LOCAL sift.enable_agg = on;
SET LOCAL sift.enable_scan = on;
SET LOCAL sift.enable_col_scan = on;
CREATE TEMP TABLE clg_on ON COMMIT DROP AS
SELECT d1, count(*)::bigint AS cnt, round(avg((doc->'m'->>'k1')::float8)::numeric, 6) AS avg_k1
FROM clg_facts WHERE deleted_at IS NULL GROUP BY d1;

SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;
CREATE TEMP TABLE clg_off ON COMMIT DROP AS
SELECT d1, count(*)::bigint AS cnt, round(avg((doc->'m'->>'k1')::float8)::numeric, 6) AS avg_k1
FROM clg_facts WHERE deleted_at IS NULL GROUP BY d1;

SELECT count(*) AS diff_cnt FROM (
  (SELECT * FROM clg_on EXCEPT ALL SELECT * FROM clg_off)
  UNION ALL
  (SELECT * FROM clg_off EXCEPT ALL SELECT * FROM clg_on)
) d;
COMMIT;

DROP TABLE clg_facts;
