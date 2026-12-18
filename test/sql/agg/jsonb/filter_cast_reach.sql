-- Cast reachability, FILTER-gated arguments, shared derived arguments, scope fold,
-- alternating rescans, and first-error characterization across Format 2 and Format 1.
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;
SET sift.test_create_format1 = off;

CREATE TABLE dim_a (id int NOT NULL, status int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO dim_a VALUES (1, 1), (2, 2);
ANALYZE dim_a;

CREATE TABLE key_sets (dim_a_id int NOT NULL, tenant_id int NOT NULL, PRIMARY KEY (dim_a_id, tenant_id)) WITH (autovacuum_enabled = false);
INSERT INTO key_sets VALUES (1, 1), (1, 2), (2, 1);
ANALYZE key_sets;

CREATE TABLE facts (
    id int NOT NULL,
    category_id int NOT NULL,
    dim_a_id int NOT NULL,
    flag_a text NOT NULL,
    value_num int NOT NULL,
    label_a text NOT NULL,
    doc jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO facts VALUES
    (1, 200, 1, 'ok',  1, 'k_bad_1', '{"a": "bad_a_r1", "b": "10",       "i": "bad_int_r1"}'),
    (2, 100, 1, 'ok',  0, 'k_bad_2', '{"a": "1.0",      "b": "bad_b_r2", "i": "2"}'),
    (3, 150, 1, 'ok',  1, 'k_bad_3', '{"a": "bad_a_r3", "b": "bad_b_r3", "i": "9999999999999"}'),
    (4, 160, 2, 'bad', 1, 'k_bad_4', '{"a": "bad_join", "b": "1.0",      "i": "1"}');

INSERT INTO facts
SELECT i,
       300 + (i % 50),
       1,
       'ok',
       1 + (i % 5),
       'grp_' || lpad((i % 20)::text, 4, '0') || '_' || repeat('x', 80),
       jsonb_build_object('a', (i % 10)::text, 'b', (i % 7)::text, 'i', (i % 5)::text)
FROM generate_series(10, 1200) i;

CREATE TABLE facts_f1 (LIKE facts) WITH (autovacuum_enabled = false);
INSERT INTO facts_f1 SELECT * FROM facts ORDER BY id;

CREATE INDEX facts_col ON facts
    USING sift_col (id, category_id, dim_a_id, flag_a, value_num, label_a, doc)
    WITH (key_order = 'category_id, id', paths = 'doc.a float8, doc.b float8, doc.i int8', preagg = 'off',
          scope = 'tenant_id: dim_a_id -> key_sets(dim_a_id, tenant_id)');

SET sift.test_create_format1 = on;
CREATE INDEX facts_f1_col ON facts_f1
    USING sift_col (id, category_id, dim_a_id, flag_a, value_num, label_a, doc)
    WITH (key_order = 'category_id, id', paths = 'doc.a float8, doc.b float8, doc.i int8', preagg = 'off');
SET sift.test_create_format1 = off;

VACUUM ANALYZE facts, facts_f1;
SELECT sift._test_index_format('facts_col') AS f2, sift._test_index_format('facts_f1_col') AS f1;

-- Helper returning plan + exact outcome (hash or SQLSTATE: message) for characterization.
CREATE FUNCTION reach_probe(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    l text;
    scan bool := false;
    res text;
BEGIN
    FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
        scan := scan OR l ~ 'Custom Scan \(Sift';
    END LOOP;
    BEGIN
        EXECUTE 'SELECT md5(coalesce(string_agg(r::text, ''|'' ORDER BY r::text), ''<empty>'')) FROM (' || q || ') r' INTO res;
    EXCEPTION WHEN OTHERS THEN
        res := 'ERR[' || SQLSTATE || '] ' || SQLERRM;
    END;
    RETURN CASE WHEN scan THEN 'scan ' ELSE 'plain ' END || res;
END $$;

-- 1. Parity cases: masked WHERE, masked FILTER, empty INNER JOIN, two FILTERs, shared arg, derived arg.
CREATE TABLE shapes (n int, label text, q text);
INSERT INTO shapes VALUES
    (1, 'masked by WHERE',
        $q$SELECT count(*), sum((doc->>'a')::float8) FROM @ WHERE flag_a = 'ok' AND id >= 10$q$),
    (2, 'masked by FILTER',
        $q$SELECT count(*), sum((doc->>'a')::float8) FILTER (WHERE id >= 10) FROM @ WHERE flag_a = 'ok'$q$),
    (3, 'masked by empty inner join',
        $q$SELECT count(*), sum((f.doc->>'a')::float8) FROM @ f JOIN dim_a d ON d.id = f.dim_a_id WHERE d.status = 99$q$),
    (4, 'two FILTERs, both mask bad cast',
        $q$SELECT sum((doc->>'a')::float8) FILTER (WHERE id >= 10 AND id < 500) AS s1, sum((doc->>'a')::float8) FILTER (WHERE id >= 500) AS s2 FROM @ WHERE flag_a = 'ok'$q$),
    (5, 'two FILTERs, second admits bad cast',
        $q$SELECT sum((doc->>'a')::float8) FILTER (WHERE id >= 10) AS s1, sum((doc->>'a')::float8) FILTER (WHERE id = 1) AS s2 FROM @ WHERE flag_a = 'ok'$q$),
    (6, 'shared arg: FILTERed plus unfiltered admits bad cast',
        $q$SELECT sum((doc->>'a')::float8) FILTER (WHERE id >= 10) AS s1, sum((doc->>'a')::float8) AS s2 FROM @ WHERE id IN (1, 10)$q$),
    (7, 'derived arg masked by FILTER',
        $q$SELECT sum(id / value_num) FILTER (WHERE value_num > 0) AS s1, count(*) AS c1 FROM @ WHERE id IN (2, 10, 11)$q$),
    (8, 'shared derived arg across two FILTERs',
        $q$SELECT sum(id / value_num) FILTER (WHERE value_num > 0 AND id < 100) AS s1, sum(id / value_num) FILTER (WHERE value_num > 0 AND id >= 100) AS s2 FROM @ WHERE id <= 200$q$),
    (9, 'wide group key with FILTERed derived arg',
        $q$SELECT label_a, sum(id / value_num) FILTER (WHERE value_num > 0) AS s1, count(*) FILTER (WHERE id >= 10) AS c1 FROM @ WHERE id <= 200 GROUP BY label_a$q$);

SELECT tbl, n, label, sift_helpers.agg_check_outcome(replace(q, '@', tbl)) AS outcome
FROM (VALUES (1, 'facts'), (2, 'facts_f1')) t(ord, tbl), shapes
ORDER BY ord, n;

-- 2. Scope fold with duplicate member weights and FILTERed derived arg (F2).
SELECT sift_helpers.agg_check_outcome($q$
    SELECT sum(f.id / f.value_num) FILTER (WHERE f.value_num > 0) AS s1,
           count(*) FILTER (WHERE f.id >= 10) AS c1
    FROM facts f
    JOIN key_sets ks ON ks.dim_a_id = f.dim_a_id
    WHERE ks.tenant_id IN (1, 2) AND f.id IN (2, 10, 11)
$q$) AS scope_fold_derived_filter;

-- 3. Alternating rescans via prepared statements (bad row excluded -> included -> excluded).
CREATE FUNCTION rescan_check(tbl text) RETURNS TABLE (step text, outcome text) LANGUAGE plpgsql AS $$
DECLARE
    v float8;
BEGIN
    EXECUTE format(
        'PREPARE p_reach(int) AS SELECT sum((doc->>''a'')::float8) FILTER (WHERE id >= $1) FROM %I WHERE flag_a = ''ok''',
        tbl);
    SET LOCAL plan_cache_mode = force_generic_plan;
    BEGIN
        EXECUTE 'EXECUTE p_reach(10)' INTO v;
        step := '1_excl'; outcome := 'ok:' || v::text; RETURN NEXT;
    EXCEPTION WHEN OTHERS THEN
        step := '1_excl'; outcome := 'ERR[' || SQLSTATE || '] ' || SQLERRM; RETURN NEXT;
    END;
    BEGIN
        EXECUTE 'EXECUTE p_reach(1)' INTO v;
        step := '2_incl'; outcome := 'ok:' || v::text; RETURN NEXT;
    EXCEPTION WHEN OTHERS THEN
        step := '2_incl'; outcome := 'ERR[' || SQLSTATE || '] ' || SQLERRM; RETURN NEXT;
    END;
    BEGIN
        EXECUTE 'EXECUTE p_reach(10)' INTO v;
        step := '3_excl'; outcome := 'ok:' || v::text; RETURN NEXT;
    EXCEPTION WHEN OTHERS THEN
        step := '3_excl'; outcome := 'ERR[' || SQLSTATE || '] ' || SQLERRM; RETURN NEXT;
    END;
    DEALLOCATE p_reach;
END $$;

SELECT 'facts' AS tbl, * FROM rescan_check('facts');
SELECT 'facts_f1' AS tbl, * FROM rescan_check('facts_f1');

-- 4. First-error characterization across F2 (key_order) and F1 (heap order / local raise delivery).
CREATE TABLE err_shapes (n int, label text, q text);
INSERT INTO err_shapes VALUES
    (1, 'key_order vs heap order',
        $q$SELECT sum((doc->>'a')::float8) FROM @ WHERE id IN (1, 3)$q$),
    (2, 'derived div0 beside jsonb cast',
        $q$SELECT sum((doc->>'a')::float8), sum(id / value_num) FROM @ WHERE id IN (1, 2)$q$),
    (3, 'same-row FILTER-gated vs unfiltered cast',
        $q$SELECT sum((doc->>'a')::float8) FILTER (WHERE id = 3), sum((doc->>'a')::float8) FILTER (WHERE value_num = 1), sum((doc->>'b')::float8) FROM @ WHERE id = 3$q$),
    (4, 'int4 overflow beside float8 cast',
        $q$SELECT sum((doc->>'i')::int4), sum((doc->>'a')::float8) FROM @ WHERE id = 3$q$);

SELECT tbl, n, label, reach_probe(replace(q, '@', tbl)) AS probe
FROM (VALUES (1, 'facts'), (2, 'facts_f1')) t(ord, tbl), err_shapes
ORDER BY ord, n;

DROP FUNCTION rescan_check(text), reach_probe(text);
DROP TABLE err_shapes, shapes, facts, facts_f1, dim_a, key_sets;
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
