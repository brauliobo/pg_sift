-- Wave 9 Track 1C (T1-15 & T1-17):
-- T1-15: Batch and reuse exact distinct-state reads across matching cells.
-- T1-17: Preserve preagg coverage over settled parts while folding fresh uncompacted L0 inserts.
CREATE EXTENSION pg_sift;

CREATE TEMP TABLE dist_facts (
    id      int4 PRIMARY KEY,
    grp_id  int4 NOT NULL,
    usr_id  int4 NOT NULL,
    tag_id  int4 NOT NULL,
    val     int4 NOT NULL
);

INSERT INTO dist_facts
SELECT g,
       (g % 16) + 1,
       (g % 12) + 1,
       (g % 10) + 1,
       (g % 100) + 1
FROM generate_series(1, 2048) g;

CREATE INDEX dist_facts_col ON dist_facts USING sift_col (id, grp_id, usr_id, tag_id, val)
    WITH (preagg = 'off');

CREATE INDEX dist_facts_pa ON dist_facts USING sift_preagg (grp_id)
    WITH (
        base        = 'dist_facts_col',
        measures    = 'count(*), sum(val), count(distinct usr_id), count(distinct tag_id)',
        granularity = 'granule'
    );

VACUUM ANALYZE dist_facts;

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

-- T1-15: Grouped exact distinct across 16 groups (batched payload reads + repeated distinct reuse)
SELECT 't1_15_dist_batch',
       pg_temp.check_parity($$
           SELECT grp_id, count(*) AS cnt, sum(val) AS s_val,
                  count(DISTINCT usr_id) AS du1,
                  count(DISTINCT usr_id) AS du2,
                  count(DISTINCT tag_id) AS dt
           FROM dist_facts
           GROUP BY grp_id
           ORDER BY grp_id
       $$),
       pg_temp.uses_derived($$
           SELECT grp_id, count(*) AS cnt, sum(val) AS s_val,
                  count(DISTINCT usr_id) AS du1,
                  count(DISTINCT usr_id) AS du2,
                  count(DISTINCT tag_id) AS dt
           FROM dist_facts
           GROUP BY grp_id
           ORDER BY grp_id
       $$, 'dist_facts_pa') AS uses_pa;

-- T1-17: Fresh uncompacted L0 inserts preserve preagg coverage over settled L1 parts
CREATE TEMP TABLE l0_facts (
    id      int4 PRIMARY KEY,
    grp_id  int4 NOT NULL,
    val     int4 NOT NULL
);

INSERT INTO l0_facts
SELECT g, (g % 16) + 1, (g % 100) + 1
FROM generate_series(1, 2048) g;

CREATE INDEX l0_facts_col ON l0_facts USING sift_col (id, grp_id, val)
    WITH (preagg = 'off');

CREATE INDEX l0_part_pa ON l0_facts USING sift_preagg (grp_id)
    WITH (
        base        = 'l0_facts_col',
        measures    = 'count(*), sum(val)',
        granularity = 'part'
    );

VACUUM ANALYZE l0_facts;

INSERT INTO l0_facts
SELECT 10000 + g, (g % 16) + 1, (g % 50) + 1
FROM generate_series(1, 200) g;

SELECT 't1_17_l0_delta_coverage',
       pg_temp.check_parity($$
           SELECT grp_id, count(*) AS cnt, sum(val) AS s_val
           FROM l0_facts
           GROUP BY grp_id
           ORDER BY grp_id
       $$),
       pg_temp.uses_derived($$
           SELECT grp_id, count(*) AS cnt, sum(val) AS s_val
           FROM l0_facts
           GROUP BY grp_id
           ORDER BY grp_id
       $$, 'l0_part_pa') AS uses_pa;

DROP TABLE dist_facts, l0_facts;
DROP EXTENSION pg_sift;
