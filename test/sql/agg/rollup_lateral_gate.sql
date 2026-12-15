SET client_min_messages=warning;
LOAD 'pg_sift';
SET max_parallel_workers_per_gather=0;
SET max_parallel_maintenance_workers=0;
SET jit=off;
CREATE TEMP TABLE receivers (id int PRIMARY KEY, slot int);
CREATE TEMP TABLE chosen (id int PRIMARY KEY);
CREATE TEMP TABLE bursts (seq int PRIMARY KEY, receiver int, amp int);
INSERT INTO receivers SELECT i, i%4 FROM generate_series(1,40) i;
INSERT INTO chosen SELECT i FROM generate_series(1,9) i;
INSERT INTO bursts SELECT i, 1+i%40, i%29 FROM generate_series(1,16384) i;
CREATE INDEX burst_col ON bursts USING sift_col(seq, receiver, amp);
VACUUM (FREEZE, ANALYZE) receivers, chosen, bursts;
CREATE FUNCTION pg_temp.plan_work() RETURNS text AS 'pg_sift', 'sift_test_plan_work' LANGUAGE C;
SET client_min_messages=notice;
CREATE TEMP TABLE runs (body text, wrapped bool, attempts int, scopes int, same_as_native bool, chosen_plan jsonb);
DO $$
DECLARE
    q text;
    body text;
    wrapped bool;
    j jsonb;
    work text;
BEGIN
    FOREACH body IN ARRAY ARRAY['SELECT id, slot FROM receivers WHERE id IN (SELECT id FROM chosen)',
                                'SELECT id, slot FROM receivers JOIN chosen USING(id)'] LOOP
        FOREACH wrapped IN ARRAY ARRAY[false,true] LOOP
            q := format($q$
                WITH keys AS NOT MATERIALIZED (%s),
                lo AS (SELECT k.slot, count(*) AS hits FROM bursts b JOIN keys k ON b.receiver=k.id WHERE b.amp<14 GROUP BY k.slot),
                hi AS (SELECT k.slot, sum(b.amp) AS power FROM bursts b JOIN keys k ON b.receiver=k.id WHERE b.amp>=14 GROUP BY k.slot)
                SELECT * FROM lo JOIN hi USING(slot)
            $q$, CASE WHEN wrapped THEN 'SELECT * FROM (' || body || ') s' ELSE body END);
            SET LOCAL sift.enable_agg = off;
            SET LOCAL sift.enable_scan = off;
            SET LOCAL sift.enable_col_scan = off;
            EXECUTE 'CREATE TEMP TABLE wanted AS ' || q;
            SET LOCAL sift.enable_agg = on;
            SET LOCAL sift.enable_scan = on;
            SET LOCAL sift.enable_col_scan = on;
            EXECUTE 'CREATE TEMP TABLE actual AS ' || q;
            FOR i IN 1..2 LOOP
                EXECUTE 'EXPLAIN (FORMAT JSON, COSTS ON) ' || q INTO j;
                work := pg_temp.plan_work();
            END LOOP;
            INSERT INTO runs SELECT body, wrapped, split_part(work, ',', 1)::int, split_part(work, ',', 2)::int,
                NOT EXISTS ((TABLE actual EXCEPT ALL TABLE wanted) UNION ALL (TABLE wanted EXCEPT ALL TABLE actual)),
                j#>'{0,Plan}';
            DROP TABLE actual, wanted;
        END LOOP;
    END LOOP;
END $$;
SELECT body, wrapped, attempts, scopes, same_as_native FROM runs ORDER BY body, wrapped;
DO $$
BEGIN
    IF EXISTS (SELECT FROM runs WHERE NOT same_as_native OR attempts = 0 OR
        jsonb_array_length(jsonb_path_query_array(chosen_plan,
            'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate")')) <> 2)
        OR EXISTS (SELECT FROM runs GROUP BY body HAVING count(DISTINCT chosen_plan) <> 1) THEN
        RAISE EXCEPTION 'Expected the same two accelerated aggregations with native results';
    END IF;
END $$;
\if :{?strict}
DO $$
BEGIN
    IF EXISTS (SELECT FROM runs a JOIN runs b USING(body) WHERE NOT a.wrapped AND b.wrapped
               AND (a.attempts > b.attempts OR a.scopes > b.scopes)) THEN
        RAISE EXCEPTION 'Avoid a speculative lateral plan for plain key relations';
    END IF;
END $$;
\endif
DROP FUNCTION pg_temp.plan_work();
DROP TABLE runs, bursts, chosen, receivers;
RESET max_parallel_workers_per_gather;
RESET max_parallel_maintenance_workers;
RESET jit;
RESET client_min_messages;
