-- Windowed buffer bounds and key_order pruning on scoped F2 indexes:
-- verifies that key_order = 'entity_id, event_date' prunes granules/buffers for bounded
-- date windows compared to both unordered (key_order = 'off') and full-history scans,
-- with exact parity against sift.enable_agg = off.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET TimeZone = 'UTC';
SET sift.async_maintenance = off;
SET sift.test_limits = 'f2_granule_rows=1024';
SET seq_page_cost = 1000;
SET random_page_cost = 1000;

CREATE TABLE wb_groups (
    entity_id  int NOT NULL,
    group_id   int NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX wb_groups_active ON wb_groups (entity_id, group_id) WHERE deleted_at IS NULL;
INSERT INTO wb_groups
SELECT e, 1 + ((e - 1) / 25), NULL FROM generate_series(1, 200) e;

CREATE TABLE wb_facts (
    id         bigint PRIMARY KEY,
    entity_id  int NOT NULL,
    event_date date NOT NULL,
    kind       text NOT NULL,
    amount     numeric(12,2) NOT NULL,
    score      float8 NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO wb_facts
SELECT i,
       1 + ((i * 7919) % 200),
       DATE '2024-01-01' + ((i % 720) || ' days')::interval,
       'k' || (i % 4),
       ((i * 13) % 1000) / 10.0,
       (i % 100) * 0.25
FROM generate_series(1, 40000) i;

CREATE INDEX wb_facts_ordered ON wb_facts USING sift_col (id, entity_id, event_date, kind, amount, score)
WITH (key_order = 'entity_id, event_date', scope = 'group_id: entity_id -> wb_groups(entity_id, group_id)',
      track_changes = 'ctid', preagg = 'cube(entity_id: amount, score; kind)');

CREATE TABLE wb_facts_unord (LIKE wb_facts INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO wb_facts_unord SELECT * FROM wb_facts;
CREATE INDEX wb_facts_unord_col ON wb_facts_unord USING sift_col (id, entity_id, event_date, kind, amount, score)
WITH (key_order = 'off', scope = 'group_id: entity_id -> wb_groups(entity_id, group_id)',
      track_changes = 'ctid', preagg = 'cube(entity_id: amount, score; kind)');

VACUUM (FREEZE, ANALYZE) wb_facts, wb_facts_unord, wb_groups;

CREATE FUNCTION pg_temp.measure_wb(tbl text, win_sql text, OUT provider text, OUT kept int, OUT total int, OUT exec_blks int, OUT parity bool)
LANGUAGE plpgsql AS $$
DECLARE
    q text;
    plan jsonb;
    node jsonb;
    a jsonb;
    b jsonb;
BEGIN
    q := format(
        'SELECT f.kind, count(*) AS n, sum(f.amount) AS total_amount FROM %I f JOIN wb_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 2 AND g.deleted_at IS NULL %s GROUP BY f.kind ORDER BY f.kind',
        tbl, win_sql
    );
    -- Warmup once then measure EXPLAIN BUFFERS
    EXECUTE q;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO plan;
    exec_blks := (plan->0->'Plan'->>'Shared Hit Blocks')::int + (plan->0->'Plan'->>'Shared Read Blocks')::int;
    SELECT n INTO node FROM jsonb_path_query(plan, '$.** ? (exists(@."Custom Plan Provider"))') n LIMIT 1;
    provider := coalesce(node->>'Custom Plan Provider', 'PG');
    kept := (node->>'Scope Granules Kept')::int;
    total := (node->>'Scope Granules Total')::int;

    EXECUTE 'SELECT jsonb_agg(to_jsonb(r) ORDER BY r.kind) FROM (' || q || ') r' INTO a;
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'SELECT jsonb_agg(to_jsonb(r) ORDER BY r.kind) FROM (' || q || ') r' INTO b;
    RESET sift.enable_agg;
    parity := a IS NOT DISTINCT FROM b;
END $$;

WITH
    ord_full AS MATERIALIZED (SELECT * FROM pg_temp.measure_wb('wb_facts', 'AND f.score < 20')),
    ord_win  AS MATERIALIZED (SELECT * FROM pg_temp.measure_wb('wb_facts', 'AND f.score < 20 AND f.event_date >= DATE ''2024-06-01'' AND f.event_date < DATE ''2024-07-01''')),
    ord_open AS MATERIALIZED (SELECT * FROM pg_temp.measure_wb('wb_facts', 'AND f.score < 20 AND f.event_date >= DATE ''2025-11-01''')),
    unord_win AS MATERIALIZED (SELECT * FROM pg_temp.measure_wb('wb_facts_unord', 'AND f.score < 20 AND f.event_date >= DATE ''2024-06-01'' AND f.event_date < DATE ''2024-07-01'''))
SELECT
    (ord_full.parity AND ord_win.parity AND ord_open.parity AND unord_win.parity) AS all_parity,
    (ord_win.provider = 'Sift Scope Scan' AND ord_open.provider = 'Sift Scope Scan') AS used_scope_scan,
    (ord_win.kept IS NOT NULL AND ord_win.kept < ord_win.total) AS window_granules_pruned,
    (ord_open.kept IS NOT NULL AND ord_open.kept < ord_open.total) AS open_end_pruned,
    (ord_win.exec_blks <= ord_full.exec_blks) AS window_buffers_bounded,
    (ord_win.exec_blks <= unord_win.exec_blks + 10) AS ordered_within_unordered
FROM ord_full, ord_win, ord_open, unord_win;

RESET sift.test_limits;
DROP TABLE wb_facts, wb_facts_unord, wb_groups CASCADE;
