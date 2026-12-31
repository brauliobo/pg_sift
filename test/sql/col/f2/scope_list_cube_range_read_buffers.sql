-- Verify that SLC1 / SLPF / SLCD list-cube and member_list_cube queries
-- range-read only header/dict/kdir + the requested key's byte slice rather
-- than reading the entire section into memory.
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
    dim1 int,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

-- 40 groups x 2 members = 80 members.
INSERT INTO members (member_id, label, etype, attr)
SELECT
    g,
    'M-' || g,
    CASE WHEN g % 2 = 0 THEN 'type_a' ELSE 'type_b' END,
    CASE WHEN g % 2 = 1 THEN 'A' ELSE 'B' END
FROM generate_series(1, 80) g;

INSERT INTO groups (group_id, member_id, removed_at)
SELECT ((g - 1) / 2) + 1, g, NULL
FROM generate_series(1, 80) g;

INSERT INTO pairs (parent_id, member_id, group_id, removed_at)
SELECT 100, NULL::int, g, NULL::timestamp
FROM generate_series(1, 40) g;

INSERT INTO item_map (id, etype, cat, sub, mapped_cat, mapped_sub, scope_ids)
SELECT
    row_number() OVER (),
    et,
    'C' || c,
    'S' || s,
    'MC' || c,
    'MS' || s,
    '{}'::int[]
FROM (VALUES ('type_a'), ('type_b')) AS e(et),
     generate_series(0, 7) c,
     generate_series(0, 3) s;

-- 8,000 facts (100 per member, 200 per group) across 90 days so SLC1 + SLPF + SLCD
-- and member_list_cube span well over 100 8KB pages.
INSERT INTO facts (id, member_id, event_date, removed_at, dim1, doc)
SELECT
    g,
    1 + ((g - 1) % 80),
    DATE '2025-09-01' + (((g * 17) + (g / 80)) % 90),
    NULL,
    100 + ((g * 7 + (g / 80)) % 4),
    jsonb_build_object(
        'items',
        jsonb_build_array(
            jsonb_build_object(
                'cat', 'C' || ((g * 3 + (g / 80)) % 8),
                'sub', 'S' || ((g * 5 + (g / 80)) % 4),
                'tag', CASE WHEN g % 3 = 0 THEN 'pos' WHEN g % 3 = 1 THEN 'neg' ELSE 'neu' END,
                'score', round((5.0 + ((g * 37) % 50) / 10.0)::numeric, 1)
            ),
            jsonb_build_object(
                'cat', 'C' || ((g * 3 + 1 + (g / 80)) % 8),
                'sub', 'S' || ((g * 5 + 1 + (g / 80)) % 4),
                'tag', CASE WHEN g % 2 = 0 THEN 'pos' ELSE 'neg' END,
                'score', round((5.2 + ((g * 29) % 45) / 10.0)::numeric, 1)
            )
        )
    )
FROM generate_series(1, 8000) g;

VACUUM (FREEZE, ANALYZE) members, groups, pairs, item_map, facts;

SELECT $$doc.items: member_id -> members(member_id, etype) | item_map(etype, cat=cat, sub=sub) -> (mapped_cat, mapped_sub) where COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND mapped_cat IS NOT NULL bypass doc.bypass$$ AS lookup \gset

CREATE INDEX facts_col ON facts USING sift_col (
    id, member_id, event_date, removed_at, dim1, doc
) WITH (
    key_order = 'member_id, event_date',
    paths = 'doc.bypass astext, doc.items[]{cat astext, sub astext, tag astext, score float8}',
    preagg = basic,
    list_lookup = :'lookup'
);

CREATE INDEX facts_scope_group ON facts USING sift_scope (member_id, event_date) WITH (
    base = facts_col,
    pairs = 'groups(member_id, group_id) using groups_active_idx',
    dims = 'dim1',
    measures = 'doc.items[].score: [6.0, 8.0]'
) WHERE removed_at IS NULL;

CREATE INDEX facts_scope_parent ON facts USING sift_scope (member_id, event_date) WITH (
    base = facts_col,
    pairs = 'pairs(member_id, parent_id) using pairs_mem_idx | pairs(group_id, parent_id) using pairs_grp_idx via groups(group_id, member_id) using groups_active_idx',
    dims = 'dim1',
    measures = 'doc.items[].score: [6.0, 8.0]'
) WHERE removed_at IS NULL;

ANALYZE members, groups, pairs, item_map, facts;

CREATE FUNCTION pg_temp.check_range_read(label text, q text)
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
    summary_bufs int;
    plan_bufs int;
    total_blocks int;
BEGIN
    total_blocks := (pg_relation_size('facts_scope_group') / 8192)::int;
    IF total_blocks < 100 THEN
        RAISE EXCEPTION '%: scope index too small (% blocks < 100)', label, total_blocks;
    END IF;

    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    EXECUTE 'CREATE TEMP TABLE _rr_want AS ' || q;
    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);

    EXECUTE 'CREATE TEMP TABLE _rr_got AS ' || q;

    SELECT count(*) INTO d1 FROM (TABLE _rr_want EXCEPT ALL TABLE _rr_got) x;
    SELECT count(*) INTO d2 FROM (TABLE _rr_got EXCEPT ALL TABLE _rr_want) x;
    DROP TABLE _rr_want, _rr_got;

    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO j;

    p := j #> '{0,Plan}';
    n_summary := coalesce((SELECT count(*) FROM jsonb_path_query(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Summary")') x), 0);
    stored := coalesce((SELECT sum(x::int) FROM jsonb_path_query(p, 'strict $.** ? (@."Actual Loops" > 0)."Stored Summaries Read"') x), 0);
    raw := coalesce((SELECT sum(x::int) FROM jsonb_path_query(p, 'strict $.** ? (@."Actual Loops" > 0)."Sift"."Granules"."Scanned"') x), 0);
    src := (SELECT x #>> '{}' FROM jsonb_path_query(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Summary")."Scope Source"') x LIMIT 1);
    summary_bufs := coalesce((
        SELECT sum(coalesce((x->>'Shared Hit Blocks')::int, 0) + coalesce((x->>'Shared Read Blocks')::int, 0))
        FROM jsonb_path_query(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Summary")') x
    ), 0);
    plan_bufs := coalesce((j #>> '{0,Planning,Shared Hit Blocks}')::int, 0)
               + coalesce((j #>> '{0,Planning,Shared Read Blocks}')::int, 0);

    IF d1 <> 0 OR d2 <> 0 THEN
        RAISE EXCEPTION '%: DIFF=%/%', label, d1, d2;
    END IF;
    IF n_summary = 0 OR stored = 0 OR raw > 0 OR src IS DISTINCT FROM 'Stored summary' THEN
        RAISE EXCEPTION '%: BAD_PLAN summary=% stored=% raw=% src=%', label, n_summary, stored, raw, coalesce(src, 'NULL');
    END IF;
    IF summary_bufs > 32 OR summary_bufs * 10 >= total_blocks THEN
        RAISE EXCEPTION '%: TOO_MANY_SUMMARY_BUFFERS summary_bufs=% total_blocks=%', label, summary_bufs, total_blocks;
    END IF;
    IF plan_bufs >= total_blocks / 4 THEN
        RAISE EXCEPTION '%: TOO_MANY_PLAN_BUFFERS plan_bufs=% total_blocks=%', label, plan_bufs, total_blocks;
    END IF;
    RETURN label || ': ok';
END $$;

-- Case 1: 1-group list_cube query (SLC1 elem + SLPF per-fact)
SELECT $q$
WITH scoped_members AS MATERIALIZED (
    SELECT m.* FROM members m
    WHERE m.member_id IN (SELECT member_id FROM groups WHERE removed_at IS NULL AND group_id IN (7))
),
periods AS (
    SELECT * FROM (VALUES
        ('current', daterange('2025-11-01', '2025-11-29', '[]')),
        ('previous', daterange('2025-10-01', '2025-10-31', '[]'))
    ) AS p(period, rng)
),
all_dates AS (SELECT period FROM periods),
scoped_facts AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.doc, 'current'::text AS bucket_period, sm.etype AS mtype
    FROM facts f INNER JOIN scoped_members sm ON sm.member_id = f.member_id
    WHERE f.removed_at IS NULL AND f.event_date >= '2025-11-01' AND f.event_date <= '2025-11-29'
    UNION ALL
    SELECT f.id, f.member_id, f.doc, 'previous'::text AS bucket_period, sm.etype AS mtype
    FROM facts f INNER JOIN scoped_members sm ON sm.member_id = f.member_id
    WHERE f.removed_at IS NULL AND f.event_date >= '2025-10-01' AND f.event_date <= '2025-10-31'
),
mapped_item_rows AS NOT MATERIALIZED (
    SELECT sf.id, sf.member_id, sf.bucket_period, mi.cat, mi.sub, mi.tag, mi.score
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
            SELECT r.id, r.member_id, r.bucket_period, r.cat, r.sub,
                   avg(score) AS score,
                   count(r.id) FILTER (WHERE tag = 'pos') AS pos_cnt,
                   count(r.id) AS items_cnt
            FROM mapped_item_rows r WHERE r.cat IS NOT NULL
            GROUP BY r.id, r.member_id, r.bucket_period, r.cat, r.sub
            UNION ALL
            SELECT r.id, r.member_id, r.bucket_period, r.cat, CAST(NULL AS text) AS sub,
                   avg(score) AS score,
                   count(r.id) FILTER (WHERE tag = 'pos') AS pos_cnt,
                   count(r.id) AS items_cnt
            FROM mapped_item_rows r WHERE r.cat IS NOT NULL
            GROUP BY r.id, r.member_id, r.bucket_period, r.cat
        ) t1
        UNION ALL
        SELECT r.id, r.member_id, r.bucket_period, CAST(NULL AS text) AS cat, CAST(NULL AS text) AS sub,
               avg(score) AS score,
               count(r.id) FILTER (WHERE tag = 'pos') AS pos_cnt,
               count(r.id) AS items_cnt
        FROM mapped_item_rows r
        GROUP BY r.id, r.member_id, r.bucket_period
    ) t2
)
SELECT period, coalesce(cat, 'overall') AS cat, sub,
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
GROUP BY period, cat, sub
ORDER BY 1, 2, 3 NULLS LAST
$q$ AS q1 \gset

SELECT pg_temp.check_range_read('case1_group_slc1_slpf', :'q1');

-- Case 2: 1-group SLCD fact-dim query (GROUP BY f.dim1)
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
    AND m.member_id IN (SELECT member_id FROM groups WHERE removed_at IS NULL AND group_id IN (12))
),
periods AS (
    SELECT * FROM (VALUES
        ('current', daterange('2025-11-01', '2025-11-29', '[]')),
        ('previous', daterange('2025-10-01', '2025-10-31', '[]'))
    ) AS p(period, rng)
),
all_dates AS (SELECT period FROM periods),
scoped_facts AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.doc, 'current'::text AS bucket_period, sm.etype AS mtype, f.dim1 AS dim
    FROM facts f INNER JOIN scoped_members sm ON sm.member_id = f.member_id
    WHERE f.removed_at IS NULL AND f.event_date >= '2025-11-01' AND f.event_date <= '2025-11-29'
    UNION ALL
    SELECT f.id, f.member_id, f.doc, 'previous'::text AS bucket_period, sm.etype AS mtype, f.dim1 AS dim
    FROM facts f INNER JOIN scoped_members sm ON sm.member_id = f.member_id
    WHERE f.removed_at IS NULL AND f.event_date >= '2025-10-01' AND f.event_date <= '2025-10-31'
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

SELECT pg_temp.check_range_read('case2_group_slcd_dim1', :'q2');

-- Case 3: 1-member filtered MATERIALIZED member CTE (member_list_cube)
SELECT $q$
WITH scoped_members AS MATERIALIZED (
    SELECT m.* FROM members m
    WHERE m.attr = 'A'
      AND m.member_id IN (SELECT member_id FROM groups WHERE removed_at IS NULL AND group_id IN (19))
),
periods AS (
    SELECT * FROM (VALUES
        ('current', daterange('2025-11-01', '2025-11-29', '[]')),
        ('previous', daterange('2025-10-01', '2025-10-31', '[]'))
    ) AS p(period, rng)
),
all_dates AS (SELECT period FROM periods),
scoped_facts AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.doc, 'current'::text AS bucket_period, sm.etype AS mtype
    FROM facts f INNER JOIN scoped_members sm ON sm.member_id = f.member_id
    WHERE f.removed_at IS NULL AND f.event_date >= '2025-11-01' AND f.event_date <= '2025-11-29'
    UNION ALL
    SELECT f.id, f.member_id, f.doc, 'previous'::text AS bucket_period, sm.etype AS mtype
    FROM facts f INNER JOIN scoped_members sm ON sm.member_id = f.member_id
    WHERE f.removed_at IS NULL AND f.event_date >= '2025-10-01' AND f.event_date <= '2025-10-31'
),
mapped_item_rows AS NOT MATERIALIZED (
    SELECT sf.id, sf.member_id, sf.bucket_period, mi.cat, mi.sub, mi.tag, mi.score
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
            SELECT r.id, r.member_id, r.bucket_period, r.cat, r.sub,
                   avg(score) AS score,
                   count(r.id) FILTER (WHERE tag = 'pos') AS pos_cnt,
                   count(r.id) AS items_cnt
            FROM mapped_item_rows r WHERE r.cat IS NOT NULL
            GROUP BY r.id, r.member_id, r.bucket_period, r.cat, r.sub
            UNION ALL
            SELECT r.id, r.member_id, r.bucket_period, r.cat, CAST(NULL AS text) AS sub,
                   avg(score) AS score,
                   count(r.id) FILTER (WHERE tag = 'pos') AS pos_cnt,
                   count(r.id) AS items_cnt
            FROM mapped_item_rows r WHERE r.cat IS NOT NULL
            GROUP BY r.id, r.member_id, r.bucket_period, r.cat
        ) t1
        UNION ALL
        SELECT r.id, r.member_id, r.bucket_period, CAST(NULL AS text) AS cat, CAST(NULL AS text) AS sub,
               avg(score) AS score,
               count(r.id) FILTER (WHERE tag = 'pos') AS pos_cnt,
               count(r.id) AS items_cnt
        FROM mapped_item_rows r
        GROUP BY r.id, r.member_id, r.bucket_period
    ) t2
)
SELECT period, coalesce(cat, 'overall') AS cat, sub,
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
GROUP BY period, cat, sub
ORDER BY 1, 2, 3 NULLS LAST
$q$ AS q3 \gset

SELECT pg_temp.check_range_read('case3_member_list_cube', :'q3');

DROP TABLE facts, item_map, pairs, groups, members;
DROP EXTENSION pg_sift_test, pg_sift;
