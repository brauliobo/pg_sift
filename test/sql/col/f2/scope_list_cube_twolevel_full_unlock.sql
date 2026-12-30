-- Wave 9: Two-level list-cube full unlock with scope-level list_lookup,
-- compact raw enum-only fallback group, and exact per-cell val_has_null
-- handling for fact_count and distinct_member.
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
    region text NOT NULL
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

INSERT INTO members (member_id, label, etype, region)
SELECT g, 'M-' || g, CASE WHEN g % 2 = 0 THEN 'type_a' ELSE 'type_b' END, 'R' || (g % 3)
FROM generate_series(1, 40) g;

-- group 10 = members 1..20 (covered by parent 100); group 20 = members 21..40.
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

-- 1200 facts across 2025-11-01 .. 2025-12-15.
-- Facts with g % 7 = 0 in group 10 include an extra item with score = NULL
-- alongside a non-NULL score item (sets global val_has_null[0] = 1 while
-- keeping val_fact_count[0] == fact_count for every cell in group 10).
INSERT INTO facts (id, member_id, event_date, removed_at, doc)
SELECT
    g,
    1 + (g % 40),
    DATE '2025-11-01' + (g % 45),
    NULL,
    CASE WHEN g % 5 = 0 THEN '{"bypass": true}'::jsonb ELSE '{}'::jsonb END ||
    jsonb_build_object(
        'items',
        CASE WHEN g % 7 = 0 THEN
            jsonb_build_array(
                jsonb_build_object(
                    'cat', 'C' || (g % 4),
                    'sub', 'S' || (g % 3),
                    'tag', CASE WHEN g % 3 = 0 THEN 'pos' WHEN g % 3 = 1 THEN 'neg' ELSE 'neu' END,
                    'score', round((5.0 + (g % 50) / 10.0)::numeric, 1)
                ),
                jsonb_build_object(
                    'cat', 'C' || (g % 4),
                    'sub', 'S' || (g % 3),
                    'tag', 'neu',
                    'score', NULL
                )
            )
        ELSE
            jsonb_build_array(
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
        END
    )
FROM generate_series(1, 1200) g;

-- Add one fact in group 20 (member 40) whose ONLY item has score = NULL
-- so group 20 has val_fact_count[0] < fact_count.
INSERT INTO facts (id, member_id, event_date, removed_at, doc) VALUES (
    9001, 40, DATE '2025-12-10', NULL,
    '{"bypass": true, "items": [{"cat": "M0", "sub": "MS0", "tag": "neu", "score": null}]}'::jsonb
);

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

CREATE FUNCTION check_plan(label text, q text, min_summary int, min_stored int)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    p jsonb;
    n_sum int;
    n_stored int;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO p;
    WITH RECURSIVE nodes(n) AS (
        SELECT p->0->'Plan'
        UNION ALL
        SELECT elem FROM nodes, jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
    )
    SELECT
        count(*) FILTER (WHERE n->>'Custom Plan Provider' = 'Sift Scope Summary'),
        COALESCE(sum((n->>'Stored Summaries Read')::int), 0)
    INTO n_sum, n_stored
    FROM nodes;
    IF n_sum < min_summary OR n_stored < min_stored THEN
        RAISE EXCEPTION '%: got summary=% stored=%, want summary>=% stored>=%',
            label, n_sum, n_stored, min_summary, min_stored;
    END IF;
    RETURN format('%s: summary=%s stored=%s', label, n_sum, n_stored);
END $$;

CREATE FUNCTION check_parity(label text, q text)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    d1 bigint;
    d2 bigint;
BEGIN
    EXECUTE 'CREATE TEMP TABLE _sift_res AS ' || q;
    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    EXECUTE 'CREATE TEMP TABLE _pg_res AS ' || q;
    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);
    SELECT count(*) INTO d1 FROM (SELECT * FROM _sift_res EXCEPT ALL SELECT * FROM _pg_res) t;
    SELECT count(*) INTO d2 FROM (SELECT * FROM _pg_res EXCEPT ALL SELECT * FROM _sift_res) t;
    DROP TABLE _sift_res, _pg_res;
    IF d1 <> 0 OR d2 <> 0 THEN
        RAISE EXCEPTION '%: PARITY MISMATCH sift-pg=% pg-sift=%', label, d1, d2;
    END IF;
    RETURN label || ': parity OK';
END $$;

-- Case 1: Overall total shape with global val_has_null[0] = 1,
-- count(distinct id), count(distinct member_id), and band_ratio.
SELECT $q$
WITH periods AS (
    SELECT * FROM (VALUES
        ('current', daterange('2025-12-01', '2025-12-15', '[]'), CAST('0 day' AS interval)),
        ('current-1', daterange('2025-11-16', '2025-11-30', '[]'), CAST('15 day' AS interval))
    ) AS p(period, rng, step)
),
all_dates AS (
    SELECT period, CAST(NULL AS date) AS dt, CAST(NULL AS jsonb) AS season FROM periods
),
scoped_facts AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.doc,
           CAST('current' AS text) AS bucket_period,
           CAST(NULL AS date) AS bucket_date,
           CAST(NULL AS jsonb) AS bucket_season,
           CAST(NULL AS jsonb) AS dim
    FROM facts f
    WHERE f.removed_at IS NULL
      AND f.event_date >= '2025-12-01' AND f.event_date <= '2025-12-15'
      AND f.member_id IN (
          SELECT p.member_id FROM pairs p
          WHERE p.removed_at IS NULL AND p.parent_id IN (100) AND p.member_id IS NOT NULL
          UNION
          SELECT g.member_id FROM pairs p
          INNER JOIN groups g ON g.group_id = p.group_id AND g.removed_at IS NULL
          WHERE p.removed_at IS NULL AND p.parent_id IN (100)
      )
      AND f.member_id IN (SELECT member_id FROM groups WHERE removed_at IS NULL AND group_id IN (10))
    UNION ALL
    SELECT f.id, f.member_id, f.doc,
           CAST('current-1' AS text) AS bucket_period,
           CAST(NULL AS date) AS bucket_date,
           CAST(NULL AS jsonb) AS bucket_season,
           CAST(NULL AS jsonb) AS dim
    FROM facts f
    WHERE f.removed_at IS NULL
      AND f.event_date >= '2025-11-16' AND f.event_date <= '2025-11-30'
      AND f.member_id IN (
          SELECT p.member_id FROM pairs p
          WHERE p.removed_at IS NULL AND p.parent_id IN (100) AND p.member_id IS NOT NULL
          UNION
          SELECT g.member_id FROM pairs p
          INNER JOIN groups g ON g.group_id = p.group_id AND g.removed_at IS NULL
          WHERE p.removed_at IS NULL AND p.parent_id IN (100)
      )
      AND f.member_id IN (SELECT member_id FROM groups WHERE removed_at IS NULL AND group_id IN (10))
),
mapped_items AS (
    SELECT sf.id, sf.member_id, sf.bucket_date, sf.bucket_period, sf.bucket_season, sf.dim,
           CAST(NULL AS text) AS cat, CAST(NULL AS text) AS sub,
           avg(score) AS score,
           count(sf.id) FILTER (WHERE tag = 'pos') AS pos_cnt,
           count(sf.id) FILTER (WHERE tag = 'neg') AS neg_cnt,
           count(sf.id) FILTER (WHERE tag = 'neu') AS neu_cnt,
           count(sf.id) AS items_cnt
    FROM scoped_facts sf
    INNER JOIN LATERAL (
        SELECT cat AS src_cat, sub AS src_sub, tag, score
        FROM jsonb_to_recordset(sf.doc['items']) AS it(cat text, sub text, tag text, score float)
        WHERE it.score IS NOT NULL
    ) AS it ON true
    GROUP BY sf.id, sf.member_id, sf.bucket_date, sf.bucket_period, sf.bucket_season, sf.dim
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
    LEFT JOIN mapped_items mi ON (ad.period = mi.bucket_period)
) AS mi
GROUP BY cat, sub, dt, period, season, dim
ORDER BY period
$q$ AS q1 \gset

SELECT check_plan('case1_overall_val_has_null', :'q1', 1, 1);
SELECT check_parity('case1_overall_val_has_null', :'q1');

-- Case 2: Full 3-arm rollup with scope-level list_lookup + val_has_null
-- + MATERIALIZED member CTE + 2-period UNION ALL + all_dates LEFT JOIN.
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
        ('current', daterange('2025-12-01', '2025-12-15', '[]'), CAST('0 day' AS interval)),
        ('current-1', daterange('2025-11-16', '2025-11-30', '[]'), CAST('15 day' AS interval))
    ) AS p(period, rng, step)
),
all_dates AS (
    SELECT period, CAST(NULL AS date) AS dt, CAST(NULL AS jsonb) AS season FROM periods
),
scoped_facts AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.doc,
           CAST('current' AS text) AS bucket_period,
           sm.set_name, sm.etype AS mtype,
           CAST(NULL AS date) AS bucket_date,
           CAST(NULL AS jsonb) AS bucket_season,
           CAST(NULL AS jsonb) AS dim
    FROM facts f
    INNER JOIN scoped_members sm ON sm.member_id = f.member_id
    WHERE f.removed_at IS NULL AND f.event_date >= '2025-12-01' AND f.event_date <= '2025-12-15'
    UNION ALL
    SELECT f.id, f.member_id, f.doc,
           CAST('current-1' AS text) AS bucket_period,
           sm.set_name, sm.etype AS mtype,
           CAST(NULL AS date) AS bucket_date,
           CAST(NULL AS jsonb) AS bucket_season,
           CAST(NULL AS jsonb) AS dim
    FROM facts f
    INNER JOIN scoped_members sm ON sm.member_id = f.member_id
    WHERE f.removed_at IS NULL AND f.event_date >= '2025-11-16' AND f.event_date <= '2025-11-30'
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
    LEFT JOIN mapped_items mi ON (ad.period = mi.bucket_period)
) AS mi
GROUP BY cat, sub, dt, period, season, dim
ORDER BY period, (cat = 'overall') DESC, cat, sub
$q$ AS q2 \gset

SELECT check_plan('case2_3arm_rollup_val_has_null', :'q2', 1, 1);
SELECT check_parity('case2_3arm_rollup_val_has_null', :'q2');

-- Case 3a: Group 20 contains fact 9001 whose ONLY item has score = NULL
-- (val_fact_count[0] < fact_count). Without count(distinct member_id),
-- count(distinct id) is still exact from val_fact_count[0] on Stored summary.
SELECT $q$
SELECT round(avg(s)::numeric, 6) AS val,
       count(distinct id) AS facts_cnt,
       sum(ic) AS items_cnt
FROM (
    SELECT f.id, avg(it.score) AS s, count(f.id) AS ic
    FROM facts f
    INNER JOIN LATERAL (
        SELECT score
        FROM jsonb_to_recordset(f.doc['items']) AS it(cat text, sub text, tag text, score float)
        WHERE it.score IS NOT NULL
    ) AS it ON true
    WHERE f.removed_at IS NULL
      AND f.event_date >= '2025-12-01' AND f.event_date <= '2025-12-15'
      AND f.member_id IN (SELECT member_id FROM groups WHERE removed_at IS NULL AND group_id IN (20))
    GROUP BY f.id
) sub
$q$ AS q3a \gset

SELECT check_plan('case3a_all_null_fact_count_only', :'q3a', 1, 1);
SELECT check_parity('case3a_all_null_fact_count_only', :'q3a');

-- Case 3b: Same group 20 WITH count(distinct member_id) must detect
-- val_fact_count[0] != fact_count and fall back to Join with exact parity.
SELECT $q$
SELECT round(avg(s)::numeric, 6) AS val,
       count(distinct id) AS facts_cnt,
       count(distinct member_id) AS members_cnt
FROM (
    SELECT f.id, f.member_id, avg(it.score) AS s
    FROM facts f
    INNER JOIN LATERAL (
        SELECT score
        FROM jsonb_to_recordset(f.doc['items']) AS it(cat text, sub text, tag text, score float)
        WHERE it.score IS NOT NULL
    ) AS it ON true
    WHERE f.removed_at IS NULL
      AND f.event_date >= '2025-12-01' AND f.event_date <= '2025-12-15'
      AND f.member_id IN (SELECT member_id FROM groups WHERE removed_at IS NULL AND group_id IN (20))
    GROUP BY f.id, f.member_id
) sub
$q$ AS q3b \gset

SELECT check_parity('case3b_all_null_distinct_member_fallback', :'q3b');

DROP FUNCTION check_plan(text, text, int, int);
DROP FUNCTION check_parity(text, text);
DROP TABLE facts, item_map, pairs, groups, members;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
