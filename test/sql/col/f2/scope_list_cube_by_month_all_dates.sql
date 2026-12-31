-- Two-level SLC1 list-cube Sift Scope Summary for monthly time-series rollups
-- joining all_dates on BOTH (period, date), for unfiltered two-scope group
-- queries and filtered MATERIALIZED member CTE queries, with both 1-year and
-- day-shift intervals and empty months.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.test_create_format1 = off;
SET TimeZone = 'UTC';

CREATE TABLE members (
    member_id int PRIMARY KEY,
    label text NOT NULL,
    etype text NOT NULL,
    attr text NOT NULL
) WITH (autovacuum_enabled = false);
CREATE INDEX members_journal ON members USING sift_col (member_id) WITH (track_changes = 'member_id');

CREATE TABLE groups (
    group_id int NOT NULL,
    member_id int NOT NULL,
    removed_at timestamp
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX groups_active_idx
    ON groups (group_id, member_id)
    WHERE removed_at IS NULL;
CREATE INDEX groups_mem_grp_idx
    ON groups (member_id, group_id)
    WHERE removed_at IS NULL;

CREATE TABLE pairs (
    parent_id int NOT NULL,
    member_id int,
    group_id int,
    removed_at timestamp
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX pairs_mem_idx
    ON pairs (member_id, parent_id)
    WHERE removed_at IS NULL AND member_id IS NOT NULL;
CREATE UNIQUE INDEX pairs_grp_idx
    ON pairs (group_id, parent_id)
    WHERE removed_at IS NULL AND group_id IS NOT NULL;

CREATE TABLE item_map (
    id int PRIMARY KEY,
    etype text,
    cat text,
    sub text,
    mapped_cat text,
    mapped_sub text,
    scope_ids int[]
) WITH (autovacuum_enabled = false);
CREATE INDEX item_map_key ON item_map (etype, cat, sub);
CREATE INDEX item_map_journal ON item_map USING sift_col (id) WITH (track_changes = 'id');

CREATE TABLE facts (
    id int PRIMARY KEY,
    member_id int NOT NULL,
    event_date date NOT NULL,
    removed_at timestamp,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO members (member_id, label, etype, attr)
SELECT
    g,
    'M-' || g,
    CASE WHEN g % 2 = 0 THEN 'type_a' ELSE 'type_b' END,
    CASE WHEN g % 3 = 0 THEN 'A' ELSE 'B' END
FROM generate_series(1, 40) g;

INSERT INTO groups (group_id, member_id, removed_at)
SELECT CASE WHEN g <= 20 THEN 10 ELSE 20 END, g, NULL
FROM generate_series(1, 40) g;

INSERT INTO pairs (parent_id, member_id, group_id, removed_at)
SELECT 100, NULL::int, 10, NULL::timestamp
UNION ALL
SELECT 100, g, NULL::int, NULL::timestamp
FROM generate_series(21, 30) g;

INSERT INTO item_map (id, etype, cat, sub, mapped_cat, mapped_sub, scope_ids) VALUES
    (1, 'type_a', 'C0', 'S0', 'M0', 'MS0', NULL),
    (2, 'type_a', 'C1', 'S1', 'M0', 'MS0', '{}'),
    (3, 'type_a', 'C2', 'S2', 'M1', 'MS1', '{}'),
    (4, 'type_a', 'C3', 'S0', 'EXCL', 'EXCL', '{1}'),
    (5, 'type_b', 'C0', 'S0', 'M2', 'MS2', '{}'),
    (6, 'type_b', 'C1', 'S1', 'M2', 'MS2', NULL),
    (7, 'type_b', 'C2', 'S2', 'M1', 'MS1', '{}');

-- 600 facts in 2024-11-01..2024-12-31 and 2025-11-01..2025-12-31 (none in Oct).
INSERT INTO facts (id, member_id, event_date, removed_at, doc)
SELECT
    g,
    1 + (g % 40),
    CASE WHEN g <= 300
        THEN DATE '2025-11-01' + (g % 61)
        ELSE DATE '2024-11-01' + (g % 61)
    END,
    NULL,
    CASE WHEN g % 5 = 0 THEN '{"bypass": true}'::jsonb ELSE '{}'::jsonb END ||
    jsonb_build_object(
        'items', jsonb_build_array(
            jsonb_build_object(
                'cat', 'C' || (g % 4),
                'sub', 'S' || (g % 3),
                'tag', CASE WHEN g % 3 = 0 THEN 'pos' WHEN g % 3 = 1 THEN 'neg' ELSE 'neu' END,
                'score', round((5.0 + (g % 50) / 10.0)::numeric, 1)
            ),
            jsonb_build_object(
                'cat', 'C' || ((g + 1) % 4),
                'sub', 'S' || ((g + 1) % 3),
                'tag', 'pos',
                'score', round((6.0 + (g % 40) / 10.0)::numeric, 1)
            )
        )
    )
FROM generate_series(1, 600) g;

VACUUM (FREEZE, ANALYZE) members, groups, pairs, item_map, facts;

SELECT $$doc.items: member_id -> members(member_id, etype) | item_map(etype, cat=cat, sub=sub) -> (mapped_cat, mapped_sub) where COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND mapped_cat IS NOT NULL bypass doc.bypass$$ AS lookup \gset

CREATE INDEX facts_col ON facts USING sift_col (
    id, member_id, event_date, removed_at, doc
) WITH (
    key_order = 'member_id, event_date',
    paths = 'doc.bypass astext, doc.items[]{cat astext, sub astext, tag astext, score float8}',
    preagg = basic
);

CREATE INDEX facts_scope_group_list ON facts USING sift_scope (member_id, event_date) WITH (
    base = facts_col,
    pairs = 'groups(member_id, group_id) using groups_active_idx',
    measures = 'doc.items[].score: [6.0, 8.0]',
    list_lookup = :'lookup'
) WHERE removed_at IS NULL;

CREATE INDEX facts_scope_parent ON facts USING sift_scope (member_id, event_date) WITH (
    base = facts_col,
    pairs = 'pairs(member_id, parent_id) using pairs_mem_idx | pairs(group_id, parent_id) using pairs_grp_idx via groups(group_id, member_id) using groups_active_idx',
    measures = 'doc.items[].score: [6.0, 8.0]'
) WHERE removed_at IS NULL;

ANALYZE members, groups, pairs, item_map, facts;

CREATE FUNCTION check_case(label text, q text)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    p jsonb;
    d1 bigint;
    d2 bigint;
    n_sum int;
    n_src int;
    n_stored int;
    n_raw int;
BEGIN
    PERFORM set_config('sift.agg_scope', 'off', true);
    EXECUTE 'CREATE TEMP TABLE _ref_res AS ' || q;

    PERFORM set_config('sift.agg_scope', 'on', true);
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE _sift_res AS ' || q INTO j;

    SELECT count(*) INTO d1 FROM (TABLE _sift_res EXCEPT ALL TABLE _ref_res) t;
    SELECT count(*) INTO d2 FROM (TABLE _ref_res EXCEPT ALL TABLE _sift_res) t;
    DROP TABLE _sift_res, _ref_res;

    p := j #> '{0,Plan}';
    n_sum := coalesce((SELECT count(*) FROM jsonb_path_query(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Summary")') x), 0);
    n_src := coalesce((SELECT count(*) FROM jsonb_path_query(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Summary" && @."Scope Source" == "Stored summary")') x), 0);
    n_stored := coalesce((SELECT sum(x::int) FROM jsonb_path_query(p, 'strict $.** ? (@."Actual Loops" > 0)."Stored Summaries Read"') x), 0);
    n_raw := coalesce((SELECT sum(x::int) FROM jsonb_path_query(p, 'strict $.** ? (@."Actual Loops" > 0)."Raw Rows Read"') x), 0);

    IF d1 <> 0 OR d2 <> 0 THEN
        RAISE EXCEPTION '%: PARITY MISMATCH sift-ref=% ref-sift=%', label, d1, d2;
    END IF;
    IF n_sum < 1 OR n_src < 1 OR n_stored < 1 OR n_raw <> 0 THEN
        RAISE EXCEPTION '%: PLAN MISMATCH summary=% stored_src=% stored=% raw=%', label, n_sum, n_src, n_stored, n_raw;
    END IF;
    RETURN format('%s: ok (summary=%s stored_src=%s stored=%s raw=%s)', label, n_sum, n_src, n_stored, n_raw);
END $$;

-- Case 1a: Unfiltered 2-scope group by_month 3-arm rollup with generate_series
-- all_dates LEFT JOIN ON (period = bucket_period AND dt = bucket_date) and +1 year shift.
SELECT $q$
WITH scoped_members AS MATERIALIZED (
    SELECT m.*, jsonb_build_object('id', m.member_id, 'name', m.label) AS perset, 'base' AS set_name
    FROM members m
    WHERE m.member_id IN (
        SELECT p.member_id FROM pairs p
        WHERE p.removed_at IS NULL AND p.parent_id IN (100) AND p.member_id IS NOT NULL
        UNION
        SELECT g.member_id FROM pairs p
        INNER JOIN groups g ON g.group_id = p.group_id AND g.removed_at IS NULL
        WHERE p.removed_at IS NULL AND p.parent_id IN (100)
    )
    AND m.member_id IN (SELECT member_id FROM groups WHERE removed_at IS NULL AND group_id IN (10))
),
periods AS (
    SELECT * FROM (VALUES
        ('current', daterange('2025-11-15', '2025-12-15', '[]'), CAST('0 day' AS interval)),
        ('current-1', daterange('2024-11-15', '2024-12-15', '[]'), CAST('1 year' AS interval))
    ) AS p(period, rng, step)
),
all_dates AS (
    SELECT period,
           CAST(generate_series(
               (CAST(date_trunc('month', CAST(lower(rng) AS date)) AS date) + step),
               (CAST(date_trunc('month', CAST((upper(rng) - CAST('1 day' AS interval)) AS date)) AS date) + step),
               CAST('1 month' AS interval)
           ) AS date) AS dt,
           CAST(NULL AS jsonb) AS season
    FROM periods
),
scoped_facts AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.doc,
           CAST('current' AS text) AS bucket_period,
           sm.etype AS mtype,
           CAST((CAST(date_trunc('month', f.event_date) AS date) + CAST('0 day' AS interval)) AS date) AS bucket_date,
           CAST(NULL AS jsonb) AS bucket_season,
           CAST(NULL AS jsonb) AS dim
    FROM facts f
    INNER JOIN scoped_members sm ON sm.member_id = f.member_id
    WHERE f.removed_at IS NULL AND f.event_date >= '2025-11-15' AND f.event_date <= '2025-12-15'
    UNION ALL
    SELECT f.id, f.member_id, f.doc,
           CAST('current-1' AS text) AS bucket_period,
           sm.etype AS mtype,
           CAST((CAST(date_trunc('month', f.event_date) AS date) + CAST('1 year' AS interval)) AS date) AS bucket_date,
           CAST(NULL AS jsonb) AS bucket_season,
           CAST(NULL AS jsonb) AS dim
    FROM facts f
    INNER JOIN scoped_members sm ON sm.member_id = f.member_id
    WHERE f.removed_at IS NULL AND f.event_date >= '2024-11-15' AND f.event_date <= '2024-12-15'
),
mapped_item_rows AS NOT MATERIALIZED (
    SELECT sf.id, sf.member_id, sf.bucket_date, sf.bucket_period, sf.bucket_season, sf.dim,
           mi.cat AS cat, mi.sub AS sub, mi.tag, mi.score
    FROM scoped_facts sf
    INNER JOIN LATERAL (
        SELECT (CASE WHEN jsonb_exists(sf.doc, 'bypass') THEN it.src_cat ELSE rm.mapped_cat END) AS cat,
               (CASE WHEN jsonb_exists(sf.doc, 'bypass') THEN it.src_sub ELSE rm.mapped_sub END) AS sub,
               it.tag, it.score
        FROM LATERAL (
            SELECT cat AS src_cat, sub AS src_sub, tag, score
            FROM jsonb_to_recordset(sf.doc['items']) AS it(cat text, sub text, tag text, score float)
            WHERE it.score IS NOT NULL
        ) AS it
        LEFT JOIN LATERAL (
            SELECT mapped_cat, mapped_sub
            FROM item_map
            WHERE COALESCE(scope_ids, '{}'::int[]) = '{}'::int[]
              AND mapped_cat IS NOT NULL
              AND item_map.etype = sf.mtype
              AND item_map.cat = it.src_cat
              AND item_map.sub = it.src_sub
              AND item_map.mapped_cat IS NOT NULL
              AND NOT jsonb_exists(sf.doc, 'bypass')
            LIMIT 1
        ) AS rm ON true
    ) AS mi ON true
),
mapped_items AS (
    SELECT * FROM (
        SELECT * FROM (
            SELECT r.id, r.member_id, r.bucket_date, r.bucket_period, r.bucket_season, r.dim,
                   r.cat AS cat, r.sub AS sub,
                   avg(score) AS score,
                   count(r.id) FILTER (WHERE tag = 'pos') AS pos_cnt,
                   count(r.id) FILTER (WHERE tag = 'neg') AS neg_cnt,
                   count(r.id) FILTER (WHERE tag = 'neu') AS neu_cnt,
                   count(r.id) AS items_cnt
            FROM mapped_item_rows AS r
            WHERE r.cat IS NOT NULL
            GROUP BY r.id, r.member_id, r.bucket_date, r.bucket_period, r.bucket_season, r.dim, r.cat, r.sub
            UNION ALL
            SELECT r.id, r.member_id, r.bucket_date, r.bucket_period, r.bucket_season, r.dim,
                   r.cat AS cat, CAST(NULL AS text) AS sub,
                   avg(score) AS score,
                   count(r.id) FILTER (WHERE tag = 'pos') AS pos_cnt,
                   count(r.id) FILTER (WHERE tag = 'neg') AS neg_cnt,
                   count(r.id) FILTER (WHERE tag = 'neu') AS neu_cnt,
                   count(r.id) AS items_cnt
            FROM mapped_item_rows AS r
            WHERE r.cat IS NOT NULL
            GROUP BY r.id, r.member_id, r.bucket_date, r.bucket_period, r.bucket_season, r.dim, r.cat
        ) AS t1
        UNION ALL
        SELECT r.id, r.member_id, r.bucket_date, r.bucket_period, r.bucket_season, r.dim,
               CAST(NULL AS text) AS cat, CAST(NULL AS text) AS sub,
               avg(score) AS score,
               count(r.id) FILTER (WHERE tag = 'pos') AS pos_cnt,
               count(r.id) FILTER (WHERE tag = 'neg') AS neg_cnt,
               count(r.id) FILTER (WHERE tag = 'neu') AS neu_cnt,
               count(r.id) AS items_cnt
        FROM mapped_item_rows AS r
        GROUP BY r.id, r.member_id, r.bucket_date, r.bucket_period, r.bucket_season, r.dim
    ) AS t1
)
SELECT coalesce(cat, 'overall') AS cat, sub, dt, period, season, dim,
       round(avg(score)::numeric, 6) AS val,
       CAST(sum(pos_cnt) AS int) AS pos_cnt,
       CAST(sum(neg_cnt) AS int) AS neg_cnt,
       CAST(sum(neu_cnt) AS int) AS neu_cnt,
       CAST(sum(items_cnt) AS int) AS items_cnt,
       coalesce(count(distinct(id)), 0) AS facts_cnt,
       count(distinct(member_id)) AS members_cnt,
       count(distinct(id)) FILTER (WHERE score >= 8.0) AS high_cnt,
       count(distinct(id)) FILTER (WHERE score <= 6.0) AS low_cnt
FROM (
    SELECT mi.*, ad.dt AS dt, ad.period AS period, ad.season AS season
    FROM all_dates ad
    LEFT JOIN mapped_items mi ON (ad.period = mi.bucket_period AND ad.dt = mi.bucket_date)
) AS mi
GROUP BY cat, sub, dt, period, season, dim
ORDER BY period, dt, (cat = 'overall') DESC, cat, sub
$q$ AS q1a \gset

SELECT check_case('case1a_group_month_1yr', :'q1a');

-- Case 1b: Unfiltered 2-scope group by_month 3-arm rollup with non-zero day shift
-- (+365 days) and an empty month (Oct) in all_dates.
SELECT $q$
WITH scoped_members AS MATERIALIZED (
    SELECT m.*, 'base' AS set_name
    FROM members m
    WHERE m.member_id IN (
        SELECT p.member_id FROM pairs p
        WHERE p.removed_at IS NULL AND p.parent_id IN (100) AND p.member_id IS NOT NULL
        UNION
        SELECT g.member_id FROM pairs p
        INNER JOIN groups g ON g.group_id = p.group_id AND g.removed_at IS NULL
        WHERE p.removed_at IS NULL AND p.parent_id IN (100)
    )
    AND m.member_id IN (SELECT member_id FROM groups WHERE removed_at IS NULL AND group_id IN (10))
),
periods AS (
    SELECT * FROM (VALUES
        ('current', daterange('2025-10-01', '2025-12-31', '[]'), CAST('0 day' AS interval)),
        ('current-1', daterange('2024-10-01', '2024-12-31', '[]'), CAST('365 day' AS interval))
    ) AS p(period, rng, step)
),
all_dates AS (
    SELECT period,
           CAST(generate_series(
               (CAST(date_trunc('month', CAST(lower(rng) AS date)) AS date) + step),
               (CAST(date_trunc('month', CAST((upper(rng) - CAST('1 day' AS interval)) AS date)) AS date) + step),
               CAST('1 month' AS interval)
           ) AS date) AS dt,
           CAST(NULL AS jsonb) AS season
    FROM periods
),
scoped_facts AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.doc,
           CAST('current' AS text) AS bucket_period,
           sm.etype AS mtype,
           CAST((CAST(date_trunc('month', f.event_date) AS date) + CAST('0 day' AS interval)) AS date) AS bucket_date,
           CAST(NULL AS jsonb) AS bucket_season,
           CAST(NULL AS jsonb) AS dim
    FROM facts f
    INNER JOIN scoped_members sm ON sm.member_id = f.member_id
    WHERE f.removed_at IS NULL AND f.event_date >= '2025-10-01' AND f.event_date <= '2025-12-31'
    UNION ALL
    SELECT f.id, f.member_id, f.doc,
           CAST('current-1' AS text) AS bucket_period,
           sm.etype AS mtype,
           CAST((CAST(date_trunc('month', f.event_date) AS date) + CAST('365 day' AS interval)) AS date) AS bucket_date,
           CAST(NULL AS jsonb) AS bucket_season,
           CAST(NULL AS jsonb) AS dim
    FROM facts f
    INNER JOIN scoped_members sm ON sm.member_id = f.member_id
    WHERE f.removed_at IS NULL AND f.event_date >= '2024-10-01' AND f.event_date <= '2024-12-31'
),
mapped_item_rows AS NOT MATERIALIZED (
    SELECT sf.id, sf.member_id, sf.bucket_date, sf.bucket_period, sf.bucket_season, sf.dim,
           mi.cat AS cat, mi.sub AS sub, mi.tag, mi.score
    FROM scoped_facts sf
    INNER JOIN LATERAL (
        SELECT (CASE WHEN jsonb_exists(sf.doc, 'bypass') THEN it.src_cat ELSE rm.mapped_cat END) AS cat,
               (CASE WHEN jsonb_exists(sf.doc, 'bypass') THEN it.src_sub ELSE rm.mapped_sub END) AS sub,
               it.tag, it.score
        FROM LATERAL (
            SELECT cat AS src_cat, sub AS src_sub, tag, score
            FROM jsonb_to_recordset(sf.doc['items']) AS it(cat text, sub text, tag text, score float)
            WHERE it.score IS NOT NULL
        ) AS it
        LEFT JOIN LATERAL (
            SELECT mapped_cat, mapped_sub
            FROM item_map
            WHERE COALESCE(scope_ids, '{}'::int[]) = '{}'::int[]
              AND mapped_cat IS NOT NULL
              AND item_map.etype = sf.mtype
              AND item_map.cat = it.src_cat
              AND item_map.sub = it.src_sub
              AND item_map.mapped_cat IS NOT NULL
              AND NOT jsonb_exists(sf.doc, 'bypass')
            LIMIT 1
        ) AS rm ON true
    ) AS mi ON true
),
mapped_items AS (
    SELECT * FROM (
        SELECT * FROM (
            SELECT r.id, r.member_id, r.bucket_date, r.bucket_period, r.bucket_season, r.dim,
                   r.cat AS cat, r.sub AS sub,
                   avg(score) AS score,
                   count(r.id) FILTER (WHERE tag = 'pos') AS pos_cnt,
                   count(r.id) AS items_cnt
            FROM mapped_item_rows AS r
            WHERE r.cat IS NOT NULL
            GROUP BY r.id, r.member_id, r.bucket_date, r.bucket_period, r.bucket_season, r.dim, r.cat, r.sub
            UNION ALL
            SELECT r.id, r.member_id, r.bucket_date, r.bucket_period, r.bucket_season, r.dim,
                   r.cat AS cat, CAST(NULL AS text) AS sub,
                   avg(score) AS score,
                   count(r.id) FILTER (WHERE tag = 'pos') AS pos_cnt,
                   count(r.id) AS items_cnt
            FROM mapped_item_rows AS r
            WHERE r.cat IS NOT NULL
            GROUP BY r.id, r.member_id, r.bucket_date, r.bucket_period, r.bucket_season, r.dim, r.cat
        ) AS t1
        UNION ALL
        SELECT r.id, r.member_id, r.bucket_date, r.bucket_period, r.bucket_season, r.dim,
               CAST(NULL AS text) AS cat, CAST(NULL AS text) AS sub,
               avg(score) AS score,
               count(r.id) FILTER (WHERE tag = 'pos') AS pos_cnt,
               count(r.id) AS items_cnt
        FROM mapped_item_rows AS r
        GROUP BY r.id, r.member_id, r.bucket_date, r.bucket_period, r.bucket_season, r.dim
    ) AS t1
)
SELECT coalesce(cat, 'overall') AS cat, sub, dt, period, season, dim,
       round(avg(score)::numeric, 6) AS val,
       CAST(sum(pos_cnt) AS int) AS pos_cnt,
       CAST(sum(items_cnt) AS int) AS items_cnt,
       coalesce(count(distinct(id)), 0) AS facts_cnt,
       count(distinct(member_id)) AS members_cnt,
       count(distinct(id)) FILTER (WHERE score >= 8.0) AS high_cnt
FROM (
    SELECT mi.*, ad.dt AS dt, ad.period AS period, ad.season AS season
    FROM all_dates ad
    LEFT JOIN mapped_items mi ON (ad.period = mi.bucket_period AND ad.dt = mi.bucket_date)
) AS mi
GROUP BY cat, sub, dt, period, season, dim
ORDER BY period, dt, (cat = 'overall') DESC, cat, sub
$q$ AS q1b \gset

SELECT check_case('case1b_group_month_365d_empty_month', :'q1b');

-- Case 2a: Filtered MATERIALIZED member CTE (WHERE m.attr = 'A') by_month 3-arm
-- rollup with generate_series all_dates LEFT JOIN ON (period AND dt) and +1 year shift.
SELECT $q$
WITH scoped_members AS MATERIALIZED (
    SELECT m.*, jsonb_build_object('id', m.member_id, 'name', m.label) AS perset, 'base' AS set_name
    FROM members m
    WHERE m.member_id IN (SELECT member_id FROM groups WHERE removed_at IS NULL AND group_id IN (10))
      AND m.attr IN ('A')
),
periods AS (
    SELECT * FROM (VALUES
        ('current', daterange('2025-11-15', '2025-12-15', '[]'), CAST('0 day' AS interval)),
        ('current-1', daterange('2024-11-15', '2024-12-15', '[]'), CAST('1 year' AS interval))
    ) AS p(period, rng, step)
),
all_dates AS (
    SELECT period,
           CAST(generate_series(
               (CAST(date_trunc('month', CAST(lower(rng) AS date)) AS date) + step),
               (CAST(date_trunc('month', CAST((upper(rng) - CAST('1 day' AS interval)) AS date)) AS date) + step),
               CAST('1 month' AS interval)
           ) AS date) AS dt,
           CAST(NULL AS jsonb) AS season
    FROM periods
),
scoped_facts AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.doc,
           CAST('current' AS text) AS bucket_period,
           sm.etype AS mtype,
           CAST((CAST(date_trunc('month', f.event_date) AS date) + CAST('0 day' AS interval)) AS date) AS bucket_date,
           CAST(NULL AS jsonb) AS bucket_season,
           CAST(NULL AS jsonb) AS dim
    FROM facts f
    INNER JOIN scoped_members sm ON sm.member_id = f.member_id
    WHERE f.removed_at IS NULL AND f.event_date >= '2025-11-15' AND f.event_date <= '2025-12-15'
    UNION ALL
    SELECT f.id, f.member_id, f.doc,
           CAST('current-1' AS text) AS bucket_period,
           sm.etype AS mtype,
           CAST((CAST(date_trunc('month', f.event_date) AS date) + CAST('1 year' AS interval)) AS date) AS bucket_date,
           CAST(NULL AS jsonb) AS bucket_season,
           CAST(NULL AS jsonb) AS dim
    FROM facts f
    INNER JOIN scoped_members sm ON sm.member_id = f.member_id
    WHERE f.removed_at IS NULL AND f.event_date >= '2024-11-15' AND f.event_date <= '2024-12-15'
),
mapped_item_rows AS NOT MATERIALIZED (
    SELECT sf.id, sf.member_id, sf.bucket_date, sf.bucket_period, sf.bucket_season, sf.dim,
           mi.cat AS cat, mi.sub AS sub, mi.tag, mi.score
    FROM scoped_facts sf
    INNER JOIN LATERAL (
        SELECT (CASE WHEN jsonb_exists(sf.doc, 'bypass') THEN it.src_cat ELSE rm.mapped_cat END) AS cat,
               (CASE WHEN jsonb_exists(sf.doc, 'bypass') THEN it.src_sub ELSE rm.mapped_sub END) AS sub,
               it.tag, it.score
        FROM LATERAL (
            SELECT cat AS src_cat, sub AS src_sub, tag, score
            FROM jsonb_to_recordset(sf.doc['items']) AS it(cat text, sub text, tag text, score float)
            WHERE it.score IS NOT NULL
        ) AS it
        LEFT JOIN LATERAL (
            SELECT mapped_cat, mapped_sub
            FROM item_map
            WHERE COALESCE(scope_ids, '{}'::int[]) = '{}'::int[]
              AND mapped_cat IS NOT NULL
              AND item_map.etype = sf.mtype
              AND item_map.cat = it.src_cat
              AND item_map.sub = it.src_sub
              AND item_map.mapped_cat IS NOT NULL
              AND NOT jsonb_exists(sf.doc, 'bypass')
            LIMIT 1
        ) AS rm ON true
    ) AS mi ON true
),
mapped_items AS (
    SELECT * FROM (
        SELECT * FROM (
            SELECT r.id, r.member_id, r.bucket_date, r.bucket_period, r.bucket_season, r.dim,
                   r.cat AS cat, r.sub AS sub,
                   avg(score) AS score,
                   count(r.id) FILTER (WHERE tag = 'pos') AS pos_cnt,
                   count(r.id) FILTER (WHERE tag = 'neg') AS neg_cnt,
                   count(r.id) AS items_cnt
            FROM mapped_item_rows AS r
            WHERE r.cat IS NOT NULL
            GROUP BY r.id, r.member_id, r.bucket_date, r.bucket_period, r.bucket_season, r.dim, r.cat, r.sub
            UNION ALL
            SELECT r.id, r.member_id, r.bucket_date, r.bucket_period, r.bucket_season, r.dim,
                   r.cat AS cat, CAST(NULL AS text) AS sub,
                   avg(score) AS score,
                   count(r.id) FILTER (WHERE tag = 'pos') AS pos_cnt,
                   count(r.id) FILTER (WHERE tag = 'neg') AS neg_cnt,
                   count(r.id) AS items_cnt
            FROM mapped_item_rows AS r
            WHERE r.cat IS NOT NULL
            GROUP BY r.id, r.member_id, r.bucket_date, r.bucket_period, r.bucket_season, r.dim, r.cat
        ) AS t1
        UNION ALL
        SELECT r.id, r.member_id, r.bucket_date, r.bucket_period, r.bucket_season, r.dim,
               CAST(NULL AS text) AS cat, CAST(NULL AS text) AS sub,
               avg(score) AS score,
               count(r.id) FILTER (WHERE tag = 'pos') AS pos_cnt,
               count(r.id) FILTER (WHERE tag = 'neg') AS neg_cnt,
               count(r.id) AS items_cnt
        FROM mapped_item_rows AS r
        GROUP BY r.id, r.member_id, r.bucket_date, r.bucket_period, r.bucket_season, r.dim
    ) AS t1
)
SELECT coalesce(cat, 'overall') AS cat, sub, dt, period, season, dim,
       round(avg(score)::numeric, 6) AS val,
       CAST(sum(pos_cnt) AS int) AS pos_cnt,
       CAST(sum(neg_cnt) AS int) AS neg_cnt,
       CAST(sum(items_cnt) AS int) AS items_cnt,
       coalesce(count(distinct(id)), 0) AS facts_cnt,
       count(distinct(member_id)) AS members_cnt,
       count(distinct(id)) FILTER (WHERE score >= 8.0) AS high_cnt,
       count(distinct(id)) FILTER (WHERE score <= 6.0) AS low_cnt
FROM (
    SELECT mi.*, ad.dt AS dt, ad.period AS period, ad.season AS season
    FROM all_dates ad
    LEFT JOIN mapped_items mi ON (ad.period = mi.bucket_period AND ad.dt = mi.bucket_date)
) AS mi
GROUP BY cat, sub, dt, period, season, dim
ORDER BY period, dt, (cat = 'overall') DESC, cat, sub
$q$ AS q2a \gset

SELECT check_case('case2a_member_cte_month_1yr', :'q2a');

-- Case 2b: Filtered MATERIALIZED member CTE by_month 3-arm rollup with VALUES
-- all_dates, non-zero day shift (+365 days), and an empty month (Oct).
SELECT $q$
WITH scoped_members AS MATERIALIZED (
    SELECT m.*, 'base' AS set_name
    FROM members m
    WHERE m.member_id IN (SELECT member_id FROM groups WHERE removed_at IS NULL AND group_id IN (10))
      AND m.attr IN ('A')
),
all_dates AS (
    SELECT * FROM (VALUES
        ('current', DATE '2025-10-01', CAST(NULL AS jsonb)),
        ('current', DATE '2025-11-01', CAST(NULL AS jsonb)),
        ('current', DATE '2025-12-01', CAST(NULL AS jsonb)),
        ('current-1', DATE '2025-10-01', CAST(NULL AS jsonb)),
        ('current-1', DATE '2025-11-01', CAST(NULL AS jsonb)),
        ('current-1', DATE '2025-12-01', CAST(NULL AS jsonb))
    ) AS ad(period, dt, season)
),
scoped_facts AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.doc,
           CAST('current' AS text) AS bucket_period,
           sm.etype AS mtype,
           CAST((CAST(date_trunc('month', f.event_date) AS date) + CAST('0 day' AS interval)) AS date) AS bucket_date,
           CAST(NULL AS jsonb) AS bucket_season,
           CAST(NULL AS jsonb) AS dim
    FROM facts f
    INNER JOIN scoped_members sm ON sm.member_id = f.member_id
    WHERE f.removed_at IS NULL AND f.event_date >= '2025-10-01' AND f.event_date <= '2025-12-31'
    UNION ALL
    SELECT f.id, f.member_id, f.doc,
           CAST('current-1' AS text) AS bucket_period,
           sm.etype AS mtype,
           CAST((CAST(date_trunc('month', f.event_date) AS date) + CAST('365 day' AS interval)) AS date) AS bucket_date,
           CAST(NULL AS jsonb) AS bucket_season,
           CAST(NULL AS jsonb) AS dim
    FROM facts f
    INNER JOIN scoped_members sm ON sm.member_id = f.member_id
    WHERE f.removed_at IS NULL AND f.event_date >= '2024-10-01' AND f.event_date <= '2024-12-31'
),
mapped_item_rows AS NOT MATERIALIZED (
    SELECT sf.id, sf.member_id, sf.bucket_date, sf.bucket_period, sf.bucket_season, sf.dim,
           mi.cat AS cat, mi.sub AS sub, mi.tag, mi.score
    FROM scoped_facts sf
    INNER JOIN LATERAL (
        SELECT (CASE WHEN jsonb_exists(sf.doc, 'bypass') THEN it.src_cat ELSE rm.mapped_cat END) AS cat,
               (CASE WHEN jsonb_exists(sf.doc, 'bypass') THEN it.src_sub ELSE rm.mapped_sub END) AS sub,
               it.tag, it.score
        FROM LATERAL (
            SELECT cat AS src_cat, sub AS src_sub, tag, score
            FROM jsonb_to_recordset(sf.doc['items']) AS it(cat text, sub text, tag text, score float)
            WHERE it.score IS NOT NULL
        ) AS it
        LEFT JOIN LATERAL (
            SELECT mapped_cat, mapped_sub
            FROM item_map
            WHERE COALESCE(scope_ids, '{}'::int[]) = '{}'::int[]
              AND mapped_cat IS NOT NULL
              AND item_map.etype = sf.mtype
              AND item_map.cat = it.src_cat
              AND item_map.sub = it.src_sub
              AND item_map.mapped_cat IS NOT NULL
              AND NOT jsonb_exists(sf.doc, 'bypass')
            LIMIT 1
        ) AS rm ON true
    ) AS mi ON true
),
mapped_items AS (
    SELECT * FROM (
        SELECT * FROM (
            SELECT r.id, r.member_id, r.bucket_date, r.bucket_period, r.bucket_season, r.dim,
                   r.cat AS cat, r.sub AS sub,
                   avg(score) AS score,
                   count(r.id) FILTER (WHERE tag = 'pos') AS pos_cnt,
                   count(r.id) AS items_cnt
            FROM mapped_item_rows AS r
            WHERE r.cat IS NOT NULL
            GROUP BY r.id, r.member_id, r.bucket_date, r.bucket_period, r.bucket_season, r.dim, r.cat, r.sub
            UNION ALL
            SELECT r.id, r.member_id, r.bucket_date, r.bucket_period, r.bucket_season, r.dim,
                   r.cat AS cat, CAST(NULL AS text) AS sub,
                   avg(score) AS score,
                   count(r.id) FILTER (WHERE tag = 'pos') AS pos_cnt,
                   count(r.id) AS items_cnt
            FROM mapped_item_rows AS r
            WHERE r.cat IS NOT NULL
            GROUP BY r.id, r.member_id, r.bucket_date, r.bucket_period, r.bucket_season, r.dim, r.cat
        ) AS t1
        UNION ALL
        SELECT r.id, r.member_id, r.bucket_date, r.bucket_period, r.bucket_season, r.dim,
               CAST(NULL AS text) AS cat, CAST(NULL AS text) AS sub,
               avg(score) AS score,
               count(r.id) FILTER (WHERE tag = 'pos') AS pos_cnt,
               count(r.id) AS items_cnt
        FROM mapped_item_rows AS r
        GROUP BY r.id, r.member_id, r.bucket_date, r.bucket_period, r.bucket_season, r.dim
    ) AS t1
)
SELECT coalesce(cat, 'overall') AS cat, sub, dt, period, season, dim,
       round(avg(score)::numeric, 6) AS val,
       CAST(sum(pos_cnt) AS int) AS pos_cnt,
       CAST(sum(items_cnt) AS int) AS items_cnt,
       coalesce(count(distinct(id)), 0) AS facts_cnt,
       count(distinct(member_id)) AS members_cnt,
       count(distinct(id)) FILTER (WHERE score >= 8.0) AS high_cnt
FROM (
    SELECT mi.*, ad.dt AS dt, ad.period AS period, ad.season AS season
    FROM all_dates ad
    LEFT JOIN mapped_items mi ON (ad.period = mi.bucket_period AND ad.dt = mi.bucket_date)
) AS mi
GROUP BY cat, sub, dt, period, season, dim
ORDER BY period, dt, (cat = 'overall') DESC, cat, sub
$q$ AS q2b \gset

SELECT check_case('case2b_member_cte_month_values_365d_empty', :'q2b');

-- Case 3: groups by day against a list of months. A day that the list lacks has no row.
SELECT replace(replace(replace(replace(replace(:'q1a',
    'date_trunc(''month'', f.event_date)', 'date_trunc(''day'', f.event_date)'),
    '2025-11-15', '2025-12-01'), '2025-12-15', '2025-12-03'),
    '2024-11-15', '2024-12-01'), '2024-12-15', '2024-12-03') AS q3 \gset
SET sift.agg_scope = off;
CREATE TEMP TABLE day_ref AS :q3;
SET sift.agg_scope = on;
CREATE TEMP TABLE day_sift AS :q3;
SELECT (SELECT count(*) > 0 FROM day_ref) AS has_rows,
       (SELECT count(*) FROM (TABLE day_sift EXCEPT ALL TABLE day_ref) t) AS extra,
       (SELECT count(*) FROM (TABLE day_ref EXCEPT ALL TABLE day_sift) t) AS missing;

-- Case 4a: Unfiltered 2-scope group by_month with materialized daterange
-- generate_series all_dates CTE wrapped by outer WindowAgg (lag over period).
SELECT format(
    'WITH grouped AS (%s) SELECT cat, sub, dt, period, val, lag(val, 1) OVER (PARTITION BY dt, cat, sub ORDER BY period DESC) AS prev_val, facts_cnt, members_cnt FROM grouped ORDER BY period, dt, (cat = ''overall'') DESC, cat, sub',
    replace(:'q1a', 'all_dates AS (', 'all_dates AS MATERIALIZED (')
) AS q4a \gset
SELECT check_case('case4a_group_month_mat_all_dates_daterange', :'q4a');

-- Case 4b: Filtered MATERIALIZED member CTE by_month with materialized
-- daterange generate_series all_dates CTE wrapped by outer WindowAgg.
SELECT format(
    'WITH grouped AS (%s) SELECT cat, sub, dt, period, val, lag(val, 1) OVER (PARTITION BY dt, cat, sub ORDER BY period DESC) AS prev_val, facts_cnt, members_cnt FROM grouped ORDER BY period, dt, (cat = ''overall'') DESC, cat, sub',
    replace(:'q2a', 'all_dates AS (', 'all_dates AS MATERIALIZED (')
) AS q4b \gset
SELECT check_case('case4b_member_cte_month_mat_all_dates_daterange', :'q4b');

DROP FUNCTION check_case(text, text);
DROP TABLE facts, item_map, pairs, groups, members;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
