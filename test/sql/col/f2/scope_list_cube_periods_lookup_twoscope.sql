-- SLC1 v2 list-cube: 2-period UNION ALL / periods CTE, two-scope cover
-- (has_cover_probe), list_lookup with bypass flag, and MATERIALIZED member CTE
-- on two-level per_fact aggregates with buckets, element_enum, distinct counts,
-- and 3-arm rollup.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.test_create_format1 = off;
SET TimeZone = 'UTC';

CREATE TABLE members (
    member_id int PRIMARY KEY,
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

CREATE TABLE parent_links (
    parent_id int NOT NULL,
    member_id int,
    group_id int,
    removed_at timestamp
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX parent_links_mem_idx
    ON parent_links (member_id, parent_id)
    WHERE removed_at IS NULL AND member_id IS NOT NULL;
CREATE UNIQUE INDEX parent_links_grp_idx
    ON parent_links (group_id, parent_id)
    WHERE removed_at IS NULL AND group_id IS NOT NULL;
CREATE INDEX groups_mem_grp_idx
    ON groups (member_id, group_id)
    WHERE removed_at IS NULL;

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

INSERT INTO members (member_id, etype, region)
SELECT g, CASE WHEN g % 2 = 0 THEN 'type_a' ELSE 'type_b' END, 'R' || (g % 3)
FROM generate_series(1, 60) g;

-- group 10 = members 1..30 (subset of parent 100); group 20 = members 31..60.
-- parent 100 covers group 10 via group link + direct members 31..45.
INSERT INTO groups (group_id, member_id, removed_at)
SELECT CASE WHEN g <= 30 THEN 10 ELSE 20 END, g, NULL
FROM generate_series(1, 60) g;

INSERT INTO parent_links (parent_id, member_id, group_id, removed_at)
SELECT 100, NULL::int, 10, NULL::timestamp
UNION ALL
SELECT 100, g, NULL::int, NULL::timestamp
FROM generate_series(31, 45) g;

-- Mapping rules:
-- For type_a: (C0, S0) -> (M0, MS0), (C1, S1) -> (M0, MS0) [two raw pairs merge into one!],
--             (C2, S2) -> (M1, MS1), (C3, S0) -> excluded by scope_ids / NULL.
-- For type_b: (C0, S0) -> (M2, MS2), (C1, S1) -> (M2, MS2), (C2, S2) -> (M1, MS1).
INSERT INTO item_map (id, etype, cat, sub, mapped_cat, mapped_sub, scope_ids) VALUES
    (1, 'type_a', 'C0', 'S0', 'M0', 'MS0', NULL),
    (2, 'type_a', 'C1', 'S1', 'M0', 'MS0', '{}'),
    (3, 'type_a', 'C2', 'S2', 'M1', 'MS1', '{}'),
    (4, 'type_a', 'C3', 'S0', 'EXCL', 'EXCL', '{1}'),
    (5, 'type_a', 'C3', 'S1', NULL, 'MS_NULL', '{}'),
    (6, 'type_b', 'C0', 'S0', 'M2', 'MS2', '{}'),
    (7, 'type_b', 'C1', 'S1', 'M2', 'MS2', NULL),
    (8, 'type_b', 'C2', 'S2', 'M1', 'MS1', '{}');

INSERT INTO facts (id, member_id, event_date, removed_at, doc)
SELECT
    g,
    1 + (g % 60),
    DATE '2025-11-01' + (g % 60),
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

VACUUM (FREEZE, ANALYZE) members, groups, parent_links, item_map, facts;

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
    pairs = 'parent_links(member_id, parent_id) using parent_links_mem_idx | parent_links(group_id, parent_id) using parent_links_grp_idx via groups(group_id, member_id) using groups_active_idx',
    measures = 'doc.items[].score: [6.0, 8.0]'
) WHERE removed_at IS NULL;

ANALYZE members, groups, parent_links, item_map, facts;

CREATE FUNCTION check_plan(label text, q text, want_summary int, want_stored int)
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
    IF n_sum <> want_summary OR n_stored <> want_stored THEN
        RAISE EXCEPTION '%: got summary=% stored=%, want summary=% stored=%',
            label, n_sum, n_stored, want_summary, want_stored;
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

-- Case 1: 2-period UNION ALL (rolling 15d current + previous) two-level per_fact
-- + element_enum + buckets + count(DISTINCT id) + count(DISTINCT member_id) + 3-arm rollup
SELECT $q$
WITH periods AS (
    SELECT 'current'::text AS period, DATE '2025-12-01' AS lo, DATE '2025-12-15' AS hi
    UNION ALL
    SELECT 'previous'::text AS period, DATE '2025-11-16' AS lo, DATE '2025-11-30' AS hi
)
SELECT period, cat, sub,
       round(avg(ev_score)::numeric, 6) AS avg_score,
       count(*) FILTER (WHERE ev_score < 6.0) AS low_cnt,
       count(*) FILTER (WHERE ev_score >= 6.0 AND ev_score < 8.0) AS mid_cnt,
       count(DISTINCT id) FILTER (WHERE ev_score >= 8.0) AS high_cnt,
       sum(pos_cnt)::bigint AS pos_cnt,
       sum(entry_cnt)::bigint AS entry_cnt,
       count(DISTINCT id) AS fact_cnt,
       count(DISTINCT member_id) AS mem_cnt
FROM (
    SELECT p.period, f.id, f.member_id, en.cat, en.sub,
           avg(en.score) AS ev_score,
           count(f.id) FILTER (WHERE en.tag = 'pos') AS pos_cnt,
           count(f.id) AS entry_cnt
    FROM facts f
    JOIN periods p ON f.event_date >= p.lo AND f.event_date <= p.hi
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS en(cat text, sub text, tag text, score float8)
    WHERE f.removed_at IS NULL
      AND f.member_id IN (SELECT member_id FROM groups WHERE removed_at IS NULL AND group_id IN (10))
      AND en.score IS NOT NULL
    GROUP BY p.period, f.id, f.member_id, en.cat, en.sub
) a
GROUP BY period, cat, sub
UNION ALL
SELECT period, cat, NULL::text AS sub,
       round(avg(ev_score)::numeric, 6) AS avg_score,
       count(*) FILTER (WHERE ev_score < 6.0) AS low_cnt,
       count(*) FILTER (WHERE ev_score >= 6.0 AND ev_score < 8.0) AS mid_cnt,
       count(DISTINCT id) FILTER (WHERE ev_score >= 8.0) AS high_cnt,
       sum(pos_cnt)::bigint AS pos_cnt,
       sum(entry_cnt)::bigint AS entry_cnt,
       count(DISTINCT id) AS fact_cnt,
       count(DISTINCT member_id) AS mem_cnt
FROM (
    SELECT p.period, f.id, f.member_id, en.cat,
           avg(en.score) AS ev_score,
           count(f.id) FILTER (WHERE en.tag = 'pos') AS pos_cnt,
           count(f.id) AS entry_cnt
    FROM facts f
    JOIN periods p ON f.event_date >= p.lo AND f.event_date <= p.hi
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS en(cat text, sub text, tag text, score float8)
    WHERE f.removed_at IS NULL
      AND f.member_id IN (SELECT member_id FROM groups WHERE removed_at IS NULL AND group_id IN (10))
      AND en.score IS NOT NULL
    GROUP BY p.period, f.id, f.member_id, en.cat
) b
GROUP BY period, cat
ORDER BY 1, 2 NULLS LAST, 3 NULLS LAST
$q$ AS q1 \gset

SELECT check_plan('case1_periods_2arm', :'q1', 2, 2);
SELECT check_parity('case1_periods_2arm', :'q1');

-- Case 2: Two-scope (parent_links 2-hop UNION + groups with has_cover_probe) two-level per_fact
SELECT $q$
WITH per_fact AS (
    SELECT f.id, f.member_id, en.cat, en.sub,
           avg(en.score) AS ev_score,
           count(f.id) FILTER (WHERE en.tag = 'pos') AS pos_cnt
    FROM facts f
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS en(cat text, sub text, tag text, score float8)
    WHERE f.removed_at IS NULL
      AND f.event_date >= DATE '2025-11-15' AND f.event_date <= DATE '2025-12-15'
      AND f.member_id IN (
          SELECT member_id FROM parent_links
          WHERE removed_at IS NULL AND parent_id = 100 AND member_id IS NOT NULL
          UNION
          SELECT g.member_id FROM parent_links pl
          JOIN groups g ON g.group_id = pl.group_id
          WHERE pl.removed_at IS NULL AND g.removed_at IS NULL
            AND pl.parent_id = 100 AND pl.group_id IS NOT NULL
      )
      AND f.member_id IN (SELECT member_id FROM groups WHERE removed_at IS NULL AND group_id IN (10))
      AND en.score IS NOT NULL
    GROUP BY f.id, f.member_id, en.cat, en.sub
)
SELECT cat, sub,
       round(avg(ev_score)::numeric, 6) AS avg_score,
       sum(pos_cnt)::bigint AS pos_cnt,
       count(DISTINCT id) AS fact_cnt,
       count(DISTINCT member_id) AS mem_cnt
FROM per_fact
GROUP BY cat, sub
ORDER BY cat, sub
$q$ AS q2 \gset

SELECT check_plan('case2_twoscope', :'q2', 1, 1);
SELECT check_parity('case2_twoscope', :'q2');

-- Case 3: list_lookup (LEFT JOIN LATERAL item_map with bypass jsonb key) two-level per_fact
SELECT $q$
WITH periods AS (
    SELECT * FROM (VALUES
        ('current'::text, daterange('2025-12-01', '2025-12-15', '[]')),
        ('previous'::text, daterange('2025-11-16', '2025-11-30', '[]'))
    ) p(period, rng)
),
base_facts AS (
    SELECT f.id, f.member_id, p.period, m.etype, f.doc
    FROM facts f
    JOIN periods p ON f.event_date <@ p.rng
    JOIN members m ON m.member_id = f.member_id
    WHERE f.removed_at IS NULL
      AND f.member_id IN (SELECT member_id FROM groups WHERE removed_at IS NULL AND group_id IN (10))
),
mapped_items AS (
    SELECT bf.id, bf.member_id, bf.period, mi.cat, mi.sub, mi.tag, mi.score
    FROM base_facts bf
    JOIN LATERAL (
        SELECT CASE WHEN jsonb_exists(bf.doc, 'bypass') THEN it.src_cat ELSE rm.mapped_cat END AS cat,
               CASE WHEN jsonb_exists(bf.doc, 'bypass') THEN it.src_sub ELSE rm.mapped_sub END AS sub,
               it.tag, it.score
        FROM LATERAL (
            SELECT cat AS src_cat, sub AS src_sub, tag, score
            FROM jsonb_to_recordset(bf.doc -> 'items') AS it(cat text, sub text, tag text, score float8)
            WHERE it.score IS NOT NULL
        ) it
        LEFT JOIN LATERAL (
            SELECT mapped_cat, mapped_sub
            FROM item_map
            WHERE mapped_cat IS NOT NULL
              AND COALESCE(scope_ids, '{}'::int[]) = '{}'::int[]
              AND item_map.etype = bf.etype
              AND item_map.cat = it.src_cat
              AND item_map.sub = it.src_sub
              AND NOT jsonb_exists(bf.doc, 'bypass')
            LIMIT 1
        ) rm ON true
    ) mi ON true
    WHERE mi.cat IS NOT NULL
),
per_fact AS (
    SELECT id, member_id, period, cat, sub,
           avg(score) AS ev_score,
           count(id) FILTER (WHERE tag = 'pos') AS pos_cnt,
           count(id) AS entry_cnt
    FROM mapped_items
    GROUP BY id, member_id, period, cat, sub
)
SELECT period, cat, sub,
       round(avg(ev_score)::numeric, 6) AS avg_score,
       count(*) FILTER (WHERE ev_score < 6.0) AS low_cnt,
       count(*) FILTER (WHERE ev_score >= 6.0 AND ev_score < 8.0) AS mid_cnt,
       count(DISTINCT id) FILTER (WHERE ev_score >= 8.0) AS high_cnt,
       sum(pos_cnt)::bigint AS pos_cnt,
       sum(entry_cnt)::bigint AS entry_cnt,
       count(DISTINCT id) AS fact_cnt,
       count(DISTINCT member_id) AS mem_cnt
FROM per_fact
GROUP BY period, cat, sub
ORDER BY period, cat, sub
$q$ AS q3 \gset

SELECT check_plan('case3_list_lookup_periods', :'q3', 1, 1);
SELECT check_parity('case3_list_lookup_periods', :'q3');

-- Case 4: MATERIALIZED member CTE + 2-period 3-arm rollup two-level per_fact
SELECT $q$
WITH scoped_members AS MATERIALIZED (
    SELECT member_id FROM groups WHERE removed_at IS NULL AND group_id = 10
),
periods AS (
    SELECT 'current'::text AS period, DATE '2025-12-01' AS lo, DATE '2025-12-15' AS hi
    UNION ALL
    SELECT 'previous'::text AS period, DATE '2025-11-16' AS lo, DATE '2025-11-30' AS hi
)
SELECT period, cat, sub,
       round(avg(ev_score)::numeric, 6) AS avg_score,
       count(*) FILTER (WHERE ev_score < 6.0) AS low_cnt,
       count(*) FILTER (WHERE ev_score >= 6.0 AND ev_score < 8.0) AS mid_cnt,
       count(DISTINCT id) FILTER (WHERE ev_score >= 8.0) AS high_cnt,
       sum(pos_cnt)::bigint AS pos_cnt,
       count(DISTINCT id) AS fact_cnt,
       count(DISTINCT member_id) AS mem_cnt
FROM (
    SELECT p.period, f.id, f.member_id, en.cat, en.sub,
           avg(en.score) AS ev_score,
           count(f.id) FILTER (WHERE en.tag = 'pos') AS pos_cnt
    FROM facts f
    JOIN periods p ON f.event_date >= p.lo AND f.event_date <= p.hi
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS en(cat text, sub text, tag text, score float8)
    WHERE f.removed_at IS NULL
      AND f.member_id IN (SELECT member_id FROM scoped_members)
      AND en.score IS NOT NULL
    GROUP BY p.period, f.id, f.member_id, en.cat, en.sub
) a
GROUP BY period, cat, sub
UNION ALL
SELECT period, cat, NULL::text AS sub,
       round(avg(ev_score)::numeric, 6) AS avg_score,
       count(*) FILTER (WHERE ev_score < 6.0) AS low_cnt,
       count(*) FILTER (WHERE ev_score >= 6.0 AND ev_score < 8.0) AS mid_cnt,
       count(DISTINCT id) FILTER (WHERE ev_score >= 8.0) AS high_cnt,
       sum(pos_cnt)::bigint AS pos_cnt,
       count(DISTINCT id) AS fact_cnt,
       count(DISTINCT member_id) AS mem_cnt
FROM (
    SELECT p.period, f.id, f.member_id, en.cat,
           avg(en.score) AS ev_score,
           count(f.id) FILTER (WHERE en.tag = 'pos') AS pos_cnt
    FROM facts f
    JOIN periods p ON f.event_date >= p.lo AND f.event_date <= p.hi
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS en(cat text, sub text, tag text, score float8)
    WHERE f.removed_at IS NULL
      AND f.member_id IN (SELECT member_id FROM scoped_members)
      AND en.score IS NOT NULL
    GROUP BY p.period, f.id, f.member_id, en.cat
) b
GROUP BY period, cat
UNION ALL
SELECT period, NULL::text AS cat, NULL::text AS sub,
       round(avg(ev_score)::numeric, 6) AS avg_score,
       count(*) FILTER (WHERE ev_score < 6.0) AS low_cnt,
       count(*) FILTER (WHERE ev_score >= 6.0 AND ev_score < 8.0) AS mid_cnt,
       count(DISTINCT id) FILTER (WHERE ev_score >= 8.0) AS high_cnt,
       sum(pos_cnt)::bigint AS pos_cnt,
       count(DISTINCT id) AS fact_cnt,
       count(DISTINCT member_id) AS mem_cnt
FROM (
    SELECT p.period, f.id, f.member_id,
           avg(en.score) AS ev_score,
           count(f.id) FILTER (WHERE en.tag = 'pos') AS pos_cnt
    FROM facts f
    JOIN periods p ON f.event_date >= p.lo AND f.event_date <= p.hi
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS en(cat text, sub text, tag text, score float8)
    WHERE f.removed_at IS NULL
      AND f.member_id IN (SELECT member_id FROM scoped_members)
      AND en.score IS NOT NULL
    GROUP BY p.period, f.id, f.member_id
) c
GROUP BY period
ORDER BY 1, 2 NULLS LAST, 3 NULLS LAST
$q$ AS q4 \gset

SELECT check_plan('case4_mat_cte_periods_3arm', :'q4', 3, 3);
SELECT check_parity('case4_mat_cte_periods_3arm', :'q4');

DROP FUNCTION check_plan(text, text, int, int);
DROP FUNCTION check_parity(text, text);
DROP TABLE facts, item_map, parent_links, groups, members;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
