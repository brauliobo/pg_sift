-- Red regression test: src/agg/two/disjoint.c:sift_two_arm_cost() (L671-682)
-- discounts TWO_ARM_STORED by only cp->path.rows * cpu_tuple_cost * (0.5 + 0.5 * stored),
-- leaving a 1-arm stored Sift Two-Level Aggregate within PostgreSQL's 1% fuzz
-- factor (PG_COST_FUZZ = 1.01) of single-level Sift Aggregate + PG HashAggregate.
-- PostgreSQL's add_path() discards Sift Two-Level Aggregate with:
--   Sift Refusal: two_level [cost] — equal within PostgreSQL's fuzz factor of 1%
-- forcing raw single-level Sift Aggregate + PG HashAggregate with 0 stored preagg use!
--
-- Expected today (17f53add26):
--   - selective_1arm_mapped_cal (1-arm mapped rollup on selective ents): FAILS
--     (two_level refused on 1% fuzz; Stored Preaggregate Arms=0; parity passes).
--   - selective_1arm_unmapped_cal (1-arm unmapped overall rollup on selective ents):
--     FAILS (two_level refused on 1% fuzz; Stored Preaggregate Arms=0; parity passes).
-- Expected after fix: BOTH choose Custom Scan (Sift Two-Level Aggregate) with
--   Stored Preaggregate Arms=1, Pre-Aggregated Granules>=1, Intermediate Groups=0,
--   and exact bidirectional EXCEPT ALL parity vs sift-off.

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET client_min_messages = warning;
SET sift.progress_notices = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE ents (
    id int PRIMARY KEY,
    kind text NOT NULL,
    region text NOT NULL
);
INSERT INTO ents
SELECT g, 't' || (g % 3), CASE WHEN g <= 10 THEN 'R1' ELSE 'R2' END
FROM generate_series(1, 1000) g;
CREATE INDEX ents_col ON ents USING sift_col (id, kind) WITH (track_changes = id);

CREATE TABLE maps (
    id int PRIMARY KEY,
    kind text NOT NULL,
    k1 text NOT NULL,
    k2 text NOT NULL,
    out_k1 text,
    out_k2 text,
    scopes int[]
);
INSERT INTO maps (id, kind, k1, k2, out_k1, out_k2, scopes)
SELECT row_number() OVER (), 't' || k, 'a' || a, 'b' || b, 'ok1_' || a, 'ok2_' || b, '{}'::int[]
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
    ((g - 1) % 1000) + 1,
    date '2022-01-01' + ((g * 17) % 1800),
    NULL,
    jsonb_build_object(
        'items', jsonb_build_array(
            jsonb_build_object('k1', 'a' || ((g % 3) + 1), 'k2', 'b' || ((g % 3) + 1),
                               'tag', CASE g % 3 WHEN 0 THEN 'p' WHEN 1 THEN 'q' ELSE 'r' END,
                               'val', ((g % 10) + 1)::float8),
            jsonb_build_object('k1', 'a' || (((g + 1) % 3) + 1), 'k2', 'b' || (((g + 2) % 3) + 1),
                               'tag', CASE (g + 1) % 3 WHEN 0 THEN 'p' WHEN 1 THEN 'q' ELSE 'r' END,
                               'val', (((g + 3) % 10) + 1)::float8)
        )
    )
FROM generate_series(1, 40000) g;

CREATE TABLE members (
    group_id int NOT NULL,
    entity_id int NOT NULL,
    PRIMARY KEY (group_id, entity_id)
);
INSERT INTO members SELECT 1, g FROM generate_series(1, 10) g;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, deleted_at, doc)
WITH (
    key_order = 'entity_id, ts',
    paths = 'doc.mapped astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
    preagg = 'off'
);

CREATE INDEX facts_scope ON facts USING sift_scope (entity_id, ts)
WITH (base = 'facts_col', pairs = 'members(entity_id, group_id) using members_pkey');

CREATE INDEX preagg_month ON facts USING sift_preagg (entity_id, date_trunc('month'::text, ts::timestamp without time zone))
WITH (
    base = facts_col, unnest = 'doc.items', dims = 'out_k1, out_k2',
    measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
    element_enum = tag,
    list_lookup = 'entity_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(scopes, ''{}''::integer[]) = ''{}''::integer[] AND out_k1 IS NOT NULL bypass doc.mapped',
    granularity = part
) WHERE deleted_at IS NULL;

ANALYZE ents, maps, facts;

CREATE FUNCTION pg_temp.check_single_arm(label text, mapped boolean, ent_pred text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    q text;
    plan_j jsonb;
    plan_txt text;
    has_two boolean;
    stored_arms int;
    preagg_grans int;
    interm_groups int;
    cost_on numeric;
    cost_off numeric;
    diff_cnt int;
BEGIN
    IF mapped THEN
        q := format($q$
            WITH ents_sel AS MATERIALIZED (
                SELECT id, kind FROM ents WHERE %s
            ),
            periods AS (
                SELECT * FROM (VALUES ('cur'), ('prev')) AS p(period)
            ),
            base AS NOT MATERIALIZED (
                SELECT f.id, f.entity_id, f.doc, e.kind, 'cur'::text AS bp
                FROM facts f JOIN ents_sel e ON e.id = f.entity_id
                WHERE f.deleted_at IS NULL AND f.ts >= DATE '2026-08-01' AND f.ts <= DATE '2026-08-31'
                UNION ALL
                SELECT f.id, f.entity_id, f.doc, e.kind, 'prev'::text AS bp
                FROM facts f JOIN ents_sel e ON e.id = f.entity_id
                WHERE f.deleted_at IS NULL AND f.ts >= DATE '2026-07-01' AND f.ts <= DATE '2026-07-31'
            ),
            mapped_rows AS NOT MATERIALIZED (
                SELECT b.id, b.entity_id, b.bp, mo.out_k1, mo.out_k2, mo.tag, mo.val
                FROM base b
                JOIN LATERAL (
                    SELECT CASE WHEN jsonb_exists(b.doc, 'mapped') THEN it.k1 ELSE rm.out_k1 END AS out_k1,
                           CASE WHEN jsonb_exists(b.doc, 'mapped') THEN it.k2 ELSE rm.out_k2 END AS out_k2,
                           it.tag, it.val
                    FROM LATERAL (
                        SELECT k1, k2, tag, val
                        FROM jsonb_to_recordset(b.doc['items']) AS it(k1 text, k2 text, tag text, val float8)
                        WHERE it.val IS NOT NULL
                    ) it
                    LEFT JOIN LATERAL (
                        SELECT out_k1, out_k2 FROM maps
                        WHERE COALESCE(scopes, '{}'::int[]) = '{}'::int[]
                          AND out_k1 IS NOT NULL
                          AND maps.kind = b.kind AND maps.k1 = it.k1 AND maps.k2 = it.k2
                          AND NOT jsonb_exists(b.doc, 'mapped')
                        LIMIT 1
                    ) rm ON true
                ) mo ON true
            ),
            inner_agg AS (
                SELECT id, entity_id, bp, out_k1, out_k2,
                       avg(val) AS val,
                       count(id) FILTER (WHERE tag = 'p') AS p_cnt,
                       count(id) AS n_cnt
                FROM mapped_rows WHERE out_k1 IS NOT NULL AND out_k2 IS NOT NULL
                GROUP BY id, entity_id, bp, out_k1, out_k2
            )
            SELECT coalesce(a.out_k1, 'all') AS k1, a.out_k2 AS k2, p.period,
                   round(avg(a.val)::numeric, 6) AS avg_v,
                   sum(a.p_cnt)::bigint AS sum_p,
                   sum(a.n_cnt)::bigint AS sum_n,
                   count(DISTINCT a.id)::bigint AS n_facts,
                   count(DISTINCT a.entity_id)::bigint AS n_ents,
                   count(DISTINCT a.id) FILTER (WHERE a.val >= 8.0)::bigint AS hi_facts,
                   count(DISTINCT a.id) FILTER (WHERE a.val < 6.0)::bigint AS lo_facts
            FROM periods p LEFT JOIN inner_agg a ON p.period = a.bp
            GROUP BY a.out_k1, a.out_k2, p.period
            ORDER BY 1, 2 NULLS FIRST, 3
        $q$, ent_pred);
    ELSE
        q := format($q$
            WITH ents_sel AS MATERIALIZED (
                SELECT id, kind FROM ents WHERE %s
            ),
            periods AS (
                SELECT * FROM (VALUES ('cur'), ('prev')) AS p(period)
            ),
            base AS NOT MATERIALIZED (
                SELECT f.id, f.entity_id, f.doc, 'cur'::text AS bp
                FROM facts f JOIN ents_sel e ON e.id = f.entity_id
                WHERE f.deleted_at IS NULL AND f.ts >= DATE '2026-08-01' AND f.ts <= DATE '2026-08-31'
                UNION ALL
                SELECT f.id, f.entity_id, f.doc, 'prev'::text AS bp
                FROM facts f JOIN ents_sel e ON e.id = f.entity_id
                WHERE f.deleted_at IS NULL AND f.ts >= DATE '2026-07-01' AND f.ts <= DATE '2026-07-31'
            ),
            inner_agg AS (
                SELECT b.id, b.entity_id, b.bp,
                       NULL::text AS out_k1, NULL::text AS out_k2,
                       avg(it.val) AS val,
                       count(b.id) FILTER (WHERE it.tag = 'p') AS p_cnt,
                       count(b.id) AS n_cnt
                FROM base b
                JOIN LATERAL (
                    SELECT tag, val
                    FROM jsonb_to_recordset(b.doc['items']) AS it(k1 text, k2 text, tag text, val float8)
                    WHERE it.val IS NOT NULL
                ) it ON true
                GROUP BY b.id, b.entity_id, b.bp
            )
            SELECT coalesce(a.out_k1, 'all') AS k1, a.out_k2 AS k2, p.period,
                   round(avg(a.val)::numeric, 6) AS avg_v,
                   sum(a.p_cnt)::bigint AS sum_p,
                   sum(a.n_cnt)::bigint AS sum_n,
                   count(DISTINCT a.id)::bigint AS n_facts,
                   count(DISTINCT a.entity_id)::bigint AS n_ents,
                   count(DISTINCT a.id) FILTER (WHERE a.val >= 8.0)::bigint AS hi_facts,
                   count(DISTINCT a.id) FILTER (WHERE a.val < 6.0)::bigint AS lo_facts
            FROM periods p LEFT JOIN inner_agg a ON p.period = a.bp
            GROUP BY a.out_k1, a.out_k2, p.period
            ORDER BY 1, 2 NULLS FIRST, 3
        $q$, ent_pred);
    END IF;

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

    PERFORM set_config('sift.explain_refusals', 'on', true);
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO plan_j;
    plan_txt := plan_j::text;
    has_two := position('Sift Two-Level Aggregate' in plan_txt) > 0;
    stored_arms := COALESCE((SELECT (regexp_match(plan_txt, '"Stored Preaggregate Arms": ([0-9]+)'))[1]::int), 0);
    preagg_grans := COALESCE((SELECT (regexp_match(plan_txt, '"Pre-Aggregated Granules": ([0-9]+)'))[1]::int), 0);
    interm_groups := COALESCE((SELECT (regexp_match(plan_txt, '"Intermediate Groups": ([0-9]+)'))[1]::int), -1);

    RAISE NOTICE '[%] has_two=%, stored_arms=%, preagg_grans=%, interm_groups=%',
        label, has_two, stored_arms, preagg_grans, interm_groups;

    IF NOT has_two OR stored_arms < 1 OR preagg_grans < 1 OR interm_groups <> 0 THEN
        RAISE EXCEPTION '[%] TWO_LEVEL LOST ON COST/FUZZ: has_two=%, stored_arms=%, preagg_grans=%, interm_groups=%',
            label, has_two, stored_arms, preagg_grans, interm_groups;
    END IF;

    cost_on := (plan_j->0->'Plan'->>'Total Cost')::numeric;
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO plan_j;
    PERFORM set_config('sift.enable_agg', 'on', true);
    cost_off := (plan_j->0->'Plan'->>'Total Cost')::numeric;
    IF cost_on * 1.01 >= cost_off THEN
        RAISE EXCEPTION '[%] COST MARGIN <= 1%%: sift_cost=%, pg_cost=%', label, cost_on, cost_off;
    END IF;
END;
$$;

SET client_min_messages = notice;
SELECT pg_temp.check_single_arm('wide_1arm_unmapped_cal_control', false, 'id <= 800');
SELECT pg_temp.check_single_arm('selective_1arm_mapped_cal', true, 'region = ''R1''');
SELECT pg_temp.check_single_arm('selective_1arm_unmapped_cal', false, 'region = ''R1''');
SELECT pg_temp.check_single_arm('routed_1arm_mapped_cal', true, 'id IN (SELECT entity_id FROM members WHERE group_id = 1)');


DROP TABLE facts, maps, members, ents;
DROP EXTENSION pg_sift;
