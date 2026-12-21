-- Range-join day-grain preagg distinctness check must be exact and independent
-- of the granule date span [z->min, z->max]. A granule with one historical row
-- (> 4096 days old) must still be answered from the day preagg for:
--   1. Disjoint multi-day periods.
--   2. Adjacent non-overlapping periods with identical period keys.
--   3. Single-day periods (disjoint accepted, overlapping duplicate refused).
-- Overlapping periods where distinctness fails must still be refused.

SET sift.test_create_format1 = off;
LOAD 'pg_sift';
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET enable_nestloop = off;
SET enable_indexscan = off;
SET enable_bitmapscan = off;

CREATE TEMP TABLE ents (id int PRIMARY KEY, kind text NOT NULL);
INSERT INTO ents SELECT g, 't0' FROM generate_series(1, 20) g;
CREATE INDEX ents_col ON ents USING sift_col (id, kind) WITH (track_changes = id);

CREATE TEMP TABLE maps (
    id int PRIMARY KEY,
    kind text NOT NULL,
    k1 text NOT NULL,
    k2 text NOT NULL,
    out_k1 text,
    out_k2 text,
    scopes int[]
);
INSERT INTO maps VALUES (1, 't0', 'raw_c1', 'raw_s1', 'cat1', 'sub1', '{}'::int[]);
CREATE INDEX maps_col ON maps USING sift_col (id) WITH (track_changes = id);

CREATE TEMP TABLE facts (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz,
    doc jsonb NOT NULL
);

-- 12,000 modern rows across 20 entities plus one historical row (2010-01-01)
-- on entity_id = 1 so granule 0 spans > 4096 days (2010-01-01..2026-06-24).
INSERT INTO facts (id, entity_id, ts, deleted_at, doc)
SELECT
    g,
    ((g - 1) % 20) + 1,
    date '2025-01-01' + ((g * 7) % 540),
    NULL,
    jsonb_build_object(
        'm', jsonb_build_object('a', ((g % 10) + 1)::float8),
        'items', jsonb_build_array(
            jsonb_build_object('k1', 'raw_c1', 'k2', 'raw_s1', 'tag', 'p', 'val', ((g % 10) + 1)::float8)
        )
    )
FROM generate_series(1, 12000) g;

INSERT INTO facts (id, entity_id, ts, deleted_at, doc)
VALUES (90001, 1, date '2010-01-01', NULL,
        '{"m":{"a":5.0},"items":[{"k1":"raw_c1","k2":"raw_s1","tag":"p","val":5.0}]}'::jsonb);

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, deleted_at, doc)
WITH (
    key_order = 'entity_id, ts',
    paths = 'doc.mapped astext, doc.m.* float8, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
    preagg = 'off'
);

CREATE INDEX preagg_day ON facts USING sift_preagg (entity_id, ts)
WITH (
    base = facts_col, unnest = 'doc.items', dims = 'out_k1, out_k2',
    measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
    element_enum = tag,
    list_lookup = 'entity_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(scopes, ''{}''::integer[]) = ''{}''::integer[] AND out_k1 IS NOT NULL bypass doc.mapped',
    granularity = granule
) WHERE deleted_at IS NULL;

ANALYZE ents, maps, facts;

CREATE FUNCTION pg_temp.check_case(
    case_name text,
    p1_name text, p1_lo date, p1_hi date,
    p2_name text, p2_lo date, p2_hi date,
    expect_preagg boolean
) RETURNS text
LANGUAGE plpgsql AS $$
DECLARE
    q text;
    pj jsonb;
    plan_node jsonb;
    stored_arms int;
    preagg_grans bigint;
    interm_groups bigint;
    total_grans bigint;
    diff_cnt int;
    has_sift_explain boolean := current_setting('server_version_num')::int >= 180000;
BEGIN
    q := format($q$
        WITH ents_sel AS MATERIALIZED (
            SELECT id, kind FROM ents WHERE id <= 20
        ),
        periods(period, rng) AS (
            VALUES (%L, daterange(%L::date, %L::date, '[]')),
                   (%L, daterange(%L::date, %L::date, '[]'))
        ),
        base AS (
            SELECT f.id, f.entity_id, f.doc, e.kind, %L::text AS period
            FROM facts f JOIN ents_sel e ON e.id = f.entity_id
            WHERE f.deleted_at IS NULL AND f.ts >= %L::date AND f.ts <= %L::date
            UNION ALL
            SELECT f.id, f.entity_id, f.doc, e.kind, %L::text AS period
            FROM facts f JOIN ents_sel e ON e.id = f.entity_id
            WHERE f.deleted_at IS NULL AND f.ts >= %L::date AND f.ts <= %L::date
        ),
        mapped AS (
            SELECT b.id, b.entity_id, b.period,
                   CASE WHEN jsonb_exists(b.doc, 'mapped') THEN it.k1 ELSE m.out_k1 END AS out_k1,
                   CASE WHEN jsonb_exists(b.doc, 'mapped') THEN it.k2 ELSE m.out_k2 END AS out_k2,
                   it.tag, it.val
            FROM base b
            CROSS JOIN LATERAL (
                SELECT k1, k2, tag, val
                FROM jsonb_to_recordset(b.doc -> 'items') AS it(k1 text, k2 text, tag text, val float8)
                WHERE val IS NOT NULL
            ) it
            LEFT JOIN LATERAL (
                SELECT out_k1, out_k2 FROM maps m
                WHERE COALESCE(m.scopes, '{}'::int[]) = '{}'::int[]
                  AND m.out_k1 IS NOT NULL
                  AND m.kind = b.kind AND m.k1 = it.k1 AND m.k2 = it.k2
                  AND NOT jsonb_exists(b.doc, 'mapped')
                LIMIT 1
            ) m ON true
        ),
        arms AS (
            SELECT id, entity_id, period, out_k1, out_k2, avg(val) AS val,
                   count(id) FILTER (WHERE tag = 'p') AS p_cnt, count(id) AS cnt
            FROM mapped WHERE out_k1 IS NOT NULL
            GROUP BY id, entity_id, period, out_k1, out_k2
            UNION ALL
            SELECT id, entity_id, period, out_k1, NULL::text AS out_k2, avg(val) AS val,
                   count(id) FILTER (WHERE tag = 'p') AS p_cnt, count(id) AS cnt
            FROM mapped WHERE out_k1 IS NOT NULL
            GROUP BY id, entity_id, period, out_k1
            UNION ALL
            SELECT id, entity_id, period, NULL::text AS out_k1, NULL::text AS out_k2, avg(val) AS val,
                   count(id) FILTER (WHERE tag = 'p') AS p_cnt, count(id) AS cnt
            FROM mapped
            GROUP BY id, entity_id, period
        )
        SELECT p.period, coalesce(a.out_k1, 'all') AS k1, coalesce(a.out_k2, '') AS k2,
               round(avg(a.val)::numeric, 6) AS avg_v,
               coalesce(sum(a.p_cnt), 0) AS p_cnt,
               coalesce(sum(a.cnt), 0) AS cnt,
               count(distinct a.id) AS nf
        FROM periods p LEFT JOIN arms a ON p.period = a.period
        GROUP BY p.period, a.out_k1, a.out_k2
    $q$,
        p1_name, p1_lo, p1_hi,
        p2_name, p2_lo, p2_hi,
        p1_name, p1_lo, p1_hi,
        p2_name, p2_lo, p2_hi
    );

    DROP TABLE IF EXISTS _on;
    DROP TABLE IF EXISTS _off;
    CREATE TEMP TABLE _on (period text, k1 text, k2 text, avg_v numeric, p_cnt bigint, cnt bigint, nf bigint);
    CREATE TEMP TABLE _off (LIKE _on);
    EXECUTE 'INSERT INTO _on ' || q;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'INSERT INTO _off ' || q;
    RESET sift.enable_agg; RESET sift.enable_scan; RESET sift.enable_col_scan;

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM _on EXCEPT ALL SELECT * FROM _off)
        UNION ALL
        (SELECT * FROM _off EXCEPT ALL SELECT * FROM _on)
    ) d;

    IF diff_cnt <> 0 THEN
        RETURN format('%s: PARITY FAIL (%s diff rows)', case_name, diff_cnt);
    END IF;

    IF NOT has_sift_explain THEN
        RETURN format('%s: OK', case_name);
    END IF;

    SELECT count(*) INTO total_grans FROM sift.col_granules('facts_col'::regclass);
    EXECUTE 'EXPLAIN (ANALYZE, SIFT, TIMING OFF, FORMAT JSON) ' || q INTO pj;
    plan_node := pj->0->'Plan';
    stored_arms := coalesce((plan_node->>'Stored Preaggregate Arms')::int, 0);
    preagg_grans := coalesce((plan_node->>'Pre-Aggregated Granules')::bigint, 0);
    interm_groups := coalesce((plan_node->>'Intermediate Groups')::bigint, 0);

    IF expect_preagg THEN
        IF stored_arms <> 3 OR preagg_grans < total_grans * 3 OR interm_groups <> 0 THEN
            RETURN format(
                '%s: MISS (stored_arms=%s, preagg_grans=%s/%s, interm_groups=%s)',
                case_name, stored_arms, preagg_grans, total_grans * 3, interm_groups
            );
        END IF;
    ELSE
        IF interm_groups = 0 AND preagg_grans >= total_grans * 3 THEN
            RETURN format(
                '%s: UNEXPECTED ACCEPT (stored_arms=%s, preagg_grans=%s/%s, interm_groups=%s)',
                case_name, stored_arms, preagg_grans, total_grans * 3, interm_groups
            );
        END IF;
    END IF;

    RETURN format('%s: OK', case_name);
END;
$$;

SELECT pg_temp.check_case('disjoint_wide', 'cur', '2025-05-15', '2025-07-14', 'prev', '2025-03-15', '2025-05-14', true);
SELECT pg_temp.check_case('adjacent_non_overlap', 'adj1', '2025-05-15', '2025-06-14', 'adj2', '2025-06-15', '2025-07-14', true);
SELECT pg_temp.check_case('overlap_dup_refused', 'dup', '2025-05-15', '2025-06-20', 'dup', '2025-06-10', '2025-07-14', false);
SELECT pg_temp.check_case('single_day_adjacent', 'd1', '2025-05-15', '2025-05-15', 'd2', '2025-05-16', '2025-05-16', true);
SELECT pg_temp.check_case('single_day_dup_refused', 'dup', '2025-05-15', '2025-05-15', 'dup', '2025-05-15', '2025-05-15', false);
