-- Column batch encoding/resize, preagg option parsing, superunit summary / cube sampling,
-- and row construction under mixed types (int, float8, numeric, text, NULLs, jsonb).

\timing off

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.test_create_format1 = on;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE facts (
    id      integer NOT NULL,
    bucket  integer,
    k_str   text COLLATE "C",
    k_long  text COLLATE "C",
    m_i     bigint,
    m_f     double precision,
    m_num   numeric(12, 2),
    doc     jsonb
);

INSERT INTO facts (id, bucket, k_str, k_long, m_i, m_f, m_num, doc)
SELECT
    g,
    CASE WHEN g % 19 = 0 THEN NULL ELSE g % 8 END,
    CASE WHEN g % 23 = 0 THEN NULL ELSE 's_' || (g % 15)::text END,
    CASE WHEN g % 13 = 0 THEN NULL ELSE 'u_' || g::text || '_' || repeat('z', 24) END,
    CASE WHEN g % 17 = 0 THEN NULL ELSE (g * 7)::bigint END,
    CASE WHEN g % 29 = 0 THEN NULL ELSE ((g % 100)::double precision) / 8.0 END,
    CASE WHEN g % 31 = 0 THEN NULL ELSE ((g % 500)::numeric) / 4.0 END,
    jsonb_build_object('a', g % 11, 'b', 'v_' || (g % 7)::text)
FROM generate_series(1, 3000) AS g;

VACUUM (FREEZE, ANALYZE) facts;

CREATE INDEX facts_col_idx ON facts USING sift_col (id, bucket, k_str, k_long, m_i, m_f, m_num, doc)
    WITH (key_order = 'id');

-- Churn + maintain + verify
INSERT INTO facts (id, bucket, k_str, k_long, m_i, m_f, m_num, doc)
SELECT
    3000 + g,
    g % 8,
    's_' || (g % 15)::text,
    'u2_' || g::text || '_' || repeat('y', 24),
    (g * 3)::bigint,
    ((g % 64)::double precision) / 4.0,
    ((g % 250)::numeric) / 2.0,
    jsonb_build_object('a', g % 11, 'b', 'v_' || (g % 7)::text)
FROM generate_series(1, 1000) AS g;

DELETE FROM facts WHERE id % 10 = 0;
UPDATE facts SET m_i = coalesce(m_i, 0) + 10, k_str = 's_upd' WHERE id % 14 = 0;
VACUUM (ANALYZE) facts;
SELECT sift.maintain('facts_col_idx');
SELECT sift.col_verify('facts_col_idx', true);

DO $$
DECLARE
    q_name   text;
    q_sql    text;
    plan_txt text;
    plan_ln  text;
    n_diff   bigint;
    q_list   text[][] := ARRAY[
        ARRAY['mixed_nulls_and_measures', $Q$
            SELECT bucket, k_str, count(*) AS cnt, count(m_i) AS nn_i,
                   sum(m_i) AS s_i, round(coalesce(sum(m_f), 0)::numeric, 4) AS s_f,
                   sum(m_num) AS s_num
            FROM facts
            GROUP BY bucket, k_str
            ORDER BY 1 NULLS LAST, 2 NULLS LAST
        $Q$],
        ARRAY['high_card_inline_str_filter', $Q$
            SELECT bucket, count(*) AS cnt, min(k_long) AS mn_s, max(k_long) AS mx_s
            FROM facts
            WHERE k_long IS NOT NULL AND id BETWEEN 500 AND 3500
            GROUP BY bucket
            ORDER BY 1 NULLS LAST
        $Q$],
        ARRAY['jsonb_leaf_agg', $Q$
            SELECT (doc->>'b') AS b_val, count(*) AS cnt, sum((doc->>'a')::int) AS s_a
            FROM facts
            WHERE bucket IS NOT NULL
            GROUP BY (doc->>'b')
            ORDER BY 1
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

        plan_txt := '';
        FOR plan_ln IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q_sql LOOP
            plan_txt := plan_txt || plan_ln || E'\n';
        END LOOP;
        IF plan_txt !~ 'Custom Scan \(Sift ' THEN
            RAISE EXCEPTION '[enc_batch_summary_opt_parity:%] expected Sift custom scan in plan:%', q_name, E'\n' || plan_txt;
        END IF;

        EXECUTE 'INSERT INTO _sft SELECT to_jsonb(t)::text FROM (' || q_sql || ') t';

        SELECT count(*) INTO n_diff FROM (
            (SELECT r FROM _ref EXCEPT ALL SELECT r FROM _sft)
            UNION ALL
            (SELECT r FROM _sft EXCEPT ALL SELECT r FROM _ref)
        ) d;

        IF n_diff <> 0 THEN
            RAISE EXCEPTION '[enc_batch_summary_opt_parity:%] PARITY MISMATCH (% differing rows)', q_name, n_diff;
        END IF;

        RAISE NOTICE '[enc_batch_summary_opt_parity:%] PASS (% rows)', q_name, (SELECT count(*) FROM _sft);
    END LOOP;
END $$;

DROP TABLE facts;
DROP EXTENSION pg_sift;
