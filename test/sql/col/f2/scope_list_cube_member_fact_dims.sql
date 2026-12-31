-- Per-member SLC1 v2 list-cube (SEC_SCOPE_MEMBER_LIST_CUBE): SLCD fact-level
-- scope dimension grouping (int dim wrapped in jsonb_build_object, text dim,
-- and CASE WHEN f.code IN (SELECT code FROM ref_codes) THEN ... ELSE NULL END)
-- on filtered MATERIALIZED member CTE 3-arm 2-period list_lookup queries.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.test_create_format1 = off;
SET TimeZone = 'UTC';

CREATE TABLE members (
    id int PRIMARY KEY,
    label text NOT NULL,
    etype text NOT NULL,
    tier text NOT NULL
) WITH (autovacuum_enabled = false);
CREATE INDEX members_journal ON members USING sift_col (id) WITH (track_changes = 'id');

CREATE TABLE pairs (
    group_id int NOT NULL,
    member_id int NOT NULL,
    removed_at timestamp
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX pairs_active_idx
    ON pairs (group_id, member_id)
    WHERE removed_at IS NULL;
CREATE INDEX pairs_mem_grp_idx
    ON pairs (member_id, group_id)
    WHERE removed_at IS NULL;

CREATE TABLE ref_codes (
    code text PRIMARY KEY
) WITH (autovacuum_enabled = false);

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
    dim_int int,
    dim_str text,
    code text,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO members (id, label, etype, tier)
SELECT
    g,
    'M-' || g,
    CASE WHEN g % 2 = 0 THEN 'type_a' ELSE 'type_b' END,
    CASE WHEN g % 3 = 0 THEN 'A' ELSE 'B' END
FROM generate_series(1, 36) g;

INSERT INTO pairs (group_id, member_id, removed_at)
SELECT CASE WHEN g <= 24 THEN 10 ELSE 20 END, g, NULL
FROM generate_series(1, 36) g;

INSERT INTO ref_codes (code) VALUES ('C_ALPHA'), ('C_BETA');

INSERT INTO map_rules (id, etype, cat, sub, mapped_cat, mapped_sub, scope_ids) VALUES
    (1, 'type_a', 'C0', 'S0', 'M0', 'MS0', NULL),
    (2, 'type_a', 'C1', 'S1', 'M0', 'MS0', '{}'),
    (3, 'type_a', 'C2', 'S2', 'M1', 'MS1', '{}'),
    (4, 'type_a', 'C3', 'S0', 'EXCL', 'EXCL', '{1}'),
    (5, 'type_b', 'C0', 'S0', 'M2', 'MS2', '{}'),
    (6, 'type_b', 'C1', 'S1', 'M2', 'MS2', NULL),
    (7, 'type_b', 'C2', 'S2', 'M1', 'MS1', '{}');

INSERT INTO facts (id, member_id, event_date, removed_at, dim_int, dim_str, code, doc)
SELECT
    g,
    1 + (g % 36),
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
FROM generate_series(1, 720) g;

VACUUM (FREEZE, ANALYZE) members, pairs, ref_codes, map_rules, facts;

SELECT $$doc.items: member_id -> members(id, etype) | map_rules(etype, cat=cat, sub=sub) -> (mapped_cat, mapped_sub) where COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND mapped_cat IS NOT NULL bypass doc.bypass$$ AS lookup \gset

CREATE INDEX facts_col ON facts USING sift_col (
    id, member_id, event_date, removed_at, dim_int, dim_str, code, doc
) WITH (
    key_order = 'member_id, event_date',
    paths = 'doc.bypass astext, doc.items[]{cat astext, sub astext, tag astext, score float8}',
    preagg = basic,
    list_lookup = :'lookup'
);

CREATE INDEX facts_scope_group ON facts USING sift_scope (member_id, event_date) WITH (
    base = facts_col,
    pairs = 'pairs(member_id, group_id) using pairs_active_idx',
    dims = 'dim_int, dim_str, code',
    measures = 'doc.items[].score: [6.0, 8.0]'
) WHERE removed_at IS NULL;

ANALYZE members, pairs, ref_codes, map_rules, facts;

CREATE FUNCTION pg_temp.check_member_fact_dim(label text, q text)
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
    EXECUTE 'CREATE TEMP TABLE _mfd_want AS ' || q;
    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);

    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE _mfd_got AS ' || q INTO j;

    SELECT count(*) INTO d1 FROM (TABLE _mfd_want EXCEPT ALL TABLE _mfd_got) x;
    SELECT count(*) INTO d2 FROM (TABLE _mfd_got EXCEPT ALL TABLE _mfd_want) x;
    DROP TABLE _mfd_want, _mfd_got;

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

-- Case 1: Filtered MATERIALIZED member CTE + GROUP BY jsonb_build_object('dim_int', f.dim_int)
SELECT $q$
WITH scoped_members AS MATERIALIZED (
    SELECT m.* FROM members m
    WHERE m.id IN (SELECT member_id FROM pairs WHERE removed_at IS NULL AND group_id IN (10))
      AND m.tier = 'A'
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
           jsonb_build_object('dim_int', f.dim_int) AS dim
    FROM facts f INNER JOIN scoped_members sm ON sm.id = f.member_id
    WHERE f.removed_at IS NULL AND f.event_date >= '2025-12-01' AND f.event_date <= '2025-12-15'
    UNION ALL
    SELECT f.id, f.member_id, f.doc, 'previous'::text AS bucket_period, sm.etype AS mtype,
           jsonb_build_object('dim_int', f.dim_int) AS dim
    FROM facts f INNER JOIN scoped_members sm ON sm.id = f.member_id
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
            SELECT mapped_cat, mapped_sub FROM map_rules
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

SELECT pg_temp.check_member_fact_dim('case1_member_dim_int_jsonb', :'q1');

-- Case 2: Filtered MATERIALIZED member CTE + GROUP BY f.dim_str (text/dict dim)
SELECT $q$
WITH scoped_members AS MATERIALIZED (
    SELECT m.* FROM members m
    WHERE m.id IN (SELECT member_id FROM pairs WHERE removed_at IS NULL AND group_id IN (10))
      AND m.tier = 'A'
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
           f.dim_str AS dim
    FROM facts f INNER JOIN scoped_members sm ON sm.id = f.member_id
    WHERE f.removed_at IS NULL AND f.event_date >= '2025-12-01' AND f.event_date <= '2025-12-15'
    UNION ALL
    SELECT f.id, f.member_id, f.doc, 'previous'::text AS bucket_period, sm.etype AS mtype,
           f.dim_str AS dim
    FROM facts f INNER JOIN scoped_members sm ON sm.id = f.member_id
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
            SELECT mapped_cat, mapped_sub FROM map_rules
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

SELECT pg_temp.check_member_fact_dim('case2_member_dim_str_text', :'q2');

-- Case 3: Filtered MATERIALIZED member CTE + GROUP BY CASE WHEN f.code IN (SELECT code FROM ref_codes)
SELECT $q$
WITH scoped_members AS MATERIALIZED (
    SELECT m.* FROM members m
    WHERE m.id IN (SELECT member_id FROM pairs WHERE removed_at IS NULL AND group_id IN (10))
      AND m.tier = 'A'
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
    FROM facts f INNER JOIN scoped_members sm ON sm.id = f.member_id
    WHERE f.removed_at IS NULL AND f.event_date >= '2025-12-01' AND f.event_date <= '2025-12-15'
    UNION ALL
    SELECT f.id, f.member_id, f.doc, 'previous'::text AS bucket_period, sm.etype AS mtype,
           CASE WHEN f.code IN (SELECT code FROM ref_codes)
                THEN jsonb_build_object('code', f.code)
                ELSE NULL
           END AS dim
    FROM facts f INNER JOIN scoped_members sm ON sm.id = f.member_id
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
            SELECT mapped_cat, mapped_sub FROM map_rules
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

SELECT pg_temp.check_member_fact_dim('case3_member_code_sublink_case', :'q3');

DROP TABLE facts, map_rules, ref_codes, pairs, members;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
