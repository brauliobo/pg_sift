-- Coexisting by_month and by_day granule-level map preaggs on a time-ordered
-- sift_col index must:
--   1. Never double-count interior Z_ALL granules (o->rows_pass == true) when
--      combining or dispatching rolling multi-month windows.
--   2. Prefer by_month on interior Z_ALL granules instead of pinning by_day
--      across the entire scan.

\set ON_ERROR_STOP on
SET client_min_messages = warning;
SET sift.progress_notices = off;

DROP SCHEMA IF EXISTS map_preagg_month_day_interior CASCADE;
CREATE SCHEMA map_preagg_month_day_interior;
SET search_path = map_preagg_month_day_interior, public;

CREATE TABLE facts (
    id bigint NOT NULL,
    ent_id int NOT NULL,
    dt date NOT NULL,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT
    g,
    1 + (g % 50),
    DATE '2025-01-01' + ((g - 1) / 300),
    jsonb_build_object(
        'm', jsonb_build_object(
            'k1', ((g % 10) + 1),
            'k2', (((g + 3) % 10) + 1),
            'k3', (((g + 7) % 10) + 1),
            'k4', (((g + 11) % 10) + 1)
        )
    )
FROM generate_series(1, 30000) g;

VACUUM (FREEZE, ANALYZE) facts;

CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, dt, doc)
    WITH (key_order = 'dt, ent_id', preagg = 'off', paths = 'doc.m.* float8');

CREATE INDEX by_month ON facts USING sift_preagg (ent_id, date_trunc('month', dt::timestamp))
    WITH (base = col_idx, unnest = 'doc.m.*', granularity = 'granule',
          refresh = 'manual', measures = 'avg(value), count(value)');

CREATE INDEX by_day ON facts USING sift_preagg (ent_id, dt)
    WITH (base = col_idx, unnest = 'doc.m.*', granularity = 'granule',
          refresh = 'manual', measures = 'avg(value), count(value)');

-- Case 1: Rolling windows where interior full-month granules have rows_pass = true.
DO $$
DECLARE
    c record;
    sift_cnt bigint;
    pg_cnt bigint;
    p jsonb;
    sift_node jsonb;
    act_src text;
    direct_g int;
    resid_g int;
BEGIN
    FOR c IN SELECT * FROM (VALUES
        ('one_boundary', DATE '2025-01-15', DATE '2025-04-01'),
        ('two_boundaries', DATE '2025-01-15', DATE '2025-04-05')
    ) AS v(tag, d_lo, d_hi) LOOP
        EXECUTE format($q$
            SELECT count(e.value::float8)
            FROM facts CROSS JOIN LATERAL jsonb_each_text(doc->'m') e
            WHERE dt >= %L::date AND dt < %L::date AND e.key = 'k1'
        $q$, c.d_lo, c.d_hi) INTO sift_cnt;

        PERFORM set_config('sift.enable_agg', 'off', true);
        PERFORM set_config('sift.enable_scan', 'off', true);
        EXECUTE format($q$
            SELECT count(e.value::float8)
            FROM facts CROSS JOIN LATERAL jsonb_each_text(doc->'m') e
            WHERE dt >= %L::date AND dt < %L::date AND e.key = 'k1'
        $q$, c.d_lo, c.d_hi) INTO pg_cnt;
        PERFORM set_config('sift.enable_agg', 'on', true);
        PERFORM set_config('sift.enable_scan', 'on', true);

        IF sift_cnt <> pg_cnt THEN
            RAISE EXCEPTION 'case % rows_pass parity fail: sift=% pg=%', c.tag, sift_cnt, pg_cnt;
        END IF;

        IF current_setting('server_version_num')::int >= 180000 THEN
            EXECUTE format($q$
                EXPLAIN (ANALYZE, BUFFERS, SIFT, FORMAT JSON)
                SELECT count(e.value::float8)
                FROM facts CROSS JOIN LATERAL jsonb_each_text(doc->'m') e
                WHERE dt >= %L::date AND dt < %L::date AND e.key = 'k1'
            $q$, c.d_lo, c.d_hi) INTO p;
            sift_node := jsonb_path_query_first(p, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
            act_src := COALESCE(sift_node #>> '{Sift,Derived Coverage,Actual Source}', 'none');
            direct_g := COALESCE((sift_node #>> '{Sift,Derived Coverage,Direct Granules}')::int, 0);
            resid_g := COALESCE((sift_node #>> '{Sift,Derived Coverage,Residual Granules}')::int, 0);
            IF direct_g < 10 OR resid_g <> 0 THEN
                RAISE EXCEPTION 'case % expected all granules answered directly: act=% direct=% resid=%',
                    c.tag, act_src, direct_g, resid_g;
            END IF;
            IF c.tag = 'one_boundary' AND act_src <> 'by_month' THEN
                RAISE EXCEPTION 'case % dropped interior granules to % instead of by_month',
                    c.tag, act_src;
            END IF;
        END IF;
    END LOOP;
END $$;

-- Case 2: Rolling window with non-Z_ALL entity filter (ent_id <= 49) prefers by_month
-- on interior Z_ALL granules and matches PG heap exactly.
DO $$
DECLARE
    q text := $q$
        SELECT e.key,
               count(e.value::float8) AS cnt,
               round(avg(e.value::float8)::numeric, 6) AS avg_v
        FROM facts CROSS JOIN LATERAL jsonb_each_text(doc->'m') e
        WHERE dt >= DATE '2025-01-15' AND dt < DATE '2025-04-01'
          AND ent_id <= 49
        GROUP BY e.key
        ORDER BY e.key
    $q$;
    diffs bigint;
    p_both jsonb;
    n_both jsonb;
    both_src text;
    direct_g int;
    resid_g int;
BEGIN
    EXECUTE 'CREATE TEMP TABLE r_sift ON COMMIT DROP AS ' || q;
    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    EXECUTE 'CREATE TEMP TABLE r_pg ON COMMIT DROP AS ' || q;
    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);

    SELECT count(*) INTO diffs FROM (
        (TABLE r_sift EXCEPT ALL TABLE r_pg)
        UNION ALL
        (TABLE r_pg EXCEPT ALL TABLE r_sift)
    ) d;
    IF diffs <> 0 THEN
        RAISE EXCEPTION 'case 2 parity fail: % differing rows', diffs;
    END IF;

    IF current_setting('server_version_num')::int >= 180000 THEN
        EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, SIFT, FORMAT JSON) ' || q INTO p_both;
        n_both := p_both->0->'Plan';
        both_src := COALESCE(n_both #>> '{Sift,Derived Coverage,Actual Source}', 'none');
        direct_g := COALESCE((n_both #>> '{Sift,Derived Coverage,Direct Granules}')::int, 0);
        resid_g := COALESCE((n_both #>> '{Sift,Derived Coverage,Residual Granules}')::int, 0);

        IF both_src <> 'by_month' THEN
            RAISE EXCEPTION 'case 2 dropped interior granules to % (direct=% resid=%)',
                both_src, direct_g, resid_g;
        END IF;
        IF direct_g < 10 OR resid_g <> 0 THEN
            RAISE EXCEPTION 'case 2 expected direct coverage without raw fallback (direct=% resid=%)',
                direct_g, resid_g;
        END IF;
    END IF;
END $$;

SELECT 'ok' AS month_day_interior_check;

RESET search_path;
DROP SCHEMA map_preagg_month_day_interior CASCADE;
RESET sift.progress_notices;
RESET client_min_messages;
