-- Wave 4D: Full two-level list-cube query shapes with 2-period UNION ALL facts,
-- all_dates LEFT JOIN, band_ratio (score-band ratio) expressions, MATERIALIZED member
-- CTE, list_lookup with bypass, and 3-arm nested UNION ALL rollups.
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
FROM generate_series(1, 60) g;

INSERT INTO groups (group_id, member_id, removed_at)
SELECT CASE WHEN g <= 30 THEN 10 ELSE 20 END, g, NULL
FROM generate_series(1, 60) g;

INSERT INTO pairs (parent_id, member_id, group_id, removed_at)
SELECT 100, NULL::int, 10, NULL::timestamp
UNION ALL
SELECT 100, g, NULL::int, NULL::timestamp
FROM generate_series(31, 45) g;

INSERT INTO item_map (id, etype, cat, sub, mapped_cat, mapped_sub, scope_ids) VALUES
    (1, 'type_a', 'C0', 'S0', 'M0', 'MS0', NULL),
    (2, 'type_a', 'C1', 'S1', 'M0', 'MS0', '{}'),
    (3, 'type_a', 'C2', 'S2', 'M1', 'MS1', '{}'),
    (4, 'type_a', 'C3', 'S0', 'EXCL', 'EXCL', '{1}'),
    (5, 'type_a', 'C3', 'S1', NULL, 'MS_NULL', '{}'),
    (6, 'type_b', 'C0', 'S0', 'M2', 'MS2', '{}'),
    (7, 'type_b', 'C1', 'S1', 'M2', 'MS2', NULL),
    (8, 'type_b', 'C2', 'S2', 'M1', 'MS1', '{}');

-- 3000 facts across 2025-10-01 .. 2025-12-15 (76 days)
INSERT INTO facts (id, member_id, event_date, removed_at, doc)
SELECT
    g,
    1 + (g % 60),
    DATE '2025-10-01' + (g % 76),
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
FROM generate_series(1, 3000) g;

VACUUM (FREEZE, ANALYZE) members, groups, pairs, item_map, facts;

SELECT $$doc.items: member_id -> members(member_id, etype) | item_map(etype, cat=cat, sub=sub) -> (mapped_cat, mapped_sub) where COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND mapped_cat IS NOT NULL bypass doc.bypass$$ AS lookup \gset

CREATE INDEX facts_col ON facts USING sift_col (
    id, member_id, event_date, removed_at, doc
) WITH (
    key_order = 'member_id, event_date',
    paths = 'doc.bypass astext, doc.items[]{cat astext, sub astext, tag astext, score float8}',
    preagg = basic,
    list_lookup = :'lookup'
);

CREATE INDEX facts_scope_group ON facts USING sift_scope (member_id, event_date) WITH (
    base = facts_col,
    pairs = 'groups(member_id, group_id) using groups_active_idx',
    measures = 'doc.items[].score: [6.0, 8.0]'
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

-- Case 1: Overall total shape (2-period UNION ALL facts, all_dates LEFT JOIN,
-- two-scope IN, band_ratio json_build_object, trended LAG window).
SELECT $q$
WITH scoped_members AS NOT MATERIALIZED (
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
           CAST('base' AS text) AS set_name,
           CAST(NULL AS text) AS mtype,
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
           CAST('base' AS text) AS set_name,
           CAST(NULL AS text) AS mtype,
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
),
grouped AS (
    SELECT coalesce(cat, 'overall') AS cat, sub, dt, period, season, dim,
           round(avg(score)::numeric, 6) AS val,
           CAST(sum(pos_cnt) AS int) AS pos_cnt,
           CAST(sum(neg_cnt) AS int) AS neg_cnt,
           CAST(sum(neu_cnt) AS int) AS neu_cnt,
           CAST(sum(items_cnt) AS int) AS items_cnt,
           coalesce(count(distinct(id)), 0) AS facts_cnt,
           count(distinct(member_id)) AS members_cnt,
           json_build_object(
               'value', round((100 * ((CAST(count(distinct(id)) FILTER (WHERE score >= 8.0) AS float) / nullif(count(distinct(id)), 0))
                                    - (CAST(count(distinct(id)) FILTER (WHERE score < 6.0) AS float) / nullif(count(distinct(id)), 0))))::numeric, 6),
               'high', count(distinct(id)) FILTER (WHERE score >= 8.0),
               'mid', count(distinct(id)) FILTER (WHERE score > 6.0 AND score < 8.0),
               'low', count(distinct(id)) FILTER (WHERE score <= 6.0)
           )::text AS band_ratio
    FROM (
        SELECT mi.*, ad.dt AS dt, ad.period AS period, ad.season AS season
        FROM all_dates ad
        LEFT JOIN mapped_items mi ON (ad.period = mi.bucket_period)
    ) AS mi
    GROUP BY cat, sub, dt, period, season, dim
),
trended AS (
    SELECT w.cat, w.sub, w.dt, w.period, w.season, w.dim,
           w.val, w.pos_cnt, w.neg_cnt, w.neu_cnt, w.items_cnt,
           w.facts_cnt, w.members_cnt, w.band_ratio,
           json_build_object(
               'previous', json_build_object('val', w._lag_val, 'facts_cnt', w._lag_facts_cnt, 'items_cnt', w._lag_items_cnt)
           )::text AS trend
    FROM (
        SELECT grouped.*,
               lag(grouped.val, 1) OVER prev_w AS _lag_val,
               lag(grouped.facts_cnt, 1) OVER prev_w AS _lag_facts_cnt,
               lag(grouped.items_cnt, 1) OVER prev_w AS _lag_items_cnt
        FROM grouped
        WINDOW prev_w AS (PARTITION BY dt, dim, cat, sub ORDER BY period DESC)
    ) AS w
    WHERE w.period = 'current'
)
SELECT * FROM trended
ORDER BY (cat = 'overall') DESC, dt, dim, cat, sub
$q$ AS q1 \gset

SELECT check_plan('case1_overall_total_shape', :'q1', 1, 1);
SELECT check_parity('case1_overall_total_shape', :'q1');

-- Case 2: Full 3-arm nested UNION ALL + list_lookup + MATERIALIZED member CTE
-- + 2-period UNION ALL facts (rolling 15d) + all_dates LEFT JOIN + band_ratio + nested_subs.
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
),
grouped AS (
    SELECT coalesce(cat, 'overall') AS cat, sub, dt, period, season, dim,
           round(avg(score)::numeric, 6) AS val,
           CAST(sum(pos_cnt) AS int) AS pos_cnt,
           CAST(sum(neg_cnt) AS int) AS neg_cnt,
           CAST(sum(neu_cnt) AS int) AS neu_cnt,
           CAST(sum(items_cnt) AS int) AS items_cnt,
           coalesce(count(distinct(id)), 0) AS facts_cnt,
           count(distinct(member_id)) AS members_cnt,
           json_build_object(
               'value', round((100 * ((CAST(count(distinct(id)) FILTER (WHERE score >= 8.0) AS float) / nullif(count(distinct(id)), 0))
                                    - (CAST(count(distinct(id)) FILTER (WHERE score < 6.0) AS float) / nullif(count(distinct(id)), 0))))::numeric, 6),
               'high', count(distinct(id)) FILTER (WHERE score >= 8.0),
               'mid', count(distinct(id)) FILTER (WHERE score > 6.0 AND score < 8.0),
               'low', count(distinct(id)) FILTER (WHERE score <= 6.0)
           )::text AS band_ratio
    FROM (
        SELECT mi.*, ad.dt AS dt, ad.period AS period, ad.season AS season
        FROM all_dates ad
        LEFT JOIN mapped_items mi ON (ad.period = mi.bucket_period)
    ) AS mi
    GROUP BY cat, sub, dt, period, season, dim
),
trended AS (
    SELECT w.cat, w.sub, w.dt, w.period, w.season, w.dim,
           w.val, w.pos_cnt, w.neg_cnt, w.neu_cnt, w.items_cnt,
           w.facts_cnt, w.members_cnt, w.band_ratio,
           json_build_object(
               'previous', json_build_object('val', w._lag_val, 'facts_cnt', w._lag_facts_cnt, 'items_cnt', w._lag_items_cnt)
           )::text AS trend
    FROM (
        SELECT grouped.*,
               lag(grouped.val, 1) OVER prev_w AS _lag_val,
               lag(grouped.facts_cnt, 1) OVER prev_w AS _lag_facts_cnt,
               lag(grouped.items_cnt, 1) OVER prev_w AS _lag_items_cnt
        FROM grouped
        WINDOW prev_w AS (PARTITION BY dt, dim, cat, sub ORDER BY period DESC)
    ) AS w
    WHERE w.period = 'current'
),
nested_subs AS (
    SELECT rows.* FROM (
        SELECT trended.*,
               json_agg(json_build_object('cat', trended.cat, 'sub', trended.sub, 'val', trended.val, 'facts_cnt', trended.facts_cnt))
                   FILTER (WHERE sub IS NOT NULL)
                   OVER (PARTITION BY cat, dt, dim ORDER BY sub ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING)::text AS subs
        FROM trended
    ) AS rows
    WHERE sub IS NULL
)
SELECT * FROM nested_subs
ORDER BY (cat = 'overall') DESC, dt, dim, cat, sub
$q$ AS q2 \gset

SELECT check_plan('case2_group_total_rolling', :'q2', 1, 1);
SELECT check_parity('case2_group_total_rolling', :'q2');

-- Case 3: Calendar-month periods (2025-11 vs 2025-10) with full 3-arm shape.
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
        ('current', daterange('2025-11-01', '2025-11-30', '[]'), CAST('0 day' AS interval)),
        ('current-1', daterange('2025-10-01', '2025-10-31', '[]'), CAST('1 month' AS interval))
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
    WHERE f.removed_at IS NULL AND f.event_date >= '2025-11-01' AND f.event_date <= '2025-11-30'
    UNION ALL
    SELECT f.id, f.member_id, f.doc,
           CAST('current-1' AS text) AS bucket_period,
           sm.set_name, sm.etype AS mtype,
           CAST(NULL AS date) AS bucket_date,
           CAST(NULL AS jsonb) AS bucket_season,
           CAST(NULL AS jsonb) AS dim
    FROM facts f
    INNER JOIN scoped_members sm ON sm.member_id = f.member_id
    WHERE f.removed_at IS NULL AND f.event_date >= '2025-10-01' AND f.event_date <= '2025-10-31'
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
),
grouped AS (
    SELECT coalesce(cat, 'overall') AS cat, sub, dt, period, season, dim,
           round(avg(score)::numeric, 6) AS val,
           CAST(sum(pos_cnt) AS int) AS pos_cnt,
           CAST(sum(neg_cnt) AS int) AS neg_cnt,
           CAST(sum(neu_cnt) AS int) AS neu_cnt,
           CAST(sum(items_cnt) AS int) AS items_cnt,
           coalesce(count(distinct(id)), 0) AS facts_cnt,
           count(distinct(member_id)) AS members_cnt,
           json_build_object(
               'value', round((100 * ((CAST(count(distinct(id)) FILTER (WHERE score >= 8.0) AS float) / nullif(count(distinct(id)), 0))
                                    - (CAST(count(distinct(id)) FILTER (WHERE score < 6.0) AS float) / nullif(count(distinct(id)), 0))))::numeric, 6),
               'high', count(distinct(id)) FILTER (WHERE score >= 8.0),
               'mid', count(distinct(id)) FILTER (WHERE score > 6.0 AND score < 8.0),
               'low', count(distinct(id)) FILTER (WHERE score <= 6.0)
           )::text AS band_ratio
    FROM (
        SELECT mi.*, ad.dt AS dt, ad.period AS period, ad.season AS season
        FROM all_dates ad
        LEFT JOIN mapped_items mi ON (ad.period = mi.bucket_period)
    ) AS mi
    GROUP BY cat, sub, dt, period, season, dim
)
SELECT * FROM grouped
ORDER BY period, (cat = 'overall') DESC, cat, sub NULLS FIRST
$q$ AS q3 \gset

SELECT check_plan('case3_group_total_cal', :'q3', 1, 1);
SELECT check_parity('case3_group_total_cal', :'q3');

-- Case 4: Empty period under all_dates LEFT JOIN (must emit NULL-agg row for empty period).
SELECT $q$
WITH periods AS (
    SELECT * FROM (VALUES
        ('current', daterange('2025-12-01', '2025-12-15', '[]'), CAST('0 day' AS interval)),
        ('current-1', daterange('2024-01-01', '2024-01-15', '[]'), CAST('1 year' AS interval))
    ) AS p(period, rng, step)
),
all_dates AS (
    SELECT period, CAST(NULL AS date) AS dt, CAST(NULL AS jsonb) AS season FROM periods
),
scoped_facts AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.doc, CAST('current' AS text) AS bucket_period
    FROM facts f
    WHERE f.removed_at IS NULL AND f.event_date >= '2025-12-01' AND f.event_date <= '2025-12-15'
      AND f.member_id IN (SELECT member_id FROM groups WHERE removed_at IS NULL AND group_id IN (10))
    UNION ALL
    SELECT f.id, f.member_id, f.doc, CAST('current-1' AS text) AS bucket_period
    FROM facts f
    WHERE f.removed_at IS NULL AND f.event_date >= '2024-01-01' AND f.event_date <= '2024-01-15'
      AND f.member_id IN (SELECT member_id FROM groups WHERE removed_at IS NULL AND group_id IN (10))
),
mapped_items AS (
    SELECT sf.id, sf.member_id, sf.bucket_period,
           CAST(NULL AS text) AS cat, CAST(NULL AS text) AS sub,
           avg(score) AS score,
           count(sf.id) FILTER (WHERE tag = 'pos') AS pos_cnt,
           count(sf.id) AS items_cnt
    FROM scoped_facts sf
    INNER JOIN LATERAL (
        SELECT cat AS src_cat, sub AS src_sub, tag, score
        FROM jsonb_to_recordset(sf.doc['items']) AS it(cat text, sub text, tag text, score float)
        WHERE it.score IS NOT NULL
    ) AS it ON true
    GROUP BY sf.id, sf.member_id, sf.bucket_period
)
SELECT coalesce(cat, 'overall') AS cat, sub, dt, period, season,
       round(avg(score)::numeric, 6) AS val,
       CAST(sum(pos_cnt) AS int) AS pos_cnt,
       CAST(sum(items_cnt) AS int) AS items_cnt,
       coalesce(count(distinct(id)), 0) AS facts_cnt,
       count(distinct(member_id)) AS members_cnt
FROM (
    SELECT mi.*, ad.dt AS dt, ad.period AS period, ad.season AS season
    FROM all_dates ad
    LEFT JOIN mapped_items mi ON (ad.period = mi.bucket_period)
) AS mi
GROUP BY cat, sub, dt, period, season
ORDER BY period
$q$ AS q4 \gset

SELECT check_plan('case4_empty_period_left_join', :'q4', 1, 1);
SELECT check_parity('case4_empty_period_left_join', :'q4');

DROP FUNCTION check_plan(text, text, int, int);
DROP FUNCTION check_parity(text, text);
DROP TABLE facts, item_map, pairs, groups, members;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
