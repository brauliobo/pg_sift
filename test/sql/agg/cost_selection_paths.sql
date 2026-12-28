-- RC9 Aggregate Lane 3: cost selection across point/list B-tree, raw scan, and stored cubes,
-- including fixed startup, per-cell work, locality, correlated key sets, and candidate pruning.
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';

CREATE SCHEMA rc9_cost_sel;
SET search_path = rc9_cost_sel, public;

CREATE TABLE devices (
    device int PRIMARY KEY,
    band int NOT NULL,
    notes text NOT NULL
);
CREATE TABLE device_groups (
    group_id int NOT NULL,
    device int NOT NULL,
    PRIMARY KEY (group_id, device)
);
CREATE TABLE ticks (
    device int NOT NULL,
    tick date NOT NULL,
    channel int NOT NULL,
    val int NOT NULL,
    metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO devices
SELECT d, d % 8, repeat(md5(d::text), 32)
FROM generate_series(1, 512) AS d;

INSERT INTO device_groups
SELECT 73, device FROM devices WHERE band = 3;

INSERT INTO ticks
SELECT d, DATE '2008-03-01' + n, n % 4, (d + n) % 100,
       jsonb_build_object('ch_a', (d + n) % 23, 'ch_b', (d * n) % 11)
FROM generate_series(1, 512) AS d CROSS JOIN generate_series(0, 91) AS n;

CREATE UNIQUE INDEX ticks_seek ON ticks (device, tick);
CREATE INDEX ticks_store ON ticks USING sift_col (device, tick, channel, val, metrics)
    WITH (key_order = 'device, tick', paths = 'metrics.* float8', preagg = 'basic');
CREATE INDEX ticks_day_cube ON ticks USING sift_preagg
    (device, tick, channel)
    WITH (base = 'ticks_store', measures = 'sum(val), count(*)', granularity = 'granule');
CREATE INDEX ticks_month_cube ON ticks USING sift_preagg
    (device, date_trunc('month', tick::timestamp), channel)
    WITH (base = 'ticks_store', measures = 'sum(val), count(*)', granularity = 'granule');
CREATE INDEX ticks_map_month ON ticks USING sift_preagg
    (device, date_trunc('month', tick::timestamp), channel)
    WITH (base = 'ticks_store', unnest = 'metrics.*', measures = 'avg(value), count(value)',
          granularity = 'granule');
VACUUM (FREEZE, ANALYZE) devices, device_groups, ticks;

CREATE FUNCTION probe(q text, mode text)
RETURNS TABLE (
    path text, derived text, scanned int, stored int, blocks int,
    members int, spool_kb int, answer jsonb[]
) LANGUAGE plpgsql AS $$
DECLARE
    r record;
    plan jsonb;
    units jsonb;
    spool jsonb;
BEGIN
    PERFORM set_config('sift.enable_agg', (mode <> 'postgres')::text, true);
    PERFORM set_config('sift.enable_scan', (mode <> 'postgres')::text, true);
    PERFORM set_config('sift.enable_col_scan', (mode <> 'postgres')::text, true);
    PERFORM set_config('sift.agg_exact_float', (mode = 'raw')::text, true);

    FOR r IN EXECUTE q LOOP
        answer := array_append(answer, to_jsonb(r));
    END LOOP;
    answer := ARRAY(SELECT item FROM unnest(answer) item ORDER BY item);

    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO plan;
    plan := plan->0->'Plan';
    units := jsonb_path_query_first(plan, 'strict $.**.Sift.Granules');
    spool := jsonb_path_query_first(plan, 'strict $.** ? (@."CTE Name" == "selected_devices")');
    derived := coalesce(plan->>'Derived Index', 'none');
    scanned := (units->>'Scanned')::int;
    stored := (units->>'Answered From Stored Aggregates')::int;
    blocks := (plan->>'Shared Hit Blocks')::int + (plan->>'Shared Read Blocks')::int;
    members := (spool->>'Actual Rows')::numeric::int;
    spool_kb := (spool->>'Maximum Storage')::int;
    path := CASE
        WHEN scanned > 0 AND stored > 0 THEN 'mixed'
        WHEN stored > 0 THEN 'stored'
        WHEN scanned > 0 THEN 'raw'
        WHEN plan @? 'strict $.** ? (@."Index Name" == "ticks_seek")' THEN 'btree'
        ELSE 'other'
    END;
    RETURN NEXT;
END
$$;

-- 1. Scalar preagg fixed startup & per-cell work: point/list brief preserve B-tree;
--    full table picks coarse monthly cube over 1:1 daily cube.
CREATE TEMP TABLE scalar_checks AS
WITH cases(label, q, want_path, want_derived) AS (
    VALUES
        ('scalar point brief',
         'SELECT channel, sum(val), count(*) FROM ticks WHERE device = 17 AND tick = DATE ''2008-04-02'' GROUP BY channel',
         'btree', 'none'),
        ('scalar list4 brief',
         'SELECT channel, sum(val), count(*) FROM ticks WHERE device IN (2, 87, 206, 419) AND tick BETWEEN DATE ''2008-04-02'' AND DATE ''2008-04-03'' GROUP BY channel',
         'btree', 'none'),
        ('scalar full coarse',
         'SELECT channel, sum(val), count(*) FROM ticks GROUP BY channel',
         'stored', 'ticks_month_cube')
)
SELECT c.label, a.path, a.derived,
       a.path = c.want_path AS path_ok,
       a.derived = c.want_derived AS derived_ok,
       a.answer = p.answer AS parity
FROM cases c
CROSS JOIN LATERAL probe(c.q, 'auto') a
CROSS JOIN LATERAL probe(c.q, 'postgres') p;

SELECT label, path, derived, path_ok, derived_ok, parity
FROM scalar_checks ORDER BY label COLLATE "C";

-- Drop coarse cube: 1:1 ticks_day_cube must be refused in favor of raw scan.
DROP INDEX ticks_month_cube;
SELECT a.path, a.derived, a.path = 'raw' AS raw_wins_over_1to1, a.answer = p.answer AS parity
FROM probe('SELECT channel, sum(val), count(*) FROM ticks GROUP BY channel', 'auto') a
CROSS JOIN probe('SELECT channel, sum(val), count(*) FROM ticks GROUP BY channel', 'postgres') p;

-- 2. Locality-aware IN-list scan costing (no magic list-length cutoff):
--    scattered 4-key list costs more on sift_col than local 4-key list.
CREATE FUNCTION sift_scan_cost(pred text) RETURNS float8 LANGUAGE plpgsql AS $$
DECLARE
    p jsonb;
BEGIN
    PERFORM set_config('enable_seqscan', 'off', true);
    PERFORM set_config('enable_bitmapscan', 'off', true);
    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);
    EXECUTE 'EXPLAIN (FORMAT JSON) SELECT val FROM ticks WHERE ' || pred INTO p;
    RETURN (p->0->'Plan'->>'Total Cost')::float8;
END
$$;

SELECT sift_scan_cost('device IN (2, 87, 206, 419)') > sift_scan_cost('device IN (1, 2, 3, 4)')
    AS scattered_costs_more_than_local;

-- 3. Map unnest path selection, rejected-cube zero extra block visits,
--    correlated key-set estimation, and narrow vs wide spooling.
CREATE TEMP TABLE map_checks AS
WITH trials(label, predicate, lo, hi, proj, want_path) AS (
    VALUES
        ('point brief', 't.device = 17', 32, 32, NULL, 'btree'),
        ('point long', 't.device = 17', 0, 91, NULL, 'stored'),
        ('list brief', 't.device IN (2, 87, 206, 419)', 32, 33, NULL, 'btree'),
        ('list long', 't.device IN (2, 87, 206, 419)', 0, 91, NULL, 'stored'),
        ('month aligned', 'true', 31, 60, NULL, 'stored'),
        ('month unaligned', 'true', 16, 46, NULL, 'raw'),
        ('corr direct join', 'true', 31, 60, 'direct', 'stored'),
        ('keys narrow', 'true', 31, 60, 'd.device', 'stored'),
        ('rows wide', 'true', 31, 60, 'd.*', 'stored')
), queries AS (
    SELECT label, want_path,
        CASE WHEN proj = 'direct' THEN format($q$
            SELECT m.key, avg((m.value #>> '{}')::float8), count(*)
            FROM ticks t JOIN devices d USING (device) JOIN device_groups g USING (device)
            CROSS JOIN LATERAL jsonb_each(t.metrics) m
            WHERE g.group_id = 73 AND d.band = 3 AND t.tick BETWEEN %L::date AND %L::date
            GROUP BY m.key
        $q$, DATE '2008-03-01' + lo, DATE '2008-03-01' + hi)
        ELSE format($q$
            %s
            SELECT m.key, avg((m.value #>> '{}')::float8), count(*)
            FROM ticks t %s CROSS JOIN LATERAL jsonb_each(t.metrics) m
            WHERE %s AND t.tick BETWEEN %L::date AND %L::date
            GROUP BY m.key
        $q$,
        CASE WHEN proj IS NOT NULL THEN format(
            'WITH selected_devices AS MATERIALIZED (
                 SELECT %s FROM devices d JOIN device_groups g USING (device)
                 WHERE g.group_id = 73 AND d.band = 3
             )', proj) END,
        CASE WHEN proj IS NOT NULL THEN 'JOIN selected_devices s USING (device)' END,
        predicate, DATE '2008-03-01' + lo, DATE '2008-03-01' + hi)
        END AS q
    FROM trials
)
SELECT q.label, q.want_path, m.mode, r.*
FROM queries q
CROSS JOIN (VALUES ('postgres'), ('raw'), ('auto')) m(mode)
CROSS JOIN LATERAL probe(q.q, m.mode) r;

SELECT a.label, a.path, a.path = a.want_path AS path_ok,
       a.answer = p.answer AND r.answer = p.answer AS parity
FROM map_checks a
JOIN map_checks r USING (label)
JOIN map_checks p USING (label)
WHERE a.mode = 'auto' AND r.mode = 'raw' AND p.mode = 'postgres'
ORDER BY a.label COLLATE "C";

SELECT a.label, a.blocks <= r.blocks AS no_extra_blocks
FROM map_checks a JOIN map_checks r USING (label)
WHERE a.mode = 'auto' AND r.mode = 'raw' AND a.label IN ('month aligned', 'month unaligned')
ORDER BY a.label COLLATE "C";

SELECT k.members,
       (current_setting('server_version_num')::int < 180000 OR k.spool_kb <= w.spool_kb) AS narrow_spool_smaller,
       k.answer = w.answer AS parity
FROM map_checks k CROSS JOIN map_checks w
WHERE k.mode = 'auto' AND w.mode = 'auto' AND k.label = 'keys narrow' AND w.label = 'rows wide';

DROP TABLE map_checks, scalar_checks;
DROP FUNCTION sift_scan_cost(text);
DROP FUNCTION probe(text, text);
DROP TABLE ticks, device_groups, devices;
DROP SCHEMA rc9_cost_sel;
DROP EXTENSION pg_sift;
RESET search_path;
RESET timezone;
RESET jit;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET client_min_messages;
