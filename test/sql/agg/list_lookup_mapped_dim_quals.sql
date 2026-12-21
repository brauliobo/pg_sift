-- Predicates on stored list_lookup output dimensions (equality, IN / = ANY,
-- IS NULL, IS NOT NULL) must be answered from the list_lookup preagg on both
-- single-stage and two-stage paths, with exact PG parity.
--
-- Also checks IS NULL under a LEFT lookup when both a lookup miss (no matching
-- lookup row) and a matched row with a NULL output value exist.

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
    (3, NULL, 'k', 'c', 'z', NULL, 'Z'),
    (4, NULL, 'k', 'd', 'w', 'D', NULL);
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
       '{"items":[{"k1":"a","k2":"x","tag":"p","val":4},{"k1":"b","k2":"y","tag":"q","val":8}]}'::jsonb
FROM generate_series(1, 2048) i;
-- id 3000: (d,w) matches row 4 with out_k2 IS NULL; (c,z) has out_k1 IS NULL in maps (filtered out by lookup WHERE)
-- id 3001: (u,v) has no matching row in maps (LEFT lookup miss -> out_k1 IS NULL, out_k2 IS NULL)
INSERT INTO facts VALUES
    (3000, 1, date '2025-01-15', NULL,
     '{"items":[{"k1":"d","k2":"w","tag":"p","val":5},{"k1":"c","k2":"z","tag":"q","val":7}]}'::jsonb),
    (3001, 2, date '2025-01-16', NULL,
     '{"items":[{"k1":"u","k2":"v","tag":"p","val":9}]}'::jsonb);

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
        ARRAY['single_where_out_k1_eq', $q$
            SELECT CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k1 ELSE r.out_k1 END AS a,
                   CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k2 ELSE r.out_k2 END AS b,
                   count(*) AS n, avg(x.val) AS av
            FROM facts f JOIN ents e ON e.id = f.entity_id
            CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS x(k1 text, k2 text, tag text, val float8)
            LEFT JOIN LATERAL (
                SELECT m.out_k1, m.out_k2 FROM maps m
                WHERE coalesce(m.scope_ids,'{}'::int[]) = '{}'::int[] AND m.out_k1 IS NOT NULL
                  AND m.kind = e.kind AND m.k1 = x.k1 AND m.k2 = x.k2 AND NOT jsonb_exists(f.doc,'fixed')
                LIMIT 1
            ) r ON true
            WHERE f.deleted_at IS NULL
              AND (CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k1 ELSE r.out_k1 END) = 'A'
            GROUP BY 1, 2
        $q$],
        ARRAY['single_where_out_k1_in', $q$
            SELECT CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k1 ELSE r.out_k1 END AS a,
                   CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k2 ELSE r.out_k2 END AS b,
                   count(*) AS n, avg(x.val) AS av
            FROM facts f JOIN ents e ON e.id = f.entity_id
            CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS x(k1 text, k2 text, tag text, val float8)
            LEFT JOIN LATERAL (
                SELECT m.out_k1, m.out_k2 FROM maps m
                WHERE coalesce(m.scope_ids,'{}'::int[]) = '{}'::int[] AND m.out_k1 IS NOT NULL
                  AND m.kind = e.kind AND m.k1 = x.k1 AND m.k2 = x.k2 AND NOT jsonb_exists(f.doc,'fixed')
                LIMIT 1
            ) r ON true
            WHERE f.deleted_at IS NULL
              AND (CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k1 ELSE r.out_k1 END) IN ('A', 'D')
            GROUP BY 1, 2
        $q$],
        ARRAY['single_where_out_k2_is_null', $q$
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
            WHERE f.deleted_at IS NULL
              AND (CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k2 ELSE r.out_k2 END) IS NULL
            GROUP BY 1, 2
        $q$],
        ARRAY['single_where_out_k2_is_not_null', $q$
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
            WHERE f.deleted_at IS NULL
              AND (CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k2 ELSE r.out_k2 END) IS NOT NULL
            GROUP BY 1, 2
        $q$],
        ARRAY['two_where_out_k1_in', $q$
            WITH per AS (
                SELECT f.id,
                       CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k1 ELSE r.out_k1 END AS a,
                       CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k2 ELSE r.out_k2 END AS b,
                       avg(x.val) AS v, count(*) AS n
                FROM facts f JOIN ents e ON e.id = f.entity_id
                CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS x(k1 text, k2 text, tag text, val float8)
                LEFT JOIN LATERAL (
                    SELECT m.out_k1, m.out_k2 FROM maps m
                    WHERE coalesce(m.scope_ids,'{}'::int[]) = '{}'::int[] AND m.out_k1 IS NOT NULL
                      AND m.kind = e.kind AND m.k1 = x.k1 AND m.k2 = x.k2 AND NOT jsonb_exists(f.doc,'fixed')
                    LIMIT 1
                ) r ON true
                WHERE f.deleted_at IS NULL
                  AND (CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k1 ELSE r.out_k1 END) IN ('A', 'D')
                GROUP BY 1, 2, 3
            )
            SELECT a, b, count(*) AS nf, avg(v) AS av FROM per GROUP BY 1, 2
        $q$],
        ARRAY['two_where_out_k2_is_null', $q$
            WITH per AS (
                SELECT f.id,
                       CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k1 ELSE r.out_k1 END AS a,
                       CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k2 ELSE r.out_k2 END AS b,
                       avg(x.val) AS v, count(*) AS n
                FROM facts f JOIN ents e ON e.id = f.entity_id
                CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS x(k1 text, k2 text, tag text, val float8)
                LEFT JOIN LATERAL (
                    SELECT m.out_k1, m.out_k2 FROM maps m
                    WHERE coalesce(m.scope_ids,'{}'::int[]) = '{}'::int[] AND m.out_k1 IS NOT NULL
                      AND m.kind = e.kind AND m.k1 = x.k1 AND m.k2 = x.k2 AND NOT jsonb_exists(f.doc,'fixed')
                    LIMIT 1
                ) r ON true
                WHERE f.deleted_at IS NULL
                  AND (CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k2 ELSE r.out_k2 END) IS NULL
                GROUP BY 1, 2, 3
            )
            SELECT a, b, count(*) AS nf, avg(v) AS av FROM per GROUP BY 1, 2
        $q$]
    ];
    i int;
    cname text;
    q text;
    ref_rows jsonb;
    sift_rows jsonb;
    pj jsonb;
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
            ans := coalesce(
                (pj->0->'Plan'->'Sift'->'Granules'->>'Answered From Stored Aggregates')::bigint,
                (pj->0->'Plan'->>'Pre-Aggregated Granules')::bigint,
                0);
            IF ans < 1 THEN
                failures := failures || format(E'\n[%s] missed list_lookup preagg: preagg granules=%s (expected >= 1)', cname, ans);
            END IF;
        END IF;
        EXECUTE format('SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), ''[]''::jsonb) FROM (%s) t', q) INTO sift_rows;

        IF ref_rows IS DISTINCT FROM sift_rows THEN
            failures := failures || format(E'\n[%s] parity mismatch: pg=%s sift=%s', cname, ref_rows, sift_rows);
        END IF;
    END LOOP;

    IF failures <> '' THEN
        RAISE EXCEPTION 'mapped-dim WHERE filter missed preagg:%', failures;
    END IF;
END $$;
