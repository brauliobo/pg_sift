-- Test: direct SAGG_J_SEMI_EQUI scope probe runs even when the fact table has
-- unmerged column deltas, as long as the pair checkpoint and pair journals are
-- clean (nchanged == 0). Neutral names only.

SET sift.enable_agg = on;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE d_mem1 (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    s_id bigint NOT NULL,
    ent_id bigint,
    g_id bigint,
    deleted_at timestamp
);
CREATE TABLE d_mem2 (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    g_id bigint NOT NULL,
    ent_id bigint NOT NULL,
    deleted_at timestamp
);
CREATE TABLE d_facts (
    id bigint PRIMARY KEY,
    ent_id bigint NOT NULL,
    ts date NOT NULL,
    deleted_at timestamp,
    m jsonb NOT NULL
);

INSERT INTO d_facts
SELECT i, ((i - 1) % 2000) + 1, date '2026-08-01' + ((i % 30)::int), NULL,
       jsonb_build_object('a', 5.0 + (i % 5), 'b', 7.0 + (i % 3))
FROM generate_series(1, 2000) i;

INSERT INTO d_mem1(s_id, g_id) SELECT 100, g FROM generate_series(1, 10) g;
INSERT INTO d_mem2(g_id, ent_id)
SELECT g, ((g - 1) * 200) + m
FROM generate_series(1, 10) g, generate_series(1, 200) m;

CREATE INDEX d_mem1_s_ent ON d_mem1(s_id, ent_id) WHERE deleted_at IS NULL AND ent_id IS NOT NULL;
CREATE INDEX d_mem1_s_g   ON d_mem1(s_id, g_id)   WHERE deleted_at IS NULL AND g_id IS NOT NULL;
CREATE INDEX d_mem2_g_ent ON d_mem2(g_id, ent_id) WHERE deleted_at IS NULL;

CREATE INDEX d_mem1_j1 ON d_mem1 USING sift_col (ent_id, s_id) WITH (track_changes = ctid) WHERE deleted_at IS NULL;
CREATE INDEX d_mem1_j2 ON d_mem1 USING sift_col (g_id, s_id)   WITH (track_changes = ctid) WHERE deleted_at IS NULL;
CREATE INDEX d_mem2_j  ON d_mem2 USING sift_col (ent_id, g_id) WITH (track_changes = ctid) WHERE deleted_at IS NULL;

CREATE INDEX d_facts_col ON d_facts USING sift_col (ent_id, ts, id, deleted_at, m) WITH (track_changes = id);
CREATE INDEX d_facts_scope_a ON d_facts USING sift_scope (ent_id, ts)
    WITH (base = d_facts_col, pairs = 'd_mem2(ent_id, g_id) using d_mem2_g_ent')
    WHERE deleted_at IS NULL;
CREATE INDEX d_facts_scope_b ON d_facts USING sift_scope (ent_id, ts)
    WITH (base = d_facts_col, pairs = 'd_mem1(ent_id, s_id) using d_mem1_s_ent | d_mem1(g_id, s_id) using d_mem1_s_g via d_mem2(g_id, ent_id) using d_mem2_g_ent')
    WHERE deleted_at IS NULL;

VACUUM ANALYZE d_facts, d_mem1, d_mem2;
SELECT (sift.maintain('d_facts_col'::regclass)).status AS st_col;
SELECT (sift.maintain('d_facts_scope_a'::regclass)).status AS st_a;
SELECT (sift.maintain('d_facts_scope_b'::regclass)).status AS st_b;

-- Insert a new fact row so d_facts has an unmerged column delta while pair
-- tables and pair journals remain unchanged.
INSERT INTO d_facts VALUES (2001, 1, date '2026-08-15', NULL, '{"a": 9.0, "b": 4.0}'::jsonb);

DO $$
DECLARE
    v_diff bigint;
    v_sql  text := $q$
        SELECT kv.key, count(*)::bigint AS cnt
        FROM d_facts
        JOIN LATERAL jsonb_each(d_facts.m) kv ON true
        WHERE d_facts.deleted_at IS NULL
          AND d_facts.ts >= date '2026-08-01'
          AND d_facts.ts <  date '2026-08-31'
          AND d_facts.ent_id IN (
              SELECT m2.ent_id FROM d_mem2 m2
              WHERE m2.g_id BETWEEN 1 AND 10 AND m2.deleted_at IS NULL
          )
          AND d_facts.ent_id IN (
              SELECT m1.ent_id FROM d_mem1 m1
              WHERE m1.s_id = 100 AND m1.deleted_at IS NULL AND m1.ent_id IS NOT NULL
              UNION
              SELECT m2.ent_id FROM d_mem1 m1
              JOIN d_mem2 m2 ON m2.g_id = m1.g_id
              WHERE m1.s_id = 100 AND m1.deleted_at IS NULL AND m1.g_id IS NOT NULL
                AND m2.deleted_at IS NULL
          )
        GROUP BY kv.key
    $q$;
BEGIN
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

DROP INDEX d_facts_scope_b, d_facts_scope_a, d_facts_col, d_mem2_j, d_mem1_j2, d_mem1_j1;
DROP TABLE d_facts, d_mem2, d_mem1;
