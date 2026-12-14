-- Wave 9 Track 1C (T1-19 & T1-21):
-- T1-19: Broader exact aggregate capabilities (COUNT DISTINCT numeric/uuid/bool, MIN/MAX/SUM/AVG on dims).
-- T1-21: Incremental global rollup maintenance across DML + compaction.
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;

CREATE TEMP TABLE agg_ext_facts (
    id      int4 PRIMARY KEY,
    grp_id  int4 NOT NULL,
    tier    int4 NOT NULL,
    flag    bool NOT NULL,
    price   numeric(10, 2) NOT NULL,
    uid     uuid NOT NULL,
    qty     int4 NOT NULL
);

INSERT INTO agg_ext_facts
SELECT g,
       (g % 8) + 1,
       (g % 5) + 10,
       (g % 3) = 0,
       ((g % 20) + 1)::numeric(10, 2) * 1.25,
       ('00000000-0000-0000-0000-' || lpad(((g % 12) + 1)::text, 12, '0'))::uuid,
       (g % 10) + 1
FROM generate_series(1, 2048) g;

CREATE INDEX agg_ext_col ON agg_ext_facts USING sift_col (id, grp_id, tier, flag, price, uid, qty)
    WITH (preagg = 'off');

CREATE INDEX agg_ext_pa ON agg_ext_facts USING sift_preagg (grp_id, tier)
    WITH (
        base        = 'agg_ext_col',
        measures    = 'count(*), sum(qty), count(distinct price), count(distinct uid), count(distinct flag)',
        granularity = 'granule'
    );

VACUUM ANALYZE agg_ext_facts;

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

-- T1-19a: COUNT(DISTINCT numeric / uuid / bool) on preagg
SELECT 't1_19_dist_types',
       pg_temp.check_parity($$
           SELECT grp_id, count(*) AS cnt, count(DISTINCT price) AS dp,
                  count(DISTINCT uid) AS du, count(DISTINCT flag) AS df
           FROM agg_ext_facts
           GROUP BY grp_id
           ORDER BY grp_id
       $$),
       pg_temp.uses_derived($$
           SELECT grp_id, count(*) AS cnt, count(DISTINCT price) AS dp,
                  count(DISTINCT uid) AS du, count(DISTINCT flag) AS df
           FROM agg_ext_facts
           GROUP BY grp_id
           ORDER BY grp_id
       $$, 'agg_ext_pa') AS uses_pa;

-- T1-19b: MIN / MAX / SUM / AVG directly on key dimension column (tier) via ASRC_DIM
SELECT 't1_19_dim_aggs',
       pg_temp.check_parity($$
           SELECT grp_id, min(tier) AS mn, max(tier) AS mx, sum(tier) AS st,
                  round(avg(tier), 4) AS av, sum(qty) AS sq
           FROM agg_ext_facts
           GROUP BY grp_id
           ORDER BY grp_id
       $$),
       pg_temp.uses_derived($$
           SELECT grp_id, min(tier) AS mn, max(tier) AS mx, sum(tier) AS st,
                  round(avg(tier), 4) AS av, sum(qty) AS sq
           FROM agg_ext_facts
           GROUP BY grp_id
           ORDER BY grp_id
       $$, 'agg_ext_pa') AS uses_pa;

-- T1-21: Incremental global rollup maintenance across DML + compaction
CREATE TEMP TABLE glob_facts (
    id     int4 PRIMARY KEY,
    grp_id int4 NOT NULL,
    val    int4 NOT NULL
);

INSERT INTO glob_facts
SELECT g, (g % 8) + 1, (g % 100) + 1
FROM generate_series(1, 2000) g;

CREATE INDEX glob_facts_col ON glob_facts USING sift_col (id, grp_id, val)
    WITH (preagg = 'off');

-- Create multiple L1 parts by inserting separate batches, flushing, and compacting L0 -> L1
INSERT INTO glob_facts SELECT 10000 + g, (g % 8) + 1, (g % 50) + 1 FROM generate_series(1, 500) g;
SELECT sift._test_f2_slab_flush('glob_facts_col', 1, NULL) \g /dev/null
INSERT INTO glob_facts SELECT 20000 + g, (g % 8) + 1, (g % 50) + 1 FROM generate_series(1, 500) g;
SELECT sift._test_f2_slab_flush('glob_facts_col', 1, NULL) \g /dev/null
INSERT INTO glob_facts SELECT 30000 + g, (g % 8) + 1, (g % 50) + 1 FROM generate_series(1, 500) g;
SELECT sift._test_f2_slab_flush('glob_facts_col', 1, NULL) \g /dev/null
VACUUM ANALYZE glob_facts;
SELECT sift._test_f2_compact('glob_facts_col', 1, NULL, ARRAY[part_gen])
FROM sift._test_f2_parts('glob_facts_col', 1, NULL)
WHERE level = 0 \g /dev/null

CREATE INDEX glob_facts_pa ON glob_facts USING sift_preagg (grp_id)
    WITH (
        base        = 'glob_facts_col',
        measures    = 'count(*), sum(val)',
        granularity = 'global'
    );

-- DML + compact 2 of the L1 parts together, then refresh global rollup
DELETE FROM glob_facts WHERE id IN (5, 10005, 20005);
UPDATE glob_facts SET val = val + 7 WHERE id IN (10, 10010, 20010);
VACUUM glob_facts;

SELECT sift._test_f2_compact('glob_facts_col', 1, NULL,
    ARRAY(SELECT part_gen FROM sift._test_f2_parts('glob_facts_col', 1, NULL) WHERE level > 0 ORDER BY part_gen LIMIT 2)) \g /dev/null

SELECT NOT busy AS refreshed FROM sift.maintain('glob_facts_pa') \g /dev/null

CREATE OR REPLACE FUNCTION pg_temp.uses_global(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
    RETURN coalesce((jsonb_path_query_first(j, '$.**."Global Rollups Used"') #>> '{}')::bigint, 0) > 0;
END $$;

SELECT 't1_21_global_after_compact',
       pg_temp.check_parity($$
           SELECT grp_id, count(*) AS cnt, sum(val) AS s_val
           FROM glob_facts
           GROUP BY grp_id
           ORDER BY grp_id
       $$),
       pg_temp.uses_global($$
           SELECT grp_id, count(*) AS cnt, sum(val) AS s_val
           FROM glob_facts
           GROUP BY grp_id
           ORDER BY grp_id
       $$) AS uses_global;

DROP TABLE agg_ext_facts, glob_facts;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
