-- Equivalence regression test for Consolidation 05:
-- Star-join dimension intersection (subset + >=2-key partial overlap, non-empty and empty),
-- dense vs hash dimension builds, and subplan safety / short-circuit behavior.
-- Abstract names only; runs in < 3 s and verifies Sift Aggregate plan + exact parity vs sift off.

\set ON_ERROR_STOP on
\timing off

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE facts (
    id      bigint NOT NULL,
    k1      integer NOT NULL,
    k2      integer NOT NULL,
    k3      text NOT NULL,
    val     integer NOT NULL
);

CREATE TABLE dim_a (
    k1      integer NOT NULL,
    k2      integer NOT NULL,
    tag_a   text NOT NULL
);

CREATE TABLE dim_b (
    k2      integer NOT NULL,
    k3      text NOT NULL,
    tag_b   text NOT NULL
);

CREATE TABLE dim_c (
    k1      integer NOT NULL,
    k2      integer NOT NULL,
    k3      text NOT NULL
);

INSERT INTO facts (id, k1, k2, k3, val)
SELECT
    g,
    g % 40,
    (g / 2) % 30,
    's_' || (g % 20)::text,
    (g % 29) + 1
FROM generate_series(1, 4000) AS g;

INSERT INTO dim_a (k1, k2, tag_a)
SELECT g % 25, g % 20, 'a_' || (g % 5)::text
FROM generate_series(0, 199) AS g;

INSERT INTO dim_b (k2, k3, tag_b)
SELECT g % 18, 's_' || (g % 15)::text, 'b_' || (g % 4)::text
FROM generate_series(0, 179) AS g;

INSERT INTO dim_c (k1, k2, k3)
SELECT g % 30, g % 22, 's_' || (g % 16)::text
FROM generate_series(0, 249) AS g;

SET client_min_messages = warning;
CREATE INDEX facts_col_idx ON facts USING sift_col (id, k1, k2, k3, val);
VACUUM (ANALYZE) facts, dim_a, dim_b, dim_c;
CREATE TABLE hop_a (k1 integer NOT NULL, g integer NOT NULL, h integer NOT NULL);
CREATE TABLE hop_b (k2 integer NOT NULL, g integer NOT NULL, h integer NOT NULL);
CREATE TABLE low (g integer NOT NULL, h integer NOT NULL, tag text NOT NULL);
CREATE TABLE high (g integer NOT NULL, h integer NOT NULL, tag text NOT NULL);
CREATE TABLE elem_facts (id bigint NOT NULL, doc jsonb NOT NULL);
INSERT INTO hop_a SELECT g, g % 10, g % 2 FROM generate_series(0, 39) AS g;
INSERT INTO hop_b SELECT g, g % 10, g % 2 FROM generate_series(0, 29) AS g;
INSERT INTO low SELECT g, g % 2, 'l_' || g FROM generate_series(0, 4) AS g;
INSERT INTO high SELECT g, g % 2, 'h_' || g FROM generate_series(5, 9) AS g;
INSERT INTO elem_facts
SELECT g, jsonb_build_object('items', jsonb_build_array(jsonb_build_object('a', g % 10, 'b', g % 2, 'c', g / 3 % 10, 'd', g / 3 % 10 % 2)))
FROM generate_series(1, 2000) AS g;
CREATE INDEX elem_facts_col_idx ON elem_facts USING sift_col (id, doc) WITH (paths = 'doc.items[]{a int4, b int4, c int4, d int4}');
RESET client_min_messages;
VACUUM (ANALYZE) hop_a, hop_b, low, high, elem_facts;

DO $$
DECLARE
    q_name   text;
    q_sql    text;
    plan_txt text;
    plan_ln  text;
    n_diff   bigint;
    q_list   text[][] := ARRAY[
        -- 1. 3-dim star join with subset (dim_a subset of dim_c) and >=2-key overlap (dim_b overlap dim_c)
        ARRAY['multi_dim_subset_and_overlap', $Q$
            SELECT a.tag_a, b.tag_b, count(*) AS cnt, sum(f.val) AS s_val
            FROM facts f
            JOIN dim_a a ON a.k1 = f.k1 AND a.k2 = f.k2
            JOIN dim_b b ON b.k2 = f.k2 AND b.k3 = f.k3
            JOIN dim_c c ON c.k1 = f.k1 AND c.k2 = f.k2 AND c.k3 = f.k3
            GROUP BY a.tag_a, b.tag_b
            ORDER BY 1, 2
        $Q$],
        -- 2. Disjoint intersection across two multi-key dims (exercises sift_star_intersect_empty = true)
        ARRAY['multi_dim_empty_intersection', $Q$
            SELECT a.tag_a, count(*) AS cnt, sum(f.val) AS s_val
            FROM facts f
            JOIN dim_a a ON a.k1 = f.k1 AND a.k2 = f.k2 AND a.k2 < 5
            JOIN dim_b b ON b.k2 = f.k2 AND b.k3 = f.k3 AND b.k2 >= 10
            GROUP BY a.tag_a
            ORDER BY 1
        $Q$],
        -- 3. Dense single-key int dim + hashed composite dim (exercises dense.c + flat.c + intersect.c)
        ARRAY['dense_plus_composite_hash', $Q$
            SELECT b.tag_b, count(*) AS cnt, sum(f.val) AS s_val
            FROM facts f
            JOIN (SELECT DISTINCT k1 FROM dim_a WHERE k1 < 12) d1 ON d1.k1 = f.k1
            JOIN dim_b b ON b.k2 = f.k2 AND b.k3 = f.k3
            GROUP BY b.tag_b
            ORDER BY 1
        $Q$],
        -- 4. Empty strict dim short-circuit with non-raising sibling dim (exercises star_open ordering)
        ARRAY['empty_strict_dim_short_circuit', $Q$
            SELECT b.tag_b, count(*) AS cnt, sum(f.val) AS s_val
            FROM facts f
            JOIN dim_a a ON a.k1 = f.k1 AND a.k2 = f.k2 AND a.tag_a = 'never_matches'
            JOIN dim_b b ON b.k2 = f.k2 AND b.k3 = f.k3
            GROUP BY b.tag_b
            ORDER BY 1
        $Q$],
        -- 5. Two dims with no key in common, keyed by the same columns of two different joined tables
        ARRAY['keys_through_different_dims', $Q$
            SELECT l.tag AS l_tag, h.tag AS h_tag, count(*) AS cnt, sum(f.val) AS s_val
            FROM facts f
            JOIN hop_a a ON a.k1 = f.k1
            JOIN hop_b b ON b.k2 = f.k2
            JOIN low l ON l.g = a.g AND l.h = a.h
            JOIN high h ON h.g = b.g AND h.h = b.h
            GROUP BY l.tag, h.tag
            ORDER BY 1, 2
        $Q$],
        -- 6. The same dims keyed by two members of an unnested element
        ARRAY['keys_from_different_elements', $Q$
            SELECT l.tag AS l_tag, h.tag AS h_tag, count(*) AS cnt
            FROM elem_facts f
            CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS o(a int, b int, c int, d int)
            JOIN low l ON l.g = o.a AND l.h = o.b
            JOIN high h ON h.g = o.c AND h.h = o.d
            GROUP BY l.tag, h.tag
            ORDER BY 1, 2
        $Q$]
    ];
    i int;
BEGIN
    CREATE TEMP TABLE _ref (r text) ON COMMIT DROP;
    CREATE TEMP TABLE _sft (r text) ON COMMIT DROP;

    FOR i IN 1 .. array_length(q_list, 1) LOOP
        q_name := q_list[i][1];
        q_sql  := q_list[i][2];

        TRUNCATE _ref, _sft;

        EXECUTE 'SET LOCAL sift.enable_agg = off';
        EXECUTE 'SET LOCAL sift.enable_scan = off';
        EXECUTE 'SET LOCAL sift.enable_col_scan = off';
        EXECUTE 'INSERT INTO _ref SELECT to_jsonb(t)::text FROM (' || q_sql || ') t';

        EXECUTE 'SET LOCAL sift.enable_agg = on';
        EXECUTE 'SET LOCAL sift.enable_scan = on';
        EXECUTE 'SET LOCAL sift.enable_col_scan = on';
        EXECUTE 'SET LOCAL enable_hashjoin = off';
        EXECUTE 'SET LOCAL enable_mergejoin = off';
        EXECUTE 'SET LOCAL enable_nestloop = off';

        plan_txt := '';
        FOR plan_ln IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q_sql LOOP
            plan_txt := plan_txt || plan_ln || E'\n';
        END LOOP;
        IF plan_txt !~ 'Custom Scan \(Sift Aggregate\)' THEN
            RAISE EXCEPTION '[05-star-run-intersect-safety:%] expected Sift Aggregate in plan:%', q_name, E'\n' || plan_txt;
        END IF;

        EXECUTE 'INSERT INTO _sft SELECT to_jsonb(t)::text FROM (' || q_sql || ') t';
        EXECUTE 'RESET enable_hashjoin';
        EXECUTE 'RESET enable_mergejoin';
        EXECUTE 'RESET enable_nestloop';

        SELECT count(*) INTO n_diff FROM (
            (SELECT r FROM _ref EXCEPT ALL SELECT r FROM _sft)
            UNION ALL
            (SELECT r FROM _sft EXCEPT ALL SELECT r FROM _ref)
        ) d;

        IF n_diff <> 0 THEN
            RAISE EXCEPTION '[05-star-run-intersect-safety:%] PARITY MISMATCH (% differing rows)', q_name, n_diff;
        END IF;

        RAISE NOTICE '[05-star-run-intersect-safety:%] PASS (% rows)', q_name, (SELECT count(*) FROM _sft);
    END LOOP;
END $$;

DROP TABLE facts, dim_a, dim_b, dim_c, hop_a, hop_b, low, high, elem_facts;
DROP EXTENSION pg_sift;
