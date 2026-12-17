-- Wave 9 Track 1C (T1-7 & T1-18):
-- T1-7: Reusable per-fact grouping levels (overall, category, category/subcategory) built in one pass.
-- T1-18: Wide cube descriptors exceeding legacy 8-dim / 8-measure ceilings.
CREATE EXTENSION pg_sift;

CREATE TEMP TABLE pf_facts (
    id       int4 PRIMARY KEY,
    grp_id   int4 NOT NULL,
    items    jsonb NOT NULL CHECK (jsonb_typeof(items) = 'array')
);

INSERT INTO pf_facts
SELECT g,
       (g % 4) + 1,
       jsonb_build_array(
           jsonb_build_object('cat', 'c' || ((g % 3) + 1), 'subcat', 's' || ((g % 2) + 1), 'val', ((g % 10) + 1)::float8),
           jsonb_build_object('cat', 'c' || ((g % 3) + 1), 'subcat', 's' || (((g + 1) % 2) + 1), 'val', (((g * 3) % 10) + 1)::float8),
           jsonb_build_object('cat', 'c' || (((g + 1) % 3) + 1), 'subcat', 's1', 'val', (((g * 7) % 10) + 1)::float8)
       )
FROM generate_series(1, 2048) g;

CREATE INDEX pf_facts_col ON pf_facts USING sift_col (id, grp_id, items)
    WITH (paths = 'items[]{cat astext, subcat astext, val float8}', preagg = 'off');

CREATE INDEX pf_facts_pa ON pf_facts USING sift_preagg (grp_id)
    WITH (
        base        = 'pf_facts_col',
        unnest      = 'items',
        dims        = 'cat, subcat',
        measures    = 'avg(val), count(val), per_fact',
        granularity = 'granule'
    );

VACUUM ANALYZE pf_facts;

CREATE OR REPLACE FUNCTION pg_temp.check_parity(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE d int;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'CREATE TEMP TABLE _s ON COMMIT DROP AS ' || q;
    EXECUTE 'SET LOCAL sift.enable_agg = off';
    EXECUTE 'CREATE TEMP TABLE _p ON COMMIT DROP AS ' || q;
    SELECT count(*) INTO d FROM (
        (SELECT * FROM _s EXCEPT ALL SELECT * FROM _p)
        UNION ALL
        (SELECT * FROM _p EXCEPT ALL SELECT * FROM _s)
    ) x;
    RETURN CASE WHEN d = 0 THEN 'OK' ELSE 'DIFF(' || d || ')' END;
END $$;

CREATE OR REPLACE FUNCTION pg_temp.uses_derived(q text, idx text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
    RETURN j::text LIKE '%' || idx || '%'
       AND coalesce((jsonb_path_query_first(j, '$.**."Answered From Stored Aggregates"') #>> '{}')::bigint, 0) > 0;
END $$;

CREATE OR REPLACE FUNCTION pg_temp.uses_two_derived(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
    RETURN coalesce((jsonb_path_query_first(j, '$.**."Stored Preaggregate Arms"') #>> '{}')::bigint, 0) > 0
       AND coalesce((jsonb_path_query_first(j, '$.**."Pre-Aggregated Granules"') #>> '{}')::bigint, 0) > 0
       AND coalesce((jsonb_path_query_first(j, '$.**."Intermediate Groups"') #>> '{}')::bigint, -1) = 0;
END $$;

-- T1-7a: Overall average of per-fact averages (0 element dims)
SELECT 't1_7_overall_parity',
       pg_temp.check_parity($$
           SELECT round(avg(f_avg)::numeric, 6) AS avg_v, count(*) AS cnt
           FROM (
               SELECT f.id, avg((e->>'val')::float8) AS f_avg
               FROM pf_facts f, LATERAL jsonb_array_elements(f.items) e
               GROUP BY f.id
           ) s
       $$),
       pg_temp.uses_two_derived($$
           SELECT round(avg(f_avg)::numeric, 6) AS avg_v, count(*) AS cnt
           FROM (
               SELECT f.id, avg((e->>'val')::float8) AS f_avg
               FROM pf_facts f, LATERAL jsonb_array_elements(f.items) e
               GROUP BY f.id
           ) s
       $$) AS uses_pa;

-- T1-7b: Category average of per-fact averages (1 element dim prefix)
SELECT 't1_7_cat_parity',
       pg_temp.check_parity($$
           SELECT cat, round(avg(f_avg)::numeric, 6) AS avg_v, count(*) AS cnt
           FROM (
               SELECT f.id, e->>'cat' AS cat, avg((e->>'val')::float8) AS f_avg
               FROM pf_facts f, LATERAL jsonb_array_elements(f.items) e
               GROUP BY f.id, e->>'cat'
           ) s
           GROUP BY cat
           ORDER BY cat
       $$),
       pg_temp.uses_two_derived($$
           SELECT cat, round(avg(f_avg)::numeric, 6) AS avg_v, count(*) AS cnt
           FROM (
               SELECT f.id, e->>'cat' AS cat, avg((e->>'val')::float8) AS f_avg
               FROM pf_facts f, LATERAL jsonb_array_elements(f.items) e
               GROUP BY f.id, e->>'cat'
           ) s
           GROUP BY cat
           ORDER BY cat
       $$) AS uses_pa;

-- T1-7c: Category + subcategory average of per-fact averages (2 element dims)
SELECT 't1_7_cat_subcat_parity',
       pg_temp.check_parity($$
           SELECT cat, subcat, round(avg(f_avg)::numeric, 6) AS avg_v, count(*) AS cnt
           FROM (
               SELECT f.id, e->>'cat' AS cat, e->>'subcat' AS subcat, avg((e->>'val')::float8) AS f_avg
               FROM pf_facts f, LATERAL jsonb_array_elements(f.items) e
               GROUP BY f.id, e->>'cat', e->>'subcat'
           ) s
           GROUP BY cat, subcat
           ORDER BY cat, subcat
       $$),
       pg_temp.uses_two_derived($$
           SELECT cat, subcat, round(avg(f_avg)::numeric, 6) AS avg_v, count(*) AS cnt
           FROM (
               SELECT f.id, e->>'cat' AS cat, e->>'subcat' AS subcat, avg((e->>'val')::float8) AS f_avg
               FROM pf_facts f, LATERAL jsonb_array_elements(f.items) e
               GROUP BY f.id, e->>'cat', e->>'subcat'
           ) s
           GROUP BY cat, subcat
           ORDER BY cat, subcat
       $$) AS uses_pa;

-- T1-18: Wide cube spec (10 dims + 10 measures, exceeding legacy 8-dim / 8-measure ceilings)
CREATE TEMP TABLE wide_facts (
    k1 int4 NOT NULL, k2 int4 NOT NULL, k3 int4 NOT NULL, k4 int4 NOT NULL, k5 int4 NOT NULL,
    k6 int4 NOT NULL, k7 int4 NOT NULL, k8 int4 NOT NULL, k9 int4 NOT NULL, k10 int4 NOT NULL,
    m1 int4 NOT NULL, m2 int4 NOT NULL, m3 int4 NOT NULL, m4 int4 NOT NULL, m5 int4 NOT NULL,
    m6 int4 NOT NULL, m7 int4 NOT NULL, m8 int4 NOT NULL, m9 int4 NOT NULL, m10 int4 NOT NULL
);

INSERT INTO wide_facts
SELECT g % 2, (g / 2) % 2, (g / 4) % 2, (g / 8) % 2, g % 3,
       g % 2, (g + 1) % 2, (g + 1) % 3, g % 2, (g + 1) % 2,
       g % 11, g % 13, g % 17, g % 19, g % 23,
       g % 29, g % 31, g % 37, g % 41, g % 43
FROM generate_series(1, 2048) g;

CREATE INDEX wide_facts_col ON wide_facts USING sift_col (
    k1, k2, k3, k4, k5, k6, k7, k8, k9, k10,
    m1, m2, m3, m4, m5, m6, m7, m8, m9, m10
) WITH (preagg = 'off');

CREATE INDEX wide_facts_pa ON wide_facts USING sift_preagg (
    k1, k2, k3, k4, k5, k6, k7, k8, k9, k10
) WITH (
    base        = 'wide_facts_col',
    measures    = 'sum(m1), sum(m2), sum(m3), sum(m4), sum(m5), sum(m6), sum(m7), sum(m8), sum(m9), sum(m10)',
    granularity = 'granule'
);

VACUUM ANALYZE wide_facts;

SELECT 't1_18_wide_parity',
       pg_temp.check_parity($$
           SELECT k1, k9, k10, sum(m1) AS s1, sum(m5) AS s5, sum(m9) AS s9, sum(m10) AS s10, count(*) AS cnt
           FROM wide_facts
           GROUP BY k1, k9, k10
           ORDER BY k1, k9, k10
       $$),
       pg_temp.uses_derived($$
           SELECT k1, k9, k10, sum(m1) AS s1, sum(m5) AS s5, sum(m9) AS s9, sum(m10) AS s10, count(*) AS cnt
           FROM wide_facts
           GROUP BY k1, k9, k10
           ORDER BY k1, k9, k10
       $$, 'wide_facts_pa') AS uses_pa;

DROP TABLE pf_facts, wide_facts;
DROP EXTENSION pg_sift;
