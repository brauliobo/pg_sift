-- Dual-leg via membership (mem1 | mem2 via mem3): inserting 1 redundant
-- row into mem2 whose 3,000 via-members already belong to k1 via mem1
-- (0 net membership change) must not overflow the overlay cap during refresh
-- check, re-scan mem3_pkey, probe mem1_pkey 3,000 individual times, or
-- fall back to a full pair rebuild.
SET sift.async_maintenance = off;
SET client_min_messages = warning;

CREATE TABLE mem1 (
    ent_id bigint NOT NULL,
    k1 bigint NOT NULL,
    PRIMARY KEY (ent_id, k1)
);

CREATE TABLE mem2 (
    mid_id bigint NOT NULL,
    k1 bigint NOT NULL,
    PRIMARY KEY (mid_id, k1)
);

CREATE TABLE mem3 (
    mid_id bigint NOT NULL,
    ent_id bigint NOT NULL,
    PRIMARY KEY (mid_id, ent_id)
);

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    ent_id bigint NOT NULL,
    dt date NOT NULL,
    d1 int NOT NULL,
    val bigint NOT NULL
);

INSERT INTO mem1 SELECT e, 1 FROM generate_series(1, 3000) e;
INSERT INTO mem2 SELECT m, m FROM generate_series(2, 11) m;
INSERT INTO mem3 SELECT 1, e FROM generate_series(1, 3000) e;
INSERT INTO mem3
SELECT m, (m - 1) * 3000 + e
FROM generate_series(2, 11) m, generate_series(1, 3000) e;

INSERT INTO facts
SELECT ((e - 1) * 10 + r) AS id,
       e AS ent_id,
       date '2025-01-01' + (r % 28) AS dt,
       (e + r) % 20 AS d1,
       (e % 100) + r AS val
FROM generate_series(1, 3000) e, generate_series(1, 10) r;

VACUUM (FREEZE, ANALYZE) facts, mem1, mem2, mem3;

CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, dt, d1, val)
    WITH (key_order = 'ent_id,dt', preagg = 'off', track_changes = 'ctid');
CREATE INDEX scope_a ON facts USING sift_scope (ent_id, dt)
    WITH (base = 'col_idx',
          pairs = 'mem1(ent_id, k1) | mem2(mid_id, k1) via mem3(mid_id, ent_id)',
          dims = 'd1', measures = 'val', refresh = 'manual');

SELECT pg_stat_force_next_flush() \g /dev/null
CREATE TEMP TABLE idx_before AS
SELECT indexrelname, idx_scan, idx_tup_read
FROM pg_stat_user_indexes
WHERE indexrelname IN ('mem1_pkey', 'mem2_pkey', 'mem3_pkey');

INSERT INTO mem2 VALUES (1, 1);

CREATE TEMP TABLE maint_plan (plan_json jsonb);
DO $$
DECLARE
    j jsonb;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) SELECT * FROM sift.maintain(''scope_a'')' INTO j;
    INSERT INTO maint_plan VALUES (j);
END $$;

SELECT pg_stat_force_next_flush() \g /dev/null

SELECT (a3.idx_scan - b3.idx_scan) = 1 AS mem3_single_scan,
       (a3.idx_tup_read - b3.idx_tup_read) <= 3500 AS mem3_tups_bounded,
       (a1.idx_scan - b1.idx_scan) <= 10 AS mem1_batched_scans,
       COALESCE((m.plan_json->0->'Plan'->>'Shared Hit Blocks')::bigint, 0) +
       COALESCE((m.plan_json->0->'Plan'->>'Shared Read Blocks')::bigint, 0) <= 500 AS shared_blks_bounded
FROM maint_plan m,
     pg_stat_user_indexes a3 JOIN idx_before b3 ON a3.indexrelname = b3.indexrelname AND a3.indexrelname = 'mem3_pkey',
     pg_stat_user_indexes a1 JOIN idx_before b1 ON a1.indexrelname = b1.indexrelname AND a1.indexrelname = 'mem1_pkey';

SELECT count(*) = 0 AS check_clean FROM sift.check('scope_a', true);

-- Second maintain() must be a no-op once journal stamps have advanced.
SELECT max(part_gen) AS gen_after FROM sift.parts('scope_a') \gset
SELECT blocks_before = blocks_after AS second_maintain_noop
FROM sift.maintain('scope_a');
SELECT max(part_gen) = :gen_after AS summary_unchanged FROM sift.parts('scope_a');

-- Parity check against sequential execution.
CREATE TEMP TABLE res_on AS
SELECT d1, count(*) AS cnt, sum(val) AS sval
FROM facts f
WHERE f.ent_id IN (
    SELECT ent_id FROM mem1 WHERE k1 = 1
    UNION
    SELECT m3.ent_id FROM mem2 m2 JOIN mem3 m3 USING (mid_id) WHERE m2.k1 = 1
)
GROUP BY d1;

SET sift.enable_agg = off;
SET sift.enable_scan = off;
CREATE TEMP TABLE res_off AS
SELECT d1, count(*) AS cnt, sum(val) AS sval
FROM facts f
WHERE f.ent_id IN (
    SELECT ent_id FROM mem1 WHERE k1 = 1
    UNION
    SELECT m3.ent_id FROM mem2 m2 JOIN mem3 m3 USING (mid_id) WHERE m2.k1 = 1
)
GROUP BY d1;
RESET sift.enable_agg;
RESET sift.enable_scan;

SELECT count(*) = 0 AS parity_exact FROM (
    (TABLE res_on EXCEPT ALL TABLE res_off)
    UNION ALL
    (TABLE res_off EXCEPT ALL TABLE res_on)
) d;

DROP TABLE facts, mem1, mem2, mem3;
