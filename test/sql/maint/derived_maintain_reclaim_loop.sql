\set ON_ERROR_STOP on
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET client_min_messages = warning;

CREATE TABLE facts (
  id bigserial NOT NULL,
  entity_id bigint NOT NULL,
  ts date NOT NULL,
  deleted_at timestamptz,
  doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts (entity_id, ts, doc)
SELECT d,
       DATE '2022-01-01' + (d - 1),
       jsonb_build_object('m', jsonb_build_object('k1', (r % 10)::float8, 'k2', ((r + 3) % 10)::float8))
FROM generate_series(1, 600) d, generate_series(1, 4) r;

VACUUM (FREEZE) facts;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, deleted_at, doc)
  WITH (key_order='entity_id, ts', time_slice='1 day', paths='doc.m.* float8');

CREATE INDEX preagg_day ON facts USING sift_preagg (entity_id, ts)
  WITH (base=facts_col, unnest='doc.m.*', measures='avg(value), count(distinct id)', granularity=granule)
  WHERE deleted_at IS NULL;

DELETE FROM facts WHERE ts < DATE '2022-01-01' + 380;
VACUUM facts;
SELECT status FROM sift.maintain('facts_col');

SELECT (pg_relation_size('preagg_day') / current_setting('block_size')::bigint) AS initial_blocks \gset

CREATE TEMP TABLE m_pass1 AS
SELECT status, blocks_before, blocks_after FROM sift.maintain('preagg_day');

CREATE TEMP TABLE m_pass2 AS
SELECT status, blocks_before, blocks_after FROM sift.maintain('preagg_day');

SELECT
  p1.status = 'done' AS pass1_done,
  p1.blocks_before = :initial_blocks AS kept_initial_blocks_before,
  p1.blocks_after < p1.blocks_before AS pass1_shrank,
  p1.blocks_after = p2.blocks_after AS pass1_converged
FROM m_pass1 p1, m_pass2 p2;

BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
SET LOCAL sift.enable_agg = on;
SET LOCAL sift.enable_scan = on;
SET LOCAL sift.enable_col_scan = on;
CREATE TEMP TABLE res_on ON COMMIT DROP AS
SELECT kv.key, count(DISTINCT f.id)::bigint AS cnt, round(avg(kv.value::float8)::numeric, 6) AS avg_v
FROM facts f, LATERAL jsonb_each_text(f.doc->'m') kv
WHERE f.deleted_at IS NULL
GROUP BY 1;

SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;
CREATE TEMP TABLE res_off ON COMMIT DROP AS
SELECT kv.key, count(DISTINCT f.id)::bigint AS cnt, round(avg(kv.value::float8)::numeric, 6) AS avg_v
FROM facts f, LATERAL jsonb_each_text(f.doc->'m') kv
WHERE f.deleted_at IS NULL
GROUP BY 1;

SELECT count(*) AS diff_cnt FROM (
  (SELECT * FROM res_on EXCEPT ALL SELECT * FROM res_off)
  UNION ALL
  (SELECT * FROM res_off EXCEPT ALL SELECT * FROM res_on)
) d;
COMMIT;

DROP TABLE facts;
