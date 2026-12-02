-- Relative buffer/cost bounds for Sift Scope Summary vs Join/native plans, and
-- parameterized/generic prepared plans with scalar and array group bounds (> 256 members).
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

CREATE TABLE sr_groups (
    entity_id  int NOT NULL,
    group_id   int NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX sr_groups_active ON sr_groups (entity_id, group_id) WHERE deleted_at IS NULL;
INSERT INTO sr_groups VALUES (1, 1, NULL);
INSERT INTO sr_groups SELECT e, 2, NULL FROM generate_series(2, 13) e;
INSERT INTO sr_groups SELECT e, 3, NULL FROM generate_series(14, 363) e; -- 350 members (> BLOOM_MAX_PROBES=256)

CREATE TABLE sr_facts (
    id         bigint PRIMARY KEY,
    entity_id  int NOT NULL,
    event_date date NOT NULL,
    kind       text NOT NULL,
    amount     numeric(12,2) NOT NULL,
    score      float8 NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO sr_facts
SELECT i,
       1 + ((i * 7919) % 363),
       DATE '2024-01-01' + ((i % 360) || ' days')::interval,
       'k' || (i % 4),
       ((i * 17) % 1000) / 10.0,
       (i % 80) * 0.5
FROM generate_series(1, 30000) i;

CREATE INDEX sr_facts_col ON sr_facts USING sift_col (id, entity_id, event_date, kind, amount, score)
WITH (key_order = 'entity_id, event_date', scope = 'group_id: entity_id -> sr_groups(entity_id, group_id)', track_changes = 'ctid');
VACUUM (FREEZE, ANALYZE) sr_facts, sr_groups;

CREATE FUNCTION pg_temp.plan_info(q text, OUT provider text, OUT scope_src text, OUT exec_blks int, OUT kept int)
LANGUAGE plpgsql AS $$
DECLARE
    plan jsonb;
    node jsonb;
BEGIN
    EXECUTE q;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO plan;
    exec_blks := (plan->0->'Plan'->>'Shared Hit Blocks')::int + (plan->0->'Plan'->>'Shared Read Blocks')::int;
    SELECT n INTO node FROM jsonb_path_query(plan, '$.** ? (exists(@."Custom Plan Provider"))') n LIMIT 1;
    provider := coalesce(node->>'Custom Plan Provider', 'PG');
    scope_src := coalesce(node->>'Scope Source', '-');
    kept := (node->>'Scope Granules Kept')::int;
END $$;

CREATE FUNCTION pg_temp.parity_ok(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
    a jsonb;
    b jsonb;
BEGIN
    EXECUTE 'CREATE TEMP TABLE r_on AS ' || q;
    SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), '[]'::jsonb) INTO a FROM r_on r;
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'CREATE TEMP TABLE r_off AS ' || q;
    SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), '[]'::jsonb) INTO b FROM r_off r;
    DROP TABLE r_on, r_off;
    RESET sift.enable_agg;
    RETURN a IS NOT DISTINCT FROM b;
END $$;

-- 1. Summary vs native buffer comparison across group sizes 1, 12, 350
SELECT g_id,
       s.provider = 'Sift Scope Summary' AS used_summary,
       s.scope_src = 'Stored summary' AS stored_summary,
       (s.exec_blks <= 40) AS summary_tiny_buffers,
       pg_temp.parity_ok(format(
           'SELECT count(*), sum(f.amount), round(avg(f.score)::numeric, 4) FROM sr_facts f JOIN sr_groups g ON g.entity_id = f.entity_id WHERE g.group_id = %s AND g.deleted_at IS NULL',
           g_id
       )) AS parity
FROM unnest(ARRAY[1, 2, 3]) AS g_id,
     LATERAL pg_temp.plan_info(format(
         'SELECT count(*), sum(f.amount), round(avg(f.score)::numeric, 4) FROM sr_facts f JOIN sr_groups g ON g.entity_id = f.entity_id WHERE g.group_id = %s AND g.deleted_at IS NULL',
         g_id
     )) s
ORDER BY g_id;

-- 2. Parameterized prepared plans (scalar group_id, date window, array ANY($1), empty array, NULL)
SET plan_cache_mode = force_generic_plan;
PREPARE sr_p_win(int, date, date) AS
    SELECT f.kind, count(*) AS n, sum(f.amount) AS total
    FROM sr_facts f
    JOIN sr_groups g ON g.entity_id = f.entity_id
    WHERE g.group_id = $1 AND g.deleted_at IS NULL
      AND f.event_date >= $2 AND f.event_date < $3
    GROUP BY f.kind ORDER BY f.kind;

PREPARE sr_p_arr(int[]) AS
    SELECT g.group_id, count(*) AS n, sum(f.amount) AS total
    FROM sr_facts f
    JOIN sr_groups g ON g.entity_id = f.entity_id
    WHERE g.group_id = ANY($1) AND g.deleted_at IS NULL
    GROUP BY g.group_id ORDER BY g.group_id;

SELECT
    (SELECT provider IN ('Sift Scope Summary', 'Sift Scope Scan') FROM pg_temp.plan_info('EXECUTE sr_p_win(3, DATE ''2024-04-01'', DATE ''2024-06-01'')')) AS generic_win_scope,
    pg_temp.parity_ok('EXECUTE sr_p_win(3, DATE ''2024-04-01'', DATE ''2024-06-01'')') AS win_parity,
    pg_temp.parity_ok('EXECUTE sr_p_win(1, DATE ''2024-04-01'', DATE ''2024-06-01'')') AS win_small_parity,
    pg_temp.parity_ok('EXECUTE sr_p_win(NULL, DATE ''2024-04-01'', DATE ''2024-06-01'')') AS win_null_parity,
    (SELECT provider = 'Sift Scope Summary' FROM pg_temp.plan_info('EXECUTE sr_p_arr(ARRAY[1, 2, 3])')) AS generic_arr_summary,
    pg_temp.parity_ok('EXECUTE sr_p_arr(ARRAY[1, 2, 3])') AS arr_parity,
    pg_temp.parity_ok('EXECUTE sr_p_arr(''{}''::int[])') AS empty_arr_parity;

DEALLOCATE sr_p_win;
DEALLOCATE sr_p_arr;
RESET plan_cache_mode;

DROP TABLE sr_facts, sr_groups CASCADE;
DROP EXTENSION pg_sift;
