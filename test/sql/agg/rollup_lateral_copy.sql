SET client_min_messages = warning;
LOAD 'pg_sift';
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
CREATE TEMP TABLE packets (seq int PRIMARY KEY, channel int, payload jsonb);
INSERT INTO packets
SELECT i, i % 4, jsonb_build_array(
    jsonb_build_object('lane', i % 9, 'amp', i % 11),
    jsonb_build_object('lane', NULL, 'amp', i % 5))
FROM generate_series(1, 64) i;
INSERT INTO packets VALUES (65, 9, '[{"lane": 2, "amp": "broken"}]');
CREATE INDEX packet_col ON packets USING sift_col(seq, channel);
VACUUM (FREEZE, ANALYZE) packets;
CREATE FUNCTION pg_temp.plan_work() RETURNS text AS 'pg_sift', 'sift_test_plan_work' LANGUAGE C;
CREATE TEMP TABLE work (scenario text PRIMARY KEY, copies int, status text);
DO $run$
DECLARE
    stmt text := $query$
        WITH decoded AS NOT MATERIALIZED (
            SELECT p.channel, d.lane, d.amp FROM packets p
            CROSS JOIN LATERAL jsonb_to_recordset(p.payload) AS d(lane int, amp int)
        ), strata AS (
            SELECT channel, lane, sum(amp) AS signal FROM decoded WHERE lane IS NOT NULL GROUP BY 1, 2
            UNION ALL
            SELECT channel, lane, sum(amp) FROM decoded WHERE lane < 4 GROUP BY 1, 2
            UNION ALL
            SELECT channel, NULL, sum(amp) FROM decoded GROUP BY 1
        )
        SELECT * FROM strata %s
    $query$;
    predicate text;
    scenario text;
    q text;
    n int;
    j jsonb;
    code text;
BEGIN
    FOREACH scenario IN ARRAY ARRAY['restricted', 'exposed', 'clean'] LOOP
        IF scenario = 'clean' THEN DELETE FROM packets WHERE channel = 9; END IF;
        predicate := CASE WHEN scenario = 'restricted' THEN 'WHERE channel < 4' ELSE '' END;
        q := format(stmt, predicate);
        FOR pass IN 1..2 LOOP
            PERFORM set_config('sift.enable_agg', (pass = 2)::text, true);
            PERFORM set_config('sift.enable_scan', (pass = 2)::text, true);
            PERFORM set_config('sift.enable_col_scan', (pass = 2)::text, true);
            IF pass = 2 THEN
                FOR warm IN 1..2 LOOP
                    EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO j;
                    n := split_part(pg_temp.plan_work(), ',', 5)::int;
                END LOOP;
            END IF;
            code := 'ok';
            BEGIN
                EXECUTE format('CREATE TEMP TABLE %I AS ', CASE WHEN pass = 1 THEN 'wanted' ELSE 'actual' END) || q;
            EXCEPTION WHEN invalid_text_representation THEN
                code := SQLSTATE;
            END;
            IF code <> (CASE WHEN scenario = 'exposed' THEN '22P02' ELSE 'ok' END) THEN
                RAISE EXCEPTION 'Unexpected behavior in % pass % with status %', scenario, pass, code;
            END IF;
        END LOOP;
        IF code = 'ok' THEN
            IF NOT EXISTS (TABLE wanted) OR EXISTS (
                (TABLE wanted EXCEPT ALL TABLE actual) UNION ALL (TABLE actual EXCEPT ALL TABLE wanted)
            ) THEN RAISE EXCEPTION 'Unexpected output in %', scenario; END IF;
            DROP TABLE actual, wanted;
        END IF;
        INSERT INTO work VALUES (scenario, n, code);
    END LOOP;
END $run$;
SELECT * FROM work ORDER BY scenario;
\if :{?strict}
DO $$
BEGIN
    IF EXISTS (SELECT FROM work WHERE copies <> CASE WHEN scenario = 'restricted' THEN 0 ELSE 1 END) THEN
        RAISE EXCEPTION 'Prove a whole reader before copying a potentially raising expansion';
    END IF;
END $$;
\endif
DROP TABLE work, packets;
DROP FUNCTION pg_temp.plan_work();
RESET max_parallel_workers_per_gather;
RESET max_parallel_maintenance_workers;
RESET jit;
RESET client_min_messages;
