-- Test: narrow-driven union semi-probe still beats a much larger broad
-- 2-leg UNION HashAggregate when the narrow outer side has ~20k rows.
-- Neutral names only.

SET sift.test_create_format1 = off;
SET sift.enable_agg = on;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE mem1 (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    s_id bigint NOT NULL,
    ent_id bigint,
    g_id bigint,
    deleted_at timestamp
);
CREATE TABLE mem2 (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    g_id bigint NOT NULL,
    ent_id bigint NOT NULL,
    deleted_at timestamp
);
CREATE TABLE facts (
    id bigint PRIMARY KEY,
    ent_id bigint NOT NULL,
    ts date NOT NULL,
    deleted_at timestamp,
    m jsonb NOT NULL
);

INSERT INTO facts
SELECT i, ((i - 1) % 20000) + 1, date '2026-08-01' + ((i % 60)::int), NULL,
       jsonb_build_object('a', 5.0 + (i % 5), 'b', 7.0 + (i % 3))
FROM generate_series(1, 20000) i;

INSERT INTO mem1(s_id, g_id) SELECT 100, g FROM generate_series(1, 20) g;
INSERT INTO mem2(g_id, ent_id)
SELECT g, ((g - 1) * 1000) + m
FROM generate_series(1, 20) g, generate_series(1, 1000) m;

CREATE INDEX mem1_s_ent ON mem1(s_id, ent_id) WHERE deleted_at IS NULL AND ent_id IS NOT NULL;
CREATE INDEX mem1_s_g   ON mem1(s_id, g_id)   WHERE deleted_at IS NULL AND g_id IS NOT NULL;
CREATE INDEX mem2_g_ent ON mem2(g_id, ent_id) WHERE deleted_at IS NULL;

CREATE INDEX mem1_j1 ON mem1 USING sift_col (ent_id, s_id) WITH (track_changes = ctid) WHERE deleted_at IS NULL;
CREATE INDEX mem1_j2 ON mem1 USING sift_col (g_id, s_id)   WITH (track_changes = ctid) WHERE deleted_at IS NULL;
CREATE INDEX mem2_j  ON mem2 USING sift_col (ent_id, g_id) WITH (track_changes = ctid) WHERE deleted_at IS NULL;

CREATE INDEX facts_col ON facts USING sift_col (ent_id, ts, id, deleted_at, m) WITH (track_changes = id);
CREATE INDEX facts_scope_a ON facts USING sift_scope (ent_id, ts)
    WITH (base = facts_col, pairs = 'mem2(ent_id, g_id) using mem2_g_ent')
    WHERE deleted_at IS NULL;
CREATE INDEX facts_scope_b ON facts USING sift_scope (ent_id, ts)
    WITH (base = facts_col, pairs = 'mem1(ent_id, s_id) using mem1_s_ent | mem1(g_id, s_id) using mem1_s_g via mem2(g_id, ent_id) using mem2_g_ent')
    WHERE deleted_at IS NULL;

VACUUM ANALYZE facts, mem1, mem2;
SELECT (sift.maintain('facts_col'::regclass)).status AS st_col;
SELECT (sift.maintain('facts_scope_a'::regclass)).status AS st_a;
SELECT (sift.maintain('facts_scope_b'::regclass)).status AS st_b;

DO $$
DECLARE
    v_plan jsonb;
    v_bad  boolean := false;
    v_diff bigint;
    v_sql  text := $q$
        SELECT kv.key, count(*)::bigint AS cnt
        FROM facts
        JOIN LATERAL jsonb_each(facts.m) kv ON true
        WHERE facts.deleted_at IS NULL
          AND facts.ts >= date '2026-08-01'
          AND facts.ts <  date '2026-09-30'
          AND facts.ent_id IN (
              SELECT m2.ent_id FROM mem2 m2
              WHERE m2.g_id BETWEEN 1 AND 20 AND m2.deleted_at IS NULL
          )
          AND facts.ent_id IN (
              SELECT m1.ent_id FROM mem1 m1
              WHERE m1.s_id = 100 AND m1.deleted_at IS NULL AND m1.ent_id IS NOT NULL
              UNION
              SELECT m2.ent_id FROM mem1 m1
              JOIN mem2 m2 ON m2.g_id = m1.g_id
              WHERE m1.s_id = 100 AND m1.deleted_at IS NULL AND m1.g_id IS NOT NULL
                AND m2.deleted_at IS NULL
          )
        GROUP BY kv.key
    $q$;
BEGIN
    EXECUTE format('EXPLAIN (ANALYZE, FORMAT JSON) %s', v_sql) INTO v_plan;

    SELECT EXISTS (
        WITH RECURSIVE nodes(n) AS (
            SELECT v_plan->0->'Plan'
            UNION ALL
            SELECT c FROM nodes, jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) c
        )
        SELECT 1 FROM nodes
        WHERE n->>'Node Type' = 'Aggregate'
          AND n->>'Strategy' = 'Hashed'
          AND COALESCE((n->>'Actual Rows')::numeric, 0) > 500
    ) INTO v_bad;

    IF v_bad THEN
        RAISE EXCEPTION 'broad UNION HashAggregate executed for 20k narrow outer';
    END IF;

    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE format(
        'SELECT count(*) FROM ((%s) EXCEPT ALL (%s)) d',
        v_sql, v_sql
    ) INTO v_diff;
    PERFORM set_config('sift.enable_agg', 'on', true);

    IF v_diff <> 0 THEN
        RAISE EXCEPTION 'parity mismatch: % rows differ', v_diff;
    END IF;
END;
$$;

DROP INDEX facts_scope_b, facts_scope_a, facts_col, mem2_j, mem1_j2, mem1_j1;
DROP TABLE facts, mem2, mem1;
