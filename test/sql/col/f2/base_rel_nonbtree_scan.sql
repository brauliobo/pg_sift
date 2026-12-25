-- Base-relation columnar Sift Scan for wide sift_col tables with selective
-- non-opfamily predicates (IS NOT DISTINCT FROM, COALESCE, ANY(array), ILIKE)
-- without ORDER BY ... LIMIT: plan selection, low buffer hits, NULLs, L0/dirty
-- MVCC parity, generic Param plans, and costing/safety guards.
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE wide_facts (
    id int NOT NULL,
    ent_id int NOT NULL,
    kind smallint NOT NULL,
    ts timestamptz NOT NULL,
    val int NOT NULL,
    fval float8 NOT NULL,
    c1 int, c2 int, c3 int, c4 int, c5 int,
    c6 float8, c7 float8, c8 float8,
    t1 text, t2 text, t3 text, t4 text, t5 text,
    arr1 int[], arr2 text[],
    b1 bool, b2 bool, b3 bool
);

-- 40k wide rows (~2,200 heap pages vs ~25-40 index pages) for realistic cost separation.
INSERT INTO wide_facts
SELECT
    g,
    (g / 2000) + 1,
    (g % 10)::smallint,
    '2025-01-01 00:00:00+00'::timestamptz + (g * interval '1 minute'),
    (g % 1000),
    (g % 1000)::float8 * 1.25,
    CASE WHEN g % 10000 = 0 THEN NULL ELSE g END,
    g % 500, g % 200, g % 50, g % 10,
    (g % 100)::float8, (g % 300)::float8, (g % 700)::float8,
    CASE WHEN g % 10000 = 0 THEN NULL ELSE 'alpha_' || (g % 1000) || '_' || repeat('x', 40) END,
    'beta_' || (g % 500) || '_' || repeat('y', 40),
    'gamma_' || (g % 200) || '_' || repeat('z', 40),
    'delta_' || (g % 100) || '_' || repeat('w', 40),
    'eps_' || (g % 50) || '_' || repeat('q', 40),
    CASE WHEN g % 10000 = 0 THEN NULL
         WHEN g = 1 THEN ARRAY[NULL::int, 42]
         ELSE ARRAY[g % 500, (g + 1) % 500] END,
    ARRAY['tag_' || (g % 500), 'tag_' || ((g + 7) % 500)],
    (g % 2 = 0), (g % 3 = 0), (g % 5 = 0)
FROM generate_series(1, 40000) g;

CREATE INDEX wide_facts_col ON wide_facts USING sift_col (
    id, ent_id, kind, ts, val, fval,
    c1, c2, c3, c4, c5, c6, c7, c8,
    t1, t2, t3, t4, t5, arr1, arr2, b1, b2, b3
);
CREATE INDEX wide_facts_pk ON wide_facts (id);
VACUUM (FREEZE, ANALYZE) wide_facts;

SELECT count(*) AS check_problems FROM sift.check('wide_facts_col', true);

CREATE FUNCTION check_sift_scan(label text, q text, max_hits int) RETURNS text
LANGUAGE plpgsql AS $$
DECLARE
    plan text := '';
    rec record;
    hits int;
    reads int;
    used_sift boolean;
    diff_cnt int;
BEGIN
    FOR rec IN EXECUTE 'EXPLAIN (ANALYZE, BUFFERS) ' || q LOOP
        plan := plan || rec."QUERY PLAN" || E'\n';
    END LOOP;
    used_sift := plan ~ 'Custom Scan \(Sift Scan\)';
    hits := COALESCE((regexp_match(plan, 'Buffers: shared hit=([0-9]+)'))[1]::int, 0);
    reads := COALESCE((regexp_match(plan, 'Buffers: shared (?:hit=[0-9]+ )?read=([0-9]+)'))[1]::int, 0);

    EXECUTE 'CREATE TEMP TABLE _sift_res ON COMMIT DROP AS ' || q;
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    EXECUTE 'CREATE TEMP TABLE _ref_res ON COMMIT DROP AS ' || q;
    PERFORM set_config('sift.enable_col_scan', 'on', true);

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM _sift_res EXCEPT ALL SELECT * FROM _ref_res)
        UNION ALL
        (SELECT * FROM _ref_res EXCEPT ALL SELECT * FROM _sift_res)
    ) d;

    DROP TABLE _sift_res, _ref_res;
    RETURN format('%s: sift=%s low_io=%s parity=%s',
                  label, used_sift, (hits + reads) <= max_hits, diff_cnt = 0);
END $$;

-- 1. All four non-opfamily selective predicates use Sift Scan with low I/O and exact parity.
SELECT check_sift_scan('indf',  'SELECT id, ent_id, c1 FROM wide_facts WHERE c1 IS NOT DISTINCT FROM 20001', 150);
SELECT check_sift_scan('coal',  'SELECT id, ent_id, c1 FROM wide_facts WHERE COALESCE(c1, -1) = 20001', 150);
SELECT check_sift_scan('arr',   'SELECT id, ent_id, val FROM wide_facts WHERE 42 = ANY(arr1)', 150);
SELECT check_sift_scan('ilike', $$SELECT id, ent_id, t1 FROM wide_facts WHERE t1 ILIKE 'alpha_42_%'$$, 150);

-- 2. NULL-matching predicates preserve NULLs and match Seq Scan.
SELECT check_sift_scan('indf_null', 'SELECT id, ent_id, c1 FROM wide_facts WHERE c1 IS NOT DISTINCT FROM NULL', 150);
SELECT check_sift_scan('coal_null', 'SELECT id, ent_id, c1 FROM wide_facts WHERE COALESCE(c1, -1) = -1', 150);

-- 3. L0/dirty MVCC rows (uncompacted INSERT, UPDATE, DELETE).
INSERT INTO wide_facts
SELECT 40001, 99, 1, '2025-02-01 00:00:00+00', 77, 1.5,
       20001, 1, 1, 1, 1, 1, 1, 1,
       'alpha_42_dirty', 'b', 'g', 'd', 'e',
       ARRAY[42, 999], ARRAY['tag_1'], true, false, true;
INSERT INTO wide_facts
SELECT 40002, 99, 1, '2025-02-01 00:00:00+00', 78, 1.5,
       NULL, 1, 1, 1, 1, 1, 1, 1,
       NULL, 'b', 'g', 'd', 'e',
       NULL, ARRAY['tag_1'], true, false, true;
DELETE FROM wide_facts WHERE id = 20000;
UPDATE wide_facts SET c1 = 20001 WHERE id = 42;

SELECT check_sift_scan('dirty_indf',      'SELECT id, ent_id, c1 FROM wide_facts WHERE c1 IS NOT DISTINCT FROM 20001', 200);
SELECT check_sift_scan('dirty_indf_null', 'SELECT id, ent_id, c1 FROM wide_facts WHERE c1 IS NOT DISTINCT FROM NULL', 200);
SELECT check_sift_scan('dirty_coal',      'SELECT id, ent_id, c1 FROM wide_facts WHERE COALESCE(c1, -1) = 20001', 200);
SELECT check_sift_scan('dirty_arr',       'SELECT id, ent_id, val FROM wide_facts WHERE 42 = ANY(arr1)', 200);
SELECT check_sift_scan('dirty_ilike',     $$SELECT id, ent_id, t1 FROM wide_facts WHERE t1 ILIKE 'alpha_42_%'$$, 200);

-- 4. Generic plans with external Params (non-NULL and NULL).
SET plan_cache_mode = force_generic_plan;
PREPARE p_indf(int) AS SELECT id, c1 FROM wide_facts WHERE c1 IS NOT DISTINCT FROM $1 ORDER BY id;
PREPARE p_arr(int)  AS SELECT count(*) FROM (SELECT id FROM wide_facts WHERE $1 = ANY(arr1) OFFSET 0) s;
PREPARE p_ilike(text) AS SELECT count(*) FROM (SELECT id FROM wide_facts WHERE t1 ILIKE $1 OFFSET 0) s;
EXECUTE p_indf(20001);
EXECUTE p_indf(NULL);
EXECUTE p_arr(42);
EXECUTE p_arr(NULL);
EXECUTE p_ilike('alpha_42_%');
EXECUTE p_ilike(NULL);
DEALLOCATE ALL;
RESET plan_cache_mode;

-- 5. Costing and safety guards: btree PK wins, FOR UPDATE and GUCs disable Sift Scan.
EXPLAIN (COSTS OFF) SELECT id, ent_id, c1 FROM wide_facts WHERE id = 42 AND t1 ILIKE 'alpha_%';
EXPLAIN (COSTS OFF) SELECT id, ent_id, c1 FROM wide_facts WHERE c1 IS NOT DISTINCT FROM 20001 FOR UPDATE;

SET sift.enable_col_scan = off;
EXPLAIN (COSTS OFF) SELECT id, ent_id, c1 FROM wide_facts WHERE c1 IS NOT DISTINCT FROM 20001;
RESET sift.enable_col_scan;

SET enable_indexscan = off;
EXPLAIN (COSTS OFF) SELECT id, ent_id, c1 FROM wide_facts WHERE c1 IS NOT DISTINCT FROM 20001;
RESET enable_indexscan;

DROP FUNCTION check_sift_scan(text, text, int);
DROP TABLE wide_facts;
DROP EXTENSION pg_sift CASCADE;
