-- Wave 10 C1-C5, C13, C14: correlated JSONB EXISTS params, qualified lookup keys,
-- test_dim typed keys + ON/residual split, multi-test stage scheduling,
-- FILTER / CASE EXISTS joined lookups, plain rel parity, and refusal categories.
SET work_mem = '64MB';
CREATE EXTENSION pg_sift_helpers;
SET max_parallel_workers_per_gather = 0;
SET statement_timeout = '30s';

CREATE TABLE w10_fact (
    id int PRIMARY KEY,
    grp int NOT NULL,
    d1_id int NOT NULL,
    d2_id int NOT NULL,
    val int NOT NULL,
    items jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO w10_fact
SELECT i,
       i % 5,
       i % 20,
       i % 10,
       (i % 17) + 1,
       jsonb_build_array(
           jsonb_build_object('code', 'c' || (i % 6), 'score', (i % 10) + 1),
           jsonb_build_object('code', 'c' || ((i + 2) % 6), 'score', ((i + 3) % 10) + 1)
       )
FROM generate_series(1, 2000) i;

SET client_min_messages = warning;
CREATE INDEX w10_fact_col ON w10_fact USING sift_col (id, grp, d1_id, d2_id, val, items)
    WITH (paths = 'items[]{code text, score int}');
RESET client_min_messages;

CREATE TABLE w10_dim1 (id int PRIMARY KEY, tag text NOT NULL);
INSERT INTO w10_dim1 SELECT i, CASE WHEN i % 2 = 0 THEN 'alpha' ELSE 'beta' END FROM generate_series(0, 19) i;

CREATE TABLE w10_dim2 (id int PRIMARY KEY, flag bool NOT NULL);
INSERT INTO w10_dim2 SELECT i, (i % 3 <> 0) FROM generate_series(0, 9) i;

CREATE TABLE w10_lookup (code text PRIMARY KEY, upper_code text NOT NULL, cat text NOT NULL, min_score int NOT NULL);
INSERT INTO w10_lookup VALUES
    ('c0', 'C0', 'alpha', 3),
    ('c1', 'C1', 'alpha', 7),
    ('c2', 'C2', 'beta',  2),
    ('c3', 'C3', 'beta',  8),
    ('c4', 'C4', 'gamma', 1);

CREATE TABLE w10_dup_lookup (code text NOT NULL, cat text NOT NULL, min_score int NOT NULL);
INSERT INTO w10_dup_lookup VALUES
    ('c0', 'alpha', 9),
    ('c0', 'alpha', 3),
    ('c2', 'beta',  9),
    ('c2', 'beta',  2);

VACUUM (FREEZE, ANALYZE) w10_fact;
ANALYZE w10_dim1, w10_dim2, w10_lookup, w10_dup_lookup;

-- C1: external Param ($1) preserved during expression remapping (generic plan + test_dim)
SET enable_seqscan = off;
SET enable_indexscan = off;
SET enable_bitmapscan = off;
SET enable_indexonlyscan = off;

SET plan_cache_mode = force_generic_plan;
PREPARE w10_c1_plain(text) AS
SELECT f.grp, count(*)
FROM w10_fact f
WHERE EXISTS (
    SELECT 1 FROM jsonb_to_recordset(f.items) e(code text, score int)
    JOIN w10_lookup l ON l.code = e.code
    WHERE l.cat = $1
)
GROUP BY 1 ORDER BY 1;

EXPLAIN (COSTS OFF) EXECUTE w10_c1_plain('alpha');
EXECUTE w10_c1_plain('alpha');
EXECUTE w10_c1_plain('beta');

PREPARE w10_c1_td(text) AS
SELECT f.grp, count(*)
FROM w10_fact f
CROSS JOIN LATERAL jsonb_to_recordset(f.items) o(code text, score int)
WHERE EXISTS (
    SELECT 1 FROM jsonb_to_recordset(f.items) e(code text)
    LEFT JOIN w10_lookup l ON l.code = e.code
    WHERE COALESCE(l.cat, e.code) = $1
)
GROUP BY 1 ORDER BY 1;

EXPLAIN (COSTS OFF) EXECUTE w10_c1_td('alpha');
EXECUTE w10_c1_td('alpha');
EXECUTE w10_c1_td('c5');
DEALLOCATE w10_c1_plain;
DEALLOCATE w10_c1_td;
RESET plan_cache_mode;

-- C2: element stream reuse when conversion contracts agree (subset of columns) + qualified lookup safety
SELECT * FROM sift_helpers.plan_engaged_and_answers_same($q$
SELECT f.grp, count(*)
FROM w10_fact f
CROSS JOIN LATERAL jsonb_to_recordset(f.items) o(code text, score int)
WHERE EXISTS (
    SELECT 1 FROM jsonb_to_recordset(f.items) e(code text)
    LEFT JOIN LATERAL (SELECT l.cat FROM w10_lookup l WHERE l.code = e.code LIMIT 1) m ON true
    WHERE COALESCE(m.cat, e.code) = 'alpha'
)
GROUP BY 1 ORDER BY 1
$q$);

-- C2 error-order safety: malformed JSONB row filtered out before EXISTS does not raise
CREATE TABLE w10_bad_fact (id int PRIMARY KEY, keep bool NOT NULL, items jsonb) WITH (autovacuum_enabled = false);
INSERT INTO w10_bad_fact
SELECT i, true, jsonb_build_array(jsonb_build_object('code', 'c' || (i % 5), 'score', (i % 10) + 1))
FROM generate_series(1, 1500) i;
INSERT INTO w10_bad_fact VALUES (9999, false, '"not-an-array"'::jsonb);
SET client_min_messages = warning;
CREATE INDEX w10_bad_fact_col ON w10_bad_fact USING sift_col (id, keep, items)
    WITH (paths = 'items[]{code text, score int}');
RESET client_min_messages;
VACUUM (FREEZE, ANALYZE) w10_bad_fact;

SELECT * FROM sift_helpers.plan_engaged_and_answers_same($q$
SELECT count(*)
FROM w10_bad_fact f
WHERE f.keep
  AND EXISTS (
      SELECT 1 FROM jsonb_to_recordset(f.items) e(code text)
      LEFT JOIN LATERAL (SELECT l.cat FROM w10_lookup l WHERE l.code = e.code LIMIT 1) m ON true
      WHERE m.cat = 'alpha'
  )
$q$);
DROP TABLE w10_bad_fact;

-- C3 & C13: test_dim and plain relation lookup with typed key expr + LEFT JOIN match predicate (ON) vs residual
SELECT * FROM sift_helpers.plan_engaged_and_answers_same($q$
SELECT f.grp, count(*)
FROM w10_fact f
CROSS JOIN LATERAL jsonb_to_recordset(f.items) o(code text, score int)
WHERE EXISTS (
    SELECT 1 FROM jsonb_to_recordset(f.items) e(code text, score int)
    LEFT JOIN w10_lookup l ON lower(l.upper_code) = e.code AND e.score >= l.min_score
    WHERE l.cat IS NULL
)
GROUP BY 1 ORDER BY 1
$q$);

-- C3: duplicate-key lookup with ON match predicate (hash-chain traversal)
SELECT * FROM sift_helpers.plan_engaged_and_answers_same($q$
SELECT f.grp, count(*)
FROM w10_fact f
CROSS JOIN LATERAL jsonb_to_recordset(f.items) o(code text, score int)
WHERE EXISTS (
    SELECT 1 FROM jsonb_to_recordset(f.items) e(code text, score int)
    LEFT JOIN w10_dup_lookup l ON l.code = e.code AND e.score >= l.min_score
    WHERE l.cat = 'alpha'
)
GROUP BY 1 ORDER BY 1
$q$);

-- C13: plain relation lookup (no outer unnest) with typed key expr + LEFT JOIN ON predicate
SELECT * FROM sift_helpers.plan_engaged_and_answers_same($q$
SELECT f.grp, count(*)
FROM w10_fact f
WHERE EXISTS (
    SELECT 1 FROM jsonb_to_recordset(f.items) e(code text, score int)
    LEFT JOIN w10_lookup l ON lower(l.upper_code) = e.code AND e.score >= l.min_score
    WHERE l.cat = 'alpha' OR l.cat IS NULL
)
GROUP BY 1 ORDER BY 1
$q$);

-- C4: multi-test join with two EXISTS test_dims at different join stages
SELECT * FROM sift_helpers.plan_engaged_and_answers_same($q$
SELECT f.grp, count(*)
FROM w10_fact f
JOIN w10_dim1 d1 ON d1.id = f.d1_id
JOIN w10_dim2 d2 ON d2.id = f.d2_id
CROSS JOIN LATERAL jsonb_to_recordset(f.items) o(code text, score int)
WHERE EXISTS (
    SELECT 1 FROM jsonb_to_recordset(f.items) e(code text)
    LEFT JOIN w10_lookup l ON l.code = e.code
    WHERE COALESCE(l.cat, e.code) = d1.tag
)
  AND EXISTS (
    SELECT 1 FROM jsonb_to_recordset(f.items) e2(code text, score int)
    JOIN w10_lookup l2 ON l2.code = e2.code
    WHERE (l2.cat = 'beta') = d2.flag
)
GROUP BY 1 ORDER BY 1
$q$);

-- C5: FILTER (WHERE EXISTS ...) and CASE WHEN EXISTS ... using joined lookup (no outer unnest)
SELECT * FROM sift_helpers.plan_engaged_and_answers_same($q$
SELECT f.grp,
       count(*) FILTER (WHERE EXISTS (
           SELECT 1 FROM jsonb_to_recordset(f.items) e(code text)
           LEFT JOIN w10_lookup l ON l.code = e.code
           WHERE COALESCE(l.cat, e.code) = 'alpha'
       )) AS c_alpha,
       count(*) FILTER (WHERE NOT EXISTS (
           SELECT 1 FROM jsonb_to_recordset(f.items) e(code text)
           JOIN w10_lookup l ON l.code = e.code
           WHERE l.cat = 'beta'
       )) AS c_no_beta,
       sum(CASE WHEN EXISTS (
           SELECT 1 FROM jsonb_to_recordset(f.items) e(code text)
           JOIN w10_lookup l ON l.code = e.code
           WHERE l.cat = 'gamma'
       ) THEN f.val ELSE 0 END) AS s_gamma
FROM w10_fact f
GROUP BY 1 ORDER BY 1
$q$);

-- C14: refusal diagnostics record first failed proof with distinct categories
SELECT arm, used, slug, reason LIKE '%eval-order:%' AS has_eval_order
FROM sift.explain_why($q$
SELECT f.grp, count(*)
FROM w10_fact f
WHERE EXISTS (
    SELECT 1 FROM jsonb_to_recordset(f.items) e(code text)
    JOIN w10_lookup l ON l.code = e.code
    WHERE 1 / (l.min_score - 3) > 0
)
GROUP BY 1
$q$)
WHERE arm = 'single';

RESET enable_seqscan;
RESET enable_indexscan;
RESET enable_bitmapscan;
RESET enable_indexonlyscan;

SELECT arm, used, slug
FROM sift.explain_why('SELECT count(*) FROM w10_fact WHERE id = 1')
WHERE arm = 'single';

DROP TABLE w10_fact, w10_dim1, w10_dim2, w10_lookup, w10_dup_lookup;
DROP EXTENSION pg_sift_helpers;
