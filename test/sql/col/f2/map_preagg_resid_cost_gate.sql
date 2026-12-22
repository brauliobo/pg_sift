-- Post-lookup residual filters (x->resid) cannot prune map preagg keys before
-- decoding stored cells. Low-compression daily map preaggs whose summary I/O +
-- full-key decode exceeds raw sift_col must be cost-vetoed, while genuinely
-- cheaper high-compression monthly map preaggs must still win.

\set ON_ERROR_STOP on
SET client_min_messages = warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname = 'pg_sift') AS install_sift \gset
\if :install_sift
CREATE EXTENSION pg_sift;
\endif
LOAD 'pg_sift';
SET sift.async_maintenance = off;
SET sift.progress_notices = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

DROP SCHEMA IF EXISTS map_preagg_resid_cost_gate CASCADE;
CREATE SCHEMA map_preagg_resid_cost_gate;
SET search_path = map_preagg_resid_cost_gate, public;

CREATE TABLE maps (
    src_id int NOT NULL,
    k      text NOT NULL,
    c1     text
) WITH (autovacuum_enabled = false);

INSERT INTO maps VALUES
    (1, 'k0', 'c0'), (1, 'k1', 'c1'), (1, 'k2', 'c2'),
    (2, 'k0', 'c0'), (2, 'k1', 'c1');

CREATE TABLE scope_a (
    ent_id int NOT NULL,
    set_id int NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO scope_a (ent_id, set_id)
SELECT g, 1 FROM generate_series(1, 50) AS g
UNION ALL
SELECT g, 2 FROM generate_series(51, 100) AS g;
CREATE INDEX scope_a_idx ON scope_a (set_id, ent_id);

-- Case 1: Low-compression daily map preagg with post-lookup x->resid -> raw sift_col wins
CREATE TABLE facts_day (
    id         bigint PRIMARY KEY,
    ent_id     int NOT NULL,
    src_id     int NOT NULL,
    dt         date NOT NULL,
    deleted_at timestamptz,
    doc        jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts_day (id, ent_id, src_id, dt, deleted_at, doc)
SELECT g,
       1 + ((g - 1) % 100),
       1 + ((g - 1) % 2),
       DATE '2025-01-01' + ((((g - 1) / 100) % 180)::int),
       NULL,
       jsonb_build_object(
           'k0', round((5.0 + (g % 6))::numeric, 1),
           'k1', round((4.0 + (g % 7))::numeric, 1),
           'k2', round((3.0 + (g % 8))::numeric, 1),
           'k3', round((6.0 + (g % 5))::numeric, 1),
           'k4', round((2.0 + (g % 9))::numeric, 1),
           'k5', round((4.5 + (g % 5))::numeric, 1),
           'k6', round((5.5 + (g % 4))::numeric, 1),
           'k7', round((3.5 + (g % 6))::numeric, 1)
       )
FROM generate_series(1, 64000) AS g; -- 64,000 rows across 180 days so daily map preagg has low compression vs raw sift_col

VACUUM (FREEZE, ANALYZE) maps, scope_a, facts_day;

CREATE INDEX col_day_idx ON facts_day USING sift_col (id, ent_id, src_id, dt, deleted_at, doc)
WITH (key_order = 'ent_id, dt', paths = 'doc.* float8', preagg = basic);

CREATE INDEX preagg_day ON facts_day USING sift_preagg (ent_id, dt, src_id)
WITH (
    base = col_day_idx,
    unnest = 'doc.*',
    measures = 'avg(value), count(distinct id), count(distinct ent_id), buckets(value, 6.0, 8.0), per_fact',
    granularity = granule
)
WHERE deleted_at IS NULL;

ANALYZE facts_day;

-- Case 2: High-compression monthly map preagg with post-lookup x->resid -> preagg_month wins
CREATE TABLE scope_m (
    ent_id int NOT NULL,
    set_id int NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO scope_m (ent_id, set_id)
SELECT g, 1 FROM generate_series(1, 12) AS g
UNION ALL
SELECT g, 2 FROM generate_series(13, 20) AS g;
CREATE INDEX scope_m_idx ON scope_m (set_id, ent_id);

CREATE TABLE facts_month (
    id         bigint PRIMARY KEY,
    ent_id     int NOT NULL,
    src_id     int NOT NULL,
    dt         date NOT NULL,
    deleted_at timestamptz,
    payload    text NOT NULL,
    doc        jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts_month (id, ent_id, src_id, dt, deleted_at, payload, doc)
SELECT g,
       1 + (g % 20),
       1 + (g % 2),
       DATE '2025-01-01' + ((g % 365)::int),
       NULL,
       md5(g::text) || '-' || md5((g * 17)::text),
       jsonb_build_object(
           'k0', round((5.0 + (g % 6))::numeric, 1),
           'k1', round((4.0 + (g % 7))::numeric, 1),
           'k2', round((3.0 + (g % 8))::numeric, 1),
           'k3', round((6.0 + (g % 5))::numeric, 1)
       )
FROM generate_series(1, 24000) AS g;

VACUUM (FREEZE, ANALYZE) scope_m, facts_month;

CREATE INDEX col_month_idx ON facts_month USING sift_col (id, ent_id, src_id, dt, deleted_at, payload, doc)
WITH (key_order = 'ent_id, dt', paths = 'doc.* float8', preagg = basic);

CREATE INDEX preagg_month ON facts_month USING sift_preagg (
    ent_id,
    date_trunc('month'::text, dt::timestamp without time zone),
    src_id
)
WITH (
    base = col_month_idx,
    unnest = 'doc.*',
    measures = 'avg(value), count(distinct id), count(distinct ent_id), buckets(value, 6.0, 8.0), per_fact',
    granularity = granule
)
WHERE deleted_at IS NULL;

ANALYZE facts_month;

CREATE TEMP TABLE res_sift (period text, k1 text, avg_v numeric, cnt_id bigint, cnt_ent bigint, hi_cnt bigint);
CREATE TEMP TABLE res_pg   (period text, k1 text, avg_v numeric, cnt_id bigint, cnt_ent bigint, hi_cnt bigint);

CREATE FUNCTION check_resid_cost(label text, q text, want_preagg text) RETURNS text
LANGUAGE plpgsql AS $$
DECLARE
    line text;
    plan_txt text := '';
    diff_cnt bigint;
    row_cnt bigint;
    actual_src text;
    direct_grans int;
    scanned_grans int;
BEGIN
    TRUNCATE res_sift, res_pg;

    EXECUTE 'INSERT INTO res_sift ' || q;
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE 'INSERT INTO res_pg ' || q;
    PERFORM set_config('sift.enable_agg', 'on', true);

    SELECT count(*) INTO row_cnt FROM res_pg;
    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM res_sift EXCEPT ALL SELECT * FROM res_pg)
        UNION ALL
        (SELECT * FROM res_pg EXCEPT ALL SELECT * FROM res_sift)
    ) d;
    IF diff_cnt <> 0 OR row_cnt < 1 THEN
        RAISE EXCEPTION '%: parity fail (rows=%, diff=%)', label, row_cnt, diff_cnt;
    END IF;

    IF current_setting('server_version_num')::int >= 180000 THEN
        PERFORM set_config('sift.explain_refusals', 'on', true);
        FOR line IN EXECUTE 'EXPLAIN (SIFT, ANALYZE, COSTS OFF) ' || q LOOP
            plan_txt := plan_txt || line || E'\n';
        END LOOP;
        PERFORM set_config('sift.explain_refusals', 'off', true);

        actual_src := (regexp_match(plan_txt, 'actual source: ([a-zA-Z0-9_]+)'))[1];
        direct_grans := COALESCE((regexp_match(plan_txt, '([0-9]+) direct granules'))[1]::int, 0);
        scanned_grans := COALESCE((regexp_match(plan_txt, 'Granules: [0-9]+ considered, ([0-9]+) scanned'))[1]::int, -1);

        IF want_preagg IS NOT NULL THEN
            IF actual_src IS DISTINCT FROM want_preagg OR direct_grans < 1 OR scanned_grans <> 0 THEN
                RAISE EXCEPTION '%: expected % direct preagg, got actual=%, direct=%, scanned=%\n%',
                    label, want_preagg, COALESCE(actual_src, '<none>'), direct_grans, scanned_grans, plan_txt;
            END IF;
        ELSE
            IF actual_src IS NOT NULL AND actual_src <> 'col_day_idx' THEN
                RAISE EXCEPTION '%: expected raw col_day_idx, got actual=%, direct=%\n%',
                    label, actual_src, direct_grans, plan_txt;
            END IF;
            IF direct_grans <> 0 OR scanned_grans < 1 THEN
                RAISE EXCEPTION '%: expected raw scan (direct=0, scanned>=1), got direct=%, scanned=%\n%',
                    label, direct_grans, scanned_grans, plan_txt;
            END IF;
        END IF;
    END IF;

    RETURN format('%s: ok (rows=%s, diff=%s, preagg=%s)', label, row_cnt, diff_cnt, COALESCE(want_preagg, 'raw'));
END $$;

SELECT check_resid_cost('low_compression_day_vetoed', $q$
    WITH base_rows AS NOT MATERIALIZED (
        SELECT f.id, f.ent_id, f.src_id, f.doc, 'p1'::text AS period
        FROM facts_day f
        WHERE f.deleted_at IS NULL
          AND f.dt >= DATE '2025-02-15' AND f.dt <= DATE '2025-03-15'
          AND f.ent_id IN (SELECT ent_id FROM scope_a WHERE set_id = 1)
        UNION ALL
        SELECT f.id, f.ent_id, f.src_id, f.doc, 'p2'::text AS period
        FROM facts_day f
        WHERE f.deleted_at IS NULL
          AND f.dt >= DATE '2025-05-15' AND f.dt <= DATE '2025-06-15'
          AND f.ent_id IN (SELECT ent_id FROM scope_a WHERE set_id = 1)
    )
    SELECT period,
           COALESCE(m.c1, split_part(r.k, '_', 1)) AS k1,
           round(avg((r.v #>> '{}')::float8)::numeric, 6) AS avg_v,
           count(DISTINCT f.id) AS cnt_id,
           count(DISTINCT f.ent_id) AS cnt_ent,
           count(DISTINCT f.id) FILTER (WHERE (r.v #>> '{}')::float8 >= 8.0) AS hi_cnt
    FROM base_rows f
    CROSS JOIN LATERAL jsonb_each(f.doc) AS r(k, v)
    LEFT JOIN maps m ON m.src_id = f.src_id AND m.k = r.k
    WHERE COALESCE(m.c1, split_part(r.k, '_', 1)) = 'c0'
    GROUP BY 1, 2
    ORDER BY 1, 2
$q$, NULL);

SELECT check_resid_cost('high_compression_month_wins', $q$
    SELECT 'all'::text AS period,
           COALESCE(m.c1, split_part(r.k, '_', 1)) AS k1,
           round(avg((r.v #>> '{}')::float8)::numeric, 6) AS avg_v,
           count(DISTINCT f.id) AS cnt_id,
           count(DISTINCT f.ent_id) AS cnt_ent,
           count(DISTINCT f.id) FILTER (WHERE (r.v #>> '{}')::float8 >= 8.0) AS hi_cnt
    FROM facts_month f
    CROSS JOIN LATERAL jsonb_each(f.doc) AS r(k, v)
    LEFT JOIN maps m ON m.src_id = f.src_id AND m.k = r.k
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-02-01' AND f.dt < DATE '2025-11-01'
      AND f.ent_id IN (SELECT ent_id FROM scope_m WHERE set_id = 1)
      AND COALESCE(m.c1, split_part(r.k, '_', 1)) = 'c0'
    GROUP BY 1, 2
$q$, 'preagg_month');

DROP SCHEMA map_preagg_resid_cost_gate CASCADE;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET jit;
RESET sift.progress_notices;
RESET sift.async_maintenance;
\if :install_sift
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
