-- Lateral subquery wrapping jsonb_to_recordset with a raising output column
-- (val float8) combined with GROUP BY ROLLUP / CUBE / GROUPING SETS.
-- Inlining is safe when every raising column the query reads is evaluated on
-- every input row (e.g. via avg(val) or a grouping key present in a non-empty
-- grouping set). Verifies parity with sift off, Sift Aggregate usage,
-- Answered From Stored Aggregates >= 1, and that raising casts still error.

SET sift.test_create_format1 = off;
LOAD 'pg_sift';
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TEMP TABLE ents (id int PRIMARY KEY, kind text NOT NULL);
INSERT INTO ents VALUES (1, 'k'), (2, 'k');
CREATE INDEX ents_col ON ents USING sift_col (id, kind) WITH (track_changes = id);

CREATE TEMP TABLE maps (
    id int PRIMARY KEY,
    scope_ids int[],
    kind text,
    k1 text,
    k2 text,
    out_k1 text,
    out_k2 text
);
INSERT INTO maps VALUES
    (1, NULL, 'k', 'a', 'x', 'A', 'X'),
    (2, '{}', 'k', 'b', 'y', 'A', 'X'),
    (3, NULL, 'k', 'c', 'z', 'C', 'Z');
CREATE UNIQUE INDEX maps_key ON maps (coalesce(scope_ids, '{}'::int[]), kind, k1, k2);
CREATE INDEX maps_col ON maps USING sift_col (id) WITH (track_changes = id);

CREATE TEMP TABLE facts (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    ts date,
    deleted_at timestamp,
    doc jsonb
);
INSERT INTO facts
SELECT i, 1 + (i % 2), date '2025-01-01' + (i % 28), NULL,
       '{"items":[{"k1":"a","k2":"x","tag":"p","val":4},{"k1":"b","k2":"y","tag":"q","val":8},{"k1":"c","k2":"z","tag":"r","val":9}]}'::jsonb
FROM generate_series(1, 2048) i;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, deleted_at, doc)
    WITH (key_order = 'entity_id, ts',
          paths = 'doc.fixed astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
          preagg = 'off');

CREATE INDEX facts_month ON facts USING sift_preagg (entity_id, date_trunc('month', ts::timestamp))
    WITH (base = facts_col, unnest = 'doc.items', dims = 'out_k1, out_k2', element_enum = tag,
          measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
          list_lookup = 'entity_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(scope_ids, ''{}''::int[]) = ''{}''::int[] AND out_k1 IS NOT NULL bypass doc.fixed',
          granularity = part)
    WHERE deleted_at IS NULL;

ANALYZE ents;
ANALYZE maps;
ANALYZE facts;

DO $$
DECLARE
    cases text[][] := ARRAY[
        ARRAY['rollup_ab', $q$
            SELECT CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k1 ELSE r.out_k1 END AS a,
                   CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k2 ELSE r.out_k2 END AS b,
                   count(*) AS n, avg(x.val) AS av
            FROM facts f JOIN ents e ON e.id = f.entity_id
            CROSS JOIN LATERAL (
                SELECT k1, k2, tag, val
                FROM jsonb_to_recordset(f.doc['items']) AS x(k1 text, k2 text, tag text, val float8)
                WHERE val IS NOT NULL
            ) x
            LEFT JOIN LATERAL (
                SELECT m.out_k1, m.out_k2 FROM maps m
                WHERE coalesce(m.scope_ids,'{}'::int[]) = '{}'::int[] AND m.out_k1 IS NOT NULL
                  AND m.kind = e.kind AND m.k1 = x.k1 AND m.k2 = x.k2 AND NOT jsonb_exists(f.doc,'fixed')
                LIMIT 1
            ) r ON true
            WHERE f.deleted_at IS NULL
              AND (CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k1 ELSE r.out_k1 END) IS NOT NULL
            GROUP BY ROLLUP(1, 2)
        $q$],
        ARRAY['grouping_sets_ab', $q$
            SELECT CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k1 ELSE r.out_k1 END AS a,
                   CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k2 ELSE r.out_k2 END AS b,
                   count(*) AS n, avg(x.val) AS av
            FROM facts f JOIN ents e ON e.id = f.entity_id
            CROSS JOIN LATERAL (
                SELECT k1, k2, tag, val
                FROM jsonb_to_recordset(f.doc['items']) AS x(k1 text, k2 text, tag text, val float8)
                WHERE val IS NOT NULL
            ) x
            LEFT JOIN LATERAL (
                SELECT m.out_k1, m.out_k2 FROM maps m
                WHERE coalesce(m.scope_ids,'{}'::int[]) = '{}'::int[] AND m.out_k1 IS NOT NULL
                  AND m.kind = e.kind AND m.k1 = x.k1 AND m.k2 = x.k2 AND NOT jsonb_exists(f.doc,'fixed')
                LIMIT 1
            ) r ON true
            WHERE f.deleted_at IS NULL
              AND (CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k1 ELSE r.out_k1 END) IS NOT NULL
            GROUP BY GROUPING SETS ((1, 2), (1), ())
        $q$],
        ARRAY['cube_ab', $q$
            SELECT CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k1 ELSE r.out_k1 END AS a,
                   CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k2 ELSE r.out_k2 END AS b,
                   count(*) AS n, avg(x.val) AS av
            FROM facts f JOIN ents e ON e.id = f.entity_id
            CROSS JOIN LATERAL (
                SELECT k1, k2, tag, val
                FROM jsonb_to_recordset(f.doc['items']) AS x(k1 text, k2 text, tag text, val float8)
                WHERE val IS NOT NULL
            ) x
            LEFT JOIN LATERAL (
                SELECT m.out_k1, m.out_k2 FROM maps m
                WHERE coalesce(m.scope_ids,'{}'::int[]) = '{}'::int[] AND m.out_k1 IS NOT NULL
                  AND m.kind = e.kind AND m.k1 = x.k1 AND m.k2 = x.k2 AND NOT jsonb_exists(f.doc,'fixed')
                LIMIT 1
            ) r ON true
            WHERE f.deleted_at IS NULL
              AND (CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k1 ELSE r.out_k1 END) IS NOT NULL
            GROUP BY CUBE(1, 2)
        $q$]
    ];
    i int;
    cname text;
    q text;
    ref_rows jsonb;
    sift_rows jsonb;
    pj jsonb;
    prov text;
    ans bigint;
    failures text := '';
BEGIN
    FOR i IN 1 .. array_length(cases, 1) LOOP
        cname := cases[i][1];
        q := cases[i][2];

        SET LOCAL sift.enable_agg = off;
        SET LOCAL sift.enable_scan = off;
        SET LOCAL sift.enable_col_scan = off;
        EXECUTE format('SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), ''[]''::jsonb) FROM (%s) t', q) INTO ref_rows;

        SET LOCAL sift.enable_agg = on;
        SET LOCAL sift.enable_scan = on;
        SET LOCAL sift.enable_col_scan = on;
        IF current_setting('server_version_num')::int >= 180000 THEN
            EXECUTE 'EXPLAIN (ANALYZE, SIFT, TIMING OFF, FORMAT JSON) ' || q INTO pj;
        END IF;
        EXECUTE format('SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), ''[]''::jsonb) FROM (%s) t', q) INTO sift_rows;

        IF ref_rows IS DISTINCT FROM sift_rows THEN
            failures := failures || format(E'\n[%s] parity mismatch: pg=%s sift=%s', cname, ref_rows, sift_rows);
        END IF;

        IF current_setting('server_version_num')::int >= 180000 THEN
            prov := coalesce(pj->0->'Plan'->>'Custom Plan Provider', pj->0->'Plan'->>'Node Type');
            ans := coalesce((pj->0->'Plan'->'Sift'->'Granules'->>'Answered From Stored Aggregates')::bigint, 0);
            IF prov <> 'Sift Aggregate' OR ans < 1 THEN
                failures := failures || format(
                    E'\n[%s] refused/missed preagg: provider=%s, Answered From Stored Aggregates=%s (expected Sift Aggregate with >= 1)',
                    cname, prov, ans);
            END IF;
        END IF;
    END LOOP;

    IF failures <> '' THEN
        RAISE EXCEPTION 'lateral inline grouping sets check failed:%', failures;
    END IF;
    RAISE NOTICE 'lateral_inline_grouping_sets: ok';
END $$;

-- Lateral under an outer join: PlaceHolderVar carries non-empty phnullingrels
-- and must stay opaque (either refused or answered with exact parity).
DO $$
DECLARE
    q text := $q$
        SELECT CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k1 ELSE r.out_k1 END AS a,
               CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k2 ELSE r.out_k2 END AS b,
               count(*) AS n, avg(x.val) AS av
        FROM facts f
        LEFT JOIN (
            ents e
            CROSS JOIN LATERAL (
                SELECT k1, k2, tag, val
                FROM jsonb_to_recordset(f.doc['items']) AS x(k1 text, k2 text, tag text, val float8)
                WHERE val IS NOT NULL
            ) x
        ) ON e.id = f.entity_id
        LEFT JOIN LATERAL (
            SELECT m.out_k1, m.out_k2 FROM maps m
            WHERE coalesce(m.scope_ids,'{}'::int[]) = '{}'::int[] AND m.out_k1 IS NOT NULL
              AND m.kind = e.kind AND m.k1 = x.k1 AND m.k2 = x.k2 AND NOT jsonb_exists(f.doc,'fixed')
            LIMIT 1
        ) r ON true
        WHERE f.deleted_at IS NULL
        GROUP BY ROLLUP(1, 2)
    $q$;
    ref_rows jsonb;
    sift_rows jsonb;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE format('SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), ''[]''::jsonb) FROM (%s) t', q) INTO ref_rows;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE format('SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), ''[]''::jsonb) FROM (%s) t', q) INTO sift_rows;

    IF ref_rows IS DISTINCT FROM sift_rows THEN
        RAISE EXCEPTION 'outer-join lateral parity mismatch: pg=% sift=%', ref_rows, sift_rows;
    END IF;
    RAISE NOTICE 'outer_join_lateral: ok';
END $$;

-- Error-order: a raising cast in a row read by a grouping set must still raise
-- with sift on, matching plain PG.
CREATE TEMP TABLE err_facts (
    id int PRIMARY KEY,
    k1 text,
    doc jsonb
);
INSERT INTO err_facts VALUES
    (1, 'a', '{"items":[{"k1":"a","val":"bad"}]}'::jsonb);

CREATE INDEX err_facts_col ON err_facts USING sift_col (id, k1, doc)
    WITH (paths = 'doc.items[]{k1 astext, val float8}', preagg = 'off');
ANALYZE err_facts;

SELECT x.k1, count(*), avg(x.val)
FROM err_facts f
CROSS JOIN LATERAL (
    SELECT k1, val
    FROM jsonb_to_recordset(f.doc['items']) AS x(k1 text, val float8)
) x
GROUP BY ROLLUP(x.k1);
