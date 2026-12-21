-- Shifted date_trunc(unit, ts)::date + const interval keys under LATERAL unnest
-- with an INNER JOIN dimension stay on Sift Aggregate / Two-Level Aggregate when
-- fact WHERE bounds prove the arithmetic cannot overflow, and still raise with
-- identical SQLSTATE when the input date is unbounded.

SET sift.test_create_format1 = off;
LOAD 'pg_sift';
SET client_min_messages = warning;
SET work_mem = '256MB';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TABLE usdj_ents (
    id int PRIMARY KEY,
    kind text NOT NULL
);
INSERT INTO usdj_ents SELECT i, 'k' || (i % 3) FROM generate_series(1, 200) i;
CREATE INDEX usdj_ents_col ON usdj_ents USING sift_col (id, kind) WITH (track_changes = id);

CREATE TABLE usdj_maps (
    id serial PRIMARY KEY,
    scope_ids int[],
    kind text NOT NULL,
    k1 text NOT NULL,
    k2 text NOT NULL,
    out_k1 text NOT NULL,
    out_k2 text NOT NULL
);
INSERT INTO usdj_maps (scope_ids, kind, k1, k2, out_k1, out_k2)
SELECT NULL, 'k' || (g % 3), 'c' || c, 's' || s, 'OC' || c, 'OS' || s
FROM generate_series(0, 2) g, generate_series(1, 5) c, generate_series(1, 4) s;
CREATE UNIQUE INDEX usdj_maps_unique ON usdj_maps (COALESCE(scope_ids, '{}'::int[]), kind, k1, k2);
CREATE INDEX usdj_maps_col ON usdj_maps USING sift_col (id) WITH (track_changes = id);

CREATE TABLE usdj_facts (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamp,
    doc jsonb NOT NULL
);
INSERT INTO usdj_facts (id, entity_id, ts, deleted_at, doc)
SELECT i,
       1 + ((i - 1) % 200),
       date '2026-08-01' + (i % 28),
       NULL,
       jsonb_build_object(
           'items', jsonb_build_array(
               jsonb_build_object('k1', 'c' || (1 + (i % 5)), 'k2', 's' || (1 + (i % 4)), 'tag', 'p', 'val', ((i % 10) + 1)::float8),
               jsonb_build_object('k1', 'c' || (1 + ((i + 1) % 5)), 'k2', 's' || (1 + ((i + 1) % 4)), 'tag', 'q', 'val', ((i % 7) + 2)::float8)
           )
       )
FROM generate_series(1, 6000) i;

CREATE INDEX usdj_facts_col ON usdj_facts USING sift_col (id, entity_id, ts, deleted_at, doc)
    WITH (
        key_order = 'entity_id, ts',
        paths = 'doc.fixed astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
        preagg = off
    );

CREATE INDEX usdj_facts_month ON usdj_facts USING sift_preagg (entity_id, date_trunc('month', ts::timestamp))
    WITH (
        base = usdj_facts_col,
        unnest = 'doc.items',
        dims = 'out_k1, out_k2',
        element_enum = tag,
        measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
        list_lookup = 'entity_id -> usdj_ents(id, kind) | usdj_maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(scope_ids, ''{}''::int[]) = ''{}''::int[] AND out_k1 IS NOT NULL bypass doc.fixed',
        granularity = part
    )
    WHERE deleted_at IS NULL;

ANALYZE usdj_ents;
ANALYZE usdj_maps;
ANALYZE usdj_facts;

DO $$
DECLARE
    q_shift0 text := $q$
        SELECT (date_trunc('month', f.ts)::date + interval '0 day')::date AS d, x.k1, count(*) AS cnt
        FROM usdj_facts f
        INNER JOIN usdj_ents e ON e.id = f.entity_id
        CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS x(k1 text, val float8)
        WHERE f.deleted_at IS NULL AND f.ts >= date '2026-08-01' AND f.ts <= date '2026-08-31' AND x.val IS NOT NULL
        GROUP BY 1, 2
        ORDER BY 1, 2
    $q$;
    q_shift1y text := $q$
        SELECT (date_trunc('day', f.ts)::date + interval '1 year')::date AS d, x.k1, count(*) AS cnt
        FROM usdj_facts f
        INNER JOIN usdj_ents e ON e.id = f.entity_id
        CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS x(k1 text, val float8)
        WHERE f.deleted_at IS NULL AND f.ts >= date '2026-08-01' AND f.ts <= date '2026-08-31' AND x.val IS NOT NULL
        GROUP BY 1, 2
        ORDER BY 1, 2
    $q$;
    q_two_shift0 text := $q$
        WITH per_fact AS (
            SELECT f.id, f.entity_id,
                   (date_trunc('month', f.ts)::date + interval '0 day')::date AS d,
                   CASE WHEN jsonb_exists(f.doc, 'fixed') THEN x.k1 ELSE r.out_k1 END AS out_k1,
                   CASE WHEN jsonb_exists(f.doc, 'fixed') THEN x.k2 ELSE r.out_k2 END AS out_k2,
                   avg(x.val) AS val,
                   count(f.id) FILTER (WHERE x.tag = 'p') AS p_cnt
            FROM usdj_facts f
            INNER JOIN usdj_ents e ON e.id = f.entity_id
            CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS x(k1 text, k2 text, tag text, val float8)
            LEFT JOIN LATERAL (
                SELECT m.out_k1, m.out_k2 FROM usdj_maps m
                WHERE COALESCE(m.scope_ids, '{}'::int[]) = '{}'::int[]
                  AND m.out_k1 IS NOT NULL
                  AND m.kind = e.kind AND m.k1 = x.k1 AND m.k2 = x.k2
                  AND NOT jsonb_exists(f.doc, 'fixed')
                LIMIT 1
            ) r ON true
            WHERE f.deleted_at IS NULL AND f.ts >= date '2026-08-01' AND f.ts <= date '2026-08-31'
              AND x.val IS NOT NULL
              AND (CASE WHEN jsonb_exists(f.doc, 'fixed') THEN x.k1 ELSE r.out_k1 END) IS NOT NULL
            GROUP BY 1, 2, 3, 4, 5
        )
        SELECT d, out_k1, out_k2, round(avg(val)::numeric, 6) AS av, sum(p_cnt)::int AS pc, count(DISTINCT id) AS rc
        FROM per_fact
        GROUP BY 1, 2, 3
        ORDER BY 1, 2, 3
    $q$;
    q_overflow text := $q$
        SELECT (date_trunc('month', f.ts)::date + interval '6000000 years')::date AS d, x.k1, count(*) AS cnt
        FROM usdj_facts f
        INNER JOIN usdj_ents e ON e.id = f.entity_id
        CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS x(k1 text, val float8)
        WHERE f.deleted_at IS NULL AND x.val IS NOT NULL
        GROUP BY 1, 2
        ORDER BY 1, 2
    $q$;
    cases text[][];
    i int;
    cname text;
    q text;
    want_node text;
    line text;
    plan_txt text;
    pg_state text;
    sift_state text;
    has_sift_explain bool := current_setting('server_version_num')::int >= 180000;
BEGIN
    cases := ARRAY[
        ARRAY['unnest_month_plus_0day', q_shift0, 'Custom Scan (Sift Aggregate)'],
        ARRAY['unnest_day_plus_1year', q_shift1y, 'Custom Scan (Sift Aggregate)'],
        ARRAY['two_level_list_month_plus_0day', q_two_shift0, 'Custom Scan (Sift Two-Level Aggregate)']
    ];

    FOR i IN 1 .. array_length(cases, 1) LOOP
        cname := cases[i][1];
        q := cases[i][2];
        want_node := cases[i][3];

        SET LOCAL sift.enable_agg = off;
        SET LOCAL sift.enable_scan = off;
        SET LOCAL sift.enable_col_scan = off;
        DROP TABLE IF EXISTS _usdj_ref;
        EXECUTE format('CREATE TEMP TABLE _usdj_ref AS SELECT to_jsonb(t) AS r FROM (%s) t', q);

        SET LOCAL sift.enable_agg = on;
        SET LOCAL sift.enable_scan = on;
        SET LOCAL sift.enable_col_scan = on;
        DROP TABLE IF EXISTS _usdj_sift;
        EXECUTE format('CREATE TEMP TABLE _usdj_sift AS SELECT to_jsonb(t) AS r FROM (%s) t', q);

        IF EXISTS (
            SELECT 1 FROM (
                (SELECT r FROM _usdj_ref EXCEPT ALL SELECT r FROM _usdj_sift)
                UNION ALL
                (SELECT r FROM _usdj_sift EXCEPT ALL SELECT r FROM _usdj_ref)
            ) diff
        ) THEN
            RAISE EXCEPTION '[%] parity mismatch', cname;
        END IF;

        IF has_sift_explain THEN
            plan_txt := '';
            FOR line IN EXECUTE 'EXPLAIN (SIFT) ' || q LOOP
                plan_txt := plan_txt || line || E'\n';
            END LOOP;
            IF position(want_node IN plan_txt) = 0 THEN
                RAISE EXCEPTION '[%] missing %:%', cname, want_node, E'\n' || plan_txt;
            END IF;
        END IF;
    END LOOP;

    -- Unbounded overflow must raise with identical SQLSTATE
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    BEGIN
        EXECUTE q_overflow;
        RAISE EXCEPTION 'expected overflow error with sift off';
    EXCEPTION WHEN OTHERS THEN
        pg_state := SQLSTATE;
    END;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    BEGIN
        EXECUTE q_overflow;
        RAISE EXCEPTION 'expected overflow error with sift on';
    EXCEPTION WHEN OTHERS THEN
        sift_state := SQLSTATE;
    END;

    IF pg_state <> sift_state THEN
        RAISE EXCEPTION 'overflow SQLSTATE mismatch: pg=% sift=%', pg_state, sift_state;
    END IF;
END $$;

DROP TABLE usdj_facts, usdj_maps, usdj_ents;
DROP EXTENSION pg_sift;
