\set ON_ERROR_STOP on

DROP SCHEMA IF EXISTS two_disjoint_in_notnull CASCADE;
CREATE SCHEMA two_disjoint_in_notnull;
SET search_path = two_disjoint_in_notnull, public;

CREATE TABLE ents (
    id int PRIMARY KEY,
    kind text NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO ents
SELECT g, CASE WHEN g % 2 = 0 THEN 't1' ELSE 't2' END
FROM generate_series(1, 80) g;

CREATE TABLE dim_map (
    id serial PRIMARY KEY,
    scope_ids int[],
    kind text NOT NULL,
    k1 text NOT NULL,
    k2 text NOT NULL,
    out_k1 text,
    out_k2 text
) WITH (autovacuum_enabled = false);

INSERT INTO dim_map (scope_ids, kind, k1, k2, out_k1, out_k2)
SELECT '{}'::int[], k, 'a' || c, 'b' || s, 'm' || c, 'n' || s
FROM (VALUES ('t1'), ('t2')) AS tk(k),
     generate_series(1, 4) c,
     generate_series(1, 2) s;

CREATE UNIQUE INDEX dim_map_uq
    ON dim_map (COALESCE(scope_ids, '{}'::int[]), kind, k1, k2);

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    ent_id int NOT NULL,
    d date NOT NULL,
    deleted_at timestamptz,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts (id, ent_id, d, deleted_at, doc)
SELECT ((e - 1) * 150 + r)::bigint,
       e,
       DATE '2025-01-01' + (r % 180),
       NULL,
       jsonb_build_object(
           'items', jsonb_build_array(
               jsonb_build_object('k1', 'a' || (1 + (r % 4)), 'k2', 'b' || (1 + (r % 2)), 'tag', 'p', 'val', 9.0),
               jsonb_build_object('k1', 'a' || (1 + ((r + 1) % 4)), 'k2', 'b' || (1 + ((r + 1) % 2)), 'tag', 'q', 'val', 5.0)
           )
       )
FROM generate_series(1, 80) e,
     generate_series(1, 150) r;

CREATE INDEX ents_col ON ents USING sift_col (id, kind);
CREATE INDEX dim_map_col ON dim_map USING sift_col (id, scope_ids, kind, k1, k2, out_k1, out_k2);
CREATE INDEX facts_col ON facts USING sift_col (id, ent_id, d, deleted_at, doc)
WITH (
    key_order = 'ent_id, d',
    paths = 'doc.mapped astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}'
);

CREATE INDEX by_month ON facts USING sift_preagg (ent_id, date_trunc('month', d::timestamp))
WITH (
    base = facts_col,
    unnest = 'doc.items',
    dims = 'out_k1, out_k2',
    measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
    element_enum = tag,
    list_lookup = 'ent_id -> ents(id, kind) | dim_map(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(scope_ids, ''{}''::int[]) = ''{}''::int[] AND out_k1 IS NOT NULL bypass doc.mapped',
    granularity = granule
) WHERE (deleted_at IS NULL);

ANALYZE ents, dim_map, facts;

DO $$
DECLARE
    q_eq text := $q$
        WITH periods AS (
            SELECT * FROM (VALUES
                ('p1', daterange('2025-02-01', '2025-04-30', '[]')),
                ('p0', daterange('2025-05-01', '2025-06-30', '[]'))
            ) AS p(period, rng)
        ),
        all_dates AS (SELECT period, NULL::date AS dt FROM periods),
        base_facts AS NOT MATERIALIZED (
            SELECT f.id, f.ent_id, f.doc, 'p1'::text AS bucket_period, e.kind AS ent_kind, NULL::date AS bucket_date
            FROM facts f INNER JOIN ents e ON e.id = f.ent_id
            WHERE f.deleted_at IS NULL AND f.d >= DATE '2025-02-01' AND f.d <= DATE '2025-04-30'
            UNION ALL
            SELECT f.id, f.ent_id, f.doc, 'p0'::text AS bucket_period, e.kind AS ent_kind, NULL::date AS bucket_date
            FROM facts f INNER JOIN ents e ON e.id = f.ent_id
            WHERE f.deleted_at IS NULL AND f.d >= DATE '2025-05-01' AND f.d <= DATE '2025-06-30'
        ),
        mapped_items AS NOT MATERIALIZED (
            SELECT bf.id, bf.ent_id, bf.bucket_date, bf.bucket_period,
                   mi.out_k1, mi.out_k2, mi.tag, mi.val
            FROM base_facts bf
            INNER JOIN LATERAL (
                SELECT CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.raw_k1 ELSE rm.out_k1 END AS out_k1,
                       CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.raw_k2 ELSE rm.out_k2 END AS out_k2,
                       it.tag, it.val
                FROM LATERAL (
                    SELECT k1 AS raw_k1, k2 AS raw_k2, tag, val
                    FROM jsonb_to_recordset(bf.doc['items']) AS it(k1 text, k2 text, tag text, val float)
                    WHERE it.val IS NOT NULL
                ) AS it
                LEFT JOIN LATERAL (
                    SELECT out_k1, out_k2 FROM dim_map
                    WHERE COALESCE(scope_ids, '{}'::int[]) = '{}'::int[]
                      AND out_k1 IS NOT NULL
                      AND dim_map.kind = bf.ent_kind
                      AND dim_map.k1 = it.raw_k1
                      AND dim_map.k2 = it.raw_k2
                      AND NOT jsonb_exists(bf.doc, 'mapped')
                    LIMIT 1
                ) AS rm ON true
            ) AS mi ON true
        ),
        rolled AS (
            SELECT id, ent_id, bucket_date, bucket_period, out_k1, out_k2,
                   avg(val) AS val, count(id) FILTER (WHERE tag = 'p') AS p_cnt, count(id) AS item_cnt
            FROM mapped_items WHERE out_k1 = 'm1' GROUP BY 1, 2, 3, 4, 5, 6
            UNION ALL
            SELECT id, ent_id, bucket_date, bucket_period, out_k1, NULL::text AS out_k2,
                   avg(val) AS val, count(id) FILTER (WHERE tag = 'p') AS p_cnt, count(id) AS item_cnt
            FROM mapped_items WHERE out_k1 = 'm1' GROUP BY 1, 2, 3, 4, 5
            UNION ALL
            SELECT id, ent_id, bucket_date, bucket_period, NULL::text AS out_k1, NULL::text AS out_k2,
                   avg(val) AS val, count(id) FILTER (WHERE tag = 'p') AS p_cnt, count(id) AS item_cnt
            FROM mapped_items WHERE out_k1 = 'm1' GROUP BY 1, 2, 3, 4
        )
        SELECT coalesce(out_k1, 'all') AS out_k1, out_k2, ad.period,
               round(avg(val)::numeric, 6) AS avg_val, sum(p_cnt) AS p_cnt, sum(item_cnt) AS item_cnt,
               count(distinct id) AS fact_cnt, count(distinct ent_id) AS ent_cnt
        FROM all_dates ad LEFT JOIN rolled r ON ad.period = r.bucket_period
        GROUP BY out_k1, out_k2, ad.period
    $q$;
    q_in text;
    line text;
    plan_eq text := '';
    plan_in text := '';
    eq_stored int;
    eq_preagg int;
    in_stored int;
    in_preagg int;
    in_streamed int;
    diff_cnt bigint;
BEGIN
    q_in := replace(q_eq, $s$out_k1 = 'm1'$s$, $s$out_k1 IN ('m1', 'm2')$s$);

    CREATE TEMP TABLE res_sift ON COMMIT DROP AS
        SELECT ''::text AS out_k1, ''::text AS out_k2, ''::text AS period,
               0::numeric AS avg_val, 0::bigint AS p_cnt, 0::bigint AS item_cnt,
               0::bigint AS fact_cnt, 0::bigint AS ent_cnt WHERE false;
    CREATE TEMP TABLE res_pg ON COMMIT DROP AS SELECT * FROM res_sift WHERE false;

    EXECUTE 'INSERT INTO res_sift ' || q_in;
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE 'INSERT INTO res_pg ' || q_in;
    PERFORM set_config('sift.enable_agg', 'on', true);

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM res_sift EXCEPT ALL SELECT * FROM res_pg)
        UNION ALL
        (SELECT * FROM res_pg EXCEPT ALL SELECT * FROM res_sift)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'PARITY FAIL: % differing rows between sift and pg baseline', diff_cnt;
    END IF;

    FOR line IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF) ' || q_eq LOOP
        plan_eq := plan_eq || line || E'\n';
    END LOOP;
    eq_stored := COALESCE((regexp_match(plan_eq, 'Stored Preaggregate Arms: ([0-9]+)'))[1]::int, 0);
    eq_preagg := COALESCE((regexp_match(plan_eq, 'Pre-Aggregated Granules: ([0-9]+)'))[1]::int, 0);

    IF eq_stored <> 3 OR eq_preagg < 1 THEN
        RAISE EXCEPTION 'equality control did not use 3 stored arms (stored=%, preagg=%)',
            eq_stored, eq_preagg;
    END IF;

    FOR line IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF) ' || q_in LOOP
        plan_in := plan_in || line || E'\n';
    END LOOP;
    in_stored   := COALESCE((regexp_match(plan_in, 'Stored Preaggregate Arms: ([0-9]+)'))[1]::int, 0);
    in_preagg   := COALESCE((regexp_match(plan_in, 'Pre-Aggregated Granules: ([0-9]+)'))[1]::int, 0);
    in_streamed := COALESCE((regexp_match(plan_in, 'Streamed Arms: ([0-9]+)'))[1]::int, 0);

    IF in_stored <> 2 OR in_preagg < 1 THEN
        RAISE EXCEPTION 'IN-list query unexpected arm split (stored=%, preagg=%, streamed=%)',
            in_stored, in_preagg, in_streamed;
    END IF;
    RAISE NOTICE 'parity=ok eq_stored=% in_stored=% in_streamed=%', eq_stored, in_stored, in_streamed;
END $$;

DROP SCHEMA two_disjoint_in_notnull CASCADE;
