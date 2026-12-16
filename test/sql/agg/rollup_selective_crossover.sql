SET client_min_messages=warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname='pg_sift') AS install_sift \gset
\if :install_sift
CREATE EXTENSION pg_sift;
\endif
SET jit=off;
SET max_parallel_workers_per_gather=0;
SET max_parallel_maintenance_workers=0;
SET client_min_messages=warning;
LOAD 'pg_sift';
SET sift.async_maintenance=off;
SET maintenance_work_mem='64MB';
SET work_mem='32MB';
SET default_statistics_target=160;
CREATE TEMP TABLE rx (device int PRIMARY KEY, band int);
CREATE TEMP TABLE racks (node int PRIMARY KEY, rack int);
CREATE TEMP TABLE calibrators (band int);
CREATE TEMP TABLE meters (seq int PRIMARY KEY, device int, stamp date, board int, samples jsonb);
CREATE TEMP TABLE pins (board int, plug text, bus text, PRIMARY KEY(board,plug));
INSERT INTO rx SELECT i, (i-1)%128 FROM generate_series(1,16384)i;
INSERT INTO racks SELECT i, (i-1)%128 FROM generate_series(1,16384)i;
INSERT INTO calibrators SELECT i FROM generate_series(0,1023)i;
INSERT INTO pins SELECT i,'a','bus'||i%2 FROM generate_series(1,4)i;
INSERT INTO meters
SELECT i, 1+(i-1)/2, date '2000-01-01'+((i*271)%1461), 1+i%4,
       jsonb_build_object('a',i%19,'b',(i*7)%19)
FROM generate_series(1,32768)i;
CREATE INDEX rack_lookup ON racks (rack,node);
CREATE INDEX meter_points ON meters (device,stamp);
VACUUM (FREEZE, ANALYZE) rx,racks,calibrators,meters,pins;
CREATE INDEX sensor_col ON meters USING sift_col(seq,device,stamp,board,samples)
WITH (key_order='device,stamp',paths='samples.* float8',preagg='basic');
CREATE INDEX sensor_day ON meters USING sift_preagg(device,stamp,board)
WITH (base='sensor_col',unnest='samples.*',measures='avg(value), count(distinct seq), count(distinct device), buckets(value, 5.0, 13.0), per_fact',granularity='granule');
ANALYZE meters;
SET seq_page_cost=14;
SET random_page_cost=4;
SET hash_mem_multiplier=2;
CREATE TEMP TABLE observations (
    scenario text PRIMARY KEY, packets int, diff int, visits int, point_nodes int, aggregates int
);
DO $run$
DECLARE
    template text := $q$
WITH selected AS MATERIALIZED (
 SELECT device,band FROM rx WHERE band=0 AND device IN (SELECT node FROM racks WHERE rack=0)
), pairs AS NOT MATERIALIZED (
 SELECT m.*, 1 AS arm,
 CASE WHEN d.band IN (SELECT band FROM calibrators) THEN d.band END AS freq
 FROM meters m JOIN selected d USING(device)
 WHERE stamp BETWEEN %L::date AND %L::date
 UNION ALL
 SELECT m.*, 2 AS arm,
 CASE WHEN d.band IN (SELECT band FROM calibrators) THEN d.band END AS freq
 FROM meters m JOIN selected d USING(device)
 WHERE stamp BETWEEN %L::date AND %L::date
)
SELECT arm, freq, coalesce(bus,k) AS line, count(DISTINCT seq) AS ticks, count(DISTINCT device) AS boards,
       avg((v#>>'{}')::float8) AS mean_amp, count(DISTINCT seq) FILTER (WHERE (v#>>'{}')::float8 >= 13) AS high_amp
FROM pairs CROSS JOIN LATERAL jsonb_each(samples) e(k,v)
LEFT JOIN pins p ON p.board=pairs.board AND p.plug=k
GROUP BY arm,freq,coalesce(bus,k)

$q$;
    stmt text;
    j jsonb;
    label text;
    first_day date;
    next_day date;
    span int;
    n int;
    delta int;
    visits int;
    lookups int;
    agg_nodes int;
BEGIN
    FOR label, first_day, next_day, span IN VALUES
        ('sparse', DATE '2000-01-01', DATE '2002-01-01', 11),
        ('offset', DATE '2001-05-01', DATE '2003-02-01', 11),
        ('short',  DATE '2000-01-01', DATE '2002-01-01', 3),
        ('plain',  DATE '2000-01-01', DATE '2002-01-01', 11),
        ('dense',  DATE '2000-01-01', DATE '2002-01-01', 729)
    LOOP
        stmt := format(template, first_day, first_day + span, next_day, next_day + span);
        IF label = 'plain' THEN
            stmt := replace(stmt, 'CASE WHEN d.band IN (SELECT band FROM calibrators) THEN d.band END', 'd.band');
        ELSIF label = 'dense' THEN
            stmt := replace(replace(stmt, 'rack=0', 'rack>=0'), 'band=0', 'band>=0');
        END IF;
        SET LOCAL sift.enable_scan=off;
        SET LOCAL sift.enable_agg=off;
        SET LOCAL sift.enable_col_scan=off;
        EXECUTE 'CREATE TEMP TABLE wanted AS ' || stmt;
        SET LOCAL sift.enable_col_scan=on;
        SET LOCAL sift.enable_agg=on;
        SET LOCAL sift.enable_scan=on;
        EXECUTE 'CREATE TEMP TABLE actual AS ' || stmt;
        GET DIAGNOSTICS n = ROW_COUNT;
        SELECT count(*) INTO delta FROM ((TABLE actual EXCEPT ALL TABLE wanted) UNION ALL
                                         (TABLE wanted EXCEPT ALL TABLE actual)) AS changes;
        EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || stmt INTO j;
        WITH nodes AS (
            SELECT node FROM jsonb_path_query(j, 'strict $.** ? (@."Node Type" != null)') node
            WHERE (node->>'Actual Loops')::bigint > 0
        )
        SELECT coalesce(sum(coalesce((node#>>'{Sift,Granules,Scanned}')::int,0)
                    + coalesce((node#>>'{Sift,Granules,Answered From Stored Aggregates}')::int,0)),0),
               count(*) FILTER (WHERE node->>'Index Name'='meter_points'),
               count(*) FILTER (WHERE node->>'Custom Plan Provider'='Sift Aggregate')
        INTO visits, lookups, agg_nodes FROM nodes;
        INSERT INTO observations VALUES(label,n,delta,visits,lookups,agg_nodes);
        DROP TABLE wanted, actual;
    END LOOP;
END
$run$;
SELECT * FROM observations ORDER BY scenario;
DO $$
BEGIN
    IF EXISTS (SELECT FROM observations WHERE diff<>0 OR packets=0) THEN
        RAISE EXCEPTION 'Match nonempty PostgreSQL multisets';
    END IF;
    IF NOT EXISTS (SELECT FROM observations WHERE scenario='dense' AND aggregates>0 AND visits>0) THEN
        RAISE EXCEPTION 'Retain acceleration on dense inputs';
    END IF;
    IF EXISTS (SELECT FROM observations WHERE scenario<>'dense' AND
               (visits>2 OR (point_nodes<>2 AND aggregates=0))) THEN
        RAISE EXCEPTION 'Keep sparse reads bounded when map summaries cannot reduce the active granules';
    END IF;
END
$$;
DROP TABLE observations, pins, meters, calibrators, racks, rx;
\if :install_sift
DROP EXTENSION pg_sift;
\endif
RESET jit;
RESET max_parallel_workers_per_gather;
RESET max_parallel_maintenance_workers;
RESET client_min_messages;
RESET sift.async_maintenance;
RESET maintenance_work_mem;
RESET work_mem;
RESET default_statistics_target;
RESET hash_mem_multiplier;
RESET seq_page_cost;
RESET random_page_cost;
