-- Single-row refresh touching 1 of 4,000 disjoint scopes (0 membership changes)
-- must patch only the touched scope and COW-borrow untouched chunks and pair
-- checkpoint sections instead of walking all roots and rewriting the whole object.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE skpr_mem1 (
    ent_id bigint NOT NULL,
    k1 bigint NOT NULL,
    PRIMARY KEY (ent_id, k1)
) WITH (autovacuum_enabled = false);

CREATE TABLE skpr_facts (
    id bigint PRIMARY KEY,
    ent_id bigint NOT NULL,
    ts date NOT NULL,
    d1 int NOT NULL,
    val bigint NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO skpr_mem1 SELECT e, e FROM generate_series(1, 4000) e;
INSERT INTO skpr_facts
SELECT ((e - 1) * 10 + r) AS id,
       e AS ent_id,
       date '2025-01-01' + (r % 28) AS ts,
       (e + r) % 20 AS d1,
       (e % 100) + r AS val
FROM generate_series(1, 4000) e, generate_series(1, 10) r;

VACUUM (FREEZE, ANALYZE) skpr_facts, skpr_mem1;

CREATE INDEX skpr_col ON skpr_facts USING sift_col (id, ent_id, ts, d1, val)
    WITH (key_order = 'ent_id,ts', preagg = 'off', track_changes = 'ctid');
CREATE INDEX skpr_scope ON skpr_facts USING sift_scope (ent_id, ts)
    WITH (base = 'skpr_col', pairs = 'skpr_mem1(ent_id, k1)', dims = 'd1', measures = 'val', refresh = 'manual');

SELECT bytes AS init_chunk_bytes FROM sift.parts('skpr_scope') WHERE kind = 'scope_chunk' ORDER BY part_gen DESC LIMIT 1 \gset

-- Touch only the first scope (k1 = 1 of 4,000) with zero membership changes.
INSERT INTO skpr_facts VALUES (900001, 1, date '2025-02-01', 1, 42);
SELECT * FROM sift.maintain('skpr_col') \g /dev/null

CREATE TEMP TABLE skpr_m (
    plan_json jsonb,
    wal_bytes bigint
);

DO $$
DECLARE
    lsn_before pg_lsn;
    lsn_after  pg_lsn;
    j          jsonb;
BEGIN
    lsn_before := pg_current_wal_insert_lsn();
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, WAL, FORMAT JSON) SELECT * FROM sift.maintain(''skpr_scope'')' INTO j;
    lsn_after := pg_current_wal_insert_lsn();
    INSERT INTO skpr_m VALUES (j, pg_wal_lsn_diff(lsn_after, lsn_before));
END $$;

SELECT bytes AS delta_chunk_bytes FROM sift.parts('skpr_scope') WHERE kind = 'scope_chunk' ORDER BY part_gen DESC LIMIT 1 \gset

SELECT
    wal_bytes <= 32768 AS wal_bounded,
    COALESCE((plan_json->0->'Plan'->>'Shared Dirtied Blocks')::bigint, 0) <= 12 AS dirtied_bounded,
    (:delta_chunk_bytes::bigint * 10 <= :init_chunk_bytes::bigint) AS delta_le_10pct
FROM skpr_m;

SELECT count(*) AS check_problems_1 FROM sift.check('skpr_scope', true);

-- Touch a middle scope (k1 = 2000 of 4,000) as well.
INSERT INTO skpr_facts VALUES (900002, 2000, date '2025-02-02', 3, 77);
SELECT * FROM sift.maintain('skpr_col') \g /dev/null
SELECT * FROM sift.maintain('skpr_scope') \g /dev/null

SELECT count(*) AS check_problems_2 FROM sift.check('skpr_scope', true);

-- Bidirectional EXCEPT ALL parity on touched (k1 = 1, 2000) and untouched (k1 = 4000) scopes.
CREATE TEMP TABLE skpr_on AS
SELECT k, d1, count(*) AS cnt, sum(val) AS sval
FROM (VALUES (1::bigint), (2000::bigint), (4000::bigint)) AS ks(k),
LATERAL (
    SELECT f.d1, f.val
    FROM skpr_facts f
    WHERE f.ent_id IN (SELECT ent_id FROM skpr_mem1 WHERE k1 = ks.k)
) t
GROUP BY k, d1;

SET sift.enable_agg = off;
SET sift.enable_scan = off;
CREATE TEMP TABLE skpr_off AS
SELECT k, d1, count(*) AS cnt, sum(val) AS sval
FROM (VALUES (1::bigint), (2000::bigint), (4000::bigint)) AS ks(k),
LATERAL (
    SELECT f.d1, f.val
    FROM skpr_facts f
    WHERE f.ent_id IN (SELECT ent_id FROM skpr_mem1 WHERE k1 = ks.k)
) t
GROUP BY k, d1;
RESET sift.enable_agg;
RESET sift.enable_scan;

SELECT count(*) = 0 AS parity_exact FROM (
    (TABLE skpr_on EXCEPT ALL TABLE skpr_off)
    UNION ALL
    (TABLE skpr_off EXCEPT ALL TABLE skpr_on)
) d;

DROP TABLE skpr_m, skpr_on, skpr_off;
DROP TABLE skpr_facts, skpr_mem1 CASCADE;
DROP EXTENSION pg_sift;
