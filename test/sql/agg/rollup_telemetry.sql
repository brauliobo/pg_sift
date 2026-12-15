SET client_min_messages = warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname='pg_sift') AS needs_extension \gset
\if :needs_extension
CREATE EXTENSION pg_sift;
\endif
LOAD 'pg_sift';
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.async_maintenance = off;

CREATE TEMP TABLE hub (k int PRIMARY KEY, bus text NOT NULL);
INSERT INTO hub SELECT n, 'B' || (n % 2) FROM generate_series(1, 128) n;
CREATE TEMP TABLE wiring (
    k int PRIMARY KEY,
    bus text NOT NULL,
    jack text NOT NULL,
    pad text NOT NULL,
    rack text NOT NULL,
    coil text NOT NULL,
    UNIQUE (bus, jack, pad)
);
INSERT INTO wiring
SELECT i, 'B' || (i / 12), 'J' || (i / 3 % 4), 'P' || (i % 3),
       'R' || (i / 3 % 2), 'C' || (i % 3)
FROM generate_series(0, 23) i;
CREATE TEMP TABLE channel (line int, pin text, winding text, PRIMARY KEY (line,pin));
INSERT INTO channel VALUES (0,'u','main'), (0,'v','main'), (1,'v','aux');

CREATE TEMP TABLE trace (
    seq int PRIMARY KEY,
    hub int NOT NULL,
    tick date NOT NULL,
    line int NOT NULL,
    levels jsonb NOT NULL,
    wave jsonb NOT NULL
);
INSERT INTO trace
SELECT i, 1 + i % 128, DATE '2004-05-01' + (i / 128) % 123, (i / 257) % 2,
       jsonb_build_object('u', i % 31, 'v', i % 17),
       jsonb_build_object('taps', jsonb_build_array(
           jsonb_build_object('jack','J' || (i / 5 % 4), 'pad','P' || (i % 3), 'amp',i % 31),
           jsonb_build_object('jack','J' || (i / 7 % 4), 'pad','P' || (i % 3), 'amp',i % 17)))
FROM generate_series(0, 16383) i;

CREATE INDEX trace_seek ON trace (hub,tick);
CREATE INDEX hub_log ON hub USING sift_col(k) WITH (track_changes='k');
CREATE INDEX wiring_log ON wiring USING sift_col(k) WITH (track_changes='k');
CREATE INDEX trace_store ON trace USING sift_col(seq,hub,tick,line,levels,wave)
WITH (key_order='hub, tick', paths='levels.* float8, wave.pinned astext, wave.taps[]{jack astext, pad astext, amp float8}', preagg='off');
CREATE INDEX trace_day ON trace USING sift_preagg (hub,tick,line)
WITH (base='trace_store', unnest='levels.*',
      measures='avg(value), count(distinct seq), buckets(value, 11, 19), per_fact', granularity='granule');
CREATE INDEX trace_rack ON trace USING sift_preagg (hub,date_trunc('month',tick::timestamp))
WITH (base='trace_store', unnest='wave.taps', dims='rack', measures='avg(amp), count(amp), per_fact',
      granularity='part',
      list_lookup='hub -> hub(k, bus) | wiring(bus, jack=jack, pad=pad) -> (rack, coil) where rack IS NOT NULL bypass wave.pinned');
CREATE INDEX trace_coil ON trace USING sift_preagg (hub,date_trunc('month',tick::timestamp))
WITH (base='trace_store', unnest='wave.taps', dims='rack, coil', measures='avg(amp), count(amp), per_fact',
      granularity='part',
      list_lookup='hub -> hub(k, bus) | wiring(bus, jack=jack, pad=pad) -> (rack, coil) where rack IS NOT NULL bypass wave.pinned');
VACUUM (FREEZE, ANALYZE) trace, hub, wiring, channel;


CREATE FUNCTION pg_temp.exercise(kind text, span text)
RETURNS TABLE (stored integer, scanned integer, arms integer, exact boolean, elapsed_ms numeric, native_ms numeric, local_visits bigint)
LANGUAGE plpgsql AS $$
DECLARE
    condition text := CASE WHEN span='aligned' THEN 't.tick BETWEEN ''2004-05-01'' AND ''2004-08-31'''
                           ELSE 't.tick BETWEEN ''2004-05-16'' AND ''2004-06-10''' END;
    q text := CASE WHEN kind='levels' THEN $q$
SELECT coalesce(c.winding,m.key) AS winding, avg((m.value #>> '{}')::float8) AS mean,
       count(DISTINCT t.seq) AS pulses,
       count(DISTINCT t.seq) FILTER (WHERE (m.value #>> '{}')::float8 >= 19) AS peaked
FROM trace t CROSS JOIN LATERAL jsonb_each(t.levels) m
LEFT JOIN channel c ON c.line=t.line AND c.pin=m.key
WHERE {predicate}
GROUP BY 1 ORDER BY 1
$q$ ELSE $q$
WITH base AS NOT MATERIALIZED (
    SELECT t.seq, t.hub, h.bus, t.wave
    FROM trace t JOIN hub h ON h.k=t.hub
    WHERE {predicate}
), tagged AS NOT MATERIALIZED (
    SELECT b.seq, b.hub, e.amp,
           CASE WHEN b.wave ? 'pinned' THEN e.jack ELSE w.rack END AS rack,
           CASE WHEN b.wave ? 'pinned' THEN e.pad ELSE w.coil END AS coil
    FROM base b
    CROSS JOIN LATERAL jsonb_to_recordset(b.wave->'taps') e(jack text, pad text, amp float8)
    LEFT JOIN LATERAL (
        SELECT rack, coil FROM wiring
        WHERE bus=b.bus AND jack=e.jack AND pad=e.pad AND rack IS NOT NULL AND NOT (b.wave ? 'pinned')
        LIMIT 1
    ) w ON true
), arms AS (
    SELECT seq, hub, rack, coil, avg(amp) AS v, count(amp) AS n
    FROM tagged WHERE rack IS NOT NULL GROUP BY 1,2,3,4
    UNION ALL
    SELECT seq, hub, rack, NULL::text, avg(amp), count(amp)
    FROM tagged WHERE rack IS NOT NULL GROUP BY 1,2,3
    UNION ALL
    SELECT b.seq, b.hub, NULL::text, NULL::text, avg(e.amp), count(e.amp)
    FROM base b CROSS JOIN LATERAL jsonb_to_recordset(b.wave->'taps') e(jack text, pad text, amp float8)
    GROUP BY 1,2
)
SELECT rack, coil, avg(v) AS mean, sum(n) AS samples, count(DISTINCT seq) AS pulses
FROM arms GROUP BY 1,2 ORDER BY 1,2
$q$ END;
    j jsonb;
    n jsonb;
    expected text := CASE WHEN kind='levels' THEN 'Sift Aggregate' ELSE 'Sift Two-Level Aggregate' END;
BEGIN
    IF span='single' THEN condition := condition || ' AND t.hub=10'; END IF;
    q := replace(q,'{predicate}',condition);
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE actual AS ' || q INTO j;
    n := j #> '{0,Plan}';
    IF (n->>'Custom Plan Provider') IS DISTINCT FROM expected OR (n->>'Actual Loops')::int <> 1 THEN
        RAISE EXCEPTION 'missing % on %', expected, span;
    END IF;
    elapsed_ms := (j #>> '{0,Execution Time}')::numeric;
    local_visits := (n->>'Local Hit Blocks')::bigint + (n->>'Local Read Blocks')::bigint;
    stored := (n #>> '{Sift,Granules,Answered From Stored Aggregates}')::int;
    scanned := (n #>> '{Sift,Granules,Scanned}')::int;
    arms := coalesce((n->>'Stored Preaggregate Arms')::int,0);
    IF stored IS NULL OR scanned IS NULL OR stored + scanned = 0
        OR (kind='levels' AND (scanned <> 0 OR n->>'Derived Index' IS DISTINCT FROM 'trace_day'))
        OR (kind='taps' AND span='aligned' AND (stored = 0 OR arms = 0))
        OR (kind='taps' AND span<>'aligned' AND scanned = 0) THEN
        RAISE EXCEPTION 'unexpected % % coverage %, %, %', kind, span, stored, scanned, arms;
    END IF;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON, TIMING OFF) CREATE TEMP TABLE reference AS ' || q INTO j;
    IF jsonb_path_exists(j, 'strict $.** ? (@."Custom Plan Provider" like_regex "^Sift")') THEN
        RAISE EXCEPTION 'unexpected accelerated reference';
    END IF;
    native_ms := (j #>> '{0,Execution Time}')::numeric;
    SELECT NOT EXISTS ((TABLE actual EXCEPT ALL TABLE reference) UNION ALL (TABLE reference EXCEPT ALL TABLE actual))
        AND (SELECT count(*) FROM reference) = CASE WHEN kind='levels' THEN 3 ELSE 9 END INTO exact;
    IF NOT exact THEN RAISE EXCEPTION '% % mismatch', kind, span; END IF;
    DROP TABLE actual, reference;
    RETURN NEXT;
END $$;
CREATE TEMP TABLE probes AS SELECT kind, span, p.*
FROM (VALUES ('levels'),('taps')) k(kind) CROSS JOIN (VALUES ('aligned'), ('partial'), ('single')) s(span)
CROSS JOIN LATERAL pg_temp.exercise(kind,span) p;
SELECT kind, span, stored > 0 AS hit, scanned > 0 AS raw, arms > 0 AS stored_arm, exact
FROM probes ORDER BY 1,2;
\if :{?diagnostics}
TABLE probes ORDER BY kind, span;
\endif
DROP TABLE probes, trace, channel, wiring, hub;
DROP FUNCTION pg_temp.exercise(text,text);
RESET sift.async_maintenance;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
RESET max_parallel_workers_per_gather;
RESET max_parallel_maintenance_workers;
RESET jit;
