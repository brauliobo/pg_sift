-- Defer dead LEFT JOIN LATERAL lookup dimension on Top-N (ORDER BY ... LIMIT K)
-- queries over a single-stage list_lookup preagg: open the lookup child only
-- when a residual granule actually falls back to scanning the base index.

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
INSERT INTO maps
SELECT i + 10, NULL, 'k', 'd' || i, 'y', 'D', 'Z'
FROM generate_series(1, 5000) i;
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

-- Case 1: 100% preagg coverage with LIMIT K must not execute the dead lookup child.
DO $$
DECLARE
    q text := $q$
        SELECT CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k1 ELSE r.out_k1 END AS a,
               CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k2 ELSE r.out_k2 END AS b,
               avg(x.val) AS av, count(x.val) AS nv, sum(x.val) AS sv, count(*) AS n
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
        GROUP BY 1, 2
        HAVING count(*) >= 1
        ORDER BY count(*) DESC, 1, 2
        LIMIT 2
    $q$;
    ref_rows jsonb;
    sift_rows jsonb;
    plan_json jsonb;
    agg_node jsonb;
    ans_gran bigint;
    res_gran bigint;
    lk_read bigint;
    nl_loops bigint;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE format('SELECT coalesce(jsonb_agg(to_jsonb(t)), ''[]''::jsonb) FROM (%s) t', q) INTO ref_rows;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE format('SELECT coalesce(jsonb_agg(to_jsonb(t)), ''[]''::jsonb) FROM (%s) t', q) INTO sift_rows;

    IF ref_rows IS DISTINCT FROM sift_rows THEN
        RAISE EXCEPTION 'topn list_lookup parity mismatch: pg=% sift=%', ref_rows, sift_rows;
    END IF;

    IF current_setting('server_version_num')::int >= 180000 THEN
        EXECUTE 'EXPLAIN (ANALYZE, SIFT, VERBOSE, TIMING OFF, FORMAT JSON) ' || q INTO plan_json;
        agg_node := plan_json->0->'Plan'->'Plans'->0;
        ans_gran := coalesce((agg_node->'Sift'->'Granules'->>'Answered From Stored Aggregates')::bigint, 0);
        res_gran := coalesce((agg_node->'Sift'->'Derived Coverage'->>'Residual Granules')::bigint, -1);
        lk_read  := coalesce((agg_node->>'Lookup Rows Read')::bigint, -1);
        nl_loops := coalesce((agg_node->'Plans'->1->>'Actual Loops')::bigint, -1);

        IF ans_gran < 1 OR res_gran <> 0 THEN
            RAISE EXCEPTION 'expected 100%% preagg coverage, got answered=% residual=%', ans_gran, res_gran;
        END IF;

        IF lk_read <> 0 OR nl_loops <> 0 THEN
            RAISE EXCEPTION 'top-K list_lookup preagg eagerly executed dead lookup child: Lookup Rows Read=%, Nested Loop Actual Loops=% (expected 0, 0)',
                lk_read, nl_loops;
        END IF;
    END IF;
END $$;

-- Case 2: Mixed preagg + residual granule under LIMIT K must open the lookup
-- lazily for the residual rows and match PostgreSQL exactly.
INSERT INTO facts VALUES
    (9999, 1, date '2025-02-15', NULL,
     '{"items":[{"k1":"d1","k2":"y","tag":"p","val":10},{"k1":"c","k2":"z","tag":"r","val":5}]}'::jsonb);
ANALYZE facts;

DO $$
DECLARE
    q text := $q$
        SELECT CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k1 ELSE r.out_k1 END AS a,
               CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k2 ELSE r.out_k2 END AS b,
               avg(x.val) AS av, count(x.val) AS nv, sum(x.val) AS sv, count(*) AS n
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
        GROUP BY 1, 2
        HAVING count(*) >= 1
        ORDER BY count(*) DESC, 1, 2
        LIMIT 3
    $q$;
    ref_rows jsonb;
    sift_rows jsonb;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE format('SELECT coalesce(jsonb_agg(to_jsonb(t)), ''[]''::jsonb) FROM (%s) t', q) INTO ref_rows;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE format('SELECT coalesce(jsonb_agg(to_jsonb(t)), ''[]''::jsonb) FROM (%s) t', q) INTO sift_rows;

    IF ref_rows IS DISTINCT FROM sift_rows THEN
        RAISE EXCEPTION 'topn mixed list_lookup parity mismatch: pg=% sift=%', ref_rows, sift_rows;
    END IF;
END $$;
