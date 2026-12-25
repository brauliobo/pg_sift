SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET client_min_messages = warning;

CREATE TABLE dsmr_facts (
  id bigint NOT NULL,
  entity_id int NOT NULL,
  ts date NOT NULL,
  k1 int NOT NULL,
  val int NOT NULL
) WITH (autovacuum_enabled = false);

-- 500 daily time-sliced parts x 8 rows/day = 4,000 rows spanning multiple metadata slabs.
INSERT INTO dsmr_facts
SELECT (d - 1) * 8 + r, (d % 50) + 1, DATE '2023-01-01' + (d - 1), (r % 4) + 1, d + r
FROM generate_series(1, 500) d, generate_series(1, 8) r;

VACUUM (FREEZE) dsmr_facts;

CREATE INDEX dsmr_col ON dsmr_facts USING sift_col (id, entity_id, ts, k1, val)
  WITH (key_order='ts, entity_id', time_slice='1 day', preagg='off', track_changes='ctid');

CREATE INDEX dsmr_preagg_part ON dsmr_facts USING sift_preagg (entity_id, date_trunc('month', ts::timestamp), k1)
  INCLUDE (val)
  WITH (base='dsmr_col', granularity='part', measures='count(*), sum(val)', refresh='manual');

CREATE INDEX dsmr_preagg_gran ON dsmr_facts USING sift_preagg (entity_id, date_trunc('month', ts::timestamp), k1)
  INCLUDE (val)
  WITH (base='dsmr_col', granularity='granule', measures='count(*), sum(val)', refresh='manual');

CREATE INDEX dsmr_proj ON dsmr_facts USING sift_proj (entity_id, ts, id)
  INCLUDE (k1, val)
  WITH (base='dsmr_col', refresh='manual');

CREATE TEMP TABLE dsmr_before AS
SELECT idx, size_bytes, meta_bytes
FROM unnest(ARRAY['dsmr_col','dsmr_preagg_part','dsmr_preagg_gran','dsmr_proj']) idx
CROSS JOIN LATERAL sift.status(idx::regclass);

-- Delete 90% of days, interleaved, leaving a few live headers in every metadata slab.
DELETE FROM dsmr_facts WHERE (ts - DATE '2023-01-01') % 10 <> 0;
VACUUM dsmr_facts;

SELECT sift.maintain('dsmr_col') \g /dev/null
SELECT sift.maintain('dsmr_preagg_part') \g /dev/null
SELECT sift.maintain('dsmr_preagg_gran') \g /dev/null
SELECT sift.maintain('dsmr_proj') \g /dev/null
SELECT txid_current() > 0 AS x1;
SELECT sift.maintain('dsmr_col') \g /dev/null
SELECT sift.maintain('dsmr_preagg_part') \g /dev/null
SELECT sift.maintain('dsmr_preagg_gran') \g /dev/null
SELECT sift.maintain('dsmr_proj') \g /dev/null
SELECT txid_current() > 0 AS x2;
SELECT sift.maintain('dsmr_col') \g /dev/null
SELECT sift.maintain('dsmr_preagg_part') \g /dev/null
SELECT sift.maintain('dsmr_preagg_gran') \g /dev/null
SELECT sift.maintain('dsmr_proj') \g /dev/null

CREATE TEMP TABLE dsmr_after AS
SELECT idx, size_bytes, meta_bytes
FROM unnest(ARRAY['dsmr_col','dsmr_preagg_part','dsmr_preagg_gran','dsmr_proj']) idx
CROSS JOIN LATERAL sift.status(idx::regclass);

-- Derived indexes must shrink by more than half and meta_bytes must stay bounded (<= max(before, 16-block reserve)).
SELECT b.idx,
       a.size_bytes * 2 < b.size_bytes AS shrank_over_half,
       a.meta_bytes <= GREATEST(b.meta_bytes, 131072) AS meta_not_grown
FROM dsmr_before b JOIN dsmr_after a USING (idx)
ORDER BY b.idx;

-- Bidirectional EXCEPT ALL parity check between sift ON and OFF.
BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
SET LOCAL sift.enable_agg = on;
SET LOCAL sift.enable_scan = on;
SET LOCAL sift.enable_col_scan = on;
CREATE TEMP TABLE dsmr_on ON COMMIT DROP AS
SELECT entity_id, date_trunc('month', ts::timestamp) AS m, k1, count(*)::bigint AS cnt, sum(val)::bigint AS sum_v
FROM dsmr_facts GROUP BY 1, 2, 3;

SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;
CREATE TEMP TABLE dsmr_off ON COMMIT DROP AS
SELECT entity_id, date_trunc('month', ts::timestamp) AS m, k1, count(*)::bigint AS cnt, sum(val)::bigint AS sum_v
FROM dsmr_facts GROUP BY 1, 2, 3;

SELECT count(*) AS diff_cnt FROM (
  (SELECT * FROM dsmr_on EXCEPT ALL SELECT * FROM dsmr_off)
  UNION ALL
  (SELECT * FROM dsmr_off EXCEPT ALL SELECT * FROM dsmr_on)
) d;
COMMIT;

-- Structural integrity check across base and derived indexes.
SELECT idx, (SELECT count(*) FROM sift.check(idx::regclass, true)) AS issues
FROM unnest(ARRAY['dsmr_col','dsmr_preagg_part','dsmr_preagg_gran','dsmr_proj']) idx
ORDER BY idx;

DROP TABLE dsmr_facts CASCADE;
