-- Unmerged L0 slabs, 15% dirty DML, MVCC rollback/savepoint isolation, and heap_free
-- visibility budgets on Format 2 scoped and plain sift_col indexes.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET TimeZone = 'UTC';
SET sift.async_maintenance = off;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;

CREATE TABLE ds_groups (
    entity_id  int NOT NULL,
    group_id   int NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX ds_groups_active ON ds_groups (entity_id, group_id) WHERE deleted_at IS NULL;
INSERT INTO ds_groups SELECT e, 1 + (e % 4), NULL FROM generate_series(1, 120) e;

CREATE TABLE ds_facts (
    id         bigint PRIMARY KEY,
    entity_id  int NOT NULL,
    event_date date NOT NULL,
    kind       text NOT NULL,
    amount     numeric(12,2) NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);

INSERT INTO ds_facts
SELECT i, 1 + (i % 120), DATE '2024-01-01' + (i % 360), 'k' || (i % 4), (i % 100) * 1.5, NULL
FROM generate_series(1, 24576) i;

CREATE INDEX ds_facts_col ON ds_facts USING sift_col (id, entity_id, event_date, kind, amount, deleted_at)
WITH (key_order = 'entity_id, event_date', scope = 'group_id: entity_id -> ds_groups(entity_id, group_id)', track_changes = 'ctid');
VACUUM (FREEZE, ANALYZE) ds_facts, ds_groups;

SELECT heap_free AS clean_heap_free FROM sift.col_tracking('ds_facts_col');

-- 1. Sparse 1-dead-row-per-granule state on heap_free index: Rows Checked Against Heap stays 0
DELETE FROM ds_facts WHERE id IN (
    (SELECT min(id) FROM ds_facts WHERE entity_id = 15),
    (SELECT min(id) FROM ds_facts WHERE entity_id = 55),
    (SELECT min(id) FROM ds_facts WHERE entity_id = 95)
);

CREATE FUNCTION pg_temp.check_ds(q text, OUT parity bool, OUT heap_vet bigint, OUT temp_w bigint)
LANGUAGE plpgsql AS $$
DECLARE
    plan jsonb;
    a jsonb;
    b jsonb;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO plan;
    SELECT coalesce(sum(val), 0) INTO heap_vet
    FROM (
        SELECT (n->>'Rows Checked Against Heap')::bigint AS val FROM jsonb_path_query(plan, '$.** ? (exists(@."Rows Checked Against Heap"))') n
        UNION ALL
        SELECT (n->'Sift'->'Scope Work'->>'Rows Checked Against Heap')::bigint AS val FROM jsonb_path_query(plan, '$.** ? (exists(@.Sift."Scope Work"."Rows Checked Against Heap"))') n
    ) s;
    SELECT coalesce(sum((n->>'Temp Written Blocks')::bigint), 0) INTO temp_w
    FROM jsonb_path_query(plan, '$.** ? (exists(@."Temp Written Blocks"))') n;

    EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO a;
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO b;
    RESET sift.enable_agg;
    parity := a IS NOT DISTINCT FROM b;
END $$;

SELECT parity, heap_vet = 0 AS zero_heap_vet_sparse, temp_w = 0 AS zero_temp
FROM pg_temp.check_ds('SELECT kind, count(*), sum(amount) FROM ds_facts WHERE deleted_at IS NULL GROUP BY kind');

-- 2. Add unmerged L0 slab + 15% dirty DML + aborted savepoint/txn
INSERT INTO ds_facts SELECT 30000 + i, 1 + (i % 120), DATE '2025-02-01' + (i % 20), 'k' || (i % 4), 10.0, NULL FROM generate_series(1, 800) i;
UPDATE ds_facts SET amount = amount + 2.0 WHERE id <= 2458;
DELETE FROM ds_facts WHERE id BETWEEN 2459 AND 3687;

BEGIN;
INSERT INTO ds_facts SELECT 40000 + i, 1 + (i % 120), DATE '2025-03-01', 'k0', 99.0, NULL FROM generate_series(1, 200) i;
SAVEPOINT sp1;
DELETE FROM ds_facts WHERE entity_id = 1;
ROLLBACK TO sp1;
SELECT parity AS mid_tx_parity, temp_w = 0 AS zero_temp FROM pg_temp.check_ds(
    'SELECT f.kind, count(*), sum(f.amount) FROM ds_facts f JOIN ds_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1 AND g.deleted_at IS NULL GROUP BY f.kind'
);
ROLLBACK;

SELECT l0_slabs >= 1 AS has_l0_slab, dirty_rows > 0 AS has_dirty_rows FROM sift.status('ds_facts_col');

SELECT parity AS dirty_plain_parity, heap_vet <= 8000 AS bounded_vet, temp_w = 0 AS zero_temp
FROM pg_temp.check_ds('SELECT kind, count(*), sum(amount) FROM ds_facts WHERE deleted_at IS NULL GROUP BY kind');

SELECT parity AS dirty_scope_parity, temp_w = 0 AS zero_temp
FROM pg_temp.check_ds('SELECT f.kind, count(*), sum(f.amount) FROM ds_facts f JOIN ds_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 2 AND g.deleted_at IS NULL GROUP BY f.kind');

SELECT parity AS slab_tail_parity, temp_w = 0 AS zero_temp
FROM pg_temp.check_ds('SELECT entity_id, count(*), sum(amount) FROM ds_facts WHERE event_date >= DATE ''2025-01-01'' GROUP BY entity_id');

-- 3. VACUUM restores heap_free clean state and zero heap vetting
VACUUM ds_facts;
SELECT heap_free AS post_vac_heap_free FROM sift.col_tracking('ds_facts_col');
SELECT parity AS post_vac_parity, heap_vet = 0 AS zero_heap_vet_after_vac
FROM pg_temp.check_ds('SELECT kind, count(*), sum(amount) FROM ds_facts WHERE deleted_at IS NULL GROUP BY kind');

DROP TABLE ds_facts, ds_groups CASCADE;
DROP EXTENSION pg_sift;
