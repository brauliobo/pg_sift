-- Large semi-join filter dim (> SIFT_POINT_MAX_VALUES = 4096 keys) must keep
-- stored preaggregates usable in both map_preagg and two_preagg by probing
-- the materialized SiftStarDim per cube cell.

LOAD 'pg_sift';
SET client_min_messages = warning;
SET work_mem = '256MB';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TABLE ents (
    id int PRIMARY KEY,
    kind text NOT NULL
);
INSERT INTO ents SELECT i, 'k' || (i % 2) FROM generate_series(1, 5000) i;
CREATE INDEX ents_col ON ents USING sift_col (id, kind) WITH (track_changes = id);

CREATE TABLE maps (
    id serial PRIMARY KEY,
    scope_ids int[],
    kind text,
    k1 text,
    k2 text,
    out_k1 text,
    out_k2 text
);
INSERT INTO maps (scope_ids, kind, k1, k2, out_k1, out_k2)
SELECT NULL, 'k' || g, 'c' || c, 's' || s, 'OC' || c, 'OS' || s
FROM generate_series(0, 1) g, generate_series(1, 3) c, generate_series(1, 2) s;
CREATE UNIQUE INDEX maps_unique ON maps (COALESCE(scope_ids, '{}'::int[]), kind, k1, k2);
CREATE INDEX maps_col ON maps USING sift_col (id) WITH (track_changes = id);

CREATE TABLE mem2 (
    id serial PRIMARY KEY,
    k1 int NOT NULL,
    entity_id int NOT NULL,
    deleted_at timestamp
);
INSERT INTO mem2 (k1, entity_id, deleted_at)
SELECT 1, i, NULL FROM generate_series(1, 25) i;
INSERT INTO mem2 (k1, entity_id, deleted_at)
SELECT 2, i, NULL FROM generate_series(1, 5000) i;
CREATE UNIQUE INDEX mem2_active_pairs ON mem2 (k1, entity_id) WHERE deleted_at IS NULL;

CREATE TABLE facts (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    src_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamp,
    doc_m jsonb NOT NULL,
    doc jsonb NOT NULL
);
INSERT INTO facts (id, entity_id, src_id, ts, deleted_at, doc_m, doc)
SELECT i,
       1 + ((i - 1) % 50),
       1 + (i % 2),
       date '2026-08-01' + (i % 28),
       NULL,
       jsonb_build_object('a', ((i % 10) + 1)::float8, 'b', ((i % 8) + 2)::float8),
       jsonb_build_object(
           'items', jsonb_build_array(
               jsonb_build_object('k1', 'c' || (1 + (i % 3)), 'k2', 's' || (1 + (i % 2)), 'tag', CASE WHEN i % 2 = 0 THEN 'p' ELSE 'q' END, 'val', ((i % 10) + 1)::float8)
           )
       )
FROM generate_series(1, 16000) i;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, src_id, ts, deleted_at, doc_m, doc)
    WITH (
        key_order = 'entity_id, ts',
        paths = 'doc_m.* float8, doc.fixed astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
        preagg = off
    );

CREATE INDEX preagg_m_month ON facts USING sift_preagg (entity_id, date_trunc('month', ts::timestamp), src_id)
    WITH (
        base = facts_col,
        unnest = 'doc_m.*',
        measures = 'avg(value), count(distinct id), count(distinct entity_id), buckets(value, 6.0, 8.0), per_fact',
        granularity = granule
    )
    WHERE deleted_at IS NULL;

CREATE INDEX preagg_items_month ON facts USING sift_preagg (entity_id, date_trunc('month', ts::timestamp))
    WITH (
        base = facts_col,
        unnest = 'doc.items',
        dims = 'out_k1, out_k2',
        element_enum = tag,
        measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
        list_lookup = 'entity_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(scope_ids, ''{}''::int[]) = ''{}''::int[] AND out_k1 IS NOT NULL bypass doc.fixed',
        granularity = granule
    )
    WHERE deleted_at IS NULL;

VACUUM ANALYZE ents, maps, mem2, facts;

DO $$
DECLARE
    q_map_tpl text := $q$
        SELECT j.key,
               round(avg((j.value #>> '{}')::float8)::numeric, 6) AS av,
               count(DISTINCT f.id) AS rc,
               count(DISTINCT f.entity_id) AS ec
        FROM facts f
        CROSS JOIN LATERAL jsonb_each(f.doc_m) AS j(key, value)
        WHERE f.deleted_at IS NULL
          AND f.ts >= date '2026-08-01' AND f.ts <= date '2026-08-31'
          AND f.entity_id IN (SELECT entity_id FROM mem2 WHERE deleted_at IS NULL AND k1 = %s)
        GROUP BY 1
        ORDER BY 1
    $q$;
    q_two_tpl text := $q$
        WITH per_fact AS (
            SELECT f.id, f.entity_id,
                   CASE WHEN jsonb_exists(f.doc, 'fixed') THEN x.k1 ELSE r.out_k1 END AS out_k1,
                   CASE WHEN jsonb_exists(f.doc, 'fixed') THEN x.k2 ELSE r.out_k2 END AS out_k2,
                   avg(x.val) AS val,
                   count(f.id) FILTER (WHERE x.tag = 'p') AS p_cnt
            FROM facts f
            INNER JOIN ents e ON e.id = f.entity_id
            JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS x(k1 text, k2 text, tag text, val float8) ON x.val IS NOT NULL
            LEFT JOIN LATERAL (
                SELECT m.out_k1, m.out_k2 FROM maps m
                WHERE COALESCE(m.scope_ids, '{}'::int[]) = '{}'::int[]
                  AND m.out_k1 IS NOT NULL
                  AND m.kind = e.kind AND m.k1 = x.k1 AND m.k2 = x.k2
                  AND NOT jsonb_exists(f.doc, 'fixed')
                LIMIT 1
            ) r ON true
            WHERE f.deleted_at IS NULL
              AND f.ts >= date '2026-08-01' AND f.ts <= date '2026-08-31'
              AND f.entity_id IN (SELECT entity_id FROM mem2 WHERE deleted_at IS NULL AND k1 = %s)
              AND (CASE WHEN jsonb_exists(f.doc, 'fixed') THEN x.k1 ELSE r.out_k1 END) IS NOT NULL
            GROUP BY 1, 2, 3, 4
        )
        SELECT out_k1, out_k2, round(avg(val)::numeric, 6) AS av, sum(p_cnt)::int AS pc, count(DISTINCT id) AS rc
        FROM per_fact
        GROUP BY 1, 2
        ORDER BY 1, 2
    $q$;
    q text;
    line text;
    plan_txt text;
    stored_n bigint;
    has_sift_explain boolean := current_setting('server_version_num')::int >= 180000;
    failures text := '';
    checks text[][];
    i int;
    cname text;
BEGIN
    checks := ARRAY[
        ARRAY['map_ctrl_25keys', format(q_map_tpl, '1')],
        ARRAY['map_5000keys',    format(q_map_tpl, '2')],
        ARRAY['two_ctrl_25keys', format(q_two_tpl, '1')],
        ARRAY['two_5000keys',    format(q_two_tpl, '2')]
    ];

    FOR i IN 1 .. array_length(checks, 1) LOOP
        cname := checks[i][1];
        q := checks[i][2];

        SET LOCAL sift.enable_agg = off;
        SET LOCAL sift.enable_scan = off;
        SET LOCAL sift.enable_col_scan = off;
        DROP TABLE IF EXISTS _ref_rows;
        EXECUTE format('CREATE TEMP TABLE _ref_rows AS SELECT to_jsonb(t) AS r FROM (%s) t', q);

        SET LOCAL sift.enable_agg = on;
        SET LOCAL sift.enable_scan = on;
        SET LOCAL sift.enable_col_scan = on;
        plan_txt := '';
        IF has_sift_explain THEN
            FOR line IN EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, SIFT) ' || q LOOP
                plan_txt := plan_txt || line || E'\n';
            END LOOP;
        END IF;
        DROP TABLE IF EXISTS _sift_rows;
        EXECUTE format('CREATE TEMP TABLE _sift_rows AS SELECT to_jsonb(t) AS r FROM (%s) t', q);

        IF EXISTS (
            SELECT 1 FROM (
                (SELECT r FROM _ref_rows EXCEPT ALL SELECT r FROM _sift_rows)
                UNION ALL
                (SELECT r FROM _sift_rows EXCEPT ALL SELECT r FROM _ref_rows)
            ) diff
        ) THEN
            failures := failures || format(E'\n[%s] PARITY MISMATCH', cname);
        END IF;

        IF has_sift_explain THEN
            stored_n := coalesce(
                (regexp_match(plan_txt, '(\d+) answered from stored aggregates'))[1]::bigint,
                (regexp_match(plan_txt, 'Pre-Aggregated Granules:\s*(\d+)'))[1]::bigint,
                0
            );
            IF stored_n < 1 THEN
                failures := failures || format(E'\n[%s] stored_granules=%s (expected >= 1)', cname, stored_n);
            END IF;
        END IF;
    END LOOP;

    IF failures <> '' THEN
        RAISE EXCEPTION 'FAIL:%', failures;
    END IF;
    RAISE NOTICE 'OK: map and two-level stored preaggs used for 5000-key semi-join dim';
END $$;

DROP TABLE facts, mem2, maps, ents;
DROP EXTENSION pg_sift;
