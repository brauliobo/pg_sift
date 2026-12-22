\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
-- Parallel sift.maintain() across partitions with a derived dependent must
-- serialize cross-partition lineage/split commits across the lock group so
-- concurrent workers do not race on the transform-log root or double-free it.
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET sift.test_limits = 'f2_granule_rows=64,l0_slab_flush_rows=64';

CREATE SCHEMA compact_parallel_lineage_lock;
SET search_path = compact_parallel_lineage_lock, public;

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    k1 int NOT NULL,
    v int NOT NULL
) WITH (autovacuum_enabled = off);

CREATE INDEX col_idx ON facts USING sift_col (k1, v)
    WITH (key_order = 'k1', preagg = 'basic');

SELECT sift._test_f2_split_many('col_idx', 1, NULL, 7, 256) > 0;

INSERT INTO facts
SELECT p * 10000 + i, p * 256 + (i % 200), (i % 17) + 1
FROM generate_series(0, 7) p, generate_series(1, 512) i;

SELECT count(*) > 0 FROM (
    SELECT sift._test_f2_slab_flush('col_idx', part_id, key_lo)
    FROM sift._test_f2_partitions('col_idx')
) s;

CREATE INDEX pa_idx ON facts USING sift_preagg (k1) INCLUDE (v)
    WITH (granularity = 'part');

-- Dirty all 8 partitions with new L0 parts and deletes so every partition
-- compacts and publishes lineage events concurrently under sift_maint_index_window.
INSERT INTO facts
SELECT 100000 + p * 10000 + i, p * 256 + (i % 200), (i % 13) + 1
FROM generate_series(0, 7) p, generate_series(1, 256) i;

SELECT count(*) > 0 FROM (
    SELECT sift._test_f2_slab_flush('col_idx', part_id, key_lo)
    FROM sift._test_f2_partitions('col_idx')
) s;

DELETE FROM facts WHERE id % 4 = 0;

SET max_parallel_maintenance_workers = 4;
SET maintenance_work_mem = '16MB';

SELECT NOT busy FROM sift.maintain('col_idx');
SELECT NOT busy FROM sift.maintain('col_idx');
SELECT count(*) = 0 FROM sift.check('col_idx', true);

SELECT NOT busy FROM sift.maintain('pa_idx');
SELECT count(*) = 0 FROM sift.check('pa_idx', true);

SET sift.agg_force = on;
WITH agg AS (
    SELECT k1, count(*) AS cnt, sum(v) AS sv FROM facts GROUP BY k1
), ref AS (
    SELECT k1, count(*) AS cnt, sum(v) AS sv FROM (SELECT * FROM facts) f GROUP BY k1
)
SELECT count(*) = 0
FROM agg FULL OUTER JOIN ref USING (k1)
WHERE agg.cnt IS DISTINCT FROM ref.cnt OR agg.sv IS DISTINCT FROM ref.sv;

DROP SCHEMA compact_parallel_lineage_lock CASCADE;
DROP EXTENSION pg_sift_test, pg_sift;
