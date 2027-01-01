-- Range join zone-map pruning (SSP_RANGE_LIST and SSP_RANGE): single and discontiguous multi-period
-- daterange / tsrange / tstzrange / int4range joins prune outer AND middle gap granules, handle
-- empty, NULL, unbounded and exclusive bounds, fall back to the envelope above 16 disjoint
-- intervals, and keep exact parity with sift.enable_agg = off.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET timezone = 'UTC';
SET seq_page_cost = 40;
\ir test/common/sql/agg/base.sql

CREATE TABLE rjp_fact (
    k int4,
    d date,
    t timestamp,
    z timestamptz,
    v int
) WITH (autovacuum_enabled = false);

INSERT INTO rjp_fact
SELECT g,
       date '2025-01-01' + g,
       timestamp '2025-01-01 00:00:00' + g * interval '1 hour',
       timestamptz '2025-01-01 00:00:00+00' + g * interval '1 hour',
       g % 17
FROM generate_series(1, 49152) g;

CREATE INDEX rjp_fact_idx ON rjp_fact USING sift_col (k, d, t, z, v);
VACUUM (FREEZE, ANALYZE) rjp_fact;

CREATE FUNCTION rjp_check(
    q text,
    OUT pushed bool,
    OUT scanned int,
    OUT pruned int,
    OUT parity bool
) LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
BEGIN
    SET LOCAL sift.enable_agg = on;
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
    pushed := jsonb_path_exists(j, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
    scanned := coalesce((SELECT sum(x::int) FROM jsonb_path_query(j, '$.**."Granules"."Scanned"') x), 0);
    pruned := coalesce((SELECT sum(x::int) FROM jsonb_path_query(j, '$.**."Granules"."Pruned By Zone Map"') x), 0);
    parity := outcome(q, true) = outcome(q, false);
END $$;

-- 1. Single period (granule 1 only: 1 scanned, 5 outer granules pruned)
SELECT 'single_int4' AS c, c.pushed, c.scanned = 1 AS one_gran, c.pruned >= 5 AS pruned_outer, c.parity
FROM rjp_check('SELECT v, count(*), sum(k) FROM rjp_fact f JOIN (VALUES (''[9000,10000]''::int4range)) p(r) ON f.k <@ p.r GROUP BY v') c;

SELECT 'single_date' AS c, c.pushed, c.scanned = 1 AS one_gran, c.pruned >= 5 AS pruned_outer, c.parity
FROM rjp_check('SELECT v, count(*), sum(k) FROM rjp_fact f JOIN (VALUES (daterange(date ''2025-01-01'' + 9000, date ''2025-01-01'' + 10000, ''[]''))) p(r) ON f.d <@ p.r GROUP BY v') c;

SELECT 'single_ts' AS c, c.pushed, c.scanned = 1 AS one_gran, c.pruned >= 5 AS pruned_outer, c.parity
FROM rjp_check('SELECT v, count(*), sum(k) FROM rjp_fact f JOIN (VALUES (tsrange(timestamp ''2025-01-01 00:00:00'' + 9000 * interval ''1 hour'', timestamp ''2025-01-01 00:00:00'' + 10000 * interval ''1 hour'', ''[]''))) p(r) ON f.t <@ p.r GROUP BY v') c;

SELECT 'single_tstz' AS c, c.pushed, c.scanned = 1 AS one_gran, c.pruned >= 5 AS pruned_outer, c.parity
FROM rjp_check('SELECT v, count(*), sum(k) FROM rjp_fact f JOIN (VALUES (''[2026-01-11 00:00:00+00, 2026-02-21 16:00:00+00]''::tstzrange)) p(r) ON f.z <@ p.r GROUP BY v') c;

-- 2. Discontiguous multi-period across granules 1 and 4: outer (0, 5) AND middle gap (2, 3) pruned
SELECT 'multi_int4_inner' AS c, c.pushed, c.scanned = 2 AS two_grans, c.pruned >= 4 AS pruned_gaps, c.parity
FROM rjp_check('SELECT v, count(*), sum(k) FROM rjp_fact f JOIN (VALUES (''[9000,9500]''::int4range), (''[34000,34500]''::int4range)) p(r) ON f.k <@ p.r GROUP BY v') c;

SELECT 'multi_date_inner' AS c, c.pushed, c.scanned = 2 AS two_grans, c.pruned >= 4 AS pruned_gaps, c.parity
FROM rjp_check('SELECT v, count(*), sum(k) FROM rjp_fact f JOIN (VALUES (daterange(date ''2025-01-01'' + 9000, date ''2025-01-01'' + 9500, ''[]'')), (daterange(date ''2025-01-01'' + 34000, date ''2025-01-01'' + 34500, ''[]''))) p(r) ON f.d <@ p.r GROUP BY v') c;

SELECT 'multi_ts_inner' AS c, c.pushed, c.scanned = 2 AS two_grans, c.pruned >= 4 AS pruned_gaps, c.parity
FROM rjp_check('SELECT v, count(*), sum(k) FROM rjp_fact f JOIN (VALUES (tsrange(timestamp ''2025-01-01 00:00:00'' + 9000 * interval ''1 hour'', timestamp ''2025-01-01 00:00:00'' + 9500 * interval ''1 hour'', ''[]'')), (tsrange(timestamp ''2025-01-01 00:00:00'' + 34000 * interval ''1 hour'', timestamp ''2025-01-01 00:00:00'' + 34500 * interval ''1 hour'', ''[]''))) p(r) ON f.t <@ p.r GROUP BY v') c;

SELECT 'multi_tstz_inner' AS c, c.pushed, c.scanned = 2 AS two_grans, c.pruned >= 4 AS pruned_gaps, c.parity
FROM rjp_check('SELECT v, count(*), sum(k) FROM rjp_fact f JOIN (VALUES (tstzrange(timestamptz ''2026-01-11 00:00:00+00'', timestamptz ''2026-01-31 20:00:00+00'', ''[]'')), (tstzrange(timestamptz ''2028-11-17 16:00:00+00'', timestamptz ''2028-12-08 12:00:00+00'', ''[]''))) p(r) ON f.z <@ p.r GROUP BY v') c;

-- Semi-join (EXISTS) with CTE and base table dimension
SELECT 'multi_int4_semi' AS c, c.pushed, c.scanned = 2 AS two_grans, c.pruned >= 4 AS pruned_gaps, c.parity
FROM rjp_check('WITH p(r) AS (VALUES (''[9000,9500]''::int4range), (''[34000,34500]''::int4range)) SELECT v, count(*), sum(k) FROM rjp_fact f WHERE EXISTS (SELECT 1 FROM p WHERE f.k <@ p.r) GROUP BY v') c;

CREATE TABLE rjp_dim (id int, kr int4range, dr daterange) WITH (autovacuum_enabled = false);
INSERT INTO rjp_dim VALUES
    (1, '[9000,9200]', daterange(date '2025-01-01' + 9000, date '2025-01-01' + 9200, '[]')),
    (2, '[9150,9500]', daterange(date '2025-01-01' + 9150, date '2025-01-01' + 9500, '[]')),
    (3, '[34000,34500]', daterange(date '2025-01-01' + 34000, date '2025-01-01' + 34500, '[]')),
    (4, 'empty', 'empty'),
    (5, NULL, NULL);
VACUUM (FREEZE, ANALYZE) rjp_dim;

SELECT 'table_dim_merge' AS c, c.pushed, c.scanned = 2 AS two_grans, c.pruned >= 4 AS pruned_gaps, c.parity
FROM rjp_check('SELECT d.id, count(*), sum(f.k) FROM rjp_fact f JOIN rjp_dim d ON f.k <@ d.kr GROUP BY d.id') c;

SELECT 'table_dim_date' AS c, c.pushed, c.scanned = 2 AS two_grans, c.pruned >= 4 AS pruned_gaps, c.parity
FROM rjp_check('SELECT d.id, count(*), sum(f.k) FROM rjp_fact f JOIN rjp_dim d ON f.d <@ d.dr GROUP BY d.id') c;

-- 3. Exclusive, empty, NULL, and unbounded bounds
SELECT 'excl_gran_hi' AS c, c.pushed, c.scanned <= 1 AS at_most_one, c.pruned >= 5 AS pruned_outer, c.parity
FROM rjp_check('SELECT v, count(*), sum(k) FROM rjp_fact f JOIN (VALUES (''[1,8193)''::int4range)) p(r) ON f.k <@ p.r GROUP BY v') c;

SELECT 'excl_gran_lo' AS c, c.pushed, c.scanned = 1 AS one_gran, c.pruned >= 5 AS pruned_outer, c.parity
FROM rjp_check('SELECT v, count(*), sum(k) FROM rjp_fact f JOIN (VALUES (''(8192,8194)''::int4range)) p(r) ON f.k <@ p.r GROUP BY v') c;

SELECT 'excl_ts_gap' AS c, c.pushed, c.scanned = 1 AS one_gran, c.pruned >= 5 AS pruned_outer, c.parity
FROM rjp_check('SELECT v, count(*), sum(k) FROM rjp_fact f JOIN (VALUES (tsrange(timestamp ''2025-01-01 00:00:00'' + 8192 * interval ''1 hour'', timestamp ''2025-01-01 00:00:00'' + 8194 * interval ''1 hour'', ''()''))) p(r) ON f.t <@ p.r GROUP BY v') c;

SELECT 'empty_and_null' AS c, c.pushed, c.scanned = 0 AS zero_grans, c.pruned >= 6 AS pruned_all, c.parity
FROM rjp_check('SELECT v, count(*) FROM rjp_fact f JOIN (VALUES (''empty''::int4range), (''(9000,9001)''::int4range), (NULL::int4range)) p(r) ON f.k <@ p.r GROUP BY v') c;

SELECT 'empty_ts' AS c, c.pushed, c.scanned = 0 AS zero_grans, c.parity
FROM rjp_check('SELECT v, count(*) FROM rjp_fact f JOIN (VALUES (''empty''::tsrange), (''(2025-01-01 00:00:00,2025-01-01 00:00:00]''::tsrange)) p(r) ON f.t <@ p.r GROUP BY v') c;

SELECT 'unbounded_lo' AS c, c.pushed, c.scanned = 1 AS one_gran, c.pruned >= 5 AS pruned_outer, c.parity
FROM rjp_check('SELECT v, count(*), sum(k) FROM rjp_fact f JOIN (VALUES (''(,100]''::int4range)) p(r) ON f.k <@ p.r GROUP BY v') c;

SELECT 'unbounded_hi' AS c, c.pushed, c.scanned = 1 AS one_gran, c.pruned >= 5 AS pruned_outer, c.parity
FROM rjp_check('SELECT v, count(*), sum(k) FROM rjp_fact f JOIN (VALUES (''[45000,)''::int4range)) p(r) ON f.k <@ p.r GROUP BY v') c;

SELECT 'unbounded_both' AS c, c.pushed, c.pruned = 0 AS pruned_none, c.parity
FROM rjp_check('SELECT v, count(*), sum(k) FROM rjp_fact f JOIN (VALUES (''(,)''::int4range)) p(r) ON f.k <@ p.r GROUP BY v') c;

-- 4. >16 disjoint intervals fallback to envelope: outer granules 0 and 5 still pruned, middle gaps scanned
SELECT 'over16_fallback' AS c, c.pushed, c.scanned = 4 AS env_grans, c.pruned >= 2 AS pruned_outer, c.parity
FROM (
    SELECT string_agg(format('(%L::int4range)', int4range(9000 + i * 1500, 9010 + i * 1500, '[]')), ', ') AS vals
    FROM generate_series(0, 17) i
) v,
LATERAL rjp_check('SELECT v, count(*), sum(k) FROM rjp_fact f JOIN (VALUES ' || v.vals || ') p(r) ON f.k <@ p.r GROUP BY v') c;

-- 18 raw intervals that merge down to 2 disjoint intervals keep SSP_RANGE_LIST pruning
SELECT 'over16_merged_to_2' AS c, c.pushed, c.scanned = 2 AS two_grans, c.pruned >= 4 AS pruned_gaps, c.parity
FROM (
    SELECT string_agg(format('(%L::int4range)', int4range(9000 + i * 5, 9006 + i * 5, '[]')), ', ') ||
           ', (''[34000,34010]''::int4range)' AS vals
    FROM generate_series(0, 16) i
) v,
LATERAL rjp_check('SELECT v, count(*), sum(k) FROM rjp_fact f JOIN (VALUES ' || v.vals || ') p(r) ON f.k <@ p.r GROUP BY v') c;

-- 5. A joined column at any position of the index is found by its attribute number: both tables price the narrow join
-- below half of the join that keeps every granule
CREATE TABLE rjp_second (v int4, k int4) WITH (autovacuum_enabled = false);
INSERT INTO rjp_second SELECT g % 17, g FROM generate_series(1, 49152) g;
CREATE INDEX rjp_second_idx ON rjp_second USING sift_col (v, k);
VACUUM (FREEZE, ANALYZE) rjp_second;

CREATE FUNCTION rjp_cost(fact text, a int4range, b int4range) RETURNS float8 LANGUAGE plpgsql AS $$
DECLARE
    q text := format('SELECT f.v, count(*), sum(f.k) FROM %I f JOIN (VALUES (%L::int4range), (%L::int4range)) p(r) '
                     'ON f.k <@ p.r GROUP BY f.v', fact, a, b);
BEGIN
    RETURN (SELECT scan_cost FROM sift.explain_why(q) WHERE scan_cost IS NOT NULL);
END $$;

SELECT t.fact,
       rjp_cost(t.fact, '[9000,9200]', '[34000,34500]') < rjp_cost(t.fact, '[1,30000]', '[20000,49152]') / 2 AS priced
FROM (VALUES ('rjp_fact'), ('rjp_second')) t(fact);

RESET seq_page_cost;
DROP FUNCTION rjp_check(text), rjp_cost(text, int4range, int4range);
DROP FUNCTION runq(text, bool), pushed(text), outcome(text, bool), runs_in_scan(text);
DROP TABLE rjp_dim, rjp_fact, rjp_second;
