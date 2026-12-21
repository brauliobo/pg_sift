-- Equivalence regression test for Consolidation 01:
-- Star lazy lookup index selection, shared EState cache, cell decoding,
-- and point/range B-tree probing (probed LATERAL LIMIT 1 + unprobed DISTINCT ON).
-- Abstract names only; runs in < 3 s and verifies Sift Aggregate plan + exact parity vs sift off.

\set ON_ERROR_STOP on
\timing off

CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TABLE facts (
    id      bigint NOT NULL,
    k_int   integer NOT NULL,
    k_txt   text NOT NULL,
    bucket  integer NOT NULL,
    val     integer NOT NULL
);

CREATE TABLE lkp (
    id       bigserial PRIMARY KEY,
    tenant   integer NOT NULL,
    k_int    integer NOT NULL,
    k_txt    text NOT NULL,
    ord_col  integer NOT NULL,
    active   boolean NOT NULL,
    pay_i    integer,
    pay_t    text,
    pay_f    double precision
);

-- Populate lkp with enough rows (>= 1000 tuples / >= 16 pages) to activate lazy probing.
INSERT INTO lkp (tenant, k_int, k_txt, ord_col, active, pay_i, pay_t, pay_f)
SELECT
    1 + (g % 2),
    (g / 2) % 4000,
    'k_' || ((g / 2) % 4000)::text,
    (g % 7) * 10 + (g % 3),
    (g % 11) <> 0,
    CASE WHEN g % 13 = 0 THEN NULL ELSE (g * 17) % 1000 END,
    CASE WHEN g % 17 = 0 THEN NULL ELSE 'p_' || ((g % 29))::text || '_' || repeat('x', 40) END,
    CASE WHEN g % 19 = 0 THEN NULL ELSE ((g % 100)::double precision) / 4.0 END
FROM generate_series(1, 16000) AS g;

-- Const-prefix + key + tiebreak B-tree (tests const-prefix match, tiebreak order, range batching).
CREATE INDEX lkp_tenant_kint_ord_idx ON lkp (tenant, k_int, ord_col DESC) WHERE active;
-- Text-key B-tree without tiebreak column (tests sort fallback / slot_better tiebreak).
CREATE INDEX lkp_ktxt_idx ON lkp (k_txt);

-- Larger fact table with selective bucket filter so Sift Aggregate wins over Hash Right Join
-- while keeping filtered fact rows small relative to lkp so lazy probing triggers.
INSERT INTO facts (id, k_int, k_txt, bucket, val)
SELECT
    g,
    (g * 3) % 4200,  -- includes misses (4000..4199) and dense gaps (<= 32) for range probing
    'k_' || ((g * 3) % 4200)::text,
    g % 20,
    (g % 19) + 1
FROM generate_series(1, 6000) AS g;

CREATE INDEX facts_col_idx ON facts USING sift_col (id, k_int, k_txt, bucket, val);

VACUUM ANALYZE lkp;
VACUUM ANALYZE facts;

DO $$
DECLARE
    q_name   text;
    q_sql    text;
    plan_txt text;
    plan_ln  text;
    n_diff   bigint;
    q_list   text[][] := ARRAY[
        -- 1. Probed LATERAL LIMIT 1 with const-prefix + tiebreak order + range batching + mixed payload types
        ARRAY['probed_lateral_tiebreak', $Q$
            SELECT f.bucket, l.pay_t, count(*) AS cnt, sum(f.val) AS s_val,
                   sum(l.pay_i) AS s_pi, round(coalesce(sum(l.pay_f), 0)::numeric, 4) AS s_pf
            FROM facts f
            LEFT JOIN LATERAL (
                SELECT pay_i, pay_t, pay_f
                FROM lkp
                WHERE tenant = 1 AND active AND k_int = f.k_int
                ORDER BY ord_col DESC, id DESC
                LIMIT 1
            ) l ON true
            WHERE f.bucket IN (0, 1)
            GROUP BY f.bucket, l.pay_t
            ORDER BY 1 NULLS LAST, 2 NULLS LAST
        $Q$],
        -- 2. Probed LATERAL LIMIT 1 on text key where tiebreak is not in index (exercises slot_better)
        ARRAY['probed_lateral_text_tiebreak', $Q$
            SELECT f.bucket, l.pay_i, count(*) AS cnt, sum(f.val) AS s_val
            FROM facts f
            LEFT JOIN LATERAL (
                SELECT pay_i, pay_t
                FROM lkp
                WHERE k_txt = f.k_txt AND active
                ORDER BY ord_col DESC, id ASC
                LIMIT 1
            ) l ON true
            WHERE f.bucket = 2
            GROUP BY f.bucket, l.pay_i
            ORDER BY 1 NULLS LAST, 2 NULLS LAST
        $Q$],
        -- 3. Unprobed DISTINCT ON lookup (exercises init_unprobed_lazy + index fallback + nulls/misses)
        ARRAY['unprobed_distinct_on', $Q$
            SELECT f.bucket, d.pay_t, count(*) AS cnt, sum(d.pay_i) AS s_pi
            FROM facts f
            LEFT JOIN (
                SELECT DISTINCT ON (k_int) k_int, pay_i, pay_t
                FROM lkp
                WHERE tenant = 1 AND active
                ORDER BY k_int, ord_col DESC, id DESC
            ) d ON d.k_int = f.k_int
            WHERE f.bucket = 0
            GROUP BY f.bucket, d.pay_t
            ORDER BY 1 NULLS LAST, 2 NULLS LAST
        $Q$],
        -- 4. Multi-arm UNION ALL sharing one EState LazyShared cache with overlapping/disjoint payloads
        --    (exercises sift_star_lazy_shared_bind, shared_lookup pay_valid refetch, shared_store)
        ARRAY['shared_cache_union_arms', $Q$
            SELECT u.arm, u.bucket, u.k_out, count(*) AS cnt, sum(u.v_out) AS s_out
            FROM (
                SELECT 1 AS arm, f.bucket, coalesce(l.pay_t, 'none') AS k_out,
                       f.val + coalesce(l.pay_i, 0) AS v_out
                FROM facts f
                LEFT JOIN LATERAL (
                    SELECT pay_i, pay_t
                    FROM lkp
                    WHERE tenant = 1 AND active AND k_int = f.k_int
                    ORDER BY ord_col DESC
                    LIMIT 1
                ) l ON true
                WHERE f.bucket IN (0, 1)
                UNION ALL
                SELECT 2 AS arm, f.bucket, coalesce(l.pay_t, 'none') AS k_out,
                       f.val + coalesce(l.pay_f::integer, 0) AS v_out
                FROM facts f
                LEFT JOIN LATERAL (
                    SELECT pay_t, pay_f
                    FROM lkp
                    WHERE tenant = 1 AND active AND k_int = f.k_int
                    ORDER BY ord_col DESC
                    LIMIT 1
                ) l ON true
                WHERE f.bucket IN (1, 2)
            ) u
            GROUP BY u.arm, u.bucket, u.k_out
            ORDER BY 1, 2, 3
        $Q$]
    ];
    i int;
BEGIN
    CREATE TEMP TABLE _ref (r text) ON COMMIT DROP;
    CREATE TEMP TABLE _sft (r text) ON COMMIT DROP;

    FOR i IN 1 .. array_length(q_list, 1) LOOP
        q_name := q_list[i][1];
        q_sql  := q_list[i][2];

        TRUNCATE _ref, _sft;

        EXECUTE 'SET LOCAL sift.enable_agg = off';
        EXECUTE 'SET LOCAL sift.enable_scan = off';
        EXECUTE 'SET LOCAL sift.enable_col_scan = off';
        EXECUTE 'INSERT INTO _ref SELECT to_jsonb(t)::text FROM (' || q_sql || ') t';

        EXECUTE 'SET LOCAL sift.enable_agg = on';
        EXECUTE 'SET LOCAL sift.enable_scan = on';
        EXECUTE 'SET LOCAL sift.enable_col_scan = on';
        EXECUTE 'SET LOCAL enable_hashjoin = off';
        EXECUTE 'SET LOCAL enable_mergejoin = off';
        EXECUTE 'SET LOCAL enable_nestloop = off';

        plan_txt := '';
        FOR plan_ln IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q_sql LOOP
            plan_txt := plan_txt || plan_ln || E'\n';
        END LOOP;
        IF plan_txt !~ 'Custom Scan \(Sift ' THEN
            RAISE EXCEPTION '[01-star-lazy-lookup-unification:%] expected Sift custom scan in plan:%', q_name, E'\n' || plan_txt;
        END IF;

        EXECUTE 'INSERT INTO _sft SELECT to_jsonb(t)::text FROM (' || q_sql || ') t';
        EXECUTE 'RESET enable_hashjoin';
        EXECUTE 'RESET enable_mergejoin';
        EXECUTE 'RESET enable_nestloop';

        SELECT count(*) INTO n_diff FROM (
            (SELECT r FROM _ref EXCEPT ALL SELECT r FROM _sft)
            UNION ALL
            (SELECT r FROM _sft EXCEPT ALL SELECT r FROM _ref)
        ) d;

        IF n_diff <> 0 THEN
            RAISE EXCEPTION '[01-star-lazy-lookup-unification:%] PARITY MISMATCH (% differing rows)', q_name, n_diff;
        END IF;

        RAISE NOTICE '[01-star-lazy-lookup-unification:%] PASS (% rows)', q_name, (SELECT count(*) FROM _sft);
    END LOOP;
END $$;

DROP TABLE facts;
DROP TABLE lkp;
DROP EXTENSION pg_sift;
