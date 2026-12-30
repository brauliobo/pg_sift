-- Two-level list-cube cost vs stored sift_preagg on 31-day 2-period queries.
-- Sift Scope Summary (SLC1) must beat Sift Two-Level Aggregate (sift_preagg)
-- on 1-arm overall, 3-arm group rollup, and 3-arm filtered MATERIALIZED CTE.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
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

CREATE TABLE map_rules (
    id int PRIMARY KEY,
    etype text,
    cat text,
    sub text,
    mapped_cat text,
    mapped_sub text,
    scope_ids int[]
) WITH (autovacuum_enabled = false);
CREATE INDEX map_rules_key ON map_rules (etype, cat, sub);
CREATE INDEX map_rules_journal ON map_rules USING sift_col (id) WITH (track_changes = 'id');

CREATE TABLE facts (
    id int PRIMARY KEY,
    member_id int NOT NULL,
    event_date date NOT NULL,
    removed_at timestamp,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

-- 20 members across 3 groups (group 10: 1..10, group 20: 11..15, group 30: 16..20).
INSERT INTO members (member_id, label, etype, region)
SELECT g, 'M-' || g, CASE WHEN g % 2 = 0 THEN 'type_a' ELSE 'type_b' END, 'R' || (g % 2)
FROM generate_series(1, 20) g;

INSERT INTO groups (group_id, member_id, removed_at)
SELECT CASE WHEN g <= 10 THEN 10 WHEN g <= 15 THEN 20 ELSE 30 END, g, NULL
FROM generate_series(1, 20) g;

INSERT INTO pairs (parent_id, member_id, group_id, removed_at) VALUES
    (100, NULL, 10, NULL),
    (100, NULL, 20, NULL),
    (100, 16, NULL, NULL),
    (100, 17, NULL, NULL);

INSERT INTO map_rules (id, etype, cat, sub, mapped_cat, mapped_sub, scope_ids) VALUES
    (1, 'type_a', 'C0', 'S0', 'M0', 'MS0', NULL),
    (2, 'type_a', 'C1', 'S1', 'M0', 'MS0', '{}'),
    (3, 'type_a', 'C2', 'S2', 'M1', 'MS1', '{}'),
    (4, 'type_a', 'C3', 'S0', 'EXCL', 'EXCL', '{1}'),
    (5, 'type_b', 'C0', 'S0', 'M2', 'MS2', '{}'),
    (6, 'type_b', 'C1', 'S1', 'M2', 'MS2', NULL),
    (7, 'type_b', 'C2', 'S2', 'M1', 'MS1', '{}');

-- 3,200 facts across 65 days (2025-10-28 .. 2025-12-31), 20 members.
INSERT INTO facts (id, member_id, event_date, removed_at, doc)
SELECT
    g,
    1 + (g % 20),
    DATE '2025-10-28' + (g % 65),
    NULL,
    CASE WHEN g % 5 = 0 THEN '{"bypass": true}'::jsonb ELSE '{}'::jsonb END ||
    jsonb_build_object(
        'items',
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
    )
FROM generate_series(1, 3200) g;

VACUUM (FREEZE, ANALYZE) members, groups, pairs, map_rules, facts;

SELECT $$member_id -> members(member_id, etype) | map_rules(etype, cat=cat, sub=sub) -> (mapped_cat, mapped_sub) where COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND mapped_cat IS NOT NULL bypass doc.bypass$$ AS preagg_lookup \gset
SELECT $$doc.items: member_id -> members(member_id, etype) | map_rules(etype, cat=cat, sub=sub) -> (mapped_cat, mapped_sub) where COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND mapped_cat IS NOT NULL bypass doc.bypass$$ AS scope_lookup \gset

CREATE INDEX facts_col ON facts USING sift_col (
    id, member_id, event_date, removed_at, doc
) WITH (
    key_order = 'member_id, event_date',
    paths = 'doc.bypass astext, doc.items[]{cat astext, sub astext, tag astext, score float8}',
    preagg = basic
);

CREATE INDEX facts_preagg_month ON facts USING sift_preagg (
    member_id, date_trunc('month', event_date::timestamp)
) WITH (
    base = facts_col,
    unnest = 'doc.items',
    dims = 'mapped_cat, mapped_sub',
    measures = 'avg(score), count(score), buckets(score, 6.0, 8.0), per_fact',
    element_enum = tag,
    list_lookup = :'preagg_lookup',
    granularity = part
) WHERE removed_at IS NULL;

CREATE INDEX facts_preagg_day ON facts USING sift_preagg (
    member_id, event_date
) WITH (
    base = facts_col,
    unnest = 'doc.items',
    dims = 'mapped_cat, mapped_sub',
    measures = 'avg(score), count(score), buckets(score, 6.0, 8.0), per_fact',
    element_enum = tag,
    list_lookup = :'preagg_lookup',
    granularity = part
) WHERE removed_at IS NULL;

CREATE INDEX facts_scope_group ON facts USING sift_scope (member_id, event_date) WITH (
    base = facts_col,
    pairs = 'groups(member_id, group_id) using groups_active_idx',
    measures = 'doc.items[].score: [6.0, 8.0]',
    list_lookup = :'scope_lookup'
) WHERE removed_at IS NULL;

CREATE INDEX facts_scope_parent ON facts USING sift_scope (member_id, event_date) WITH (
    base = facts_col,
    pairs = 'pairs(member_id, parent_id) using pairs_mem_idx | pairs(group_id, parent_id) using pairs_grp_idx via groups(group_id, member_id) using groups_active_idx',
    measures = 'doc.items[].score: [6.0, 8.0]'
) WHERE removed_at IS NULL;

ANALYZE members, groups, pairs, map_rules, facts;

CREATE FUNCTION check_scope_wins(label text, q text)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    p jsonb;
    n_sum int;
    n_two int;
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
        count(*) FILTER (WHERE n->>'Custom Plan Provider' = 'Sift Two-Level Aggregate'),
        COALESCE(sum((n->>'Stored Summaries Read')::int), 0)
    INTO n_sum, n_two, n_stored
    FROM nodes;
    IF n_sum < 1 OR n_two > 0 OR n_stored < 1 THEN
        RAISE EXCEPTION '%: expected Sift Scope Summary (stored>=1, two_level=0), got summary=% two_level=% stored=%',
            label, n_sum, n_two, n_stored;
    END IF;
    RETURN format('%s: summary=%s two_level=%s stored=%s', label, n_sum, n_two, n_stored);
END $$;

CREATE FUNCTION check_scope_parity(label text, q text)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    d1 bigint;
    d2 bigint;
BEGIN
    EXECUTE 'CREATE TEMP TABLE _scope_on AS ' || q;
    PERFORM set_config('sift.agg_scope', 'off', true);
    EXECUTE 'CREATE TEMP TABLE _scope_off AS ' || q;
    PERFORM set_config('sift.agg_scope', 'on', true);
    SELECT count(*) INTO d1 FROM (SELECT * FROM _scope_on EXCEPT ALL SELECT * FROM _scope_off) t;
    SELECT count(*) INTO d2 FROM (SELECT * FROM _scope_off EXCEPT ALL SELECT * FROM _scope_on) t;
    DROP TABLE _scope_on, _scope_off;
    IF d1 <> 0 OR d2 <> 0 THEN
        RAISE EXCEPTION '%: PARITY MISMATCH scope_on-scope_off=% scope_off-scope_on=%', label, d1, d2;
    END IF;
    RETURN label || ': parity OK';
END $$;

-- Case 1: 1-arm overall 2-period 31-day query (all_dates LEFT JOIN mapped_items).
SELECT $q$
WITH periods AS (
    SELECT * FROM (VALUES
        ('current', daterange('2025-12-01', '2025-12-31', '[]'), CAST('0 day' AS interval)),
        ('current-1', daterange('2025-10-31', '2025-11-30', '[]'), CAST('31 day' AS interval))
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
      AND f.event_date >= '2025-12-01' AND f.event_date <= '2025-12-31'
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
      AND f.event_date >= '2025-10-31' AND f.event_date <= '2025-11-30'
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

SELECT check_scope_wins('case1_1arm_overall_31d', :'q1');
SELECT check_scope_parity('case1_1arm_overall_31d', :'q1');

-- Case 2: 3-arm rollup 2-period 31-day group query.
SELECT $q$
WITH periods AS (
    SELECT * FROM (VALUES
        ('current', daterange('2025-12-01', '2025-12-31', '[]'), CAST('0 day' AS interval)),
        ('current-1', daterange('2025-10-31', '2025-11-30', '[]'), CAST('31 day' AS interval))
    ) AS p(period, rng, step)
),
all_dates AS (
    SELECT period, CAST(NULL AS date) AS dt, CAST(NULL AS jsonb) AS season FROM periods
),
scoped_facts AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.doc,
           CAST('current' AS text) AS bucket_period,
           m.etype AS mtype,
           CAST(NULL AS date) AS bucket_date,
           CAST(NULL AS jsonb) AS bucket_season,
           CAST(NULL AS jsonb) AS dim
    FROM facts f
    INNER JOIN members m ON m.member_id = f.member_id
    WHERE f.removed_at IS NULL
      AND f.event_date >= '2025-12-01' AND f.event_date <= '2025-12-31'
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
           m.etype AS mtype,
           CAST(NULL AS date) AS bucket_date,
           CAST(NULL AS jsonb) AS bucket_season,
           CAST(NULL AS jsonb) AS dim
    FROM facts f
    INNER JOIN members m ON m.member_id = f.member_id
    WHERE f.removed_at IS NULL
      AND f.event_date >= '2025-10-31' AND f.event_date <= '2025-11-30'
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
            FROM map_rules
            WHERE COALESCE(scope_ids, '{}'::int[]) = '{}'::int[]
              AND mapped_cat IS NOT NULL
              AND map_rules.etype = sf.mtype
              AND map_rules.cat = it.src_cat
              AND map_rules.sub = it.src_sub
              AND map_rules.mapped_cat IS NOT NULL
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

SELECT check_scope_wins('case2_3arm_group_31d', :'q2');
SELECT check_scope_parity('case2_3arm_group_31d', :'q2');

-- Case 3: 3-arm rollup 2-period 31-day filtered MATERIALIZED member CTE query.
SELECT $q$
WITH scoped_members AS MATERIALIZED (
    SELECT m.*, jsonb_build_object('id', m.member_id, 'name', m.label) AS perset, 'base' AS set_name
    FROM members m
    WHERE m.region = 'R0'
      AND m.member_id IN (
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
        ('current', daterange('2025-12-01', '2025-12-31', '[]'), CAST('0 day' AS interval)),
        ('current-1', daterange('2025-10-31', '2025-11-30', '[]'), CAST('31 day' AS interval))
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
    WHERE f.removed_at IS NULL AND f.event_date >= '2025-12-01' AND f.event_date <= '2025-12-31'
    UNION ALL
    SELECT f.id, f.member_id, f.doc,
           CAST('current-1' AS text) AS bucket_period,
           sm.set_name, sm.etype AS mtype,
           CAST(NULL AS date) AS bucket_date,
           CAST(NULL AS jsonb) AS bucket_season,
           CAST(NULL AS jsonb) AS dim
    FROM facts f
    INNER JOIN scoped_members sm ON sm.member_id = f.member_id
    WHERE f.removed_at IS NULL AND f.event_date >= '2025-10-31' AND f.event_date <= '2025-11-30'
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
            FROM map_rules
            WHERE COALESCE(scope_ids, '{}'::int[]) = '{}'::int[]
              AND mapped_cat IS NOT NULL
              AND map_rules.etype = sf.mtype
              AND map_rules.cat = it.src_cat
              AND map_rules.sub = it.src_sub
              AND map_rules.mapped_cat IS NOT NULL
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
$q$ AS q3 \gset

SELECT check_scope_wins('case3_3arm_mat_cte_31d', :'q3');
SELECT check_scope_parity('case3_3arm_mat_cte_31d', :'q3');

DROP FUNCTION check_scope_wins(text, text);
DROP FUNCTION check_scope_parity(text, text);
DROP TABLE facts, map_rules, pairs, groups, members;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
