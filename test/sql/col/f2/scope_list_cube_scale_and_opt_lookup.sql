-- SLC1 v2 list-cube: list_meas group filtering (excludes unrelated array groups
-- like doc.notes[]), list_lookup option directly on sift_scope (without setting
-- list_lookup on base sift_col), and two-level 3-arm rollup + list_lookup (with
-- bypass) + 2-period rolling window parity.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.test_create_format1 = off;
SET TimeZone = 'UTC';

CREATE TABLE members (
    member_id int PRIMARY KEY,
    etype text NOT NULL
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

INSERT INTO members (member_id, etype)
SELECT g, CASE WHEN g % 2 = 0 THEN 'type_a' ELSE 'type_b' END
FROM generate_series(1, 40) g;

INSERT INTO groups (group_id, member_id, removed_at)
SELECT CASE WHEN g <= 20 THEN 10 ELSE 20 END, g, NULL
FROM generate_series(1, 40) g;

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
    1 + (g % 40),
    DATE '2025-11-01' + (g % 60),
    NULL,
    CASE WHEN g % 5 = 0 THEN '{"bypass": true}'::jsonb ELSE '{}'::jsonb END ||
    jsonb_build_object(
        'notes', jsonb_build_array(
            jsonb_build_object('kind', 'N' || (g % 5))
        ),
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
FROM generate_series(1, 1200) g;

VACUUM (FREEZE, ANALYZE) members, groups, item_map, facts;

-- Base sift_col has TWO array paths (doc.notes[] and doc.items[]) and NO list_lookup.
CREATE INDEX facts_col ON facts USING sift_col (
    id, member_id, event_date, removed_at, doc
) WITH (
    key_order = 'member_id, event_date',
    paths = 'doc.bypass astext, doc.notes[]{kind astext}, doc.items[]{cat astext, sub astext, tag astext, score float8}',
    preagg = basic
);

SELECT $$doc.items: member_id -> members(member_id, etype) | item_map(etype, cat=cat, sub=sub) -> (mapped_cat, mapped_sub) where COALESCE(scope_ids, '{}'::int[]) = '{}'::int[] AND mapped_cat IS NOT NULL bypass doc.bypass$$ AS lookup \gset

-- sift_scope declares measures on doc.items[].score and list_lookup directly on sift_scope.
CREATE INDEX facts_scope_group ON facts USING sift_scope (member_id, event_date) WITH (
    base = facts_col,
    pairs = 'groups(member_id, group_id) using groups_active_idx',
    measures = 'doc.items[].score: [6.0, 8.0]',
    list_lookup = :'lookup'
) WHERE removed_at IS NULL;

ANALYZE members, groups, item_map, facts;

CREATE FUNCTION check_plan(label text, q text, want_summary int, want_stored int, want_raw int)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    p jsonb;
    n_sum int;
    n_stored int;
    n_raw int;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO p;
    WITH RECURSIVE nodes(n) AS (
        SELECT p->0->'Plan'
        UNION ALL
        SELECT elem FROM nodes, jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
    )
    SELECT
        count(*) FILTER (WHERE n->>'Custom Plan Provider' = 'Sift Scope Summary'),
        COALESCE(sum((n->>'Stored Summaries Read')::int), 0),
        COALESCE(sum((n->>'Raw Rows Read')::int), 0)
    INTO n_sum, n_stored, n_raw
    FROM nodes;
    IF n_sum <> want_summary OR n_stored <> want_stored OR n_raw <> want_raw THEN
        RAISE EXCEPTION '%: got summary=% stored=% raw=%, want summary=% stored=% raw=%',
            label, n_sum, n_stored, n_raw, want_summary, want_stored, want_raw;
    END IF;
    RETURN format('%s: summary=%s stored=%s raw=%s', label, n_sum, n_stored, n_raw);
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

-- Case 1: doc.notes[] is NOT built into SLC1 (measures only requests doc.items[]).
SELECT $q$
SELECT n.kind, count(*) AS cnt
FROM facts f
CROSS JOIN LATERAL jsonb_to_recordset(f.doc['notes']) AS n(kind text)
WHERE f.removed_at IS NULL
  AND f.event_date >= DATE '2025-11-01' AND f.event_date <= DATE '2025-12-31'
  AND f.member_id IN (SELECT member_id FROM groups WHERE removed_at IS NULL AND group_id IN (10))
GROUP BY n.kind
ORDER BY n.kind
$q$ AS q_notes \gset

SELECT check_plan('case1_notes_excluded', :'q_notes', 0, 0, 0);

-- Case 2: Two-level 3-arm rollup + list_lookup (with bypass) + 2-period rolling window
-- served from sift_scope's own list_lookup option (base sift_col has NO list_lookup).
SELECT $q$
WITH periods AS (
    SELECT * FROM (VALUES
        ('current'::text, daterange('2025-12-01', '2025-12-15', '[]')),
        ('previous'::text, daterange('2025-11-16', '2025-11-30', '[]'))
    ) p(period, rng)
),
base_facts AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, p.period, m.etype, f.doc
    FROM facts f
    JOIN periods p ON f.event_date <@ p.rng
    JOIN members m ON m.member_id = f.member_id
    WHERE f.removed_at IS NULL
      AND f.member_id IN (SELECT member_id FROM groups WHERE removed_at IS NULL AND group_id IN (10))
),
mapped_items AS NOT MATERIALIZED (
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
    SELECT id, member_id, period, cat, sub,
           avg(score) AS ev_score,
           count(id) FILTER (WHERE tag = 'pos') AS pos_cnt,
           count(id) AS entry_cnt
    FROM mapped_items
    GROUP BY id, member_id, period, cat, sub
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
    SELECT id, member_id, period, cat,
           avg(score) AS ev_score,
           count(id) FILTER (WHERE tag = 'pos') AS pos_cnt,
           count(id) AS entry_cnt
    FROM mapped_items
    GROUP BY id, member_id, period, cat
) b
GROUP BY period, cat
UNION ALL
SELECT period, NULL::text AS cat, NULL::text AS sub,
       round(avg(ev_score)::numeric, 6) AS avg_score,
       count(*) FILTER (WHERE ev_score < 6.0) AS low_cnt,
       count(*) FILTER (WHERE ev_score >= 6.0 AND ev_score < 8.0) AS mid_cnt,
       count(DISTINCT id) FILTER (WHERE ev_score >= 8.0) AS high_cnt,
       sum(pos_cnt)::bigint AS pos_cnt,
       sum(entry_cnt)::bigint AS entry_cnt,
       count(DISTINCT id) AS fact_cnt,
       count(DISTINCT member_id) AS mem_cnt
FROM (
    SELECT id, member_id, period,
           avg(score) AS ev_score,
           count(id) FILTER (WHERE tag = 'pos') AS pos_cnt,
           count(id) AS entry_cnt
    FROM mapped_items
    GROUP BY id, member_id, period
) c
GROUP BY period
ORDER BY 1, 2 NULLS LAST, 3 NULLS LAST
$q$ AS q_lookup_3arm \gset

SELECT check_plan('case2_scope_opt_lookup_3arm', :'q_lookup_3arm', 3, 3, 0);
SELECT check_parity('case2_scope_opt_lookup_3arm', :'q_lookup_3arm');

DROP FUNCTION check_plan(text, text, int, int, int);
DROP FUNCTION check_parity(text, text);
DROP TABLE facts, item_map, groups, members;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
