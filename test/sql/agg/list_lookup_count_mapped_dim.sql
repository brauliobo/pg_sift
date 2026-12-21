-- COUNT(out_k1) / COUNT(out_k2) over a list_lookup mapped output expression
-- must be answered from the list_lookup preagg via MAP_DIM_COUNT(d) and
-- dim_null_mask, matching PG for NULL out_k1 / out_k2 values.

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
INSERT INTO facts VALUES (
    3000, 1, date '2025-01-15', NULL,
    '{"items":[{"k1":"d","k2":"w","tag":"p","val":5},{"k1":"c","k2":"z","tag":"q","val":7}]}'::jsonb
);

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
        -- 1. GROUP BY out_k1, out_k2 with COUNT(out_k1) and COUNT(out_k2)
        ARRAY['grp_ab_count_ab', $q$
            SELECT CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k1 ELSE r.out_k1 END AS a,
                   CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k2 ELSE r.out_k2 END AS b,
                   count(*) AS n,
                   count(CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k1 ELSE r.out_k1 END) AS c_a,
                   count(CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k2 ELSE r.out_k2 END) AS c_b
            FROM facts f JOIN ents e ON e.id = f.entity_id
            CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS x(k1 text, k2 text, tag text, val float8)
            LEFT JOIN LATERAL (
                SELECT m.out_k1, m.out_k2 FROM maps m
                WHERE coalesce(m.scope_ids,'{}'::int[]) = '{}'::int[] AND m.out_k1 IS NOT NULL
                  AND m.kind = e.kind AND m.k1 = x.k1 AND m.k2 = x.k2 AND NOT jsonb_exists(f.doc,'fixed')
                LIMIT 1
            ) r ON true
            WHERE f.deleted_at IS NULL
            GROUP BY 1, 2
        $q$],
        -- 2. GROUP BY out_k1 only with COUNT(out_k2) (rolls up non-null out_k2 across cells)
        ARRAY['grp_a_count_b', $q$
            SELECT CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k1 ELSE r.out_k1 END AS a,
                   count(*) AS n,
                   count(CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k2 ELSE r.out_k2 END) AS c_b
            FROM facts f JOIN ents e ON e.id = f.entity_id
            CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS x(k1 text, k2 text, tag text, val float8)
            LEFT JOIN LATERAL (
                SELECT m.out_k1, m.out_k2 FROM maps m
                WHERE coalesce(m.scope_ids,'{}'::int[]) = '{}'::int[] AND m.out_k1 IS NOT NULL
                  AND m.kind = e.kind AND m.k1 = x.k1 AND m.k2 = x.k2 AND NOT jsonb_exists(f.doc,'fixed')
                LIMIT 1
            ) r ON true
            WHERE f.deleted_at IS NULL
            GROUP BY 1
        $q$],
        -- 3. Plain (no GROUP BY) COUNT(out_k1), COUNT(out_k2)
        ARRAY['plain_count_ab', $q$
            SELECT count(*) AS n,
                   count(CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k1 ELSE r.out_k1 END) AS c_a,
                   count(CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k2 ELSE r.out_k2 END) AS c_b
            FROM facts f JOIN ents e ON e.id = f.entity_id
            CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS x(k1 text, k2 text, tag text, val float8)
            LEFT JOIN LATERAL (
                SELECT m.out_k1, m.out_k2 FROM maps m
                WHERE coalesce(m.scope_ids,'{}'::int[]) = '{}'::int[] AND m.out_k1 IS NOT NULL
                  AND m.kind = e.kind AND m.k1 = x.k1 AND m.k2 = x.k2 AND NOT jsonb_exists(f.doc,'fixed')
                LIMIT 1
            ) r ON true
            WHERE f.deleted_at IS NULL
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
            ans := coalesce((pj->0->'Plan'->'Sift'->'Granules'->>'Answered From Stored Aggregates')::bigint, 0);
            IF ans < 1 THEN
                failures := failures || format(E'\n[%s] missed list_lookup preagg: Answered From Stored Aggregates=%s (expected >= 1)', cname, ans);
            END IF;
        END IF;
        EXECUTE format('SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), ''[]''::jsonb) FROM (%s) t', q) INTO sift_rows;

        IF ref_rows IS DISTINCT FROM sift_rows THEN
            failures := failures || format(E'\n[%s] parity mismatch: pg=%s sift=%s', cname, ref_rows, sift_rows);
        END IF;
    END LOOP;

    IF failures <> '' THEN
        RAISE EXCEPTION 'COUNT(out_k) missed preagg:%', failures;
    END IF;
END $$;
