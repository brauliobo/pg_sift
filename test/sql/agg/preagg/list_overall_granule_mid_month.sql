-- Unmapped mid-month overall rollups over a granularity=granule list_lookup
-- sift_preagg are eligible whether or not the list_lookup has a where clause
-- on lookup columns, matching the granularity=part path: the per-fact overall
-- rollup cube contains every fact regardless of lookup where filtering, so
-- exact EXCEPT ALL parity holds before and after NULL edits on lookup rows.

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE ents (
    id int PRIMARY KEY,
    kind text NOT NULL
);
INSERT INTO ents SELECT g, 't' || (g % 3) FROM generate_series(1, 200) g;
CREATE INDEX ents_col ON ents USING sift_col (id, kind) WITH (track_changes = id);

CREATE TABLE maps (
    id int PRIMARY KEY,
    kind text NOT NULL,
    k1 text NOT NULL,
    k2 text NOT NULL,
    out_k1 text,
    out_k2 text
);
INSERT INTO maps (id, kind, k1, k2, out_k1, out_k2)
SELECT row_number() OVER (), 't' || k, 'a' || a, 'b' || b, 'ok1_' || a, 'ok2_' || b
FROM generate_series(0, 2) k, generate_series(1, 3) a, generate_series(1, 3) b;
CREATE INDEX maps_col ON maps USING sift_col (id) WITH (track_changes = id);

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz,
    doc jsonb NOT NULL
);
INSERT INTO facts (id, entity_id, ts, deleted_at, doc)
SELECT
    g,
    ((g - 1) % 200) + 1,
    date '2026-01-01' + ((g * 3) % 180),
    NULL,
    jsonb_build_object(
        'items', jsonb_build_array(
            jsonb_build_object('k1', 'a' || ((g % 3) + 1), 'k2', 'b' || ((g % 3) + 1),
                               'tag', CASE g % 3 WHEN 0 THEN 'p' WHEN 1 THEN 'q' ELSE 'r' END,
                               'val', ((g % 10) + 1)::float8),
            jsonb_build_object('k1', 'a' || (((g + 1) % 3) + 1), 'k2', 'b' || (((g + 1) % 3) + 1),
                               'tag', CASE (g + 1) % 3 WHEN 0 THEN 'p' WHEN 1 THEN 'q' ELSE 'r' END,
                               'val', (((g + 2) % 10) + 1)::float8)
        )
    )
FROM generate_series(1, 24000) g;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, deleted_at, doc)
WITH (
    key_order = 'entity_id, ts',
    paths = 'doc.mapped astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
    preagg = 'off'
);

CREATE INDEX preagg_day_filtered ON facts USING sift_preagg (entity_id, ts)
WITH (
    base = facts_col, unnest = 'doc.items', dims = 'out_k1, out_k2',
    measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
    element_enum = tag,
    list_lookup = 'entity_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where out_k1 IS NOT NULL bypass doc.mapped',
    granularity = granule
) WHERE deleted_at IS NULL;

ANALYZE ents, maps, facts;

CREATE FUNCTION pg_temp.check_overall(
    label text, expect_stored boolean, c1 text, c2 text
) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    q text;
    plan_j jsonb;
    plan_txt text;
    stored_arms int;
    preagg_grans int;
    interm_groups int;
    diff_cnt int;
BEGIN
    q := format($q$
        WITH ents_sel AS MATERIALIZED (SELECT id, kind FROM ents WHERE id <= 120),
        base AS NOT MATERIALIZED (
            SELECT f.id, f.entity_id, f.doc, e.kind, 'cur'::text AS bp
            FROM facts f JOIN ents_sel e ON e.id = f.entity_id
            WHERE f.deleted_at IS NULL AND f.ts >= %L::date AND f.ts <= %L::date
        ),
        inner_agg AS (
            SELECT b.id, b.entity_id, b.bp,
                   avg(it.val) AS val,
                   count(b.id) FILTER (WHERE it.tag = 'p') AS p_cnt,
                   count(b.id) FILTER (WHERE it.tag = 'q') AS q_cnt,
                   count(b.id) FILTER (WHERE it.tag = 'r') AS r_cnt,
                   count(b.id) AS n_cnt
            FROM base b
            JOIN LATERAL (
                SELECT tag, val
                FROM jsonb_to_recordset(b.doc['items']) AS it(k1 text, k2 text, tag text, val float8)
                WHERE it.val IS NOT NULL
            ) it ON true
            GROUP BY b.id, b.entity_id, b.bp
        )
        SELECT a.bp AS period,
               round(avg(a.val)::numeric, 6) AS avg_v,
               sum(a.p_cnt)::bigint AS sum_p,
               sum(a.q_cnt)::bigint AS sum_q,
               sum(a.r_cnt)::bigint AS sum_r,
               sum(a.n_cnt)::bigint AS sum_n,
               count(DISTINCT a.id)::bigint AS n_facts,
               count(DISTINCT a.entity_id)::bigint AS n_ents,
               count(DISTINCT a.id) FILTER (WHERE a.val >= 8.0)::bigint AS hi_facts,
               count(DISTINCT a.id) FILTER (WHERE a.val < 6.0)::bigint AS lo_facts
        FROM inner_agg a
        GROUP BY a.bp
        ORDER BY 1
    $q$, c1, c2);

    EXECUTE format('CREATE TEMP TABLE pg_temp.res_on ON COMMIT DROP AS %s', q);
    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    EXECUTE format('CREATE TEMP TABLE pg_temp.res_off ON COMMIT DROP AS %s', q);
    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM pg_temp.res_on EXCEPT ALL SELECT * FROM pg_temp.res_off)
        UNION ALL
        (SELECT * FROM pg_temp.res_off EXCEPT ALL SELECT * FROM pg_temp.res_on)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION '[%] PARITY MISMATCH: % differing rows', label, diff_cnt;
    END IF;
    DROP TABLE pg_temp.res_on, pg_temp.res_off;

    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO plan_j;
    plan_txt := plan_j::text;
    stored_arms := COALESCE((SELECT (regexp_match(plan_txt, '"Stored Preaggregate Arms": ([0-9]+)'))[1]::int), 0);
    preagg_grans := COALESCE((SELECT (regexp_match(plan_txt, '"Pre-Aggregated Granules": ([0-9]+)'))[1]::int), 0);
    interm_groups := COALESCE((SELECT (regexp_match(plan_txt, '"Intermediate Groups": ([0-9]+)'))[1]::int), -1);

    IF expect_stored THEN
        IF stored_arms < 1 OR preagg_grans < 1 OR interm_groups <> 0 THEN
            RAISE EXCEPTION '[%] EXPECTED STORED GRANULE PREAGG: stored_arms=%, preagg_grans=%, interm_groups=%',
                label, stored_arms, preagg_grans, interm_groups;
        END IF;
        RETURN format('%s: stored_arms=%s preagg_grans_pos=%s interm_groups=%s parity=ok',
                      label, stored_arms, (preagg_grans >= 1), interm_groups);
    END IF;
    IF stored_arms <> 0 OR preagg_grans <> 0 THEN
        RAISE EXCEPTION '[%] UNEXPECTED STORED GRANULE PREAGG: stored_arms=%, preagg_grans=%, interm_groups=%',
            label, stored_arms, preagg_grans, interm_groups;
    END IF;
    RETURN format('%s: stored_arms=%s preagg_grans_pos=%s parity=ok',
                  label, stored_arms, (preagg_grans >= 1));
END;
$$;

-- With lookup where clause: overall rollup cube is independent of lookup where
-- filtering, so granule preagg serves mid-month unmapped overall before and after NULL edit.
SELECT pg_temp.check_overall('filtered_clean_mid', true, '2026-03-10', '2026-04-09');
UPDATE maps SET out_k1 = NULL WHERE k1 = 'a1';
SELECT pg_temp.check_overall('filtered_null_edit_mid', true, '2026-03-10', '2026-04-09');

-- Without lookup where clause: element membership is independent of lookup rows,
-- so granule preagg serves mid-month unmapped overall before and after NULL edit.
DROP INDEX preagg_day_filtered;
CREATE INDEX preagg_day_unfiltered ON facts USING sift_preagg (entity_id, ts)
WITH (
    base = facts_col, unnest = 'doc.items', dims = 'out_k1, out_k2',
    measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
    element_enum = tag,
    list_lookup = 'entity_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) bypass doc.mapped',
    granularity = granule
) WHERE deleted_at IS NULL;

SELECT pg_temp.check_overall('unfiltered_clean_mid', true, '2026-03-10', '2026-04-09');
UPDATE maps SET out_k1 = NULL WHERE k1 = 'a2';
SELECT pg_temp.check_overall('unfiltered_null_edit_mid', true, '2026-03-10', '2026-04-09');

DROP TABLE facts, maps, ents;
DROP EXTENSION pg_sift;
