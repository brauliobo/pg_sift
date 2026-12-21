-- Inner joins that mix a non-element key with element keys must keep element
-- hash keys on both LATERAL and regular INNER lookup dimensions so they share
-- the 3-key hash-probe path instead of demoting element keys into resid and
-- falling back to expand() or plain PostgreSQL.

LOAD 'pg_sift';
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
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
    (2, '{}', 'k', 'b', 'y', 'A', 'X');
INSERT INTO maps
SELECT i + 10, NULL, 'k', 'd' || i, 'y', 'D', 'Z'
FROM generate_series(1, 100) i;
CREATE UNIQUE INDEX maps_key ON maps (coalesce(scope_ids, '{}'::int[]), kind, k1, k2);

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
FROM generate_series(1, 256) i;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, deleted_at, doc)
    WITH (key_order = 'entity_id, ts',
          paths = 'doc.fixed astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
          preagg = 'off');

ANALYZE ents;
ANALYZE maps;
ANALYZE facts;

DO $$
DECLARE
    cases text[][] := ARRAY[
        -- 1. LEFT JOIN LATERAL simplified to INNER by outer WHERE r.out_k1 IS NOT NULL
        ARRAY['left_lateral_simplified_inner', 'true', $q$
            SELECT r.out_k1, r.out_k2, count(*) AS n, avg(x.val) AS av
            FROM facts f JOIN ents e ON e.id = f.entity_id
            CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS x(k1 text, k2 text, tag text, val float8)
            LEFT JOIN LATERAL (
                SELECT m.out_k1, m.out_k2 FROM maps m
                WHERE coalesce(m.scope_ids,'{}'::int[]) = '{}'::int[] AND m.out_k1 IS NOT NULL
                  AND m.kind = e.kind AND m.k1 = x.k1 AND m.k2 = x.k2 AND NOT jsonb_exists(f.doc,'fixed')
                LIMIT 1
            ) r ON true
            WHERE f.deleted_at IS NULL AND NOT jsonb_exists(f.doc,'fixed')
              AND r.out_k1 IS NOT NULL AND f.entity_id IN (1, 2) AND x.val IS NOT NULL
            GROUP BY 1, 2
        $q$],
        -- 2. Explicit INNER JOIN LATERAL
        ARRAY['explicit_inner_lateral', 'true', $q$
            SELECT r.out_k1, r.out_k2, count(*) AS n, avg(x.val) AS av
            FROM facts f JOIN ents e ON e.id = f.entity_id
            CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS x(k1 text, k2 text, tag text, val float8)
            INNER JOIN LATERAL (
                SELECT m.out_k1, m.out_k2 FROM maps m
                WHERE coalesce(m.scope_ids,'{}'::int[]) = '{}'::int[] AND m.out_k1 IS NOT NULL
                  AND m.kind = e.kind AND m.k1 = x.k1 AND m.k2 = x.k2
                LIMIT 1
            ) r ON true
            WHERE f.deleted_at IS NULL AND NOT jsonb_exists(f.doc,'fixed')
              AND f.entity_id IN (1, 2) AND x.val IS NOT NULL
            GROUP BY 1, 2
        $q$],
        -- 3. Regular non-lateral INNER JOIN on (kind, k1, k2)
        ARRAY['regular_inner_join', 'true', $q$
            SELECT m.out_k1, m.out_k2, count(*) AS n, avg(x.val) AS av
            FROM facts f JOIN ents e ON e.id = f.entity_id
            CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS x(k1 text, k2 text, tag text, val float8)
            INNER JOIN maps m
              ON coalesce(m.scope_ids,'{}'::int[]) = '{}'::int[] AND m.out_k1 IS NOT NULL
             AND m.kind = e.kind AND m.k1 = x.k1 AND m.k2 = x.k2
            WHERE f.deleted_at IS NULL AND NOT jsonb_exists(f.doc,'fixed')
              AND f.entity_id IN (1, 2) AND x.val IS NOT NULL
            GROUP BY 1, 2
        $q$]
    ];
    i int;
    cname text;
    expect_hash boolean;
    q text;
    ref_rows jsonb;
    sift_rows jsonb;
    plan_json jsonb;
    dim_probes bigint;
    failures text := '';
BEGIN
    SET LOCAL enable_indexscan = off;
    SET LOCAL enable_bitmapscan = off;

    FOR i IN 1 .. array_length(cases, 1) LOOP
        cname := cases[i][1];
        expect_hash := cases[i][2]::boolean;
        q := cases[i][3];

        SET LOCAL sift.enable_agg = off;
        SET LOCAL sift.enable_scan = off;
        SET LOCAL sift.enable_col_scan = off;
        EXECUTE format('SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), ''[]''::jsonb) FROM (%s) t', q)
            INTO ref_rows;

        SET LOCAL sift.enable_agg = on;
        SET LOCAL sift.enable_scan = on;
        SET LOCAL sift.enable_col_scan = on;
        EXECUTE format('SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), ''[]''::jsonb) FROM (%s) t', q)
            INTO sift_rows;

        IF ref_rows IS DISTINCT FROM sift_rows THEN
            failures := failures || format(E'\n[%s] parity mismatch: pg=%s sift=%s', cname, ref_rows, sift_rows);
        END IF;

        IF current_setting('server_version_num')::int >= 180000 THEN
            EXECUTE 'EXPLAIN (ANALYZE, SIFT, VERBOSE, TIMING OFF, FORMAT JSON) ' || q INTO plan_json;
            dim_probes := coalesce((plan_json->0->'Plan'->'Sift'->'Unnest Work'->>'Dimension Probes')::bigint, 0);

            IF expect_hash AND dim_probes < 768 THEN
                failures := failures || format(
                    E'\n[%s] quadratic expand fallback: Dimension Probes=%s (expected >= 768 for 3-key hash probe on maps)',
                    cname, dim_probes);
            ELSIF NOT expect_hash AND dim_probes > 0 AND dim_probes < 768 THEN
                failures := failures || format(
                    E'\n[%s] unpriced quadratic expand picked: Dimension Probes=%s',
                    cname, dim_probes);
            END IF;
        END IF;
    END LOOP;

    IF failures <> '' THEN
        RAISE EXCEPTION 'inner mixed-key elem join regression:%', failures;
    END IF;
END $$;

RESET ALL;
