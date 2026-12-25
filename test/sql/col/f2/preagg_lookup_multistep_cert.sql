\set ECHO none
-- Multi-step derived_refresh (SIFT_MSTEP_MORE) on a list_lookup sift_preagg must
-- preserve the prior ledger's lookup_certified baseline across checkpoints so
-- continuation steps retain O(1) SEC_LOOKUP_ROUTE pruning on clean segments,
-- while still catching intervening lookup updates between checkpoints.
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;

CREATE SCHEMA preagg_lkp_mstep;
SET search_path = preagg_lkp_mstep, public;

CREATE FUNCTION pg_temp.step(regclass, int, int, OUT more bool, OUT bytes bigint, OUT wal bigint, OUT busy bool)
    LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step';

CREATE UNLOGGED TABLE ents (
    id   int PRIMARY KEY,
    kind text NOT NULL
);
INSERT INTO ents SELECT i, 'k' || (1 + (i % 2)) FROM generate_series(1, 50) i;
INSERT INTO ents VALUES (51, 'k1');
CREATE INDEX ents_col ON ents USING sift_col (id, kind) WITH (track_changes = 'id');

CREATE UNLOGGED TABLE maps (
    id        int PRIMARY KEY,
    scope_ids int[],
    kind      text NOT NULL,
    k1        text NOT NULL,
    k2        text NOT NULL,
    out_k1    text NOT NULL,
    out_k2    text NOT NULL
);
INSERT INTO maps
SELECT row_number() OVER (), NULL, k, 'a' || c, 'b' || s, k || '_A' || c, k || '_B' || s
FROM unnest(ARRAY['k1', 'k2']) k,
     generate_series(1, 8) c,
     generate_series(1, 4) s;
CREATE UNIQUE INDEX maps_key ON maps (coalesce(scope_ids, '{}'::int[]), kind, k1, k2);
CREATE INDEX maps_col ON maps USING sift_col (id) WITH (track_changes = 'id');

CREATE UNLOGGED TABLE facts (
    id         bigint PRIMARY KEY,
    entity_id  int NOT NULL,
    ts         date NOT NULL,
    deleted_at timestamptz,
    pad        text,
    doc        jsonb NOT NULL
);

-- Months 1..3: ~1.5 MB each; the ONLY months containing entity_id = 51.
INSERT INTO facts
SELECT (m - 1) * 8192 + i,
       CASE WHEN i % 256 = 1 THEN 51 ELSE 1 + (i % 50) END,
       (date '2010-01-01' + ((m - 1) || ' months')::interval)::date,
       NULL,
       md5(i::text || ':' || m::text) || md5((i * 13)::text) || md5((i * 31)::text) || md5((i * 97)::text),
       jsonb_build_object('items', jsonb_build_array(
           jsonb_build_object('k1', 'a' || (1 + (i % 8)), 'k2', 'b' || (1 + (i % 4)), 'tag', 'p', 'val', 6.0 + (i % 4))
       ))
FROM generate_series(1, 3) m,
     generate_series(1, 8192) i;

-- Months 4..63 (60 clean months): NO entity_id = 51 rows.
INSERT INTO facts
SELECT 100000 + (m - 1) * 128 + i,
       1 + (i % 50),
       (date '2010-01-01' + ((m - 1) || ' months')::interval)::date,
       NULL,
       NULL,
       jsonb_build_object('items', jsonb_build_array(
           jsonb_build_object('k1', 'a' || (1 + (i % 8)), 'k2', 'b' || (1 + (i % 4)), 'tag', 'p', 'val', 6.0 + (i % 4))
       ))
FROM generate_series(4, 63) m,
     generate_series(1, 128) i;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, deleted_at, pad, doc)
    WITH (key_order = 'entity_id, ts',
          time_slice = '1 month',
          paths = 'doc.fixed astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
          preagg = 'off');

CREATE INDEX preagg_a ON facts USING sift_preagg (entity_id, date_trunc('month', ts::timestamp))
    WITH (base = facts_col, unnest = 'doc.items', dims = 'out_k1, out_k2', element_enum = tag,
          measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
          list_lookup = 'entity_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(scope_ids, ''{}''::int[]) = ''{}''::int[] AND out_k1 IS NOT NULL bypass doc.fixed',
          granularity = granule)
    WHERE deleted_at IS NULL;

ANALYZE ents;
ANALYZE maps;
ANALYZE facts;

SELECT sift.maintain('preagg_a') IS NOT NULL AS primed;

CREATE FUNCTION pg_temp.check_parity() RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
    diff_cnt bigint;
    chk_bad  bigint;
BEGIN
    SELECT count(*) INTO chk_bad FROM sift.check('preagg_a', true);
    IF chk_bad <> 0 THEN
        RAISE EXCEPTION 'sift.check found % errors', chk_bad;
    END IF;

    DROP TABLE IF EXISTS pg_temp.idx_res, pg_temp.heap_res;
    CREATE TEMP TABLE idx_res AS
    SELECT CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k1 ELSE r.out_k1 END AS a,
           CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k2 ELSE r.out_k2 END AS b,
           count(*) AS n
    FROM facts f JOIN ents e ON e.id = f.entity_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS x(k1 text, k2 text, tag text, val float8)
    LEFT JOIN LATERAL (
        SELECT m.out_k1, m.out_k2 FROM maps m
        WHERE coalesce(m.scope_ids,'{}'::int[]) = '{}'::int[] AND m.out_k1 IS NOT NULL
          AND m.kind = e.kind AND m.k1 = x.k1 AND m.k2 = x.k2 AND NOT jsonb_exists(f.doc,'fixed')
        LIMIT 1
    ) r ON true
    WHERE f.deleted_at IS NULL AND x.val >= 6.0
    GROUP BY 1, 2;

    SET LOCAL sift.enable_agg = off;
    CREATE TEMP TABLE heap_res AS
    SELECT CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k1 ELSE r.out_k1 END AS a,
           CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k2 ELSE r.out_k2 END AS b,
           count(*) AS n
    FROM facts f JOIN ents e ON e.id = f.entity_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS x(k1 text, k2 text, tag text, val float8)
    LEFT JOIN LATERAL (
        SELECT m.out_k1, m.out_k2 FROM maps m
        WHERE coalesce(m.scope_ids,'{}'::int[]) = '{}'::int[] AND m.out_k1 IS NOT NULL
          AND m.kind = e.kind AND m.k1 = x.k1 AND m.k2 = x.k2 AND NOT jsonb_exists(f.doc,'fixed')
        LIMIT 1
    ) r ON true
    WHERE f.deleted_at IS NULL AND x.val >= 6.0
    GROUP BY 1, 2;
    RESET sift.enable_agg;

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM idx_res EXCEPT ALL SELECT * FROM heap_res)
        UNION ALL
        (SELECT * FROM heap_res EXCEPT ALL SELECT * FROM idx_res)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'parity mismatch: % rows', diff_cnt;
    END IF;
    RETURN true;
END $$;

-- Case 1: Multi-step refresh with SIFT_MSTEP_MORE preserves lookup_certified and O(1)
-- route pruning across the 60 clean months on continuation steps.
UPDATE ents SET kind = 'k2' WHERE id = 51;
VACUUM ents;
SET sift.vacuum_rewrite_limit = '1MB';

DO $$
DECLARE
    st      record;
    steps   int := 0;
    s_evals bigint;
    s_deps  bigint;
BEGIN
    SELECT * INTO st FROM pg_temp.step('preagg_a'::regclass, 10, 0);
    IF NOT st.more THEN
        RAISE EXCEPTION 'expected first step to checkpoint with more=true';
    END IF;
    steps := 1;

    -- Mid-checkpoint parity must hold before continuation steps run.
    IF NOT pg_temp.check_parity() THEN
        RAISE EXCEPTION 'mid-checkpoint parity failed';
    END IF;

    -- Reset lookup plan stats before continuation steps; 60 clean months must be pruned in O(1).
    PERFORM sift._test_f2_lookup_plan_stats(true);
    WHILE st.more AND steps < 10 LOOP
        SELECT * INTO st FROM pg_temp.step('preagg_a'::regclass, 10, 0);
        steps := steps + 1;
    END LOOP;
    IF st.more THEN
        RAISE EXCEPTION 'refresh did not complete within 10 steps';
    END IF;

    SELECT rdep_payload_evals, deps_sec_validations
      INTO s_evals, s_deps
      FROM sift._test_f2_lookup_plan_stats(false);
    IF s_evals > 12 OR s_deps > 12 THEN
        RAISE EXCEPTION 'continuation step lost O(1) route pruning: rdep_payload_evals=% deps_sec_validations=%',
            s_evals, s_deps;
    END IF;
END $$;
SELECT 'case1_parity', pg_temp.check_parity();

-- Case 2: Intervening lookup UPDATEs (both entity and mapping, affecting already-visited
-- and unvisited months) between Step 1 and Step 2 must converge to exact 0-diff parity.
UPDATE ents SET kind = 'k1' WHERE id = 51;
VACUUM ents;

DO $$
DECLARE
    st    record;
    steps int := 1;
BEGIN
    SELECT * INTO st FROM pg_temp.step('preagg_a'::regclass, 10, 0);
    IF NOT st.more THEN
        RAISE EXCEPTION 'case2 expected first step to checkpoint with more=true';
    END IF;
END $$;

-- Intervening lookup edits between step 1 and step 2:
-- 1) flip entity 51 back to k2 (touches already-visited Month 1)
-- 2) flip entity 1 to k1 (touches both visited and unvisited months)
-- 3) remap (k2, a1, b1) -> k2_A1_v2 (mapping table update)
UPDATE ents SET kind = 'k2' WHERE id = 51;
UPDATE ents SET kind = 'k1' WHERE id = 1;
UPDATE maps SET out_k1 = 'k2_A1_v2' WHERE kind = 'k2' AND k1 = 'a1' AND k2 = 'b1';
VACUUM ents;
VACUUM maps;

-- Mid-checkpoint parity with intervening edits must still hold.
SELECT 'case2_mid_parity', pg_temp.check_parity();

-- Complete remaining steps.
DO $$
DECLARE
    st    record;
    steps int := 0;
BEGIN
    LOOP
        SELECT * INTO st FROM pg_temp.step('preagg_a'::regclass, 10, 0);
        steps := steps + 1;
        EXIT WHEN NOT st.more OR steps >= 100;
    END LOOP;
    IF st.more THEN
        RAISE EXCEPTION 'case2 refresh did not complete within 100 steps';
    END IF;
END $$;
SELECT 'case2_final_parity', pg_temp.check_parity();

RESET sift.vacuum_rewrite_limit;
DROP SCHEMA preagg_lkp_mstep CASCADE;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
