\pset format unaligned
SET client_min_messages = warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname='pg_sift') AS needs_extension \gset
\if :needs_extension
CREATE EXTENSION pg_sift;
\endif
LOAD 'pg_sift';
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET jit = off;

CREATE TEMP TABLE routes (rack int, grid int, PRIMARY KEY (rack, grid));
INSERT INTO routes VALUES (1, 7), (2, 7), (3, 7), (4, 7), (3, 8), (5, 8);
CREATE TEMP TABLE pulses (seq int PRIMARY KEY, rack int NOT NULL, stamp date NOT NULL, samples jsonb NOT NULL);
INSERT INTO pulses
SELECT i, rack, stamp,
       jsonb_build_object('amp', i % 21) ||
       CASE WHEN rack = 4 OR (rack = 3 AND stamp BETWEEN '2012-02-01' AND '2012-03-12')
            THEN '{}'::jsonb ELSE jsonb_build_object('hz', i % 32) END
FROM (SELECT i, 1 + i % 5 AS rack,
             (ARRAY['2011-09-03', '2012-01-03', '2012-02-02', '2012-02-29', '2012-03-10',
                    '2012-03-13', '2012-06-29', '2012-11-05']::date[])[1 + (i / 5) % 8] AS stamp
      FROM generate_series(0, 5119) i) p;
VACUUM (FREEZE, ANALYZE) pulses, routes;
CREATE INDEX routes_col ON routes USING sift_col (rack, grid) WITH (track_changes = 'ctid');
CREATE INDEX pulses_col ON pulses USING sift_col (seq, rack, stamp, samples)
WITH (key_order='rack, stamp', paths='samples.* float8', track_changes='ctid');
CREATE INDEX pulses_grid ON pulses USING sift_scope (rack, stamp)
WITH (pairs='routes(rack, grid) using routes_pkey', measures='samples.*: [12, 24]');

CREATE FUNCTION pg_temp.distinct_probe(grain text, metric text, lo date, hi date)
RETURNS TABLE (stored boolean, fact_scan boolean, fallback text, exact boolean)
LANGUAGE plpgsql AS $$
DECLARE
    q text := format($q$
        SELECT date_trunc(%L, stamp::timestamp)::date AS tick,
               count((samples->>%L)::float8) AS n,
               count(DISTINCT rack) FILTER (WHERE (samples->>%L)::float8 IS NOT NULL) AS seen
        FROM pulses
        WHERE rack IN (SELECT rack FROM routes WHERE grid = 7) AND stamp BETWEEN %L AND %L
        GROUP BY 1
    $q$, grain, metric, metric, lo, hi);
    j jsonb;
    node jsonb;
BEGIN
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, TIMING OFF) CREATE TEMP TABLE fast AS ' || q INTO j;
    node := jsonb_path_query_first(j, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Summary" && @."Actual Loops" > 0)');
    stored := coalesce(node->>'Scope Source' = 'Stored summary', false);
    fallback := node->>'Scope Fallback';
    fact_scan := jsonb_path_exists(j, 'strict $.** ? (@."Relation Name" == "pulses" && @."Actual Loops" > 0)');
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, TIMING OFF) CREATE TEMP TABLE native AS ' || q INTO j;
    IF jsonb_path_exists(j, 'strict $.** ? (@."Custom Plan Provider" like_regex "^Sift")') THEN
        RAISE EXCEPTION 'accelerated reference';
    END IF;
    SELECT EXISTS (TABLE native) AND NOT EXISTS (
        (TABLE native EXCEPT ALL TABLE fast) UNION ALL (TABLE fast EXCEPT ALL TABLE native)
    ) INTO exact;
    IF NOT exact OR EXISTS (SELECT FROM native WHERE seen <> CASE WHEN metric = 'amp' THEN 4
        WHEN lo >= date '2012-02-01' AND hi <= date '2012-03-12' THEN 2 ELSE 3 END) THEN
        RAISE EXCEPTION 'unexpected distinct count for %, % between % and %', grain, metric, lo, hi;
    END IF;
    DROP TABLE fast, native;
    RETURN NEXT;
END $$;

CREATE TEMP TABLE checks AS
SELECT grain, metric, span, p.*
FROM (VALUES ('quarter'), ('year')) g(grain)
CROSS JOIN (VALUES ('amp'), ('hz')) m(metric)
CROSS JOIN (VALUES
    ('aligned', date '2012-01-01', date '2012-12-31'),
    ('shifted', date '2011-07-01', date '2012-06-30'),
    ('month',   date '2012-02-01', date '2012-02-29'),
    ('edges',   date '2012-02-15', date '2012-03-10'),
    ('day',     date '2012-02-29', date '2012-02-29')
) s(span, lo, hi)
CROSS JOIN LATERAL pg_temp.distinct_probe(grain, metric, lo, hi) p;

SELECT grain, metric, count(*) AS windows, bool_and(exact) AS exact
FROM checks GROUP BY 1, 2 ORDER BY 1, 2;
DO $$ BEGIN
    IF EXISTS (SELECT FROM checks WHERE (metric = 'amp' OR span = 'aligned' OR
        (span = 'shifted' AND grain = 'quarter')) AND (NOT stored OR fact_scan)) THEN
        RAISE EXCEPTION 'lost a stored control';
    END IF;
END $$;
\if :{?diagnostics}
TABLE checks ORDER BY 1, 2, 3;
\endif
SELECT bool_or(NOT stored OR fact_scan) AS gap FROM checks \gset
DROP FUNCTION pg_temp.distinct_probe(text, text, date, date);
DROP TABLE pulses, routes, checks;
RESET sift.async_maintenance;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
RESET max_parallel_workers_per_gather;
RESET max_parallel_maintenance_workers;
RESET jit;
\pset format aligned
\if :{?strict}
\if :strict
\if :gap
DO $$ BEGIN RAISE EXCEPTION 'partial distinct windows still require a fact scan'; END $$;
\endif
\endif
\endif
\unset gap
