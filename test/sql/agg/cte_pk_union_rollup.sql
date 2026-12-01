-- Planner Track P5: scope_key_cte inlining, 1:1 FK-verified PK entity stripping, SELECT DISTINCT semi-scope,
-- and UNION ALL multi-level rollup fusion into a single GROUPING SETS scan.
CREATE EXTENSION pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;

CREATE TABLE entities (
    id int PRIMARY KEY,
    kind int NOT NULL,
    status text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO entities
SELECT g, g % 5, CASE WHEN g % 4 = 0 THEN 'paused' ELSE 'active' END
FROM generate_series(1, 200) g;

CREATE TABLE entity_groups (
    entity_id int NOT NULL REFERENCES entities(id),
    group_id int NOT NULL,
    PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);
INSERT INTO entity_groups
SELECT g, 1 + (g % 8) FROM generate_series(1, 180) g;
INSERT INTO entity_groups
SELECT g, 1 + ((g + 3) % 8) FROM generate_series(1, 180, 5) g ON CONFLICT DO NOTHING;
CREATE INDEX entity_groups_journal ON entity_groups USING sift_col (entity_id, group_id) WITH (track_changes = 'ctid');

CREATE TABLE dims (
    id int PRIMARY KEY,
    label text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO dims SELECT g, 'd' || g FROM generate_series(0, 9) g;

CREATE TABLE facts (
    id int PRIMARY KEY,
    entity_id int NOT NULL REFERENCES entities(id),
    dim1_id int REFERENCES dims(id),
    event_date date NOT NULL,
    amount int NOT NULL,
    tag text
) WITH (autovacuum_enabled = false);
INSERT INTO facts
SELECT g,
       1 + ((g::bigint * 7919) % 200)::int,
       CASE WHEN g % 19 = 0 THEN NULL ELSE g % 10 END,
       date '2025-01-01' + (g % 180),
       1 + (g % 50),
       CASE WHEN g % 13 = 0 THEN NULL ELSE 't' || (g % 4) END
FROM generate_series(1, 6000) g;
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, dim1_id, event_date, amount, tag)
    WITH (scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)');
REINDEX INDEX facts_col;

-- Negative-guard tables for PK stripping: unvalidated FK and nullable FK.
CREATE TABLE facts_unval (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    dim1_id int NOT NULL,
    amount int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO facts_unval SELECT id, entity_id, coalesce(dim1_id, 0), amount FROM facts;
ALTER TABLE facts_unval ADD CONSTRAINT facts_unval_fk FOREIGN KEY (entity_id) REFERENCES entities(id) NOT VALID;
CREATE INDEX facts_unval_col ON facts_unval USING sift_col (id, entity_id, dim1_id, amount)
    WITH (scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)');
REINDEX INDEX facts_unval_col;

CREATE TABLE facts_null (
    id int PRIMARY KEY,
    entity_id int,
    dim1_id int NOT NULL,
    amount int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO facts_null SELECT id, CASE WHEN id % 11 = 0 THEN NULL ELSE entity_id END, coalesce(dim1_id, 0), amount FROM facts;
ALTER TABLE facts_null ADD CONSTRAINT facts_null_fk FOREIGN KEY (entity_id) REFERENCES entities(id);
CREATE INDEX facts_null_col ON facts_null USING sift_col (id, entity_id, dim1_id, amount);

VACUUM (FREEZE, ANALYZE) entities, entity_groups, dims, facts, facts_unval, facts_null;

-- Bag-semantic parity check (EXCEPT ALL in both directions) against sift.enable_agg = off.
CREATE FUNCTION parity_ok(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE diff bigint;
BEGIN
    SET LOCAL sift.enable_agg = on;
    EXECUTE 'CREATE TEMP TABLE r_on ON COMMIT DROP AS ' || q;
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'CREATE TEMP TABLE r_off ON COMMIT DROP AS ' || q;
    SELECT count(*) INTO diff FROM ((TABLE r_on EXCEPT ALL TABLE r_off) UNION ALL (TABLE r_off EXCEPT ALL TABLE r_on)) x;
    DROP TABLE r_on, r_off;
    RETURN diff = 0;
END $$;

CREATE FUNCTION plan_summary(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; out text := '';
BEGIN
    SET LOCAL sift.enable_agg = on;
    FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
        IF l ~ '(Custom Scan|CTE Scan|Append|Grouping Sets|Lookup Joins|Hash Join|Nested Loop|Seq Scan on entities)' THEN
            out := out || CASE WHEN out = '' THEN '' ELSE ' | ' END || btrim(l);
        END IF;
    END LOOP;
    RETURN out;
END $$;

-- =============================================================================
-- 1. scope_key_cte() Inlining
-- =============================================================================
CREATE TABLE p5_cases (section text, name text, q text);
INSERT INTO p5_cases VALUES
  ('1_cte', 'pos: single join',
   $q$WITH scoped AS (SELECT entity_id FROM entity_groups WHERE group_id = 3)
      SELECT f.dim1_id, count(*) AS n, sum(f.amount) AS total
      FROM facts f JOIN scoped s ON s.entity_id = f.entity_id GROUP BY f.dim1_id$q$),
  ('1_cte', 'pos: shared across UNION ALL',
   $q$WITH scoped AS (SELECT entity_id FROM entity_groups WHERE group_id = 3)
      SELECT 'join' AS mode, count(*) AS n, sum(f.amount) AS total FROM facts f JOIN scoped s ON s.entity_id = f.entity_id
      UNION ALL
      SELECT 'semi', count(*), sum(f.amount) FROM facts f WHERE f.entity_id IN (SELECT entity_id FROM scoped)$q$),
  ('1_cte', 'pos: shared across CTEs',
   $q$WITH scoped AS (SELECT entity_id FROM entity_groups WHERE group_id = 3),
           a AS (SELECT count(*) AS n FROM facts f JOIN scoped s ON s.entity_id = f.entity_id),
           b AS (SELECT sum(f.amount) AS total FROM facts f WHERE f.entity_id IN (SELECT entity_id FROM scoped))
      SELECT a.n, b.total FROM a, b$q$),
  ('1_cte', 'neg: MATERIALIZED CTE shared',
   $q$WITH scoped AS MATERIALIZED (SELECT id FROM dims WHERE id < 5)
      SELECT 'a' AS mode, count(*) AS n FROM facts f JOIN scoped s ON s.id = f.dim1_id
      UNION ALL
      SELECT 'b', count(*) FROM facts f JOIN scoped s ON s.id = f.dim1_id$q$),
  ('1_cte', 'pos: non-scannable filter CTE shared',
   $q$WITH scoped AS (SELECT id FROM dims WHERE id < 5)
      SELECT 'a' AS mode, count(*) AS n FROM facts f JOIN scoped s ON s.id = f.dim1_id
      UNION ALL
      SELECT 'b', count(*) FROM facts f JOIN scoped s ON s.id = f.dim1_id$q$),
  ('1_cte', 'neg: LIMIT in CTE shared',
   $q$WITH scoped AS (SELECT entity_id FROM entity_groups WHERE group_id = 3 ORDER BY entity_id LIMIT 5)
      SELECT 'a' AS mode, count(*) AS n FROM facts f JOIN scoped s ON s.entity_id = f.entity_id
      UNION ALL
      SELECT 'b', count(*) FROM facts f JOIN scoped s ON s.entity_id = f.entity_id$q$),
  ('1_cte', 'neg: volatile in CTE shared',
   $q$WITH scoped AS (SELECT entity_id FROM entity_groups WHERE group_id = 3 AND random() >= 0)
      SELECT 'a' AS mode, count(*) AS n FROM facts f JOIN scoped s ON s.entity_id = f.entity_id
      UNION ALL
      SELECT 'b', count(*) FROM facts f JOIN scoped s ON s.entity_id = f.entity_id$q$),
  ('1_cte', 'neg: SRF in CTE shared',
   $q$WITH scoped AS (SELECT entity_id, generate_series(1, 1) AS k FROM entity_groups WHERE group_id = 3)
      SELECT 'a' AS mode, count(*) AS n FROM facts f JOIN scoped s ON s.entity_id = f.entity_id
      UNION ALL
      SELECT 'b', count(*) FROM facts f JOIN scoped s ON s.entity_id = f.entity_id$q$),
  ('1_cte', 'neg: RECURSIVE CTE',
   $q$WITH RECURSIVE scoped AS (
        SELECT entity_id, 1 AS depth FROM entity_groups WHERE group_id = 3
        UNION ALL
        SELECT entity_id, depth + 1 FROM scoped WHERE depth < 1
      )
      SELECT 'a' AS mode, count(*) AS n FROM facts f JOIN scoped s ON s.entity_id = f.entity_id
      UNION ALL
      SELECT 'b', count(*) FROM facts f JOIN scoped s ON s.entity_id = f.entity_id$q$);

-- =============================================================================
-- 2. 1:1 FK-Verified PK Entity-Table Stripping
-- =============================================================================
INSERT INTO p5_cases VALUES
  ('2_pk', 'pos: facts->entities->entity_groups summary',
   $q$SELECT eg.group_id, count(*) AS n, sum(f.amount) AS total
      FROM facts f
      JOIN entities e ON f.entity_id = e.id
      JOIN entity_groups eg ON eg.entity_id = e.id
      WHERE eg.group_id = 3
      GROUP BY eg.group_id$q$),
  ('2_pk', 'pos: facts->entities->entity_groups scan',
   $q$SELECT f.dim1_id, count(*) AS n, sum(f.amount) AS total
      FROM facts f
      JOIN entities e ON f.entity_id = e.id
      JOIN entity_groups eg ON eg.entity_id = e.id
      WHERE eg.group_id = 3
      GROUP BY f.dim1_id$q$),
  ('2_pk', 'pos: facts->entities + IN semi-join',
   $q$SELECT f.dim1_id, count(*) AS n
      FROM facts f
      JOIN entities e ON f.entity_id = e.id
      WHERE e.id IN (SELECT eg.entity_id FROM entity_groups eg WHERE eg.group_id = 3)
      GROUP BY f.dim1_id$q$),
  ('2_pk', 'pos: IN (entities JOIN entity_groups)',
   $q$SELECT f.dim1_id, count(*) AS n
      FROM facts f
      WHERE f.entity_id IN (
          SELECT e.id FROM entities e JOIN entity_groups eg ON eg.entity_id = e.id WHERE eg.group_id = 3
      )
      GROUP BY f.dim1_id$q$),
  ('2_pk', 'pos: redundant PK join + bridged key',
   $q$SELECT e.id, count(*) AS n, sum(f.amount) AS total
      FROM facts f JOIN entities e ON f.entity_id = e.id
      GROUP BY e.id$q$),
  ('2_pk', 'pos: nullable FK adds IS NOT NULL',
   $q$SELECT f.dim1_id, count(*) AS n
      FROM facts_null f
      JOIN entities e ON f.entity_id = e.id
      GROUP BY f.dim1_id$q$),
  ('2_pk', 'neg: unvalidated FK refused',
   $q$SELECT f.dim1_id, count(*) AS n
      FROM facts_unval f
      JOIN entities e ON f.entity_id = e.id
      GROUP BY f.dim1_id$q$),
  ('2_pk', 'neg: extra filter on entities refused',
   $q$SELECT f.dim1_id, count(*) AS n
      FROM facts f
      JOIN entities e ON f.entity_id = e.id
      JOIN entity_groups eg ON eg.entity_id = e.id
      WHERE eg.group_id = 3 AND e.status = 'active'
      GROUP BY f.dim1_id$q$),
  ('2_pk', 'neg: extra column of entities selected',
   $q$SELECT e.kind, count(*) AS n
      FROM facts f
      JOIN entities e ON f.entity_id = e.id
      JOIN entity_groups eg ON eg.entity_id = e.id
      WHERE eg.group_id = 3
      GROUP BY e.kind$q$),
  ('2_pk', 'neg: LEFT JOIN entities refused',
   $q$SELECT e.id, count(*) AS n
      FROM facts_null f
      LEFT JOIN entities e ON f.entity_id = e.id
      GROUP BY e.id$q$);

-- =============================================================================
-- 3. SELECT DISTINCT Semi-Scope Recognition
-- =============================================================================
INSERT INTO p5_cases VALUES
  ('3_dist', 'pos: DISTINCT join entity_groups',
   $q$SELECT DISTINCT f.dim1_id, f.tag
      FROM facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id
      WHERE eg.group_id = 3$q$),
  ('3_dist', 'pos: DISTINCT IN entity_groups',
   $q$SELECT DISTINCT f.dim1_id
      FROM facts f
      WHERE f.entity_id IN (SELECT entity_id FROM entity_groups WHERE group_id = 3)$q$),
  ('3_dist', 'pos: DISTINCT ordered with NULLs',
   $q$SELECT DISTINCT f.dim1_id, f.tag
      FROM facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id
      WHERE eg.group_id = 3
      ORDER BY f.dim1_id NULLS FIRST, f.tag NULLS FIRST$q$),
  ('3_dist', 'pos: DISTINCT group_id summary',
   $q$SELECT DISTINCT eg.group_id
      FROM facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id
      WHERE eg.group_id IN (1, 3, 5)
      ORDER BY eg.group_id$q$),
  ('3_dist', 'pos: DISTINCT + PK strip combined',
   $q$SELECT DISTINCT f.dim1_id
      FROM facts f
      JOIN entities e ON f.entity_id = e.id
      JOIN entity_groups eg ON eg.entity_id = e.id
      WHERE eg.group_id = 3$q$),
  ('3_dist', 'neg: DISTINCT ON preserved',
   $q$SELECT DISTINCT ON (f.dim1_id) f.dim1_id, f.amount
      FROM facts f JOIN entity_groups eg ON eg.entity_id = f.entity_id
      WHERE eg.group_id = 3
      ORDER BY f.dim1_id NULLS FIRST, f.amount DESC$q$);

-- =============================================================================
-- 4. UNION ALL Multi-Level Rollup Fusion
-- =============================================================================
INSERT INTO p5_cases VALUES
  ('4_rollup', 'pos: 3-level rollup with tags',
   $q$SELECT 'detail' AS lvl, entity_id, dim1_id, count(*) AS n, sum(amount) AS total
      FROM facts WHERE event_date >= date '2025-02-01' GROUP BY entity_id, dim1_id
      UNION ALL
      SELECT 'entity', entity_id, NULL::int, count(*), sum(amount)
      FROM facts WHERE event_date >= date '2025-02-01' GROUP BY entity_id
      UNION ALL
      SELECT 'total', NULL::int, NULL::int, count(*), sum(amount)
      FROM facts WHERE event_date >= date '2025-02-01'$q$),
  ('4_rollup', 'pos: 3-level rollup + scope_key_cte',
   $q$WITH scoped AS (SELECT entity_id FROM entity_groups WHERE group_id = 3)
      SELECT 'detail' AS lvl, f.entity_id, f.dim1_id, sum(f.amount) AS total
      FROM facts f JOIN scoped s ON s.entity_id = f.entity_id GROUP BY f.entity_id, f.dim1_id
      UNION ALL
      SELECT 'entity', f.entity_id, NULL, sum(f.amount)
      FROM facts f JOIN scoped s ON s.entity_id = f.entity_id GROUP BY f.entity_id
      UNION ALL
      SELECT 'total', NULL, NULL, sum(f.amount)
      FROM facts f JOIN scoped s ON s.entity_id = f.entity_id$q$),
  ('4_rollup', 'pos: 2-level empty input parity',
   $q$SELECT entity_id, count(*) AS n FROM facts WHERE dim1_id = -999 GROUP BY entity_id
      UNION ALL
      SELECT NULL::int, count(*) FROM facts WHERE dim1_id = -999$q$),
  ('4_rollup', 'pos: shared COUNT(DISTINCT) + HAVING',
   $q$SELECT entity_id, count(DISTINCT dim1_id) AS ndims, count(*) AS n
      FROM facts GROUP BY entity_id HAVING count(*) > 25
      UNION ALL
      SELECT NULL::int, count(DISTINCT dim1_id), count(*)
      FROM facts$q$),
  ('4_rollup', 'neg: UNION (non-ALL) refused',
   $q$SELECT entity_id, dim1_id, count(*) AS n FROM facts GROUP BY entity_id, dim1_id
      UNION
      SELECT entity_id, NULL::int, count(*) FROM facts GROUP BY entity_id$q$),
  ('4_rollup', 'neg: differing WHERE refused',
   $q$SELECT entity_id, dim1_id, count(*) AS n FROM facts WHERE dim1_id = 1 GROUP BY entity_id, dim1_id
      UNION ALL
      SELECT entity_id, NULL::int, count(*) FROM facts WHERE dim1_id = 2 GROUP BY entity_id$q$),
  ('4_rollup', 'neg: LIMIT in branch refused',
   $q$(SELECT entity_id, dim1_id, count(*) AS n FROM facts GROUP BY entity_id, dim1_id ORDER BY entity_id, dim1_id LIMIT 10)
      UNION ALL
      SELECT entity_id, NULL::int, count(*) FROM facts GROUP BY entity_id$q$),
  ('4_rollup', 'neg: differing DISTINCT aggs refused',
   $q$SELECT entity_id, count(DISTINCT dim1_id) AS d FROM facts GROUP BY entity_id
      UNION ALL
      SELECT NULL::int, count(DISTINCT tag) FROM facts$q$),
  ('4_rollup', 'neg: volatile expression refused',
   $q$SELECT entity_id, count(*) AS n, (random() * 0)::int AS r FROM facts GROUP BY entity_id
      UNION ALL
      SELECT NULL::int, count(*), (random() * 0)::int FROM facts$q$);

SELECT section, name, parity_ok(q) AS parity, plan_summary(q) AS plan
FROM p5_cases
ORDER BY section, name COLLATE "C";

DROP TABLE p5_cases;
DROP FUNCTION parity_ok(text), plan_summary(text);
DROP TABLE facts_null, facts_unval, facts, dims, entity_groups, entities;
DROP EXTENSION pg_sift;
