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
    (2, '{}', 'k', 'b', 'y', 'A', 'X');
INSERT INTO maps
SELECT i + 10, NULL, 'k', 'd' || i, 'y', 'D', 'Z'
FROM generate_series(1, 5000) i;
CREATE UNIQUE INDEX maps_key ON maps (coalesce(scope_ids, '{}'::int[]), kind, k1, k2);
CREATE INDEX maps_col ON maps USING sift_col (id) WITH (track_changes = id);

CREATE TEMP TABLE facts (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    ts date,
    note int DEFAULT 0,
    deleted_at timestamp,
    doc jsonb
);
INSERT INTO facts
SELECT i, 1 + (i % 2), date '2025-01-01' + (i % 28), 0, NULL,
       '{"items":[{"k1":"a","k2":"x","tag":"p","val":4},{"k1":"b","k2":"y","tag":"q","val":8}]}'::jsonb
FROM generate_series(1, 2048) i;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, note, deleted_at, doc)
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

CREATE FUNCTION pg_temp.check_preagg(phase text)
RETURNS TABLE(phase_name text, single_ok boolean, two_ok boolean)
LANGUAGE plpgsql AS $$
DECLARE
    q_single text := $q$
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
        WHERE f.deleted_at IS NULL AND f.entity_id = 2
        GROUP BY 1, 2
    $q$;
    q_two text := $q$
        WITH per AS (
            SELECT f.id,
                   CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k1 ELSE r.out_k1 END AS a,
                   CASE WHEN jsonb_exists(f.doc,'fixed') THEN x.k2 ELSE r.out_k2 END AS b,
                   avg(x.val) AS v, count(*) AS n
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
            WHERE f.deleted_at IS NULL AND f.entity_id = 2
            GROUP BY 1, 2, 3
        )
        SELECT a, b, count(*) AS nf, avg(v) AS av
        FROM per WHERE a IS NOT NULL
        GROUP BY 1, 2
    $q$;
    pj jsonb;
    ans_single bigint;
    ans_two bigint;
BEGIN
    IF current_setting('server_version_num')::int >= 180000 THEN
        EXECUTE 'EXPLAIN (ANALYZE, SIFT, TIMING OFF, FORMAT JSON) ' || q_single INTO pj;
        ans_single := coalesce((pj->0->'Plan'->'Sift'->'Granules'->>'Answered From Stored Aggregates')::bigint, 0);

        EXECUTE 'EXPLAIN (ANALYZE, SIFT, TIMING OFF, FORMAT JSON) ' || q_two INTO pj;
        ans_two := coalesce((pj->0->'Plan'->>'Pre-Aggregated Granules')::bigint, 0);

        RETURN QUERY SELECT phase, ans_single >= 1, ans_two >= 1;
    ELSE
        RETURN QUERY SELECT phase, true, true;
    END IF;
END $$;

SELECT * FROM pg_temp.check_preagg('baseline');

UPDATE facts SET note = 1 WHERE id = 1;
SELECT * FROM pg_temp.check_preagg('after_unrelated_scalar_update');

DO $$
DECLARE
    r record;
BEGIN
    INSERT INTO facts VALUES (99999, 1, date '2025-02-01', 0, NULL,
        '{"items":[{"k1":"a","k2":"x","tag":"p","val":4}]}'::jsonb);
    SELECT * INTO r FROM pg_temp.check_preagg('after_same_xact_l0_insert');
    IF NOT r.single_ok OR NOT r.two_ok THEN
        RAISE EXCEPTION 'same-xact unrelated L0 insert killed preagg: single_ok=%, two_ok=%', r.single_ok, r.two_ok;
    END IF;
END $$;
