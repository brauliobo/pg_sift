\set ON_ERROR_STOP 1
\pset pager off

-- Correlated B-tree IndexScan probe with a selective post-index filter.
-- When the table is physically clustered on the indexed key (correlation ~ 1.0),
-- PostgreSQL's cost_index() blends sequential and random page cost via
-- correlation^2. plan_probe_fetch_rows() estimates pre-filter fetched rows from
-- the index qual selectivity (pg_statistic ndistinct * reltuples) instead of
-- inverting scan->total_cost by random_page_cost.

SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET effective_cache_size = '4GB';

CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
-- preagg=basic is F2-only (306b1757e0).
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE cbp_ents (
    id int PRIMARY KEY,
    attr text NOT NULL
);
INSERT INTO cbp_ents
SELECT g, 'a' || (g % 10)
FROM generate_series(1, 200) g;

CREATE TABLE cbp_mem1 (
    entity_id int NOT NULL,
    scope_id int NOT NULL,
    deleted_at timestamp
);
INSERT INTO cbp_mem1
SELECT g, CASE WHEN g <= 10 THEN 1 ELSE 2 END, NULL
FROM generate_series(1, 200) g;
CREATE INDEX cbp_mem1_active_idx ON cbp_mem1 (scope_id, entity_id) WHERE deleted_at IS NULL;

CREATE TABLE cbp_maps (
    dim_a int NOT NULL,
    raw_key text NOT NULL,
    out_k1 text NOT NULL,
    out_k2 text
);
INSERT INTO cbp_maps VALUES
    (1, 'm_a', 'k1_a', NULL),
    (1, 'm_b', 'k1_b', 'k2_1'),
    (2, 'm_a', 'k1_a', NULL),
    (2, 'm_c', 'k1_c', 'k2_2');

CREATE TABLE cbp_facts (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    dim_a int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamp,
    pad text NOT NULL,
    doc jsonb NOT NULL
);

INSERT INTO cbp_facts
SELECT
    (e - 1) * 1000 + n AS id,
    e AS entity_id,
    1 + ((e + n) % 2) AS dim_a,
    DATE '2021-01-01' + (((n - 1) * 1825) / 1000) AS ts,
    NULL,
    repeat('x', 80) AS pad,
    jsonb_build_object(
        'm_a', 5.0 + ((e + n) % 6),
        'm_b', 4.0 + ((e * 3 + n) % 7),
        'm_c', 6.0 + ((e + n * 2) % 5)
    ) AS doc
FROM generate_series(1, 200) e
CROSS JOIN generate_series(1, 1000) n;

CREATE INDEX cbp_facts_ent_idx ON cbp_facts (entity_id);
CREATE INDEX cbp_facts_col ON cbp_facts USING sift_col (id, entity_id, dim_a, ts, deleted_at, doc)
    WITH (key_order='entity_id, ts', paths='doc.* float8', preagg=basic);
CREATE INDEX cbp_scope_a ON cbp_facts USING sift_scope (entity_id, ts)
    WITH (base=cbp_facts_col, pairs='cbp_mem1(entity_id, scope_id) using cbp_mem1_active_idx', dims='dim_a', measures='doc.*: [6.0, 8.0]')
    WHERE deleted_at IS NULL;

ANALYZE cbp_ents;
ANALYZE cbp_mem1;
ANALYZE cbp_maps;
ANALYZE cbp_facts;

SELECT correlation >= 0.98 AS is_correlated
FROM pg_stats
WHERE tablename = 'cbp_facts' AND attname = 'entity_id';

DO $$
DECLARE
    q text := $q$
        WITH picked AS MATERIALIZED (
            SELECT id, attr FROM cbp_ents
            WHERE id IN (SELECT entity_id FROM cbp_mem1 WHERE deleted_at IS NULL AND scope_id = 1)
        ),
        u AS NOT MATERIALIZED (
            SELECT f.id, f.entity_id, f.dim_a, f.doc, 'p1'::text AS per, p.attr
            FROM cbp_facts f JOIN picked p ON p.id = f.entity_id
            WHERE f.deleted_at IS NULL AND f.ts >= DATE '2025-08-15' AND f.ts <= DATE '2025-09-14'
            UNION ALL
            SELECT f.id, f.entity_id, f.dim_a, f.doc, 'p0'::text AS per, p.attr
            FROM cbp_facts f JOIN picked p ON p.id = f.entity_id
            WHERE f.deleted_at IS NULL AND f.ts >= DATE '2024-08-15' AND f.ts <= DATE '2024-09-14'
        )
        SELECT
            coalesce(m.out_k1, split_part(e.key, '_', 1)) AS k1,
            CASE WHEN m.out_k1 IS NOT NULL THEN nullif(m.out_k2, '') ELSE nullif(split_part(e.key, '_', 2), '') END AS k2,
            u.per,
            u.attr,
            round(avg((e.value #>> '{}')::float8)::numeric, 6) AS avg_v,
            count(DISTINCT u.id) AS cnt_id,
            count(DISTINCT u.entity_id) AS cnt_ent,
            count(DISTINCT u.id) FILTER (WHERE (e.value #>> '{}')::float8 >= 8.0) AS b_hi,
            count(DISTINCT u.id) FILTER (WHERE (e.value #>> '{}')::float8 < 6.0) AS b_lo,
            count(DISTINCT u.id) FILTER (WHERE (e.value #>> '{}')::float8 > 6.0 AND (e.value #>> '{}')::float8 < 8.0) AS b_mid,
            count(DISTINCT u.id) FILTER (WHERE (e.value #>> '{}')::float8 <= 6.0) AS b_le
        FROM u
        CROSS JOIN LATERAL jsonb_each(u.doc) e(key, value)
        LEFT JOIN cbp_maps m ON m.dim_a = u.dim_a AND m.raw_key = e.key
        GROUP BY 1, 2, 3, 4
    $q$;
    diff_cnt int;
    used_single boolean;
    sc double precision;
    nc double precision;
BEGIN
    CREATE TEMP TABLE r_on AS SELECT ''::text AS row_j WHERE false;
    CREATE TEMP TABLE r_off AS SELECT ''::text AS row_j WHERE false;

    EXECUTE 'INSERT INTO r_on SELECT to_jsonb(t)::text FROM (' || q || ') t';
    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    EXECUTE 'INSERT INTO r_off SELECT to_jsonb(t)::text FROM (' || q || ') t';
    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT row_j FROM r_on EXCEPT ALL SELECT row_j FROM r_off)
        UNION ALL
        (SELECT row_j FROM r_off EXCEPT ALL SELECT row_j FROM r_on)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'parity mismatch: % differing rows', diff_cnt;
    END IF;

    SELECT used, scan_cost, normal_cost INTO used_single, sc, nc
    FROM sift.explain_why(q)
    WHERE arm = 'single';

    IF used_single IS DISTINCT FROM true OR sc IS NULL OR nc IS NULL OR nc <= sc THEN
        RAISE EXCEPTION 'correlated probe not selected: used=% scan_cost=% normal_cost=%', used_single, sc, nc;
    END IF;
    RAISE NOTICE 'correlated_btree_probe ok: diff=% used=% normal_gt_scan=%', diff_cnt, used_single, (nc > sc);
END $$;

DROP TABLE cbp_facts, cbp_maps, cbp_mem1, cbp_ents CASCADE;
DROP EXTENSION pg_sift;
