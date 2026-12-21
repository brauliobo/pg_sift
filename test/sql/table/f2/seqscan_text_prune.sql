-- A sift_table SeqScan with a text equality predicate prunes missing values
-- via the part string dictionary / skip index and pre-filters dictionary-coded
-- rows before slot materialization.

CREATE SCHEMA seqscan_text_prune;
SET search_path TO seqscan_text_prune, public;

CREATE TABLE items (
    id bigint NOT NULL,
    grp_id int NOT NULL,
    tag text NOT NULL,
    payload text NOT NULL,
    val int NOT NULL
) USING sift_table;

CREATE TABLE items_heap (
    id bigint NOT NULL,
    grp_id int NOT NULL,
    tag text NOT NULL,
    payload text NOT NULL,
    val int NOT NULL
);

INSERT INTO items (id, grp_id, tag, payload, val)
SELECT g,
       ((g - 1) / 8192) + 1,
       CASE WHEN g <= 10 THEN 'rare' ELSE 'common_' || (g % 5) END,
       repeat('x', 80),
       g
-- span multiple 8192-row granules so text pruning skips non-matching ones
FROM generate_series(1, 65536) g;

INSERT INTO items_heap SELECT * FROM items;

ANALYZE items;
ANALYZE items_heap;

-- Pre-VACUUM uncompacted parts/slabs must also pre-filter text predicates
-- before slot materialization (Rows Removed by Filter = 0).
DO $$
DECLARE
    plan_str  text := '';
    plan_miss text := '';
    rec record;
    str_removed  int;
    miss_removed int;
BEGIN
    FOR rec IN
        EXECUTE 'EXPLAIN (ANALYZE, BUFFERS) SELECT id, payload FROM items WHERE tag = ''rare'''
    LOOP
        plan_str := plan_str || rec."QUERY PLAN" || E'\n';
    END LOOP;

    FOR rec IN
        EXECUTE 'EXPLAIN (ANALYZE, BUFFERS) SELECT id, payload FROM items WHERE tag = ''never_exists'''
    LOOP
        plan_miss := plan_miss || rec."QUERY PLAN" || E'\n';
    END LOOP;

    str_removed  := COALESCE((regexp_match(plan_str,  'Rows Removed by Filter: ([0-9]+)'))[1]::int, 0);
    miss_removed := COALESCE((regexp_match(plan_miss, 'Rows Removed by Filter: ([0-9]+)'))[1]::int, 0);

    IF str_removed <> 0 THEN
        RAISE EXCEPTION 'pre-VACUUM expected tag=''rare'' Rows Removed by Filter = 0, got %', str_removed;
    END IF;
    IF miss_removed <> 0 THEN
        RAISE EXCEPTION 'pre-VACUUM expected tag=''never_exists'' Rows Removed by Filter = 0, got %', miss_removed;
    END IF;
END $$;

VACUUM items;
ANALYZE items;

-- Bidirectional parity against heap for selective and nonexistent predicates.
SELECT count(*) AS diff_rare FROM (
    (SELECT id, tag FROM items WHERE tag = 'rare'
     EXCEPT ALL
     SELECT id, tag FROM items_heap WHERE tag = 'rare')
    UNION ALL
    (SELECT id, tag FROM items_heap WHERE tag = 'rare'
     EXCEPT ALL
     SELECT id, tag FROM items WHERE tag = 'rare')
) d;

SELECT count(*) AS diff_missing FROM (
    (SELECT id, tag FROM items WHERE tag = 'never_exists'
     EXCEPT ALL
     SELECT id, tag FROM items_heap WHERE tag = 'never_exists')
    UNION ALL
    (SELECT id, tag FROM items_heap WHERE tag = 'never_exists'
     EXCEPT ALL
     SELECT id, tag FROM items WHERE tag = 'never_exists')
) d;

-- Deterministic EXPLAIN (ANALYZE, BUFFERS) checks: no rows removed by Filter
-- for either the selective or the nonexistent text equality predicate.
DO $$
DECLARE
    plan_str  text := '';
    plan_miss text := '';
    rec record;
    str_removed  int;
    miss_removed int;
BEGIN
    FOR rec IN
        EXECUTE 'EXPLAIN (ANALYZE, BUFFERS) SELECT id, payload FROM items WHERE tag = ''rare'''
    LOOP
        plan_str := plan_str || rec."QUERY PLAN" || E'\n';
    END LOOP;

    FOR rec IN
        EXECUTE 'EXPLAIN (ANALYZE, BUFFERS) SELECT id, payload FROM items WHERE tag = ''never_exists'''
    LOOP
        plan_miss := plan_miss || rec."QUERY PLAN" || E'\n';
    END LOOP;

    str_removed  := COALESCE((regexp_match(plan_str,  'Rows Removed by Filter: ([0-9]+)'))[1]::int, 0);
    miss_removed := COALESCE((regexp_match(plan_miss, 'Rows Removed by Filter: ([0-9]+)'))[1]::int, 0);

    IF str_removed <> 0 THEN
        RAISE EXCEPTION 'expected tag=''rare'' Rows Removed by Filter = 0, got %', str_removed;
    END IF;
    IF miss_removed <> 0 THEN
        RAISE EXCEPTION 'expected tag=''never_exists'' Rows Removed by Filter = 0, got %', miss_removed;
    END IF;
END $$;

DROP SCHEMA seqscan_text_prune CASCADE;
