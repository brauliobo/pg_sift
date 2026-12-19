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

CREATE TEMP TABLE pulses (
    seq int PRIMARY KEY, rack int, stamp date, bus int, bank text, slot text, pin_type text,
    circuit int, retired timestamp, samples jsonb, meta jsonb, codec text
);
CREATE TEMP TABLE wiring (bus int, pin text, label text, PRIMARY KEY (bus, pin));
INSERT INTO wiring VALUES (0,'x','low'), (0,'z','low'), (1,'x','high'), (1,'z','low');
INSERT INTO pulses
SELECT i, i % 4, date '2012-02-01' + (i / 4) % 58, (i / 232) % 2,
       CASE WHEN i % 7 <> 0 THEN 'b' || (i / 464) % 3 END,
       CASE WHEN i % 11 <> 0 THEN 's' || (i / 1392) % 2 END,
       CASE WHEN i % 13 <> 0 THEN 'p' || (i / 2784) % 2 END,
       i % 5, CASE WHEN i % 31 = 0 THEN timestamp '2014-07-02' END,
       jsonb_build_object('x', i % 15, 'z', CASE WHEN i % 17 <> 0 THEN i % 12 END, 'y', i % 13),
       jsonb_build_object('tag', 'c' || i % 3), 'c' || i % 3
FROM generate_series(0, 3071) i;
VACUUM (FREEZE, ANALYZE) pulses, wiring;
CREATE INDEX pulses_col ON pulses USING sift_col
    (seq, rack, stamp, bus, bank, slot, pin_type, circuit, retired, samples, meta, codec)
WITH (key_order='rack, stamp', paths='samples.* float8, meta.tag astext', preagg='off');

DO $$ BEGIN
    IF NOT EXISTS (SELECT FROM pulses WHERE retired IS NOT NULL AND stamp BETWEEN '2012-02-01' AND '2012-02-29')
       OR NOT EXISTS (SELECT FROM pulses WHERE retired IS NULL AND bank IS NULL AND samples->'z' = 'null'::jsonb)
       OR NOT EXISTS (
           SELECT p.seq FROM pulses p CROSS JOIN LATERAL jsonb_each(p.samples) e
           JOIN wiring w ON w.bus=p.bus AND w.pin=e.key
           WHERE p.retired IS NULL AND p.stamp BETWEEN '2012-02-11' AND '2012-02-29'
           GROUP BY p.seq, w.label HAVING count(*) > count(DISTINCT p.seq)
       ) THEN RAISE EXCEPTION 'missing nullable, retired, or many-to-one fixture'; END IF;
END $$;

CREATE FUNCTION pg_temp.build_cube(n text, dims text, m text, opts text DEFAULT '')
RETURNS bigint LANGUAGE plpgsql AS $$
BEGIN
    EXECUTE format('CREATE INDEX %I ON pulses USING sift_preagg (rack, %s)
        WITH (base=pulses_col, unnest=''samples.*'', measures=%L, granularity=granule%s)
        WHERE retired IS NULL', n, dims, m, opts);
    RETURN pg_relation_size(n::regclass);
END $$;

CREATE FUNCTION pg_temp.probe(attr text, aligned boolean, mapped boolean DEFAULT true,
                              active boolean DEFAULT true, weekly boolean DEFAULT false)
RETURNS TABLE (chosen text, stored int, scanned int, exact boolean, reason text)
LANGUAGE plpgsql AS $$
DECLARE
    q text := format($q$
        WITH unpacked AS (
            SELECT p.seq, p.rack, %s AS dimension, %s AS channel, (e.value #>> '{}')::float8 AS v
            FROM pulses p CROSS JOIN LATERAL jsonb_each(p.samples) e
            %s WHERE %s p.stamp BETWEEN %L::date AND %L::date
        )
        SELECT dimension, channel, avg(v), count(DISTINCT seq) AS ticks, count(DISTINCT rack) AS racks,
               count(DISTINCT seq) FILTER (WHERE v >= 11) AS hi,
               count(DISTINCT seq) FILTER (WHERE v < 3) AS lo,
               count(DISTINCT seq) FILTER (WHERE v > 3 AND v < 11) AS mid,
               count(DISTINCT seq) FILTER (WHERE v <= 3) AS under
        FROM unpacked GROUP BY 1, 2
    $q$, CASE WHEN weekly THEN 'date_trunc(''week'', p.stamp::timestamp)'
              WHEN attr='tag' THEN 'p.meta->>''tag''' ELSE format('p.%I', attr) END,
         CASE WHEN mapped THEN 'coalesce(w.label,e.key)' ELSE 'e.key' END,
         CASE WHEN mapped THEN 'LEFT JOIN wiring w ON w.bus=p.bus AND w.pin=e.key' ELSE '' END,
         CASE WHEN active THEN 'p.retired IS NULL AND' ELSE '' END,
         CASE WHEN aligned THEN '2012-02-01' ELSE '2012-02-11' END,
         CASE WHEN aligned THEN '2012-02-29' ELSE '2012-03-10' END);
    j jsonb;
    n jsonb;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_col_scan = on;
    SET LOCAL enable_seqscan = off;
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, TIMING OFF) CREATE TEMP TABLE fast AS ' || q INTO j;
    n := jsonb_path_query_first(j, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
    IF n IS NULL THEN RAISE EXCEPTION 'no aggregate plan for %', attr; END IF;
    chosen := n->>'Derived Index';
    stored := coalesce((n #>> '{Sift,Granules,Answered From Stored Aggregates}')::int, 0);
    scanned := coalesce((n #>> '{Sift,Granules,Scanned}')::int, 0);
    reason := n #>> '{Sift,Derived Coverage,Fallback Reason}';
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_col_scan = off;
    SET LOCAL enable_seqscan = on;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON, TIMING OFF) CREATE TEMP TABLE native AS ' || q INTO j;
    IF jsonb_path_exists(j, 'strict $.** ? (@."Custom Plan Provider" like_regex "^Sift")') THEN
        RAISE EXCEPTION 'unexpected accelerated reference';
    END IF;
    SELECT NOT EXISTS ((TABLE fast EXCEPT ALL TABLE native) UNION ALL (TABLE native EXCEPT ALL TABLE fast))
        AND EXISTS (TABLE native) INTO exact;
    IF NOT exact OR stored + scanned = 0 THEN
        RAISE EXCEPTION 'invalid plan or results for %, %, %', attr, aligned, mapped;
    END IF;
    DROP TABLE fast, native;
    RETURN NEXT;
END $$;
SELECT 'avg(value), count(distinct seq), count(distinct rack), buckets(value, 3, 11), per_fact' AS complete,
       'avg(value), count(distinct seq), buckets(value, 3, 11)' AS lean,
       'date_trunc(''month'',stamp::timestamp)' AS mon \gset
CREATE FUNCTION pg_temp.variant(dims text, m text, attr text DEFAULT 'rack')
RETURNS TABLE (bytes bigint, idx text, stored int, scanned int, exact boolean, reason text)
LANGUAGE plpgsql AS $$
BEGIN
    bytes := pg_temp.build_cube('trial', dims, m);
    RETURN QUERY SELECT bytes, p.* FROM pg_temp.probe(attr,false) p;
    DROP INDEX trial;
END $$;
CREATE TEMP TABLE variants AS SELECT name, q.* FROM (VALUES
    ('complete','stamp,bus', :'complete','rack'),
    ('lean','stamp,bus', :'lean','rack'),
    ('no distinct', 'stamp,bus','avg(value), buckets(value,3,11)','rack'),
    ('no bins', 'stamp,bus','avg(value), count(distinct seq)','rack'),
    ('no bus', 'stamp', :'lean','rack'),
    ('typed', 'date_trunc(''day'',stamp::timestamp),bus', :'lean','rack'),
    ('circuit', 'stamp,bus,circuit', :'lean','circuit'),
    ('filtered', 'stamp,bus', :'lean' || ', avg(value) FILTER (WHERE circuit = 2)','circuit'),
    ('no fact', 'stamp,bus', replace(:'complete', ', per_fact', ''),'rack'),
    ('no rack', 'stamp,bus', :'lean' || ', per_fact','rack'),
    ('codec', 'stamp,bus,codec', :'lean','codec')
) a(name,dims,m,attr) CROSS JOIN LATERAL pg_temp.variant(dims,m,attr) q ORDER BY 1;

SELECT name, idx, stored > 0 AS used, scanned > 0 AS raw, reason = 'cube_cost_exceeds_raw' AS cost_refused, exact
FROM variants ORDER BY 1;
DO $$ BEGIN
    IF EXISTS (SELECT FROM variants WHERE
        CASE WHEN name IN ('no distinct','no bins','no bus') THEN stored <> 0
             ELSE scanned <> 0 AND reason IS DISTINCT FROM 'cube_cost_exceeds_raw' END)
    THEN RAISE EXCEPTION 'unexpected measure coverage'; END IF;
END $$;
CREATE FUNCTION pg_temp.matrix()
RETURNS TABLE (field text, aligned boolean, mapped boolean, idx text, stored int, scanned int, exact boolean)
LANGUAGE sql AS $$
 SELECT attr, a, m, p.chosen, p.stored, p.scanned, p.exact FROM (VALUES('rack'),('bank'),('slot'),('pin_type'),('tag')) d(attr)
 CROSS JOIN (VALUES (true), (false)) u(a) CROSS JOIN (VALUES (true), (false)) v(m)
 CROSS JOIN LATERAL pg_temp.probe(attr,a,m) p
$$;

CREATE TEMP TABLE sizes (name text, bytes bigint);
INSERT INTO sizes VALUES
    ('daily', pg_temp.build_cube('daily', 'stamp,bus', :'complete')),
    ('monthly', pg_temp.build_cube('monthly', :'mon'||',bus', :'complete')),
    ('bank_cube', pg_temp.build_cube('bank_cube', :'mon'||',bus,bank', :'complete')),
    ('ports', pg_temp.build_cube('ports', :'mon'||',slot,pin_type', :'complete'));

CREATE TEMP TABLE results AS SELECT 'split'::text AS design, q.* FROM pg_temp.matrix() q;
DROP INDEX bank_cube, ports;
INSERT INTO sizes VALUES
    ('combined', pg_temp.build_cube('combined', :'mon'||',bus,slot,pin_type,bank', :'complete'));
INSERT INTO results SELECT 'merged', q.* FROM pg_temp.matrix() q;
SELECT design, aligned, mapped, count(*) AS probes, count(*) FILTER (WHERE stored > 0) AS hits,
       count(*) FILTER (WHERE scanned > 0) AS raw, bool_and(exact) AS exact
FROM results GROUP BY 1,2,3 ORDER BY 1,2,3;
DO $$ BEGIN
    IF EXISTS (
        SELECT FROM results WHERE idx IS DISTINCT FROM CASE
            WHEN field='rack' THEN CASE WHEN aligned THEN 'monthly' ELSE 'daily' END
            WHEN field='tag' OR NOT aligned THEN NULL
            WHEN design='merged' THEN 'combined'
            WHEN field='bank' THEN 'bank_cube'
            WHEN NOT mapped THEN 'ports' END
        OR (idx IS NULL AND stored <> 0) OR (idx IS NOT NULL AND scanned <> 0)
    ) THEN RAISE EXCEPTION 'unexpected dimension coverage'; END IF;
END $$;
CREATE TEMP TABLE controls AS
SELECT 'include retired' AS name, p.chosen, p.stored, p.scanned, p.exact FROM pg_temp.probe('rack',true,true,false) p
UNION ALL SELECT 'week', chosen, stored, scanned, exact FROM pg_temp.probe('rack',true,true,true,true);
DROP INDEX daily, monthly;
INSERT INTO controls SELECT field, p.chosen, p.stored, p.scanned, p.exact FROM (VALUES ('slot'), ('pin_type'), ('bank')) d(field)
CROSS JOIN LATERAL pg_temp.probe(field,true) p ORDER BY 1;
TABLE controls ORDER BY name;
DO $$ BEGIN
    IF EXISTS (SELECT FROM controls WHERE
        CASE WHEN name='include retired' THEN stored <> 0 ELSE scanned <> 0 END)
    THEN RAISE EXCEPTION 'unexpected control coverage'; END IF;
END $$;
DO $$
DECLARE
    ddl text;
BEGIN
    FOREACH ddl IN ARRAY ARRAY[
        $q$SELECT pg_temp.build_cube('bad', 'stamp,bus,(meta->>''tag'')', 'avg(value)')$q$,
        $q$SELECT pg_temp.build_cube('bad', 'stamp,bus', 'avg(value)', ',dims=''meta.tag''')$q$,
        $q$SELECT pg_temp.build_cube('bad', 'stamp,bus', 'avg(value)', ',grouping_sets=''(rack),(bus)''')$q$,
        $q$CREATE INDEX bad ON pulses USING sift_preagg (rack,stamp,bus)
           WITH (base=pulses_col,unnest='samples.*',measures='avg(value)') WHERE stamp >= current_date - 7$q$
    ] LOOP
        BEGIN
            EXECUTE ddl;
            RAISE EXCEPTION 'unexpectedly accepted %', ddl;
        EXCEPTION WHEN invalid_object_definition THEN NULL;
        END;
    END LOOP;
END $$;
\if :{?diagnostics}
SELECT name, bytes FROM sizes UNION ALL SELECT name, bytes FROM variants ORDER BY 1;
\endif
DROP TABLE pulses, wiring, sizes, variants, results, controls;
DROP FUNCTION pg_temp.probe(text,boolean,boolean,boolean,boolean), pg_temp.variant(text,text,text),
              pg_temp.matrix(), pg_temp.build_cube(text,text,text,text);
RESET sift.async_maintenance;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
RESET max_parallel_workers_per_gather;
RESET max_parallel_maintenance_workers;
RESET jit;
