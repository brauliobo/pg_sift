-- Exact row-delta scope refresh stays bounded for untimed scopes and preserves distinct counts.
\set ON_ERROR_STOP on
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '64MB';
SET sift.async_maintenance = off;

CREATE OR REPLACE FUNCTION pg_temp.check_query(q text, OUT parity boolean, OUT stored boolean)
LANGUAGE plpgsql AS $$
DECLARE
    plan json;
    actual jsonb;
    expected jsonb;
    wrapped text := format('SELECT jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)) FROM (%s) t', q);
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE wrapped INTO expected;
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, FORMAT JSON) '
            'CREATE TEMP TABLE got ON COMMIT DROP AS ' || q INTO plan;
    SELECT jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)) INTO actual FROM got t;
    parity := expected IS NOT NULL AND actual = expected;
    stored := plan->0->'Plan'->>'Custom Plan Provider' = 'Sift Scope Summary'
              AND plan->0->'Plan'->>'Scope Index' = 'sc (_scope)'
              AND plan->0->'Plan'->>'Scope Source' = 'Stored summary';
END $$;

CREATE OR REPLACE FUNCTION pg_temp.verify_case(p_label text)
RETURNS TABLE(label text, spread boolean, published boolean, bounded boolean, parity boolean, stored boolean)
LANGUAGE plpgsql AS $$
BEGIN
    SELECT count(*) >= 16 INTO spread FROM sift.col_granules('bc');
    SELECT count(*) > 0 AND max(total) FILTER (WHERE resource_id = 'inputs.published') > 0,
           coalesce(max(total) FILTER (WHERE phase_id = 'scan' AND resource_id = 'rows.done'), 0) <= 8193
    INTO published, bounded
    FROM sift.resource_usage()
    WHERE leader_pid = pg_backend_pid() AND rel_oid = 'sc'::regclass AND operation_id = 'rollup';
    SELECT c.parity, c.stored INTO parity, stored
    FROM pg_temp.check_query($q$
        SELECT count(*), sum(v), min(v), max(v), count(DISTINCT entity_id) AS n_entities FROM facts
        WHERE deleted_at IS NULL AND entity_id IN (SELECT entity_id FROM mem1 WHERE k = 1)
    $q$) c;
    label := p_label;
    RETURN NEXT;
END $$;

-- Case 1: wide, untimed, delete only
CREATE TABLE mem1(entity_id int, k int, PRIMARY KEY(entity_id, k));
INSERT INTO mem1 SELECT i, 1 FROM generate_series(1, 128) i;
CREATE TABLE facts(id int PRIMARY KEY, entity_id int, ts date, d text, v int, deleted_at date)
    WITH (autovacuum_enabled = false);
-- size: 131072 rows spread across >= 16 granules to prove the refresh scan bound
INSERT INTO facts SELECT i, 1, date '2024-01-01' + i % 28, 'p' || (i % 3), i % 31, NULL FROM generate_series(1, 131072) i;
VACUUM (FREEZE, ANALYZE) facts, mem1;
CREATE INDEX bc ON facts USING sift_col(id, entity_id, ts, d, v, deleted_at)
    WITH (key_order = 'entity_id,ts', preagg = 'basic');
CREATE INDEX sc ON facts USING sift_scope(entity_id)
    WITH (base = bc, pairs = 'mem1(entity_id,k)', dims = 'd', measures = 'v', refresh = 'manual')
    WHERE deleted_at IS NULL;
DELETE FROM facts WHERE id = 1741;
SELECT status FROM sift.maintain('bc');
SELECT status FROM sift.maintain('sc');
SELECT * FROM pg_temp.verify_case('wide_untimed_delete');
DROP TABLE facts, mem1 CASCADE;
-- Case 2: wide, untimed, delete + append
CREATE TABLE mem1(entity_id int, k int, PRIMARY KEY(entity_id, k));
INSERT INTO mem1 SELECT i, 1 FROM generate_series(1, 128) i;
CREATE TABLE facts(id int PRIMARY KEY, entity_id int, ts date, d text, v int, deleted_at date)
    WITH (autovacuum_enabled = false);
-- size: 131072 rows spread across >= 16 granules to prove the refresh scan bound
INSERT INTO facts SELECT i, 1, date '2024-01-01' + i % 28, 'p' || (i % 3), i % 31, NULL FROM generate_series(1, 131072) i;
VACUUM (FREEZE, ANALYZE) facts, mem1;
CREATE INDEX bc ON facts USING sift_col(id, entity_id, ts, d, v, deleted_at)
    WITH (key_order = 'entity_id,ts', preagg = 'basic');
CREATE INDEX sc ON facts USING sift_scope(entity_id)
    WITH (base = bc, pairs = 'mem1(entity_id,k)', dims = 'd', measures = 'v', refresh = 'manual')
    WHERE deleted_at IS NULL;
INSERT INTO facts VALUES (150000, 1, '2024-01-04', 'p1', 12, NULL);
DELETE FROM facts WHERE id = 1741;
SELECT status FROM sift.maintain('bc');
SELECT status FROM sift.maintain('sc');
SELECT * FROM pg_temp.verify_case('wide_untimed_append');
DROP TABLE facts, mem1 CASCADE;
-- Case 3: distinct count on a single pair (delete one of two shared, then delete the last)
CREATE TABLE mem1(entity_id int, k int, PRIMARY KEY(entity_id, k));
INSERT INTO mem1 VALUES (1, 1), (2, 1);
CREATE TABLE facts(id int PRIMARY KEY, entity_id int, d text, v int, deleted_at date)
    WITH (autovacuum_enabled = false);
INSERT INTO facts VALUES (1, 1, 'p1', 10, NULL), (2, 1, 'p1', 20, NULL), (3, 2, 'p2', 30, NULL);
VACUUM (FREEZE, ANALYZE) facts, mem1;
CREATE INDEX bc ON facts USING sift_col(id, entity_id, d, v, deleted_at)
    WITH (key_order = 'entity_id', preagg = 'basic');
CREATE INDEX sc ON facts USING sift_scope(entity_id)
    WITH (base = bc, pairs = 'mem1(entity_id,k)', dims = 'd', measures = 'v', refresh = 'manual')
    WHERE deleted_at IS NULL;
DELETE FROM facts WHERE id = 1;
SELECT status FROM sift.maintain('bc');
SELECT status FROM sift.maintain('sc');
SELECT 'distinct_single_keep' AS label, count(DISTINCT entity_id) AS n_entities FROM facts
    WHERE deleted_at IS NULL AND entity_id IN (SELECT entity_id FROM mem1 WHERE k = 1);
SELECT * FROM pg_temp.check_query($q$
    SELECT count(*), sum(v), count(DISTINCT entity_id) AS n_entities FROM facts
    WHERE deleted_at IS NULL AND entity_id IN (SELECT entity_id FROM mem1 WHERE k = 1)
$q$);
DELETE FROM facts WHERE id = 2;
SELECT status FROM sift.maintain('bc');
SELECT status FROM sift.maintain('sc');
SELECT 'distinct_single_drop' AS label, count(DISTINCT entity_id) AS n_entities FROM facts
    WHERE deleted_at IS NULL AND entity_id IN (SELECT entity_id FROM mem1 WHERE k = 1);
SELECT * FROM pg_temp.check_query($q$
    SELECT count(*), sum(v), count(DISTINCT entity_id) AS n_entities FROM facts
    WHERE deleted_at IS NULL AND entity_id IN (SELECT entity_id FROM mem1 WHERE k = 1)
$q$);
DROP TABLE facts, mem1 CASCADE;
-- Case 4: distinct count on a spread map (delete one of two shared, then delete the last)
CREATE TABLE mem1(entity_id int, k int, PRIMARY KEY(entity_id, k));
INSERT INTO mem1 SELECT i, 1 FROM generate_series(1, 128) i;
CREATE TABLE facts(id int PRIMARY KEY, entity_id int, d text, v int, deleted_at date)
    WITH (autovacuum_enabled = false);
-- size: 131072 rows spread across >= 16 granules to prove distinct count parity on a spread map
INSERT INTO facts SELECT i, 1 + (i - 1) / 1024, 'p' || (i % 3), i % 31, NULL FROM generate_series(1, 131072) i;
INSERT INTO facts VALUES (200001, 200, 'p1', 10, NULL), (200002, 200, 'p1', 20, NULL);
INSERT INTO mem1 VALUES (200, 1);
VACUUM (FREEZE, ANALYZE) facts, mem1;
CREATE INDEX bc ON facts USING sift_col(id, entity_id, d, v, deleted_at)
    WITH (key_order = 'entity_id', preagg = 'basic');
CREATE INDEX sc ON facts USING sift_scope(entity_id)
    WITH (base = bc, pairs = 'mem1(entity_id,k)', dims = 'd', measures = 'v', refresh = 'manual')
    WHERE deleted_at IS NULL;
DELETE FROM facts WHERE id = 200001;
SELECT status FROM sift.maintain('bc');
SELECT status FROM sift.maintain('sc');
SELECT 'distinct_spread_keep' AS label, count(DISTINCT entity_id) AS n_entities FROM facts
    WHERE deleted_at IS NULL AND entity_id IN (SELECT entity_id FROM mem1 WHERE k = 1);
SELECT * FROM pg_temp.check_query($q$
    SELECT count(*), sum(v), count(DISTINCT entity_id) AS n_entities FROM facts
    WHERE deleted_at IS NULL AND entity_id IN (SELECT entity_id FROM mem1 WHERE k = 1)
$q$);
DELETE FROM facts WHERE id = 200002;
SELECT status FROM sift.maintain('bc');
SELECT status FROM sift.maintain('sc');
SELECT 'distinct_spread_drop' AS label, count(DISTINCT entity_id) AS n_entities FROM facts
    WHERE deleted_at IS NULL AND entity_id IN (SELECT entity_id FROM mem1 WHERE k = 1);
SELECT * FROM pg_temp.check_query($q$
    SELECT count(*), sum(v), count(DISTINCT entity_id) AS n_entities FROM facts
    WHERE deleted_at IS NULL AND entity_id IN (SELECT entity_id FROM mem1 WHERE k = 1)
$q$);
DROP TABLE facts, mem1 CASCADE;
DROP EXTENSION pg_sift;
