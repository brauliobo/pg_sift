\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = error;
CREATE EXTENSION pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '1MB';
SET jit = off;
SET seq_page_cost = 100;

-- Sparse reference keys overflow the underestimated hash table. Two cold parts
-- have shared groups, with an extra label in one dictionary shifting its local codes.
CREATE TABLE facts (ref_id bigint, tenant_id int, category_id bigint, label varchar(64) COLLATE "C",
                    counter_a int, body text);
INSERT INTO facts
SELECT ref_id * 1000000::bigint, ref_id / 6000, (ref_id % 700) * 1000000::bigint,
       CASE WHEN ref_id < 6000 AND ref_id % 700 = 699 THEN 'a'
            ELSE md5((ref_id % 7)::text) END,
       ref_id % 31, repeat('a', 240)
FROM generate_series(0, 11999) AS ref_id;
ALTER TABLE facts ALTER COLUMN ref_id SET (n_distinct = 8);
CREATE INDEX facts_col ON facts USING sift_col (ref_id, tenant_id, category_id, label, counter_a)
    WITH (key_order = 'tenant_id');
VACUUM (FREEZE, ANALYZE) facts;

SET sift.gpu = off;
SET sift.enable_agg = off;
CREATE TEMP TABLE events AS
SELECT ref_id, count(*) AS a_count, sum(counter_a) AS counter_a FROM facts GROUP BY ref_id;
CREATE TEMP TABLE orders AS
SELECT label, category_id, sum(counter_a) AS counter_a FROM facts
GROUP BY label, category_id ORDER BY label, category_id DESC LIMIT 17;
SET sift.gpu = on;
SET sift.enable_agg = on;

WITH actual AS (
    SELECT ref_id, count(*) AS a_count, sum(counter_a) AS counter_a FROM facts GROUP BY ref_id
)
SELECT NOT EXISTS ((TABLE events EXCEPT ALL TABLE actual)
                   UNION ALL (TABLE actual EXCEPT ALL TABLE events)) AS groups_match;

WITH actual AS (
    SELECT label, category_id, sum(counter_a) AS counter_a FROM facts
    GROUP BY label, category_id ORDER BY label, category_id DESC LIMIT 17
)
SELECT NOT EXISTS ((TABLE orders EXCEPT ALL TABLE actual)
                   UNION ALL (TABLE actual EXCEPT ALL TABLE orders)) AS topk_matches;

DROP TABLE facts, events, orders;
DROP EXTENSION pg_sift;
