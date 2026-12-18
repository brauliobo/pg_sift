SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '32MB';
SET maintenance_work_mem = '96MB';
SET default_statistics_target = 512;
SET random_page_cost = 4;
SET seq_page_cost = 1;

CREATE SCHEMA adaptive_key_route;
SET search_path = adaptive_key_route, public;

CREATE UNLOGGED TABLE meters (id int PRIMARY KEY, band int, axis int, title text);
INSERT INTO meters SELECT i, i % 64, i % 9, md5(i::text) FROM generate_series(1, 16384) i;

CREATE UNLOGGED TABLE links (rack int, meter int, retired int, PRIMARY KEY (rack, meter));
INSERT INTO links SELECT 2 + i % 511, i, NULL FROM generate_series(1, 16384) i WHERE i % 32 <> 1;
INSERT INTO links SELECT 1, i, NULL FROM generate_series(1, 16384, 32) i;

CREATE UNLOGGED TABLE permits (viewer int, rack int, meter int, retired int);
INSERT INTO permits SELECT i, CASE WHEN i = 4 THEN 1 ELSE i END, NULL, NULL
    FROM generate_series(1, 512) i WHERE i <> 2;
INSERT INTO permits VALUES (4, NULL, 129, NULL), (2, NULL, 129, NULL), (3, NULL, 129, 1);

CREATE INDEX p_access ON permits (viewer, rack) WHERE retired IS NULL;
CREATE INDEX l_pairs ON links (rack, meter) WHERE retired IS NULL;

CREATE UNLOGGED TABLE pulses (id int PRIMARY KEY, meter int, bus int, stamp date, signal int, retired int);
INSERT INTO pulses
SELECT i,
       CASE WHEN i < 65536 THEN 1 + (i % 512) * 32 ELSE 1 + i % 16384 END,
       i % 5,
       DATE '2012-01-01' + i % 731,
       i % 17,
       CASE WHEN i % 31 = 0 THEN 1 END
-- 131072 rows (16 granules) so one-pass columnar scan sits between 1-key probe cost and 256/512-key probe cost.
FROM generate_series(0, 131071) i;

CREATE INDEX pulse_scan ON pulses (meter, bus, stamp) WHERE retired IS NULL;
VACUUM (FREEZE, ANALYZE) meters, links, permits, pulses;
CREATE INDEX pulses_s ON pulses USING sift_col (id, meter, bus, stamp, signal, retired)
    WITH (key_order = 'meter,stamp', preagg = 'off');

CREATE TEMP TABLE route_checks (
    family text,
    role_id int,
    shape text,
    has_sift boolean,
    actual_keys int,
    fact_loops int,
    fact_touches int,
    diff int
);

CREATE FUNCTION run_case(family text, role_id int, bind boolean DEFAULT false)
RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    source text := $q$
        SELECT m.*, jsonb_build_object('id', m.id, 'name', m.title) AS ref
        FROM meters m
        WHERE id IN (SELECT meter FROM links WHERE retired IS NULL AND rack = 1)
    $q$;
    arms text := $q$
        SELECT 1 AS arm, f.meter, m.axis, f.signal
        FROM pulses f JOIN chosen m ON m.id = f.meter
        WHERE f.retired IS NULL AND stamp BETWEEN DATE '2012-02-15' AND DATE '2012-03-15'
        UNION ALL
        SELECT 2 AS arm, f.meter, m.axis, f.signal
        FROM pulses f JOIN chosen m ON m.id = f.meter
        WHERE f.retired IS NULL AND stamp BETWEEN DATE '2013-02-15' AND DATE '2013-03-15'
    $q$;
    fold text := $q$
        SELECT (stamp >= DATE '2013-01-01')::int + 1 AS arm, f.meter, m.axis, f.signal
        FROM pulses f JOIN chosen m ON m.id = f.meter
        WHERE f.retired IS NULL
          AND (stamp BETWEEN DATE '2012-02-15' AND DATE '2012-03-15'
               OR stamp BETWEEN DATE '2013-02-15' AND DATE '2013-03-15')
    $q$;
    form text := $q$
        WITH chosen AS MATERIALIZED (%s),
             windows AS NOT MATERIALIZED (%s)
        SELECT arm, axis, count(*) AS n, count(DISTINCT meter) AS meters, sum(signal) AS total
        FROM windows GROUP BY 1, 2
    $q$;
    variant text;
    j jsonb;
    p jsonb;
    keyplan jsonb;
    touches int;
    loops int;
BEGIN
    IF family = 'union_grants' THEN
        source := source || format($q$
            AND id IN (
                SELECT meter FROM permits
                WHERE viewer = %1$s AND retired IS NULL AND meter IS NOT NULL
                UNION
                SELECT l.meter FROM permits p JOIN links l USING (rack)
                WHERE viewer = %1$s AND p.retired IS NULL AND l.retired IS NULL
            )$q$, CASE WHEN bind THEN '$1' ELSE role_id::text END);
    ELSE
        source := source || format(' AND band = %1$s AND band = %1$s', role_id);
    END IF;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_col_scan = off;
    SET LOCAL sift.enable_scan = off;
    EXECUTE 'CREATE TEMP TABLE expected AS ' || format(form,
        'SELECT * FROM meters WHERE ' || CASE
            WHEN family = 'band' AND role_id = 1 THEN 'id % 64 = 1'
            WHEN family = 'union_grants' AND role_id IN (1, 4) THEN 'id % 32 = 1'
            WHEN family = 'union_grants' AND role_id = 2 THEN 'id = 129'
            ELSE 'false'
        END, arms);

    FOREACH variant IN ARRAY (CASE WHEN bind THEN ARRAY['generic'] ELSE ARRAY['stock', 'actual', 'folded'] END) LOOP
        IF variant IN ('actual', 'generic') THEN
            SET LOCAL sift.enable_agg = on;
            SET LOCAL sift.enable_col_scan = on;
            SET LOCAL sift.enable_scan = on;
        END IF;
        IF bind AND role_id = 1 THEN
            EXECUTE 'PREPARE guard(int) AS ' || format(form, source, arms);
        END IF;
        EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE observed AS ' ||
            CASE WHEN bind THEN format('EXECUTE guard(%s)', role_id)
                 ELSE format(form, source, CASE WHEN variant = 'folded' THEN fold ELSE arms END) END
            INTO j;
        p := j#>'{0,Plan}';
        keyplan := jsonb_path_query_first(p, 'strict $.** ? (@."Subplan Name" == "CTE chosen")');
        -- Measure post-CTE routing and fact-scan touches so generic vs custom CTE plan
        -- differences (and CATCACHE_FORCE_RELEASE catalog lookups in CTE chosen) do not
        -- perturb the routing bound.
        touches := coalesce((p->>'Shared Hit Blocks')::int, 0) + coalesce((p->>'Shared Read Blocks')::int, 0)
                 - coalesce((keyplan->>'Shared Hit Blocks')::int, 0)
                 - coalesce((keyplan->>'Shared Read Blocks')::int, 0);
        SELECT coalesce(sum((item->>'Actual Loops')::int), 0) INTO loops
        FROM jsonb_path_query(p, 'strict $.** ? (@."Relation Name" == "pulses")') item;

        INSERT INTO route_checks
        SELECT family, role_id, variant,
               jsonb_path_exists(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate")'),
               (keyplan->>'Actual Rows')::numeric::int,
               loops,
               touches,
               (SELECT count(*) FROM (
                   (TABLE observed EXCEPT ALL TABLE expected)
                   UNION ALL
                   (TABLE expected EXCEPT ALL TABLE observed)
               ) d);
        DROP TABLE observed;
    END LOOP;
    DROP TABLE expected;
END $$;

DO $$
BEGIN
    FOR i IN 1..4 LOOP PERFORM run_case('union_grants', i); END LOOP;
    FOR i IN 1..2 LOOP PERFORM run_case('band', i); END LOOP;
    SET LOCAL plan_cache_mode = force_generic_plan;
    FOR i IN 1..4 LOOP PERFORM run_case('union_grants', i, true); END LOOP;
    IF NOT EXISTS (SELECT FROM pg_prepared_statements WHERE name = 'guard' AND generic_plans = 4 AND custom_plans = 0) THEN
        RAISE EXCEPTION 'expected four generic rebinds';
    END IF;
    DEALLOCATE guard;
END $$;

SELECT (SELECT count(*) FROM route_checks) AS total_cases,
       (SELECT count(*) FROM route_checks WHERE diff = 0) AS exact_parity,
       bool_and(a.has_sift) AS all_adaptive_have_sift,
       bool_or(
           CASE WHEN ref.actual_keys >= 256 THEN a.fact_touches > least(2 * one.fact_touches + 64, ref.fact_touches / 2) OR a.fact_loops > 0
                WHEN ref.actual_keys = 1 THEN a.fact_touches > ref.fact_touches + 16 OR a.fact_loops <> 2
                ELSE a.fact_touches > ref.fact_touches + 16 OR a.fact_loops > 0
           END
       ) AS bound_exceeded
FROM route_checks a
JOIN route_checks ref USING (family, role_id)
JOIN route_checks one USING (family, role_id)
WHERE a.shape IN ('actual', 'generic') AND ref.shape = 'stock' AND one.shape = 'folded';

SELECT a.family, a.role_id, a.shape, ref.actual_keys, a.fact_loops, a.diff
FROM route_checks a
JOIN route_checks ref USING (family, role_id)
WHERE a.shape IN ('actual', 'generic') AND ref.shape = 'stock'
ORDER BY a.shape, a.family, a.role_id;

DROP TABLE route_checks;
DROP SCHEMA adaptive_key_route CASCADE;

RESET search_path;
RESET seq_page_cost;
RESET random_page_cost;
RESET default_statistics_target;
RESET maintenance_work_mem;
RESET work_mem;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET jit;
RESET sift.async_maintenance;
RESET client_min_messages;
