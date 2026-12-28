SET client_min_messages = warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname='pg_sift') AS needs_extension \gset
\if :needs_extension
CREATE EXTENSION pg_sift;
\endif
LOAD 'pg_sift';
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';

CREATE SCHEMA antenna_access;
SET search_path = antenna_access, public;

CREATE TABLE aerials (
    aerial int PRIMARY KEY,
    band int NOT NULL,
    manual text NOT NULL
);
CREATE TABLE array_links (
    array_no int NOT NULL,
    aerial int NOT NULL,
    PRIMARY KEY (array_no, aerial)
);
CREATE TABLE pulses (
    aerial int NOT NULL,
    observed date NOT NULL,
    channel int NOT NULL,
    spectrum jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO aerials
SELECT a, a % 8, repeat(md5(a::text), 32)
FROM generate_series(1, 512) AS a;
INSERT INTO array_links
SELECT 73, aerial FROM aerials WHERE band = 3;
INSERT INTO pulses
SELECT a, DATE '2008-03-01' + n, n % 4,
       jsonb_build_object('carrier', (a + n) % 23, 'noise', (a * n) % 11)
FROM generate_series(1, 512) AS a CROSS JOIN generate_series(0, 91) AS n;

CREATE UNIQUE INDEX pulse_seek ON pulses (aerial, observed);
CREATE INDEX pulse_store ON pulses USING sift_col (aerial, observed, channel, spectrum)
    WITH (key_order = 'aerial, observed', paths = 'spectrum.* float8', preagg = 'basic');
CREATE INDEX pulse_month ON pulses USING sift_preagg
    (aerial, date_trunc('month', observed::timestamp), channel)
    WITH (base = 'pulse_store', unnest = 'spectrum.*', measures = 'avg(value), count(value)',
          granularity = 'granule');
VACUUM (FREEZE, ANALYZE) aerials, array_links, pulses;

CREATE FUNCTION probe(q text, mode text)
RETURNS TABLE (
    path text, scanned int, stored int, pruned int, blocks int,
    members int, estimate int, spool_kb int, answer jsonb[]
) LANGUAGE plpgsql AS $$
DECLARE
    row_value record;
    plan jsonb;
    units jsonb;
    spool jsonb;
BEGIN
    PERFORM set_config('sift.enable_agg', (mode <> 'postgres')::text, true);
    PERFORM set_config('sift.enable_scan', (mode <> 'postgres')::text, true);
    PERFORM set_config('sift.enable_col_scan', (mode <> 'postgres')::text, true);
    PERFORM set_config('sift.agg_exact_float', (mode = 'raw')::text, true);

    FOR row_value IN EXECUTE q LOOP
        answer := array_append(answer, to_jsonb(row_value));
    END LOOP;
    answer := ARRAY(SELECT item FROM unnest(answer) item ORDER BY item);

    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO plan;
    plan := plan->0->'Plan';
    units := jsonb_path_query_first(plan, 'strict $.**.Sift.Granules');
    spool := jsonb_path_query_first(plan, 'strict $.** ? (@."CTE Name" == "feeds")');
    scanned := (units->>'Scanned')::int;
    stored := (units->>'Answered From Stored Aggregates')::int;
    pruned := (units->>'Pruned By Zone Map')::int;
    blocks := (plan->>'Shared Hit Blocks')::int + (plan->>'Shared Read Blocks')::int;
    members := (spool->>'Actual Rows')::numeric::int;
    estimate := (spool->>'Plan Rows')::int;
    spool_kb := (spool->>'Maximum Storage')::int;
    path := CASE
        WHEN scanned > 0 AND stored > 0 THEN 'mixed'
        WHEN stored > 0 THEN 'stored'
        WHEN scanned > 0 THEN 'raw'
        WHEN plan @? 'strict $.** ? (@."Index Name" == "pulse_seek")' THEN 'btree'
        ELSE 'other'
    END;
    RETURN NEXT;
END
$$;

CREATE TEMP TABLE readings AS
WITH trials(label, predicate, lo, hi, projection, target) AS (
    VALUES
        ('point brief', 'p.aerial = 17', 32, 32, NULL, 'btree'),
        ('point long', 'p.aerial = 17', 0, 91, NULL, 'stored'),
        ('list brief', 'p.aerial IN (2, 87, 206, 419)', 32, 33, NULL, 'btree'),
        ('list long', 'p.aerial IN (2, 87, 206, 419)', 0, 91, NULL, 'stored'),
        ('range brief', 'p.aerial BETWEEN 1 AND 384', 32, 33, NULL, 'raw'),
        ('range long', 'p.aerial BETWEEN 1 AND 384', 0, 91, NULL, 'stored'),
        ('sparse brief', 'p.aerial IN (SELECT aerial FROM array_links WHERE array_no = 73)', 32, 33, NULL, 'raw'),
        ('sparse long', 'p.aerial IN (SELECT aerial FROM array_links WHERE array_no = 73)', 0, 91, NULL, 'stored'),
        ('month', 'true', 31, 60, NULL, 'stored'),
        ('cut across months', 'true', 16, 46, NULL, 'raw'),
        ('keys only', 'true', 31, 60, 'a.aerial', 'stored'),
        ('whole rows', 'true', 31, 60, 'a.*', 'stored')
), queries AS (
    SELECT label, target,
        format($q$
            %s
            SELECT m.key, avg((m.value #>> '{}')::float8) AS mean_watts, count(*) AS readings
            FROM pulses p %s CROSS JOIN LATERAL jsonb_each(p.spectrum) m
            WHERE %s AND p.observed BETWEEN %L::date AND %L::date
            GROUP BY m.key
        $q$,
        CASE WHEN projection IS NOT NULL THEN format(
            'WITH feeds AS MATERIALIZED (
                 SELECT %s FROM aerials a JOIN array_links l USING (aerial)
                 WHERE l.array_no = 73 AND a.band = 3
             )', projection) END,
        CASE WHEN projection IS NOT NULL THEN 'JOIN feeds f USING (aerial)' END,
        predicate, DATE '2008-03-01' + lo, DATE '2008-03-01' + hi) AS q
    FROM trials
)
SELECT label, target, mode, result.*
FROM queries CROSS JOIN (VALUES ('postgres'), ('raw'), ('auto')) modes(mode)
CROSS JOIN LATERAL probe(q, mode) result;

CREATE TEMP VIEW comparisons AS
SELECT a.label, a.path, a.path = a.target AS intended_path,
       a.scanned, a.stored, a.pruned, r.path AS control,
       a.scanned + a.stored = r.scanned AS same_units,
       a.blocks <= r.blocks AS no_extra_block_visits,
       cardinality(p.answer) = 2 AND a.answer = p.answer AND r.answer = p.answer AS exact_parity
FROM readings a JOIN readings r USING (label) JOIN readings p USING (label)
WHERE a.mode = 'auto' AND r.mode = 'raw' AND p.mode = 'postgres';

SELECT label, path, intended_path, scanned, stored, pruned, exact_parity
FROM comparisons
ORDER BY label COLLATE "C";

SELECT label, control, same_units
FROM comparisons
WHERE label IN ('month', 'cut across months')
ORDER BY label COLLATE "C";

SELECT k.members,
       (current_setting('server_version_num')::int < 180000 OR k.spool_kb <= w.spool_kb) AS smaller_spool, k.answer = w.answer AS same_answer
FROM readings k CROSS JOIN readings w
WHERE k.mode = 'auto' AND w.mode = 'auto' AND k.label = 'keys only' AND w.label = 'whole rows';

DO $check$
BEGIN
    IF (SELECT count(*) FROM comparisons) <> 12 OR EXISTS (
        SELECT FROM comparisons
        WHERE exact_parity IS NOT TRUE OR intended_path IS NOT TRUE
           OR (path = 'stored' AND (scanned <> 0 OR stored = 0))
           OR (path = 'raw' AND (stored <> 0 OR scanned = 0))
           OR (label IN ('month', 'cut across months') AND (control <> 'raw' OR same_units IS NOT TRUE))
           OR (label = 'month' AND no_extra_block_visits IS NOT TRUE)
    ) THEN
        RAISE EXCEPTION 'Check access selection, unit coverage and exact answers against the reference plans';
    END IF;
    IF NOT EXISTS (
        SELECT FROM readings k CROSS JOIN readings w
        WHERE k.mode = 'auto' AND w.mode = 'auto' AND k.label = 'keys only' AND w.label = 'whole rows'
          AND k.members = 64 AND w.members = 64
          AND (current_setting('server_version_num')::int < 180000 OR k.spool_kb <= w.spool_kb) AND k.answer = w.answer
    ) THEN
        RAISE EXCEPTION 'Check which columns the membership input materializes and which keys it returns';
    END IF;
END
$check$;

SELECT EXISTS (
    SELECT FROM comparisons WHERE label = 'cut across months'
      AND path = 'raw' AND control = 'raw' AND same_units AND no_extra_block_visits
) AS efficient_miss \gset

\if :{?diagnostics}
SELECT a.label, a.blocks AS auto_visits, r.blocks AS raw_visits
FROM readings a JOIN readings r USING (label)
WHERE a.mode = 'auto' AND r.mode = 'raw' AND a.label IN ('month', 'cut across months')
ORDER BY a.label COLLATE "C";
SELECT members, estimate FROM readings WHERE mode = 'auto' AND label = 'keys only';
\endif

DROP VIEW comparisons;
DROP TABLE readings;
DROP FUNCTION probe(text, text);
DROP TABLE pulses, array_links, aerials;
DROP SCHEMA antenna_access;
RESET search_path;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif

\if :{?strict}
\if :strict
\if :efficient_miss
\else
DO $strict$
BEGIN
    RAISE EXCEPTION 'A rejected cube adds block visits to the same raw scan. Check candidate pruning before payload access.';
END
$strict$;
\endif
\endif
\endif
\unset efficient_miss
