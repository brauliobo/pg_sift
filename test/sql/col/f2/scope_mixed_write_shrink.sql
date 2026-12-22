-- Verify that an already-bloated sift_scope index (>= 30% reusable free space)
-- shrinks back below 20% free under steady small live writes + sift.maintain(),
-- keeping root_gen < max_cow_gen, sift.check clean, and query parity exact.

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET client_min_messages = warning;

CREATE TABLE smws_dims (
    k1 int NOT NULL,
    k2 int NOT NULL,
    PRIMARY KEY (k1, k2)
);
INSERT INTO smws_dims SELECT g, g FROM generate_series(1, 2048) g;

CREATE TABLE smws_facts (
    id int NOT NULL,
    k1 int NOT NULL,
    d1 date NOT NULL,
    c1 text NOT NULL,
    c2 int NOT NULL
) WITH (autovacuum_enabled = off);

INSERT INTO smws_facts
SELECT g,
       ((g - 1) % 2048) + 1,
       DATE '2025-01-01' + ((g - 1) / 2048),
       'v' || ((g * 7) % 32),
       g % 1000
FROM generate_series(1, 65536) g;

CREATE INDEX smws_col ON smws_facts USING sift_col (id, k1, d1, c1, c2)
    WITH (key_order = 'k1, d1', preagg = 'off');

CREATE INDEX smws_scope ON smws_facts USING sift_scope (k1, d1)
    WITH (base = 'smws_col',
          pairs = 'smws_dims(k1, k2) using smws_dims_pkey',
          dims = 'c1',
          measures = 'c2',
          ring_cols = 'id, c2',
          topk = 16,
          refresh = 'manual');

-- Establish an already-bloated scope index (>= 30% reusable free space).
DELETE FROM smws_facts WHERE k1 <= 1200;
VACUUM smws_facts;
SELECT * FROM sift.maintain('smws_col') \g /dev/null
SELECT * FROM sift.maintain('smws_scope') \g /dev/null

INSERT INTO smws_facts
SELECT 200000 + g, 1500, DATE '2025-03-01', 'v1', g
FROM generate_series(1, 10) g;
SELECT * FROM sift.maintain('smws_col') \g /dev/null
SELECT * FROM sift.maintain('smws_scope') \g /dev/null

INSERT INTO smws_facts
SELECT 200100 + g, 1500, DATE '2025-03-02', 'v1', g
FROM generate_series(1, 10) g;
SELECT * FROM sift.maintain('smws_col') \g /dev/null
SELECT * FROM sift.maintain('smws_scope') \g /dev/null

CREATE TEMP TABLE smws_pre AS
SELECT size_bytes, free_bytes, reusable_bytes,
       round(100.0 * free_bytes / NULLIF(size_bytes, 0), 2) AS free_pct
FROM sift.status('smws_scope');

-- Steady small live writes preceding sift.maintain() across 3 cycles.
INSERT INTO smws_facts
SELECT 200200 + g, 1500, DATE '2025-03-03', 'v1', g
FROM generate_series(1, 10) g;
SELECT * FROM sift.maintain('smws_col') \g /dev/null
SELECT * FROM sift.maintain('smws_scope') \g /dev/null

INSERT INTO smws_facts
SELECT 200300 + g, 1500, DATE '2025-03-04', 'v1', g
FROM generate_series(1, 10) g;
SELECT * FROM sift.maintain('smws_col') \g /dev/null
SELECT * FROM sift.maintain('smws_scope') \g /dev/null

INSERT INTO smws_facts
SELECT 200400 + g, 1500, DATE '2025-03-05', 'v1', g
FROM generate_series(1, 10) g;
SELECT * FROM sift.maintain('smws_col') \g /dev/null
SELECT * FROM sift.maintain('smws_scope') \g /dev/null

CREATE TEMP TABLE smws_post AS
SELECT size_bytes, free_bytes, reusable_bytes,
       round(100.0 * free_bytes / NULLIF(size_bytes, 0), 2) AS free_pct
FROM sift.status('smws_scope');

SELECT pre.free_pct >= 30.0 AS pre_bloated,
       post.size_bytes < pre.size_bytes AS shrank,
       post.free_pct <= 20.0 AS post_compact,
       (SELECT part_gen FROM sift.parts('smws_scope') WHERE kind = 'immutable')
         < (SELECT max(part_gen) FROM sift.parts('smws_scope') WHERE kind <> 'immutable')
         AS root_before_cow
FROM smws_pre pre, smws_post post;

SELECT count(*) AS check_problems FROM sift.check('smws_scope', true);

BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
SET LOCAL enable_seqscan = off;
CREATE TEMP TABLE smws_idx_res ON COMMIT DROP AS
SELECT d.k2, f.c1, count(*)::bigint AS cnt, sum(f.c2)::bigint AS s
FROM smws_facts f JOIN smws_dims d ON d.k1 = f.k1
WHERE d.k2 = 1500
GROUP BY d.k2, f.c1;

SET LOCAL enable_seqscan = on;
SET LOCAL enable_indexscan = off;
SET LOCAL enable_bitmapscan = off;
CREATE TEMP TABLE smws_seq_res ON COMMIT DROP AS
SELECT d.k2, f.c1, count(*)::bigint AS cnt, sum(f.c2)::bigint AS s
FROM smws_facts f JOIN smws_dims d ON d.k1 = f.k1
WHERE d.k2 = 1500
GROUP BY d.k2, f.c1;

SELECT (SELECT count(*) FROM (SELECT * FROM smws_idx_res EXCEPT ALL SELECT * FROM smws_seq_res) a)
     + (SELECT count(*) FROM (SELECT * FROM smws_seq_res EXCEPT ALL SELECT * FROM smws_idx_res) b)
       AS parity_diff;
COMMIT;

DROP TABLE smws_facts CASCADE;
DROP TABLE smws_dims CASCADE;
DROP EXTENSION pg_sift CASCADE;
