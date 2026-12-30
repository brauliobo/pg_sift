-- SLC1 v2 list-cube: fact-level scope dimension grouping (int dim, text dim,
-- CASE WHEN f.code IN (SELECT code FROM ref_codes) THEN jsonb_build_object(...)
-- ELSE NULL END, and JSONB text path dim) on 3-arm 2-period list_lookup
-- two-level queries.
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

CREATE TABLE ref_codes (
    code text PRIMARY KEY
) WITH (autovacuum_enabled = false);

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
    dim1 int,
    dim2 text,
    code text,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO members (member_id, label, etype, region)
SELECT g, 'M-' || g, CASE WHEN g % 2 = 0 THEN 'type_a' ELSE 'type_b' END, 'R' || (g % 3)
FROM generate_series(1, 30) g;

INSERT INTO groups (group_id, member_id, removed_at)
SELECT CASE WHEN g <= 15 THEN 10 ELSE 20 END, g, NULL
FROM generate_series(1, 30) g;

INSERT INTO pairs (parent_id, member_id, group_id, removed_at)
SELECT 100, NULL::int, 10, NULL::timestamp
UNION ALL
SELECT 100, g, NULL::int, NULL::timestamp
FROM generate_series(16, 25) g;

INSERT INTO ref_codes (code) VALUES ('C_ALPHA'), ('C_BETA');

INSERT INTO item_map (id, etype, cat, sub, mapped_cat, mapped_sub, scope_ids) VALUES
    (1, 'type_a', 'C0', 'S0', 'M0', 'MS0', NULL),
    (2, 'type_a', 'C1', 'S1', 'M0', 'MS0', '{}'),
    (3, 'type_a', 'C2', 'S2', 'M1', 'MS1', '{}'),
    (4, 'type_a', 'C3', 'S0', 'EXCL', 'EXCL', '{1}'),
    (5, 'type_b', 'C0', 'S0', 'M2', 'MS2', '{}'),
    (6, 'type_b', 'C1', 'S1', 'M2', 'MS2', NULL),
    (7, 'type_b', 'C2', 'S2', 'M1', 'MS1', '{}');

INSERT INTO facts (id, member_id, event_date, removed_at, dim1, dim2, code, doc)
SELECT
    g,
    1 + (g % 30),
    DATE '2025-11-16' + ((g * 7) % 30),
    NULL,
    CASE WHEN g % 7 = 0 THEN NULL ELSE 100 + (g % 3) END,
    CASE WHEN g % 9 = 0 THEN NULL ELSE 'D_' || (g % 4) END,
    CASE
        WHEN g % 5 = 0 THEN 'C_ALPHA'
        WHEN g % 5 = 1 THEN 'C_BETA'
        WHEN g % 5 = 2 THEN 'C_GAMMA'
        WHEN g % 5 = 3 THEN 'C_DELTA'
        ELSE NULL
    END,
    CASE WHEN g % 5 = 0 THEN '{"bypass": true}'::jsonb ELSE '{}'::jsonb END ||
    CASE WHEN g % 6 = 0 THEN '{}'::jsonb ELSE jsonb_build_object('attr', 'A_' || (g % 3)) END ||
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
FROM generate_series(1, 900) g;

VACUUM (FREEZE, ANALYZE) members, groups, pairs, ref_codes, item_map, facts;

SELECT $$doc.items: member_id -> members(member_id, etype) | item_map(etype, cat=cat, sub=sub) -> (mapped_cat, mapped_sub) where COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND mapped_cat IS NOT NULL bypass doc.bypass$$ AS lookup \gset

CREATE INDEX facts_col ON facts USING sift_col (
    id, member_id, event_date, removed_at, dim1, dim2, code, doc
) WITH (
    key_order = 'member_id, event_date',
    paths = 'doc.bypass astext, doc.attr astext, doc.items[]{cat astext, sub astext, tag astext, score float8}',
    preagg = basic,
    list_lookup = :'lookup'
);

CREATE INDEX facts_scope_group ON facts USING sift_scope (member_id, event_date) WITH (
    base = facts_col,
    pairs = 'groups(member_id, group_id) using groups_active_idx',
    dims = 'dim1, dim2, code, doc.attr',
    measures = 'doc.items[].score: [6.0, 8.0]'
) WHERE removed_at IS NULL;

CREATE INDEX facts_scope_parent ON facts USING sift_scope (member_id, event_date) WITH (
    base = facts_col,
    pairs = 'pairs(member_id, parent_id) using pairs_mem_idx | pairs(group_id, parent_id) using pairs_grp_idx via groups(group_id, member_id) using groups_active_idx',
    dims = 'dim1, dim2, code, doc.attr',
    measures = 'doc.items[].score: [6.0, 8.0]'
) WHERE removed_at IS NULL;

ANALYZE members, groups, pairs, ref_codes, item_map, facts;

CREATE FUNCTION pg_temp.check_fact_dim(label text, q text)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    p jsonb;
    d1 bigint;
    d2 bigint;
    n_summary int;
    stored int;
    raw int;
    src text;
BEGIN
    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    EXECUTE 'CREATE TEMP TABLE _fd_want AS ' || q;
    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);

    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE _fd_got AS ' || q INTO j;

    SELECT count(*) INTO d1 FROM (TABLE _fd_want EXCEPT ALL TABLE _fd_got) x;
    SELECT count(*) INTO d2 FROM (TABLE _fd_got EXCEPT ALL TABLE _fd_want) x;
    DROP TABLE _fd_want, _fd_got;

    p := j #> '{0,Plan}';
    n_summary := coalesce((SELECT count(*) FROM jsonb_path_query(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Summary")') x), 0);
    stored := coalesce((SELECT sum(x::int) FROM jsonb_path_query(p, 'strict $.** ? (@."Actual Loops" > 0)."Stored Summaries Read"') x), 0);
    raw := coalesce((SELECT sum(x::int) FROM jsonb_path_query(p, 'strict $.** ? (@."Actual Loops" > 0)."Sift"."Granules"."Scanned"') x), 0);
    src := (SELECT x #>> '{}' FROM jsonb_path_query(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Summary")."Scope Source"') x LIMIT 1);

    IF d1 <> 0 OR d2 <> 0 THEN
        RETURN format('%s: DIFF=%s/%s', label, d1, d2);
    END IF;
    IF n_summary = 0 OR stored = 0 OR raw > 0 OR src IS DISTINCT FROM 'Stored summary' THEN
        RETURN format('%s: BAD_PLAN summary=%s stored=%s raw=%s src=%s', label, n_summary, stored, raw, coalesce(src, 'NULL'));
    END IF;
    RETURN label || ': ok';
END $$;

-- Case 1: 3-arm 2-period list_lookup two-level query with GROUP BY f.dim1 (int dim)
SELECT $q$
WITH scoped_members AS MATERIALIZED (
    SELECT m.* FROM members m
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
        ('current', daterange('2025-12-01', '2025-12-15', '[]')),
        ('previous', daterange('2025-11-16', '2025-11-30', '[]'))
    ) AS p(period, rng)
),
all_dates AS (
    SELECT period FROM periods
),
scoped_facts AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.doc, 'current'::text AS bucket_period, sm.etype AS mtype, f.dim1 AS dim
    FROM facts f INNER JOIN scoped_members sm ON sm.member_id = f.member_id
    WHERE f.removed_at IS NULL AND f.event_date >= '2025-12-01' AND f.event_date <= '2025-12-15'
    UNION ALL
    SELECT f.id, f.member_id, f.doc, 'previous'::text AS bucket_period, sm.etype AS mtype, f.dim1 AS dim
    FROM facts f INNER JOIN scoped_members sm ON sm.member_id = f.member_id
    WHERE f.removed_at IS NULL AND f.event_date >= '2025-11-16' AND f.event_date <= '2025-11-30'
),
mapped_item_rows AS NOT MATERIALIZED (
    SELECT sf.id, sf.member_id, sf.bucket_period, sf.dim, mi.cat, mi.sub, mi.tag, mi.score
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
            SELECT mapped_cat, mapped_sub FROM item_map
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
            SELECT r.id, r.member_id, r.bucket_period, r.dim, r.cat, r.sub,
                   avg(score) AS score,
                   count(r.id) FILTER (WHERE tag = 'pos') AS pos_cnt,
                   count(r.id) AS items_cnt
            FROM mapped_item_rows r WHERE r.cat IS NOT NULL
            GROUP BY r.id, r.member_id, r.bucket_period, r.dim, r.cat, r.sub
            UNION ALL
            SELECT r.id, r.member_id, r.bucket_period, r.dim, r.cat, CAST(NULL AS text) AS sub,
                   avg(score) AS score,
                   count(r.id) FILTER (WHERE tag = 'pos') AS pos_cnt,
                   count(r.id) AS items_cnt
            FROM mapped_item_rows r WHERE r.cat IS NOT NULL
            GROUP BY r.id, r.member_id, r.bucket_period, r.dim, r.cat
        ) t1
        UNION ALL
        SELECT r.id, r.member_id, r.bucket_period, r.dim, CAST(NULL AS text) AS cat, CAST(NULL AS text) AS sub,
               avg(score) AS score,
               count(r.id) FILTER (WHERE tag = 'pos') AS pos_cnt,
               count(r.id) AS items_cnt
        FROM mapped_item_rows r
        GROUP BY r.id, r.member_id, r.bucket_period, r.dim
    ) t2
)
SELECT period, dim, coalesce(cat, 'overall') AS cat, sub,
       round(avg(score)::numeric, 6) AS avg_score,
       count(DISTINCT id) FILTER (WHERE score < 6.0) AS low_cnt,
       count(DISTINCT id) FILTER (WHERE score >= 6.0 AND score < 8.0) AS mid_cnt,
       count(DISTINCT id) FILTER (WHERE score >= 8.0) AS high_cnt,
       sum(pos_cnt)::bigint AS pos_cnt,
       sum(items_cnt)::bigint AS items_cnt,
       count(DISTINCT id) AS fact_cnt,
       count(DISTINCT member_id) AS mem_cnt
FROM (
    SELECT mi.*, ad.period AS period
    FROM all_dates ad
    LEFT JOIN mapped_items mi ON (ad.period = mi.bucket_period)
) mi
GROUP BY period, dim, cat, sub
ORDER BY 1, 2 NULLS LAST, 3, 4 NULLS LAST
$q$ AS q1 \gset

SELECT pg_temp.check_fact_dim('case1_dim1_int', :'q1');

-- Case 2: 3-arm 2-period list_lookup two-level query with GROUP BY f.dim2 (text dim)
SELECT $q$
WITH scoped_members AS MATERIALIZED (
    SELECT m.* FROM members m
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
        ('current', daterange('2025-12-01', '2025-12-15', '[]')),
        ('previous', daterange('2025-11-16', '2025-11-30', '[]'))
    ) AS p(period, rng)
),
all_dates AS (
    SELECT period FROM periods
),
scoped_facts AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.doc, 'current'::text AS bucket_period, sm.etype AS mtype, f.dim2 AS dim
    FROM facts f INNER JOIN scoped_members sm ON sm.member_id = f.member_id
    WHERE f.removed_at IS NULL AND f.event_date >= '2025-12-01' AND f.event_date <= '2025-12-15'
    UNION ALL
    SELECT f.id, f.member_id, f.doc, 'previous'::text AS bucket_period, sm.etype AS mtype, f.dim2 AS dim
    FROM facts f INNER JOIN scoped_members sm ON sm.member_id = f.member_id
    WHERE f.removed_at IS NULL AND f.event_date >= '2025-11-16' AND f.event_date <= '2025-11-30'
),
mapped_item_rows AS NOT MATERIALIZED (
    SELECT sf.id, sf.member_id, sf.bucket_period, sf.dim, mi.cat, mi.sub, mi.tag, mi.score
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
            SELECT mapped_cat, mapped_sub FROM item_map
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
            SELECT r.id, r.member_id, r.bucket_period, r.dim, r.cat, r.sub,
                   avg(score) AS score,
                   count(r.id) FILTER (WHERE tag = 'pos') AS pos_cnt,
                   count(r.id) AS items_cnt
            FROM mapped_item_rows r WHERE r.cat IS NOT NULL
            GROUP BY r.id, r.member_id, r.bucket_period, r.dim, r.cat, r.sub
            UNION ALL
            SELECT r.id, r.member_id, r.bucket_period, r.dim, r.cat, CAST(NULL AS text) AS sub,
                   avg(score) AS score,
                   count(r.id) FILTER (WHERE tag = 'pos') AS pos_cnt,
                   count(r.id) AS items_cnt
            FROM mapped_item_rows r WHERE r.cat IS NOT NULL
            GROUP BY r.id, r.member_id, r.bucket_period, r.dim, r.cat
        ) t1
        UNION ALL
        SELECT r.id, r.member_id, r.bucket_period, r.dim, CAST(NULL AS text) AS cat, CAST(NULL AS text) AS sub,
               avg(score) AS score,
               count(r.id) FILTER (WHERE tag = 'pos') AS pos_cnt,
               count(r.id) AS items_cnt
        FROM mapped_item_rows r
        GROUP BY r.id, r.member_id, r.bucket_period, r.dim
    ) t2
)
SELECT period, dim, coalesce(cat, 'overall') AS cat, sub,
       round(avg(score)::numeric, 6) AS avg_score,
       count(DISTINCT id) FILTER (WHERE score < 6.0) AS low_cnt,
       count(DISTINCT id) FILTER (WHERE score >= 6.0 AND score < 8.0) AS mid_cnt,
       count(DISTINCT id) FILTER (WHERE score >= 8.0) AS high_cnt,
       sum(pos_cnt)::bigint AS pos_cnt,
       sum(items_cnt)::bigint AS items_cnt,
       count(DISTINCT id) AS fact_cnt,
       count(DISTINCT member_id) AS mem_cnt
FROM (
    SELECT mi.*, ad.period AS period
    FROM all_dates ad
    LEFT JOIN mapped_items mi ON (ad.period = mi.bucket_period)
) mi
GROUP BY period, dim, cat, sub
ORDER BY 1, 2 NULLS LAST, 3, 4 NULLS LAST
$q$ AS q2 \gset

SELECT pg_temp.check_fact_dim('case2_dim2_text', :'q2');

-- Case 3: 3-arm 2-period list_lookup two-level query with
-- GROUP BY CASE WHEN f.code IN (SELECT code FROM ref_codes) THEN jsonb_build_object('code', f.code) ELSE NULL END
SELECT $q$
WITH scoped_members AS MATERIALIZED (
    SELECT m.* FROM members m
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
        ('current', daterange('2025-12-01', '2025-12-15', '[]')),
        ('previous', daterange('2025-11-16', '2025-11-30', '[]'))
    ) AS p(period, rng)
),
all_dates AS (
    SELECT period FROM periods
),
scoped_facts AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.doc, 'current'::text AS bucket_period, sm.etype AS mtype,
           CASE WHEN f.code IN (SELECT code FROM ref_codes)
                THEN jsonb_build_object('code', f.code)
                ELSE NULL
           END AS dim
    FROM facts f INNER JOIN scoped_members sm ON sm.member_id = f.member_id
    WHERE f.removed_at IS NULL AND f.event_date >= '2025-12-01' AND f.event_date <= '2025-12-15'
    UNION ALL
    SELECT f.id, f.member_id, f.doc, 'previous'::text AS bucket_period, sm.etype AS mtype,
           CASE WHEN f.code IN (SELECT code FROM ref_codes)
                THEN jsonb_build_object('code', f.code)
                ELSE NULL
           END AS dim
    FROM facts f INNER JOIN scoped_members sm ON sm.member_id = f.member_id
    WHERE f.removed_at IS NULL AND f.event_date >= '2025-11-16' AND f.event_date <= '2025-11-30'
),
mapped_item_rows AS NOT MATERIALIZED (
    SELECT sf.id, sf.member_id, sf.bucket_period, sf.dim, mi.cat, mi.sub, mi.tag, mi.score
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
            SELECT mapped_cat, mapped_sub FROM item_map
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
            SELECT r.id, r.member_id, r.bucket_period, r.dim, r.cat, r.sub,
                   avg(score) AS score,
                   count(r.id) FILTER (WHERE tag = 'pos') AS pos_cnt,
                   count(r.id) AS items_cnt
            FROM mapped_item_rows r WHERE r.cat IS NOT NULL
            GROUP BY r.id, r.member_id, r.bucket_period, r.dim, r.cat, r.sub
            UNION ALL
            SELECT r.id, r.member_id, r.bucket_period, r.dim, r.cat, CAST(NULL AS text) AS sub,
                   avg(score) AS score,
                   count(r.id) FILTER (WHERE tag = 'pos') AS pos_cnt,
                   count(r.id) AS items_cnt
            FROM mapped_item_rows r WHERE r.cat IS NOT NULL
            GROUP BY r.id, r.member_id, r.bucket_period, r.dim, r.cat
        ) t1
        UNION ALL
        SELECT r.id, r.member_id, r.bucket_period, r.dim, CAST(NULL AS text) AS cat, CAST(NULL AS text) AS sub,
               avg(score) AS score,
               count(r.id) FILTER (WHERE tag = 'pos') AS pos_cnt,
               count(r.id) AS items_cnt
        FROM mapped_item_rows r
        GROUP BY r.id, r.member_id, r.bucket_period, r.dim
    ) t2
)
SELECT period, dim, coalesce(cat, 'overall') AS cat, sub,
       round(avg(score)::numeric, 6) AS avg_score,
       count(DISTINCT id) FILTER (WHERE score < 6.0) AS low_cnt,
       count(DISTINCT id) FILTER (WHERE score >= 6.0 AND score < 8.0) AS mid_cnt,
       count(DISTINCT id) FILTER (WHERE score >= 8.0) AS high_cnt,
       sum(pos_cnt)::bigint AS pos_cnt,
       sum(items_cnt)::bigint AS items_cnt,
       count(DISTINCT id) AS fact_cnt,
       count(DISTINCT member_id) AS mem_cnt
FROM (
    SELECT mi.*, ad.period AS period
    FROM all_dates ad
    LEFT JOIN mapped_items mi ON (ad.period = mi.bucket_period)
) mi
GROUP BY period, dim, cat, sub
ORDER BY 1, 2 NULLS LAST, 3, 4 NULLS LAST
$q$ AS q3 \gset

SELECT pg_temp.check_fact_dim('case3_code_subplan_case', :'q3');

-- Case 4: 3-arm 2-period list_lookup two-level query with JSONB text path dim (f.doc->>'attr')
SELECT $q$
WITH scoped_members AS MATERIALIZED (
    SELECT m.* FROM members m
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
        ('current', daterange('2025-12-01', '2025-12-15', '[]')),
        ('previous', daterange('2025-11-16', '2025-11-30', '[]'))
    ) AS p(period, rng)
),
all_dates AS (
    SELECT period FROM periods
),
scoped_facts AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.doc, 'current'::text AS bucket_period, sm.etype AS mtype, f.doc->>'attr' AS dim
    FROM facts f INNER JOIN scoped_members sm ON sm.member_id = f.member_id
    WHERE f.removed_at IS NULL AND f.event_date >= '2025-12-01' AND f.event_date <= '2025-12-15'
    UNION ALL
    SELECT f.id, f.member_id, f.doc, 'previous'::text AS bucket_period, sm.etype AS mtype, f.doc->>'attr' AS dim
    FROM facts f INNER JOIN scoped_members sm ON sm.member_id = f.member_id
    WHERE f.removed_at IS NULL AND f.event_date >= '2025-11-16' AND f.event_date <= '2025-11-30'
),
mapped_item_rows AS NOT MATERIALIZED (
    SELECT sf.id, sf.member_id, sf.bucket_period, sf.dim, mi.cat, mi.sub, mi.tag, mi.score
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
            SELECT mapped_cat, mapped_sub FROM item_map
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
            SELECT r.id, r.member_id, r.bucket_period, r.dim, r.cat, r.sub,
                   avg(score) AS score,
                   count(r.id) FILTER (WHERE tag = 'pos') AS pos_cnt,
                   count(r.id) AS items_cnt
            FROM mapped_item_rows r WHERE r.cat IS NOT NULL
            GROUP BY r.id, r.member_id, r.bucket_period, r.dim, r.cat, r.sub
            UNION ALL
            SELECT r.id, r.member_id, r.bucket_period, r.dim, r.cat, CAST(NULL AS text) AS sub,
                   avg(score) AS score,
                   count(r.id) FILTER (WHERE tag = 'pos') AS pos_cnt,
                   count(r.id) AS items_cnt
            FROM mapped_item_rows r WHERE r.cat IS NOT NULL
            GROUP BY r.id, r.member_id, r.bucket_period, r.dim, r.cat
        ) t1
        UNION ALL
        SELECT r.id, r.member_id, r.bucket_period, r.dim, CAST(NULL AS text) AS cat, CAST(NULL AS text) AS sub,
               avg(score) AS score,
               count(r.id) FILTER (WHERE tag = 'pos') AS pos_cnt,
               count(r.id) AS items_cnt
        FROM mapped_item_rows r
        GROUP BY r.id, r.member_id, r.bucket_period, r.dim
    ) t2
)
SELECT period, dim, coalesce(cat, 'overall') AS cat, sub,
       round(avg(score)::numeric, 6) AS avg_score,
       count(DISTINCT id) FILTER (WHERE score < 6.0) AS low_cnt,
       count(DISTINCT id) FILTER (WHERE score >= 6.0 AND score < 8.0) AS mid_cnt,
       count(DISTINCT id) FILTER (WHERE score >= 8.0) AS high_cnt,
       sum(pos_cnt)::bigint AS pos_cnt,
       sum(items_cnt)::bigint AS items_cnt,
       count(DISTINCT id) AS fact_cnt,
       count(DISTINCT member_id) AS mem_cnt
FROM (
    SELECT mi.*, ad.period AS period
    FROM all_dates ad
    LEFT JOIN mapped_items mi ON (ad.period = mi.bucket_period)
) mi
GROUP BY period, dim, cat, sub
ORDER BY 1, 2 NULLS LAST, 3, 4 NULLS LAST
$q$ AS q4 \gset

SELECT pg_temp.check_fact_dim('case4_doc_attr_text', :'q4');

-- Case 5: Single-arm two-level query with COALESCE(f.dim2, 'missing') derived dim
SELECT $q$
SELECT dim, cat, sub,
       round(avg(ev_score)::numeric, 6) AS avg_score,
       count(DISTINCT id) FILTER (WHERE ev_score < 6.0) AS low_cnt,
       count(DISTINCT id) FILTER (WHERE ev_score >= 8.0) AS high_cnt,
       sum(pos_cnt)::bigint AS pos_cnt,
       count(DISTINCT id) AS fact_cnt,
       count(DISTINCT member_id) AS mem_cnt
FROM (
    SELECT f.id, f.member_id, COALESCE(f.dim2, 'missing') AS dim, en.cat, en.sub,
           avg(en.score) AS ev_score,
           count(f.id) FILTER (WHERE en.tag = 'pos') AS pos_cnt
    FROM facts f
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS en(cat text, sub text, tag text, score float8)
    WHERE f.removed_at IS NULL
      AND f.event_date >= DATE '2025-11-16' AND f.event_date <= DATE '2025-12-15'
      AND f.member_id IN (SELECT member_id FROM groups WHERE removed_at IS NULL AND group_id IN (10))
      AND en.score IS NOT NULL
    GROUP BY f.id, f.member_id, COALESCE(f.dim2, 'missing'), en.cat, en.sub
) a
GROUP BY dim, cat, sub
ORDER BY 1, 2, 3
$q$ AS q5 \gset

SELECT pg_temp.check_fact_dim('case5_single_arm_coalesce', :'q5');

DROP TABLE facts, item_map, ref_codes, pairs, groups, members;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
