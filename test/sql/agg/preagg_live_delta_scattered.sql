-- Wave 9 Track 1C (T1-8 & T1-16):
-- T1-8: Signed-delta live correction for dict-dim, float8, sketch-bearing, and element/per-fact cubes
--       with UPDATE / DELETE / JSONB mutation and old REPEATABLE READ snapshot parity.
-- T1-16: Targeted group delta updates across scattered changes without repeated full-summary copies.
CREATE EXTENSION pg_sift;
CREATE EXTENSION dblink;

CREATE SCHEMA w9_t1c_live;
SET search_path = w9_t1c_live, public;

CREATE TABLE live_facts (
    id      int4 PRIMARY KEY,
    part_k  int4 NOT NULL,
    tag     text NOT NULL,
    amount  int4 NOT NULL,
    weight  float8 NOT NULL,
    items   jsonb NOT NULL CHECK (jsonb_typeof(items) = 'array')
);

INSERT INTO live_facts
SELECT g,
       (g % 4) + 1,
       (ARRAY['alpha', 'beta', 'gamma', 'delta'])[(g % 4) + 1],
       (g % 100) + 1,
       ((g % 50) + 1)::float8 * 0.5,
       jsonb_build_array(
           jsonb_build_object('cat', 'c' || ((g % 3) + 1), 'val', ((g % 10) + 1)::float8)
       )
FROM generate_series(1, 2048) g;

CREATE INDEX live_facts_col ON live_facts USING sift_col (id, part_k, tag, amount, weight, items)
    WITH (key_order = 'part_k, id', paths = 'items[]{cat astext, val float8}', preagg = 'off');

CREATE INDEX live_scalar_pa ON live_facts USING sift_preagg (part_k, tag)
    WITH (
        base        = 'live_facts_col',
        measures    = 'count(*), sum(amount), sum(weight)',
        sketches    = 'hll(id)',
        granularity = 'part'
    );

CREATE INDEX live_elem_pa ON live_facts USING sift_preagg (part_k)
    WITH (
        base        = 'live_facts_col',
        unnest      = 'items',
        dims        = 'cat',
        measures    = 'avg(val), count(val), per_fact',
        granularity = 'granule'
    );

VACUUM ANALYZE live_facts;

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

-- Open an old REPEATABLE READ snapshot before DML
SELECT dblink_connect('rr_t18', format('dbname=%L user=%L port=%L host=%L',
    current_database(), current_user, current_setting('port'),
    split_part(current_setting('unix_socket_directories'), ',', 1))) \g /dev/null
SELECT dblink_exec('rr_t18', 'BEGIN ISOLATION LEVEL REPEATABLE READ') \g /dev/null
SELECT cnt AS rr_cnt0, s_amt AS rr_amt0, s_wt AS rr_wt0
FROM dblink('rr_t18', 'SELECT count(*)::bigint, sum(amount)::bigint, round(sum(weight)::numeric, 2)::text FROM w9_t1c_live.live_facts')
    AS t(cnt bigint, s_amt bigint, s_wt text) \gset

-- Scattered UPDATE (dict dim + int + float8), DELETE, and JSONB mutation across partitions
UPDATE live_facts SET amount = amount + 10, weight = weight + 1.5, tag = 'beta'
WHERE id IN (10, 110, 210, 510, 910, 1310, 1710);

DELETE FROM live_facts WHERE id IN (25, 325, 625, 925, 1225, 1525, 1825);

UPDATE live_facts SET items = jsonb_build_array(jsonb_build_object('cat', 'c2', 'val', 9.0::float8))
WHERE id IN (50, 550, 1050, 1550);

-- T1-8a + T1-16: Dict-dim + float8 + sketch-bearing cube live correction after scattered DML
SELECT 't1_8_scalar_live',
       pg_temp.check_parity($$
           SELECT part_k, tag, count(*) AS cnt, sum(amount) AS s_amt, round(sum(weight)::numeric, 2) AS s_wt
           FROM w9_t1c_live.live_facts
           GROUP BY part_k, tag
           ORDER BY part_k, tag
       $$),
       pg_temp.uses_derived($$
           SELECT part_k, tag, count(*) AS cnt, sum(amount) AS s_amt, round(sum(weight)::numeric, 2) AS s_wt
           FROM w9_t1c_live.live_facts
           GROUP BY part_k, tag
           ORDER BY part_k, tag
       $$, 'live_scalar_pa') AS uses_pa;

CREATE OR REPLACE FUNCTION pg_temp.uses_two_derived(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
    RETURN coalesce((jsonb_path_query_first(j, '$.**."Stored Preaggregate Arms"') #>> '{}')::bigint, 0) > 0
       AND coalesce((jsonb_path_query_first(j, '$.**."Pre-Aggregated Granules"') #>> '{}')::bigint, 0) > 0;
END $$;

-- T1-8b: Element / per-fact cube live correction after DELETE + JSONB mutation
SELECT 't1_8_elem_live',
       pg_temp.check_parity($$
           SELECT cat, round(avg(f_avg)::numeric, 6) AS avg_v, count(*) AS cnt
           FROM (
               SELECT f.id, e->>'cat' AS cat, avg((e->>'val')::float8) AS f_avg
               FROM w9_t1c_live.live_facts f, LATERAL jsonb_array_elements(f.items) e
               GROUP BY f.id, e->>'cat'
           ) s
           GROUP BY cat
           ORDER BY cat
       $$),
       pg_temp.uses_two_derived($$
           SELECT cat, round(avg(f_avg)::numeric, 6) AS avg_v, count(*) AS cnt
           FROM (
               SELECT f.id, e->>'cat' AS cat, avg((e->>'val')::float8) AS f_avg
               FROM w9_t1c_live.live_facts f, LATERAL jsonb_array_elements(f.items) e
               GROUP BY f.id, e->>'cat'
           ) s
           GROUP BY cat
           ORDER BY cat
       $$) AS uses_pa;

-- T1-8c: Old snapshot parity (after DML, old RR snapshot still sees exact pre-DML totals)
SELECT 't1_8_old_snap_parity',
       cnt = :rr_cnt0 AND s_amt = :rr_amt0 AND s_wt = :'rr_wt0' AS exact_match
FROM dblink('rr_t18', 'SELECT count(*)::bigint, sum(amount)::bigint, round(sum(weight)::numeric, 2)::text FROM w9_t1c_live.live_facts')
    AS t(cnt bigint, s_amt bigint, s_wt text);

SELECT dblink_exec('rr_t18', 'COMMIT') \g /dev/null
SELECT dblink_disconnect('rr_t18') \g /dev/null

DROP SCHEMA w9_t1c_live CASCADE;
DROP EXTENSION dblink;
DROP EXTENSION pg_sift;
