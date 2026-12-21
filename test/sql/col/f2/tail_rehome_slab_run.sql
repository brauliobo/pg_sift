-- Contiguous tail metadata-slab run pinned below 5% when only the topmost slab is inspected.
-- Deleting half the small daily parts leaves two contiguous tail metadata slabs above the data run;
-- lower slabs have room for all live tail-slab pages, so rehome must cover the full contiguous run.
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET client_min_messages = warning;

CREATE TABLE items (
  id int PRIMARY KEY,
  grp int NOT NULL,
  item_ts date NOT NULL,
  bucket int NOT NULL,
  amt int NOT NULL,
  payload text NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO items
SELECT (d - 1) * 300 + r, (d % 50) + 1, DATE '2024-01-01' + (d - 1), (r % 5) + 1, d + r,
       md5(((d - 1) * 300 + r)::text) || md5(((d - 1) * 300 + r + 1)::text)
FROM generate_series(1, 100) d, generate_series(1, 300) r;

INSERT INTO items
SELECT 500000 + r, (r % 50) + 1, DATE '2024-01-01' + 100, (r % 5) + 1, r,
       md5((500000 + r)::text) || md5((500000 + r + 1)::text)
FROM generate_series(1, 45000) r;

VACUUM (FREEZE, ANALYZE) items;

CREATE INDEX items_col ON items USING sift_col (id, grp, item_ts, bucket, amt, payload)
  WITH (key_order='item_ts, grp', time_slice='1 day', preagg='off', track_changes='ctid');

CREATE TEMP TABLE before_sp AS
SELECT relation_blocks, high_water
FROM sift.space('items_col');

DELETE FROM items WHERE (item_ts - DATE '2024-01-01') < 100 AND (item_ts - DATE '2024-01-01') % 2 = 0;
VACUUM items;

SELECT status FROM sift.maintain('items_col');
SELECT txid_current() > 0 AS x1;
SELECT status FROM sift.maintain('items_col');
SELECT txid_current() > 0 AS x2;
SELECT status FROM sift.maintain('items_col');

SELECT (SELECT relation_blocks FROM sift.space('items_col')) <= (SELECT relation_blocks FROM before_sp) AS blocks_not_bloated;
SELECT count(*) = 0 AS check_clean FROM sift.check('items_col', true);

BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
SET LOCAL sift.enable_agg = on;
SET LOCAL sift.enable_scan = on;
SET LOCAL sift.enable_col_scan = on;
CREATE TEMP TABLE res_on ON COMMIT DROP AS
SELECT bucket, count(*)::bigint AS cnt, sum(amt)::bigint AS sum_a
FROM items GROUP BY bucket;

SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;
CREATE TEMP TABLE res_off ON COMMIT DROP AS
SELECT bucket, count(*)::bigint AS cnt, sum(amt)::bigint AS sum_a
FROM items GROUP BY bucket;

SELECT count(*) = 0 AS parity_ok FROM (
  (SELECT * FROM res_on EXCEPT ALL SELECT * FROM res_off)
  UNION ALL
  (SELECT * FROM res_off EXCEPT ALL SELECT * FROM res_on)
) d;
COMMIT;

DROP TABLE items;
DROP EXTENSION pg_sift;
