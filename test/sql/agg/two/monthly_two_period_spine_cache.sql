-- Monthly two-period Sift Two-Level Aggregate with MATERIALIZED entity CTE,
-- Scope Route (Once per matching key and member), by_month + by_day preaggs,
-- and an all_dates (period, month) LEFT JOIN spine:
--   1. two_preagg_ctx_init() must initialize ctx->range_dim (and month_leaf /
--      cal_*) before two_preagg_spine_init() reads u->pipe->dim[ctx->range_dim]
--      for STWO_KEY_RDIM_PAY spine cache types (avoiding NULL deref when dim[0]
--      is dead_left_dim or wrong-dim pcls when range_dim != 0).
--   2. STWO_KEY_MONTH spine keys must use sift_agg_vec_type_of(typid) so both
--      date (SVEC_I32) and timestamp (SVEC_I64) month spines match exactly.
--   3. two_preagg_shared_dim_get() must key dim_cache entries on ssel so arms
--      with different cell selection masks never alias partial dim vectors.

DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';

CREATE SCHEMA two_monthly_spine_cache;
SET search_path = two_monthly_spine_cache, public;

CREATE TABLE dim_entity (
    id int PRIMARY KEY,
    flag int NOT NULL,
    kind text NOT NULL
);
INSERT INTO dim_entity SELECT i, i % 2, 'k' || (i % 3) FROM generate_series(1, 64) i;

CREATE TABLE dim_group_members (
    gid int NOT NULL,
    entity_id int NOT NULL,
    PRIMARY KEY (gid, entity_id)
);
INSERT INTO dim_group_members SELECT 1, i FROM generate_series(1, 40) i;

CREATE TABLE dim_rules (
    id int PRIMARY KEY,
    kind text NOT NULL,
    tag text NOT NULL,
    code text NOT NULL,
    label text,
    band text
);
INSERT INTO dim_rules
SELECT row_number() OVER (), k, t, c, 'L_' || t, 'B_' || c
FROM unnest(ARRAY['k0', 'k1', 'k2']) k
CROSS JOIN unnest(ARRAY['t1', 't2', 't3', 't4']) t
CROSS JOIN unnest(ARRAY['c1', 'c2']) c;
CREATE UNIQUE INDEX dim_rules_key ON dim_rules (kind, tag, code);

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    event_date date NOT NULL,
    inactive timestamp,
    doc jsonb NOT NULL
);

CREATE INDEX entity_log ON dim_entity USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX rules_log ON dim_rules USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, inactive, doc)
    WITH (key_order = 'entity_id, event_date', time_slice = '1 year', preagg = 'off',
          paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}');
CREATE INDEX facts_scope ON facts USING sift_scope (entity_id, event_date)
    WITH (base = 'facts_col', pairs = 'dim_group_members(entity_id, gid) using dim_group_members_pkey')
    WHERE inactive IS NULL;
CREATE INDEX facts_month_pair ON facts USING sift_preagg (entity_id, date_trunc('month', event_date::timestamp))
    WITH (base = 'facts_col', unnest = 'doc.items', dims = 'label, band', granularity = granule, element_enum = flag,
          measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
          list_lookup = 'entity_id -> dim_entity(id, kind) | dim_rules(kind, tag=tag, code=code) -> (label, band) where label IS NOT NULL bypass doc.fixed')
    WHERE inactive IS NULL;
CREATE INDEX facts_day_pair ON facts USING sift_preagg (entity_id, event_date)
    WITH (base = 'facts_col', unnest = 'doc.items', dims = 'label, band', granularity = granule, element_enum = flag,
          measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
          list_lookup = 'entity_id -> dim_entity(id, kind) | dim_rules(kind, tag=tag, code=code) -> (label, band) where label IS NOT NULL bypass doc.fixed')
    WHERE inactive IS NULL;

INSERT INTO facts
SELECT i::bigint,
       1 + (i % 40),
       DATE '2024-01-01' + ((i * 17) % 720),
       NULL,
       jsonb_build_object('items', jsonb_build_array(
           jsonb_build_object('tag', 't' || (1 + (i % 4)), 'code', 'c' || (1 + (i % 2)), 'flag', 'x', 'val', (4 + (i % 6))::float8),
           jsonb_build_object('tag', 't' || (1 + ((i + 1) % 4)), 'code', 'c' || (1 + ((i + 1) % 2)), 'flag', 'y', 'val', (5 + (i % 5))::float8)
       )) || CASE WHEN i % 500 = 0 THEN '{"fixed":true, "items":[{"tag":"t1", "flag":"x", "val":7.0}]}'::jsonb ELSE '{}'::jsonb END
FROM generate_series(1, 4000) i;

SELECT sift.maintain('facts_col') IS NOT NULL AS m_col;
SELECT sift.maintain('facts_scope') IS NOT NULL AS m_scope;
SELECT sift.maintain('facts_month_pair') IS NOT NULL AS m_month;
SELECT sift.maintain('facts_day_pair') IS NOT NULL AS m_day;
VACUUM (FREEZE, ANALYZE) dim_entity, dim_group_members, dim_rules, facts;

CREATE FUNCTION pg_temp.check_monthly(
    label text,
    mo_expr text,
    spine_expr text,
    par_scan text,
    OUT case_name text,
    OUT two_level_ok bool,
    OUT scope_route_ok bool,
    OUT stored_ok bool,
    OUT rows_ok bool,
    OUT parity_ok bool
) LANGUAGE plpgsql AS $$
DECLARE
    q text := format($q$
        WITH chosen AS MATERIALIZED (
            SELECT e.id, e.flag, e.kind FROM dim_entity e
            WHERE e.id IN (SELECT entity_id FROM dim_group_members WHERE gid = 1)
        ),
        periods(period, lo, hi) AS (
            VALUES ('p1', DATE '2025-03-15', DATE '2025-06-10'),
                   ('p2', DATE '2024-03-15', DATE '2024-06-10')
        ),
        all_dates AS (
            SELECT p.period, %s AS mo
            FROM periods p
            CROSS JOIN LATERAL generate_series(date_trunc('month', p.lo::timestamp), date_trunc('month', p.hi::timestamp), interval '1 month') g
        ),
        active AS NOT MATERIALIZED (
            SELECT f.id, f.entity_id, e.flag, e.kind, f.doc, p.period AS slot, %s AS mo
            FROM facts f
            JOIN chosen e ON e.id = f.entity_id
            JOIN periods p ON f.event_date >= p.lo AND f.event_date <= p.hi
            WHERE f.inactive IS NULL
        ),
        expanded AS NOT MATERIALIZED (
            SELECT a.id, a.entity_id, a.flag, a.slot, a.mo,
                   CASE WHEN jsonb_exists(a.doc, 'fixed') THEN it.tag ELSE r.label END AS label,
                   CASE WHEN jsonb_exists(a.doc, 'fixed') THEN it.code ELSE r.band END AS band,
                   it.flag AS eflag, it.val
            FROM active a
            CROSS JOIN LATERAL jsonb_to_recordset(a.doc['items']) AS it(tag text, code text, flag text, val float8)
            LEFT JOIN LATERAL (
                SELECT m.label, m.band FROM dim_rules m
                WHERE m.label IS NOT NULL AND m.kind = a.kind AND m.tag = it.tag AND m.code = it.code
                  AND NOT jsonb_exists(a.doc, 'fixed')
                LIMIT 1
            ) r ON true
            WHERE it.val IS NOT NULL
        ),
        cells AS (
            SELECT id, entity_id, flag, slot, mo, label, band, avg(val) AS v,
                   count(id) FILTER (WHERE eflag = 'x') AS x, count(id) AS n
            FROM expanded WHERE label IS NOT NULL AND band IS NOT NULL GROUP BY 1, 2, 3, 4, 5, 6, 7
            UNION ALL
            SELECT id, entity_id, flag, slot, mo, label, NULL::text AS band, avg(val) AS v,
                   count(id) FILTER (WHERE eflag = 'x') AS x, count(id) AS n
            FROM expanded WHERE label IS NOT NULL GROUP BY 1, 2, 3, 4, 5, 6
            UNION ALL
            SELECT id, entity_id, flag, slot, mo, NULL::text AS label, NULL::text AS band, avg(val) AS v,
                   count(id) FILTER (WHERE eflag = 'x') AS x, count(id) AS n
            FROM expanded GROUP BY 1, 2, 3, 4, 5
        )
        SELECT a.period, a.mo, c.flag, coalesce(c.label, 'all') AS label, c.band,
               round(avg(c.v)::numeric, 6) AS avg_v, sum(c.x) AS sx, sum(c.n) AS sn,
               count(DISTINCT c.id) AS nf, count(DISTINCT c.entity_id) AS ne,
               count(DISTINCT c.id) FILTER (WHERE c.v >= 8.0) AS hi,
               count(DISTINCT c.id) FILTER (WHERE c.v < 6.0) AS lo
        FROM all_dates a
        LEFT JOIN cells c ON c.slot = a.period AND c.mo = a.mo
        GROUP BY 1, 2, 3, c.label, c.band
        ORDER BY 1, 2, 3, 4, 5 NULLS LAST
    $q$, spine_expr, mo_expr);
    p1 jsonb;
    p2 jsonb;
    sn jsonb;
    nrows int;
    diffs bigint;
BEGIN
    case_name := label;
    PERFORM set_config('sift.parallel_scan', par_scan, true);
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO p1;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO p2;
    sn := jsonb_path_query_first(p2, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")');
    two_level_ok := sn IS NOT NULL;
    scope_route_ok := coalesce(sn->>'Scope Row Matching', '') = 'Once per matching key and member';
    stored_ok := coalesce((sn->>'Stored Preaggregate Arms')::int, 0) >= 2;

    EXECUTE 'CREATE TEMP TABLE _sift_m ON COMMIT DROP AS SELECT to_jsonb(_q) AS j FROM (' || q || ') _q';
    SELECT count(*) INTO nrows FROM _sift_m WHERE j IS NOT NULL;
    rows_ok := nrows > 0;

    SET LOCAL sift.enable_agg = off;
    EXECUTE 'CREATE TEMP TABLE _pg_m ON COMMIT DROP AS SELECT to_jsonb(_q) AS j FROM (' || q || ') _q';
    RESET sift.enable_agg;

    SELECT count(*) INTO diffs FROM (
        (TABLE _sift_m EXCEPT ALL TABLE _pg_m)
        UNION ALL
        (TABLE _pg_m EXCEPT ALL TABLE _sift_m)
    ) d;
    parity_ok := (diffs = 0);
    DROP TABLE _sift_m, _pg_m;
END $$;

SELECT * FROM pg_temp.check_monthly('date_month_par_on', 'date_trunc(''month'', f.event_date)::date', 'g::date', 'on');
SELECT * FROM pg_temp.check_monthly('date_month_par_off', 'date_trunc(''month'', f.event_date)::date', 'g::date', 'off');
SELECT * FROM pg_temp.check_monthly('ts_month_par_on', 'date_trunc(''month'', f.event_date::timestamp)', 'g::timestamp', 'on');

RESET search_path;
DROP SCHEMA two_monthly_spine_cache CASCADE;
