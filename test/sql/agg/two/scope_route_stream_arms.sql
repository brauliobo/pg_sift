-- Multi-arm two-level unnest rollups with materialized dimension CTEs and
-- star-bound scope routing must keep 3-arm streaming (single raw granule pass)
-- for single-key, two-key, and 62-day window dimension views, with exact parity
-- against stock PostgreSQL.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '64MB';
SET jit = off;
SET timezone = 'UTC';
SET sift.async_maintenance = off;

CREATE SCHEMA two_scope_route_stream_arms;
SET search_path = two_scope_route_stream_arms, public;

CREATE TABLE dim_entity (
    id int PRIMARY KEY,
    kind text NOT NULL,
    region text NOT NULL
);
INSERT INTO dim_entity
SELECT i, 'k' || (i % 4), 'reg_' || (i % 6)
FROM generate_series(1, 252) i;
CREATE INDEX dim_entity_col ON dim_entity USING sift_col (id, kind, region);

CREATE TABLE dim_group_members (
    entity_id int NOT NULL,
    gid int NOT NULL,
    PRIMARY KEY (entity_id, gid)
);
INSERT INTO dim_group_members
SELECT i, 1 + ((i - 1) / 63)
FROM generate_series(1, 252) i;

CREATE TABLE dim_rules (
    id int PRIMARY KEY,
    flags int[],
    kind text NOT NULL,
    tag text NOT NULL,
    code text NOT NULL,
    label text,
    band text
);
INSERT INTO dim_rules
SELECT i, NULL::int[], 'k' || (i % 4), 't' || ((i / 4) % 16), 'c' || ((i / 64) % 32),
       'lbl' || ((i / 4) % 4), 'bnd' || ((i / 64) % 8)
FROM generate_series(1, 2048) i;
CREATE UNIQUE INDEX dim_rules_expr_uniq
    ON dim_rules (COALESCE(flags, '{}'::int[]), kind, tag, code);
CREATE INDEX dim_rules_journal
    ON dim_rules USING sift_col (id) WITH (track_changes = id);

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    event_date date NOT NULL,
    inactive timestamp,
    segment text NOT NULL,
    doc jsonb NOT NULL
);
INSERT INTO facts
SELECT i,
       1 + (((i - 1) / 4096) % 4) * 63 + (i % 63),
       (date '2025-05-01' + ((i * 5) % 150))::date,
       NULL,
       'seg_' || (i % 5),
       jsonb_build_object(
           'items',
           jsonb_build_array(
               jsonb_build_object('tag', 't' || (i % 8), 'code', 'c' || (i % 16),
                                  'flag', CASE WHEN i % 3 = 0 THEN 'x' ELSE 'y' END, 'val', (i % 10)::float8),
               jsonb_build_object('tag', 't' || ((i + 1) % 8), 'code', 'c' || ((i + 2) % 16),
                                  'flag', 'x', 'val', ((i + 3) % 10)::float8)
           )
       ) || CASE WHEN i % 4096 = 0 THEN '{"fixed":true}' ELSE '{}' END::jsonb
FROM generate_series(1, 32768) i;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, inactive, segment, doc)
    WITH (key_order = 'id', preagg = 'off',
          paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}');

CREATE INDEX dim_group_members_log ON dim_group_members
    USING sift_col (entity_id, gid) WITH (track_changes = 'ctid');

CREATE INDEX facts_scope ON facts USING sift_scope (entity_id, event_date)
    WITH (base = 'facts_col', pairs = 'dim_group_members(entity_id, gid) using dim_group_members_pkey')
    WHERE inactive IS NULL;

CREATE INDEX facts_lbl_preagg ON facts
    USING sift_preagg (entity_id, date_trunc('month'::text, event_date::timestamp))
    WITH (base = facts_col, unnest = 'doc.items', dims = label,
          measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
          element_enum = flag,
          list_lookup = 'entity_id -> dim_entity(id, kind) | dim_rules(kind, tag=tag, code=code) -> (label, band) where COALESCE(flags, ''{}''::int[]) = ''{}''::int[] AND label IS NOT NULL bypass doc.fixed')
    WHERE inactive IS NULL;

CREATE INDEX facts_pair_preagg ON facts
    USING sift_preagg (entity_id, date_trunc('month'::text, event_date::timestamp))
    WITH (base = facts_col, unnest = 'doc.items', dims = 'label, band',
          measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
          element_enum = flag,
          list_lookup = 'entity_id -> dim_entity(id, kind) | dim_rules(kind, tag=tag, code=code) -> (label, band) where COALESCE(flags, ''{}''::int[]) = ''{}''::int[] AND label IS NOT NULL bypass doc.fixed')
    WHERE inactive IS NULL;

VACUUM (FREEZE, ANALYZE) dim_entity, dim_group_members, dim_rules, facts;

CREATE FUNCTION pg_temp.check_case(
    stage text, dim_expr text, d1_lo date, d1_hi date, d2_lo date, d2_hi date
) RETURNS TABLE(
    stage_out text,
    non_empty boolean,
    parity_ok boolean,
    streamed_ok boolean,
    granules_ok boolean,
    scope_ok boolean
) LANGUAGE plpgsql AS $$
DECLARE
    expl_opts text := CASE WHEN current_setting('server_version_num')::int >= 180000
        THEN 'ANALYZE, TIMING OFF, SIFT, FORMAT JSON'
        ELSE 'ANALYZE, TIMING OFF, FORMAT JSON' END;
    q text := format($q$
        WITH chosen AS MATERIALIZED (
            SELECT dim_entity.*, jsonb_build_object('id', dim_entity.id) AS extra, 'base' AS grp
            FROM dim_entity
            WHERE dim_entity.id IN (SELECT entity_id FROM dim_group_members WHERE gid = 1)
        ),
        periods AS (
            SELECT * FROM (VALUES ('p', daterange(%2$L::date, %3$L::date, '[]')),
                                  ('q', daterange(%4$L::date, %5$L::date, '[]'))) AS p(period, rng)
        ),
        all_dates AS (
            SELECT period, CAST(NULL AS date) AS bdate, CAST(NULL AS jsonb) AS btag FROM periods
        ),
        active AS NOT MATERIALIZED (
            SELECT f.id, f.entity_id, f.doc, CAST('p' AS text) AS bucket_period, e.kind,
                   CAST(NULL AS date) AS bucket_date, CAST(NULL AS jsonb) AS bucket_tag,
                   %1$s AS dim_key
            FROM facts f INNER JOIN chosen e ON e.id = f.entity_id
            WHERE f.inactive IS NULL AND f.event_date >= %2$L::date AND f.event_date <= %3$L::date
            UNION ALL
            SELECT f.id, f.entity_id, f.doc, CAST('q' AS text) AS bucket_period, e.kind,
                   CAST(NULL AS date) AS bucket_date, CAST(NULL AS jsonb) AS bucket_tag,
                   %1$s AS dim_key
            FROM facts f INNER JOIN chosen e ON e.id = f.entity_id
            WHERE f.inactive IS NULL AND f.event_date >= %4$L::date AND f.event_date <= %5$L::date
        ),
        expanded AS NOT MATERIALIZED (
            SELECT f.id, f.entity_id, f.bucket_date, f.bucket_period, f.bucket_tag, f.dim_key,
                   mi.label, mi.band, mi.flag, mi.val
            FROM active f
            INNER JOIN LATERAL (
                SELECT CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.tag ELSE r.label END AS label,
                       CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.code ELSE r.band END AS band,
                       i.flag, i.val
                FROM LATERAL (
                    SELECT tag, code, flag, val
                    FROM jsonb_to_recordset(f.doc['items']) AS i(tag text, code text, flag text, val float8)
                    WHERE i.val IS NOT NULL
                ) AS i
                LEFT JOIN LATERAL (
                    SELECT m.label, m.band FROM dim_rules m
                    WHERE COALESCE(m.flags, '{}'::int[]) = '{}'::int[]
                      AND m.label IS NOT NULL AND m.kind = f.kind AND m.tag = i.tag AND m.code = i.code
                      AND NOT jsonb_exists(f.doc, 'fixed')
                    LIMIT 1
                ) AS r ON true
            ) AS mi ON true
        ),
        cells AS (
            SELECT * FROM (
                SELECT * FROM (
                    SELECT id, entity_id, bucket_date, bucket_period, bucket_tag, dim_key, label, band, avg(val) AS v,
                           count(id) FILTER (WHERE flag = 'x') AS x, count(id) FILTER (WHERE flag = 'y') AS y, count(id) AS n
                    FROM expanded WHERE label IS NOT NULL GROUP BY 1, 2, 3, 4, 5, 6, 7, 8
                    UNION ALL
                    SELECT id, entity_id, bucket_date, bucket_period, bucket_tag, dim_key, label, NULL::text, avg(val),
                           count(id) FILTER (WHERE flag = 'x'), count(id) FILTER (WHERE flag = 'y'), count(id)
                    FROM expanded WHERE label IS NOT NULL GROUP BY 1, 2, 3, 4, 5, 6, 7
                ) t1
                UNION ALL
                SELECT id, entity_id, bucket_date, bucket_period, bucket_tag, dim_key, NULL::text, NULL::text, avg(val),
                       count(id) FILTER (WHERE flag = 'x'), count(id) FILTER (WHERE flag = 'y'), count(id)
                FROM expanded GROUP BY 1, 2, 3, 4, 5, 6
            ) t1
        )
        SELECT coalesce(label, 'all') AS label, band, bdate, period, btag, dim_key,
               round(avg(v)::numeric, 6) AS avg_v, sum(x) AS sx, sum(y) AS sy, sum(n) AS sn,
               count(DISTINCT id) AS nf, count(DISTINCT entity_id) AS ne
        FROM (
            SELECT c.*, a.bdate, a.period, a.btag
            FROM all_dates a LEFT JOIN cells c ON a.period = c.bucket_period
        ) r
        GROUP BY label, band, bdate, period, btag, dim_key
    $q$, dim_expr, d1_lo, d1_hi, d2_lo, d2_hi);
    plan jsonb;
    n_rows int;
    n_diff int;
    v_streamed int;
    v_stored int;
    v_considered int;
    v_scanned int;
    v_kept int;
    v_total int;
    v_route text;
BEGIN
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'CREATE TEMP TABLE pg_temp.want AS ' || q;

    SET LOCAL sift.enable_agg = on;
    EXECUTE 'EXPLAIN (' || expl_opts || ') ' || q INTO plan;
    EXECUTE 'CREATE TEMP TABLE pg_temp.got AS ' || q;

    SELECT count(*) INTO n_rows FROM pg_temp.got;
    SELECT count(*) INTO n_diff FROM (
        (TABLE pg_temp.want EXCEPT ALL TABLE pg_temp.got)
        UNION ALL
        (TABLE pg_temp.got EXCEPT ALL TABLE pg_temp.want)
    ) d;
    DROP TABLE pg_temp.want, pg_temp.got;

    WITH RECURSIVE walk(node) AS (
        SELECT plan->0->'Plan'
        UNION ALL
        SELECT ch FROM walk, jsonb_array_elements(COALESCE(node->'Plans', '[]'::jsonb)) ch
    )
    -- Considered is a SIFT-option field (PG18+); its terms are printed on every version
    SELECT COALESCE(sum((node->>'Streamed Arms')::int), 0)::int,
           COALESCE(sum((node->>'Stored Preaggregate Arms')::int), 0)::int,
           COALESCE(sum((SELECT sum(g.value::int) FROM jsonb_each_text(node->'Sift'->'Granules') g
                         WHERE g.key IN ('Scanned', 'Answered From Stored Aggregates') OR g.key LIKE 'Pruned By %')), 0)::int,
           COALESCE(sum((node->'Sift'->'Granules'->>'Scanned')::int), 0)::int,
           COALESCE(max((node->>'Scope Granules Kept')::int), 0)::int,
           COALESCE(max((node->>'Scope Granules Total')::int), 0)::int,
           max(node->>'Scope Route')
    INTO v_streamed, v_stored, v_considered, v_scanned, v_kept, v_total, v_route
    FROM walk;

    RETURN QUERY SELECT
        stage,
        n_rows > 0,
        n_diff = 0,
        v_streamed = 3 AND v_stored = 0,
        v_considered = v_total AND v_scanned = v_kept AND v_scanned < v_total,
        v_route = 'facts_scope (_scope)' AND v_kept > 0 AND v_kept < v_total;
END;
$$;

SELECT * FROM pg_temp.check_case('dim_entity_31d', $e$jsonb_build_object('region', e.region)$e$, '2025-08-15', '2025-09-14', '2025-07-15', '2025-08-14')
UNION ALL
SELECT * FROM pg_temp.check_case('dim_fact_62d', $e$jsonb_build_object('segment', f.segment)$e$, '2025-07-15', '2025-09-14', '2025-05-14', '2025-07-14')
UNION ALL
SELECT * FROM pg_temp.check_case('dim_two_keys_31d', $e$jsonb_build_object('region', e.region, 'segment', f.segment)$e$, '2025-08-15', '2025-09-14', '2025-07-15', '2025-08-14');

DROP SCHEMA two_scope_route_stream_arms CASCADE;
