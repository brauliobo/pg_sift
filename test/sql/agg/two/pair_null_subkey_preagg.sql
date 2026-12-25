-- Regression test: 3-arm Two-Level list_lookup rollup with nullable subkey (k2 IS NULL).
-- Verifies that paired Arm 0 (k1, k2) and Arm 1 (k1, NULL) stay on stored preagg
-- (StoredArms=3, StreamedArms=0, ScannedGrans=0) with exact parity on:
--   1. clean_null_sub: facts with only (k1, NULL) or only (k1, 's1')
--   2. mixed_same_fact: same fact has both (k1, 's1', 8.5) and (k1, NULL, 4.5), plus multi-k2 non-null facts
--   3. ambiguous_bin_overlap: same-fact (k1, 's1', 5.0) + (k1, NULL, 4.0) with 0 < b < N1 safely falls back
--   4. ambiguous_no_bins: same dataset without filtered bin distinct-id stays 3/3 stored with 0 diffs

DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TEMP TABLE ents (
    id int4 PRIMARY KEY,
    kind text NOT NULL
);
CREATE TEMP TABLE mem1 (
    scope_id int4 NOT NULL,
    ent_id int4 NOT NULL,
    deleted_at timestamptz
);
CREATE INDEX mem1_active_pairs ON mem1 (scope_id, ent_id) WHERE deleted_at IS NULL;

CREATE TEMP TABLE dims (
    id int4 PRIMARY KEY,
    subs int4[] NOT NULL DEFAULT '{}',
    ent_kind text NOT NULL,
    k1 text NOT NULL,
    k2 text NOT NULL,
    mapped_k1 text,
    mapped_k2 text
);
CREATE INDEX dims_lookup_idx ON dims (ent_kind, k1, k2);

INSERT INTO ents (id, kind)
SELECT g, 'k' || (g % 2)
FROM generate_series(1, 200) g;

INSERT INTO mem1 (scope_id, ent_id, deleted_at)
SELECT 1, g, NULL
FROM generate_series(1, 200) g
WHERE g % 4 = 0;

INSERT INTO dims (id, subs, ent_kind, k1, k2, mapped_k1, mapped_k2) VALUES
    (1, '{}', 'k0', 'c1', 's1', 'mc1', 'ms1'),
    (2, '{}', 'k0', 'c1', 's2', 'mc1', NULL),
    (3, '{}', 'k0', 'c2', 's1', 'mc2', 'ms2'),
    (4, '{}', 'k1', 'c1', 's1', 'mc1', 'ms1'),
    (5, '{}', 'k1', 'c1', 's2', 'mc1', NULL),
    (6, '{}', 'k1', 'c2', 's1', 'mc2', 'ms2');

CREATE INDEX ents_col ON ents USING sift_col (id, kind) WITH (track_changes = id);
CREATE INDEX dims_col ON dims USING sift_col (id, subs, ent_kind, k1, k2, mapped_k1, mapped_k2) WITH (track_changes = id);

CREATE TEMP TABLE facts (
    id int8 PRIMARY KEY,
    ent_id int4 NOT NULL,
    src_id int4 NOT NULL,
    fact_date date NOT NULL,
    a1 text NOT NULL,
    deleted_at timestamptz,
    doc jsonb NOT NULL
);

CREATE TEMP TABLE results (
    stage text PRIMARY KEY,
    parity_ok bool,
    stored_arms int,
    streamed_arms int,
    scanned_grans int,
    preagg_grans int
);

CREATE PROCEDURE pg_temp.build_indexes() LANGUAGE plpgsql AS $$
BEGIN
    DROP INDEX IF EXISTS preagg_day;
    DROP INDEX IF EXISTS col_idx;
    CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, src_id, fact_date, a1, deleted_at, doc)
        WITH (
            key_order = 'ent_id, fact_date',
            paths = 'doc.mapped astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
            preagg = basic
        );
    CREATE INDEX preagg_day ON facts USING sift_preagg (ent_id, fact_date, src_id, a1)
        WITH (
            base = col_idx,
            unnest = 'doc.items',
            dims = 'mapped_k1, mapped_k2',
            measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
            element_enum = tag,
            list_lookup = 'ent_id -> ents(id, kind) | dims(ent_kind, k1=k1, k2=k2) -> (mapped_k1, mapped_k2) where COALESCE(subs, ''{}''::integer[]) = ''{}''::integer[] AND mapped_k1 IS NOT NULL bypass doc.mapped',
            granularity = granule
        )
        WHERE deleted_at IS NULL;
    ANALYZE ents, mem1, dims, facts;
END $$;

CREATE PROCEDURE pg_temp.run_stage(p_stage text, p_with_bins bool) LANGUAGE plpgsql AS $$
DECLARE
    bin_cols text := CASE WHEN p_with_bins THEN
        ', count(distinct id) FILTER (WHERE val >= 8.0) AS hi_c, count(distinct id) FILTER (WHERE val < 6.0) AS lo_c'
        ELSE '' END;
    q text := format($q$
        WITH sel_ents AS MATERIALIZED (
            SELECT e.id, e.kind FROM ents e
            WHERE e.id IN (SELECT m.ent_id FROM mem1 m WHERE m.deleted_at IS NULL AND m.scope_id = 1)
        ),
        periods AS (
            SELECT * FROM (VALUES ('p1'), ('p2')) AS p(period)
        ),
        f_rows AS NOT MATERIALIZED (
            SELECT f.id, f.ent_id, f.doc, 'p1'::text AS bucket_period, e.kind AS ent_kind
            FROM facts f JOIN sel_ents e ON e.id = f.ent_id
            WHERE f.deleted_at IS NULL AND f.fact_date >= DATE '2026-11-01' AND f.fact_date <= DATE '2026-11-05'
            UNION ALL
            SELECT f.id, f.ent_id, f.doc, 'p2'::text AS bucket_period, e.kind AS ent_kind
            FROM facts f JOIN sel_ents e ON e.id = f.ent_id
            WHERE f.deleted_at IS NULL AND f.fact_date >= DATE '2026-11-06' AND f.fact_date <= DATE '2026-11-10'
        ),
        mapped_items AS NOT MATERIALIZED (
            SELECT f.id, f.ent_id, f.bucket_period, mi.k1, mi.k2, mi.tag, mi.val
            FROM f_rows f
            INNER JOIN LATERAL (
                SELECT
                    CASE WHEN jsonb_exists(f.doc, 'mapped') THEN it.src_k1 ELSE rm.mapped_k1 END AS k1,
                    CASE WHEN jsonb_exists(f.doc, 'mapped') THEN it.src_k2 ELSE rm.mapped_k2 END AS k2,
                    it.tag, it.val
                FROM LATERAL (
                    SELECT k1 AS src_k1, k2 AS src_k2, tag, val
                    FROM jsonb_to_recordset(f.doc['items']) AS it(k1 text, k2 text, tag text, val float8)
                    WHERE it.val IS NOT NULL
                ) AS it
                LEFT JOIN LATERAL (
                    SELECT mapped_k1, mapped_k2 FROM dims
                    WHERE COALESCE(subs, '{}'::integer[]) = '{}'::integer[]
                      AND mapped_k1 IS NOT NULL
                      AND dims.ent_kind = f.ent_kind
                      AND dims.k1 = it.src_k1
                      AND dims.k2 = it.src_k2
                      AND NOT jsonb_exists(f.doc, 'mapped')
                    LIMIT 1
                ) AS rm ON true
            ) AS mi ON true
        ),
        two_arms AS (
            SELECT id, ent_id, bucket_period, k1, k2, avg(val) AS val,
                count(id) FILTER (WHERE tag = 'pos') AS pos_c,
                count(id) FILTER (WHERE tag = 'neg') AS neg_c,
                count(id) AS items_c
            FROM mapped_items WHERE k1 IS NOT NULL
            GROUP BY id, ent_id, bucket_period, k1, k2
            UNION ALL
            SELECT id, ent_id, bucket_period, k1, NULL::text AS k2, avg(val) AS val,
                count(id) FILTER (WHERE tag = 'pos') AS pos_c,
                count(id) FILTER (WHERE tag = 'neg') AS neg_c,
                count(id) AS items_c
            FROM mapped_items WHERE k1 IS NOT NULL
            GROUP BY id, ent_id, bucket_period, k1
            UNION ALL
            SELECT id, ent_id, bucket_period, NULL::text AS k1, NULL::text AS k2, avg(val) AS val,
                count(id) FILTER (WHERE tag = 'pos') AS pos_c,
                count(id) FILTER (WHERE tag = 'neg') AS neg_c,
                count(id) AS items_c
            FROM mapped_items
            GROUP BY id, ent_id, bucket_period
        )
        SELECT coalesce(k1, 'overall') AS k1, k2, p.period,
            round(avg(val)::numeric, 6) AS avg_val,
            sum(pos_c)::int AS pos_c,
            sum(neg_c)::int AS neg_c,
            sum(items_c)::int AS items_c,
            count(distinct id) AS facts_c,
            count(distinct ent_id) AS ents_c
            %s
        FROM periods p LEFT JOIN two_arms a ON p.period = a.bucket_period
        GROUP BY k1, k2, p.period
        ORDER BY k1, k2 NULLS FIRST, p.period
    $q$, bin_cols);
    j jsonb;
    two_node jsonb;
    diff_cnt int;
BEGIN
    SET LOCAL sift.enable_agg = on;
    EXECUTE 'CREATE TEMP TABLE res_on AS ' || q;
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'CREATE TEMP TABLE res_off AS ' || q;
    SET LOCAL sift.enable_agg = on;

    SELECT count(*) INTO diff_cnt FROM (
        (TABLE res_on EXCEPT ALL TABLE res_off)
        UNION ALL
        (TABLE res_off EXCEPT ALL TABLE res_on)
    ) d;

    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) ' || q INTO j;
    SELECT n INTO two_node
    FROM jsonb_path_query(j, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")') n
    LIMIT 1;

    INSERT INTO results VALUES (
        p_stage,
        diff_cnt = 0,
        coalesce((two_node->>'Stored Preaggregate Arms')::int, 0),
        coalesce((two_node->>'Streamed Arms')::int, 0),
        coalesce((two_node->'Sift'->'Granules'->>'Scanned')::int, 0),
        coalesce((two_node->>'Pre-Aggregated Granules')::int, 0)
    );
    DROP TABLE res_on, res_off;
END $$;

-- 1. Clean k2 IS NULL (each fact has at most one k2 under k1)
INSERT INTO facts (id, ent_id, src_id, fact_date, a1, deleted_at, doc)
SELECT g, ((g - 1) % 200) + 1, 1, DATE '2026-11-01' + (((g - 1) / 200) % 10), 'p0', NULL,
    jsonb_build_object(
        'mapped', true,
        'items', jsonb_build_array(
            CASE WHEN g % 3 = 0
                 THEN jsonb_build_object('k1', 'c1', 'k2', NULL, 'tag', 'neg', 'val', 4.5)
                 ELSE jsonb_build_object('k1', 'c1', 'k2', 's1', 'tag', 'pos', 'val', 8.5)
            END,
            jsonb_build_object('k1', 'c2', 'k2', 's1', 'tag', 'pos', 'val', 7.0)
        )
    )
FROM generate_series(1, 10000) g;
CALL pg_temp.build_indexes();
CALL pg_temp.run_stage('1_clean_null_sub', true);

-- 2. Same-fact mixed (k1='c1', k2='s1', 8.5) + (k1='c1', k2=NULL, 4.5), plus multi-k2 non-null
TRUNCATE facts;
INSERT INTO facts (id, ent_id, src_id, fact_date, a1, deleted_at, doc)
SELECT g, ((g - 1) % 200) + 1, 1, DATE '2026-11-01' + (((g - 1) / 200) % 10), 'p' || (g % 2), NULL,
    jsonb_build_object(
        'mapped', true,
        'items', jsonb_build_array(
            jsonb_build_object('k1', 'c1', 'k2', 's1', 'tag', 'pos', 'val', 8.5),
            jsonb_build_object('k1', 'c1', 'k2', CASE WHEN g % 7 = 0 THEN NULL ELSE 's2' END, 'tag', 'neg', 'val', 4.5),
            jsonb_build_object('k1', 'c2', 'k2', 's1', 'tag', 'pos', 'val', 7.0)
        )
    )
FROM generate_series(1, 10000) g;
CALL pg_temp.build_indexes();
CALL pg_temp.run_stage('2_mixed_same_fact', true);

-- 3 & 4. Ambiguous bin overlap (same cell has both multi-k2 low-val fact and high-val fact: 0 < b < N1)
TRUNCATE facts;
INSERT INTO facts (id, ent_id, src_id, fact_date, a1, deleted_at, doc)
SELECT g, ((g - 1) % 200) + 1, 1, DATE '2026-11-01' + (((g - 1) / 200) % 10), 'p0', NULL,
    jsonb_build_object(
        'mapped', true,
        'items', CASE WHEN (g / 2000) % 2 = 0 THEN
            jsonb_build_array(
                jsonb_build_object('k1', 'c1', 'k2', 's1', 'tag', 'neg', 'val', 5.0),
                jsonb_build_object('k1', 'c1', 'k2', NULL, 'tag', 'neg', 'val', 4.0)
            )
        ELSE
            jsonb_build_array(
                jsonb_build_object('k1', 'c1', 'k2', 's1', 'tag', 'pos', 'val', 8.5),
                jsonb_build_object('k1', 'c1', 'k2', 's2', 'tag', 'pos', 'val', 8.5)
            )
        END
    )
FROM generate_series(1, 10000) g;
CALL pg_temp.build_indexes();
CALL pg_temp.run_stage('3_ambiguous_bin_overlap', true);
CALL pg_temp.run_stage('4_ambiguous_no_bins', false);

SELECT stage,
       parity_ok,
       stored_arms,
       streamed_arms,
       scanned_grans = 0 AS zero_raw_scan,
       preagg_grans > 0 AS used_preagg
FROM results
ORDER BY stage;

DROP PROCEDURE pg_temp.run_stage(text, bool);
DROP PROCEDURE pg_temp.build_indexes();
DROP TABLE results, facts, dims, mem1, ents;
