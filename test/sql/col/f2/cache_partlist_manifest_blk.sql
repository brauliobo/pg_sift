-- Reusing a cached plan partlist must require manifest_blk to match; tail
-- relocation and packing can move header_blk or clear SIFT_PART_FLAG_PACKED_SLOT
-- without changing part counts, row/byte totals, or entry flags.
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE facts (
  id bigint NOT NULL,
  k1 int NOT NULL,
  ts date NOT NULL,
  k2 int NOT NULL,
  val int NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT (d - 1) * 8 + r, (d % 50) + 1, DATE '2023-01-01' + (d - 1), (r % 4) + 1, d + r
FROM generate_series(1, 500) d, generate_series(1, 8) r;

VACUUM (FREEZE) facts;

CREATE INDEX facts_col ON facts USING sift_col (id, k1, ts, k2, val)
  WITH (key_order='ts, k1', time_slice='1 day', preagg='off', track_changes='ctid');

-- Populate the plan snapshot cache before deleting and maintaining.
SELECT count(*) FROM facts;

DELETE FROM facts WHERE (ts - DATE '2023-01-01') % 10 <> 0;
VACUUM facts;

SELECT status FROM sift.maintain('facts_col');
SELECT txid_current() > 0 AS x1;
SELECT status FROM sift.maintain('facts_col');
SELECT txid_current() > 0 AS x2;
SELECT status FROM sift.maintain('facts_col');

SET enable_seqscan = off;
SET sift.enable_col_scan = on;
SET sift.enable_agg = on;
SELECT count(*)::bigint AS cnt, sum(val)::bigint AS sum_val FROM facts;

DROP TABLE facts CASCADE;
DROP EXTENSION pg_sift;
