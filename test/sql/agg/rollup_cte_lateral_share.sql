SET client_min_messages = error;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname='pg_sift') AS needs_extension \gset
\if :needs_extension
CREATE EXTENSION pg_sift;
\endif
LOAD 'pg_sift';
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';
SET sift.async_maintenance = off;
SET work_mem = '64MB';
SET hash_mem_multiplier = 2;

-- Positive cases: large repeated lateral + lookup producer (both scan and PK point-read variants)
CREATE TEMP TABLE receivers (id int PRIMARY KEY, firmware text NOT NULL);
CREATE TEMP TABLE dictionary (
    id int PRIMARY KEY, firmware text, lead text, pin text, circuit text, socket text,
    UNIQUE (firmware, lead, pin)
);
CREATE TEMP TABLE bursts (
    seq int PRIMARY KEY, receiver int NOT NULL, stamp date NOT NULL,
    retired date, active boolean NOT NULL, payload jsonb NOT NULL
);
INSERT INTO receivers SELECT i, 'v' || i % 2 FROM generate_series(1, 40) i;
INSERT INTO dictionary
SELECT 384 * j + i, 'v' || j, 'w' || i, 'p' || i, 'c' || (i % 61), 's' || i
FROM generate_series(0, 1) j CROSS JOIN generate_series(1, 384) i;
INSERT INTO bursts
SELECT i, 1 + i % 40, DATE '2011-03-01' + (i / 6) % 730,
       NULL, i % 7 <> 0, jsonb_build_object('ticks', (SELECT jsonb_agg(jsonb_build_object(
        'a', 'w' || (1 + abs(hashint4(30 * i + j)) % 384),
        'b', 'p' || (1 + abs(hashint4(30 * i + j)) % 384),
        'c', 'm' || ((j + i) % 3), 'amp', mod(abs(hashint4(i + j)), 17)))
        FROM generate_series(1, 4) j))
FROM generate_series(0, 16383) i;
CREATE INDEX recv_log ON receivers USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX wire_log ON dictionary USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX burst_col ON bursts USING sift_col (seq, receiver, stamp, retired, payload)
WITH (key_order = 'receiver, stamp',
      paths = 'payload.native astext, payload.ticks[]{a astext, b astext, c astext, amp float8}',
      buckets = 'payload.ticks[].amp: [6.0, 12.0]', preagg = 'basic');
VACUUM (FREEZE, ANALYZE) bursts, dictionary, receivers;

CREATE TEMP TABLE pos_checks (
    scenario text, variant text, rows_out int, diff int,
    pk_plans int, pk_probes int, dict_probes int, shared_cte int, writes int,
    PRIMARY KEY (scenario, variant)
);

DO $run$
DECLARE
    plan jsonb;
    variant text;
    sc text;
    base_q text := $query$
    WITH mux AS NOT MATERIALIZED (
        SELECT id, firmware, 'u'::text AS bank FROM receivers WHERE id <= 9
    ), spans(axis, span) AS (
        VALUES ('u'::text, daterange('2011-03-01', '2012-03-01')),
               ('v'::text, daterange('2012-03-01', '2013-03-01'))
    ), chosen AS MATERIALIZED (
        SELECT b.seq, s.axis FROM bursts b
        JOIN spans s ON b.stamp <@ s.span
        JOIN mux r ON r.id = b.receiver
        CROSS JOIN LATERAL jsonb_to_recordset(b.payload -> 'ticks') t(a text, b text, amp float8)
        LEFT JOIN LATERAL (
            SELECT circuit FROM dictionary w
            WHERE w.firmware = r.firmware AND w.lead = t.a AND w.pin = t.b
              AND w.circuit IS NOT NULL AND NOT (b.payload ? 'native')
            LIMIT 1
        ) d ON true
        WHERE b.retired IS NULL AND b.stamp BETWEEN '2011-03-01' AND '2013-02-28'
          AND CASE WHEN b.payload ? 'native' THEN t.a ELSE d.circuit END = 'c1'
        GROUP BY b.seq, s.axis HAVING count(*) > 0
    ), events AS NOT MATERIALIZED (
        SELECT b.seq, b.receiver, b.payload, r.firmware, r.bank, s.axis
        FROM bursts b JOIN mux r ON r.id = b.receiver
        JOIN spans s ON b.stamp <@ s.span
        WHERE b.retired IS NULL AND b.stamp BETWEEN '2011-03-01' AND '2013-02-28'
          %s AND b.seq IN (SELECT seq FROM chosen)
    ), decoded AS %s MATERIALIZED (
        SELECT e.seq, e.receiver, e.axis, e.bank, t.amp,
           CASE WHEN e.payload ? 'native' THEN t.a ELSE d.circuit END AS lane,
           CASE WHEN e.payload ? 'native' THEN t.b ELSE d.socket END AS tap
        FROM events e
        CROSS JOIN LATERAL jsonb_to_recordset(e.payload -> 'ticks') t(a text, b text, amp float8)
        LEFT JOIN LATERAL (
            SELECT circuit, socket FROM dictionary w
            WHERE w.firmware = e.firmware AND w.lead = t.a AND w.pin = t.b
              AND w.circuit IS NOT NULL AND NOT (e.payload ? 'native')
            LIMIT 1
        ) d ON true
    ), strata AS (
        SELECT seq, receiver, bank, axis, lane, tap, avg(amp) AS v, count(*) AS n
        FROM decoded WHERE lane IS NOT NULL GROUP BY 1, 2, 3, 4, 5, 6
        UNION ALL
        SELECT seq, receiver, bank, axis, lane, NULL::text, avg(amp), count(*)
        FROM decoded WHERE lane IS NOT NULL GROUP BY 1, 2, 3, 4, 5
        UNION ALL
        SELECT seq, receiver, bank, axis, NULL::text, NULL::text, avg(amp), count(*)
        FROM decoded GROUP BY 1, 2, 3, 4
    )
    SELECT bank AS channel, receiver, axis, lane, tap, grouping(bank, receiver, tap) AS mask,
           round(avg(v)::numeric, 6) AS av, sum(n) AS ns, count(DISTINCT seq) AS pulses,
           count(DISTINCT receiver) AS recvs, count(DISTINCT seq) FILTER (WHERE v < 6) AS lo,
           count(DISTINCT seq) FILTER (WHERE v >= 12) AS hi
    FROM strata GROUP BY GROUPING SETS ((bank, receiver, axis, lane, tap), (bank, axis, lane, tap))
    $query$;
    extra_pred text;
BEGIN
    FOREACH sc IN ARRAY ARRAY['scan_share', 'pk_point_reads'] LOOP
        IF sc = 'pk_point_reads' THEN
            PERFORM set_config('random_page_cost', '1.1', true);
            extra_pred := 'AND b.active';
        ELSE
            PERFORM set_config('random_page_cost', '4.0', true);
            extra_pred := '';
        END IF;

        SET LOCAL sift.enable_agg = off;
        SET LOCAL sift.enable_scan = off;
        SET LOCAL sift.enable_col_scan = off;
        EXECUTE 'CREATE TEMP TABLE reference AS ' || format(base_q, extra_pred, 'NOT');

        SET LOCAL sift.enable_agg = on;
        SET LOCAL sift.enable_scan = on;
        SET LOCAL sift.enable_col_scan = on;
        FOREACH variant IN ARRAY ARRAY['inline', 'shared'] LOOP
            EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE actual AS ' ||
                format(base_q, extra_pred, CASE WHEN variant = 'inline' THEN 'NOT' ELSE '' END) INTO plan;
            INSERT INTO pos_checks
            SELECT sc, variant, (SELECT count(*) FROM actual),
                   (SELECT count(*) FROM ((TABLE actual EXCEPT ALL TABLE reference)
                      UNION ALL (TABLE reference EXCEPT ALL TABLE actual)) delta),
                   count(*) FILTER (WHERE node->>'Index Name' = 'bursts_pkey'),
                   coalesce(sum((node->>'Actual Loops')::int) FILTER (WHERE node->>'Index Name' = 'bursts_pkey'), 0),
                   coalesce(sum((node->>'Actual Loops')::int) FILTER (WHERE node->>'Relation Name' = 'dictionary'), 0),
                   count(*) FILTER (WHERE node->>'Node Type' = 'CTE Scan' AND node->>'CTE Name' = 'decoded'),
                   (plan->0->'Plan'->>'Temp Written Blocks')::int
            FROM jsonb_path_query(plan, 'strict $.** ? (@."Actual Loops" > 0)') node;
            DROP TABLE actual;
        END LOOP;
        DROP TABLE reference;
    END LOOP;
END
$run$;

SELECT scenario, variant, rows_out, diff, pk_plans, pk_probes, dict_probes, shared_cte, writes
FROM pos_checks ORDER BY scenario, variant;

DO $$
BEGIN
    IF EXISTS (SELECT FROM pos_checks WHERE rows_out = 0 OR diff <> 0 OR writes <> 0 OR shared_cte <> 3) THEN
        RAISE EXCEPTION 'Positive sharing cases must match native results and share decoded across all 3 readers';
    END IF;
    IF EXISTS (
        SELECT FROM pos_checks a JOIN pos_checks b USING (scenario)
        WHERE a.variant = 'inline' AND b.variant = 'shared'
          AND (a.pk_plans > b.pk_plans OR a.pk_probes > b.pk_probes OR a.dict_probes > b.dict_probes)
    ) THEN
        RAISE EXCEPTION 'NOT MATERIALIZED lateral producer repeated lookups instead of sharing';
    END IF;
END
$$;

-- Negative controls: small inputs, highly selective reader filters, volatile, FOR UPDATE, RLS, raising boundary
CREATE TEMP TABLE small_dim (k int PRIMARY KEY, label text);
INSERT INTO small_dim SELECT i, 'l' || i FROM generate_series(1, 32) i;
CREATE TEMP TABLE small_fact (seq int PRIMARY KEY, grp int, payload jsonb NOT NULL);
INSERT INTO small_fact
SELECT i, i % 4, jsonb_build_object('ticks', jsonb_build_array(jsonb_build_object('k', 1 + i % 32, 'v', i % 10)))
FROM generate_series(1, 64) i;
CREATE INDEX small_fact_col ON small_fact USING sift_col (seq, grp, payload)
WITH (paths = 'payload.ticks[]{k int4, v int4}');
VACUUM (FREEZE, ANALYZE) small_fact, small_dim;

CREATE TEMP TABLE rls_fact (seq int PRIMARY KEY, grp int, payload jsonb NOT NULL);
INSERT INTO rls_fact SELECT seq, grp, payload FROM small_fact;
CREATE INDEX rls_fact_col ON rls_fact USING sift_col (seq, grp, payload)
WITH (paths = 'payload.ticks[]{k int4, v int4}');
ALTER TABLE rls_fact ENABLE ROW LEVEL SECURITY;
ALTER TABLE rls_fact FORCE ROW LEVEL SECURITY;
CREATE POLICY rls_fact_open ON rls_fact USING (seq > 0);
VACUUM (FREEZE, ANALYZE) rls_fact;

CREATE TEMP SEQUENCE tick_seq;

CREATE TEMP TABLE neg_cases (name text PRIMARY KEY, expect_inlined boolean, stmt text);
INSERT INTO neg_cases VALUES
    ('small_inlined', true, $q$
        WITH ids AS MATERIALIZED (SELECT seq FROM small_fact WHERE seq <= 8),
        decoded AS NOT MATERIALIZED (
            SELECT f.seq, f.grp, d.label, t.v
            FROM small_fact f JOIN ids ON ids.seq = f.seq
            CROSS JOIN LATERAL jsonb_to_recordset(f.payload -> 'ticks') t(k int, v int)
            LEFT JOIN small_dim d ON d.k = t.k
        )
        SELECT grp, label, sum(v) AS total FROM decoded WHERE label IS NOT NULL GROUP BY 1, 2
        UNION ALL
        SELECT grp, NULL::text, sum(v) FROM decoded GROUP BY 1
    $q$),
    ('small_sift_onepass', true, $q$
        WITH decoded AS NOT MATERIALIZED (
            SELECT f.seq, f.grp, d.label, t.v
            FROM small_fact f
            CROSS JOIN LATERAL jsonb_to_recordset(f.payload -> 'ticks') t(k int, v int)
            LEFT JOIN small_dim d ON d.k = t.k
        )
        SELECT grp, label, sum(v) AS total FROM decoded WHERE label IS NOT NULL GROUP BY 1, 2
        UNION ALL
        SELECT grp, NULL::text, sum(v) FROM decoded GROUP BY 1
    $q$),
    ('selective_disjoint', true, $q$
        WITH decoded AS NOT MATERIALIZED (
            SELECT b.seq, b.receiver, t.amp, d.circuit AS lane
            FROM bursts b
            JOIN receivers r ON r.id = b.receiver
            CROSS JOIN LATERAL jsonb_to_recordset(b.payload -> 'ticks') t(a text, b text, amp float8)
            LEFT JOIN dictionary d ON d.firmware = r.firmware AND d.lead = t.a AND d.pin = t.b
            WHERE jsonb_typeof(b.payload -> 'ticks') = 'array'
        )
        SELECT seq, lane, sum(amp) AS s FROM decoded WHERE seq = 1 GROUP BY 1, 2
        UNION ALL
        SELECT seq, lane, sum(amp) FROM decoded WHERE seq = 2 GROUP BY 1, 2
        UNION ALL
        SELECT seq, lane, sum(amp) FROM decoded WHERE seq = 3 GROUP BY 1, 2
    $q$),
    ('volatile_refused', false, $q$
        WITH decoded AS NOT MATERIALIZED (
            SELECT f.seq, nextval('tick_seq') AS tok, t.v
            FROM small_fact f
            CROSS JOIN LATERAL jsonb_to_recordset(f.payload -> 'ticks') t(k int, v int)
            WHERE f.seq <= 4
        )
        SELECT seq, sum(tok + v) AS s FROM decoded GROUP BY seq
        UNION ALL
        SELECT seq, count(*) FROM decoded GROUP BY seq
    $q$),
    ('for_update_refused', false, $q$
        WITH decoded AS NOT MATERIALIZED (
            SELECT f.seq, f.grp, t.v
            FROM small_fact f
            CROSS JOIN LATERAL jsonb_to_recordset(f.payload -> 'ticks') t(k int, v int)
            WHERE f.seq <= 8
            FOR UPDATE OF f
        )
        SELECT grp, sum(v) AS s FROM decoded GROUP BY grp
        UNION ALL
        SELECT grp, count(*) FROM decoded GROUP BY grp
    $q$),
    ('rls_refused', true, $q$
        WITH ids AS MATERIALIZED (SELECT seq FROM rls_fact WHERE seq <= 32),
        decoded AS NOT MATERIALIZED (
            SELECT f.seq, f.grp, d.label, t.v
            FROM rls_fact f JOIN ids ON ids.seq = f.seq
            CROSS JOIN LATERAL jsonb_to_recordset(f.payload -> 'ticks') t(k int, v int)
            LEFT JOIN small_dim d ON d.k = t.k
        )
        SELECT grp, label, sum(v) AS s FROM decoded WHERE label IS NOT NULL GROUP BY 1, 2
        UNION ALL
        SELECT grp, NULL::text, sum(v) FROM decoded GROUP BY 1
    $q$);

DO $neg$
DECLARE
    c neg_cases;
    native_plan jsonb;
    plan jsonb;
    diff int;
    native_cte int;
    shared_cte int;
BEGIN
    PERFORM set_config('random_page_cost', '1.1', true);
    FOR c IN SELECT * FROM neg_cases ORDER BY name LOOP
        SET LOCAL sift.enable_agg = off;
        SET LOCAL sift.enable_scan = off;
        SET LOCAL sift.enable_col_scan = off;
        ALTER SEQUENCE tick_seq RESTART;
        EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE native AS ' || c.stmt INTO native_plan;

        SET LOCAL sift.enable_agg = on;
        SET LOCAL sift.enable_scan = on;
        SET LOCAL sift.enable_col_scan = on;
        ALTER SEQUENCE tick_seq RESTART;
        EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE observed AS ' || c.stmt INTO plan;

        SELECT count(*) INTO diff FROM ((TABLE native EXCEPT ALL TABLE observed)
                                  UNION ALL (TABLE observed EXCEPT ALL TABLE native)) d;
        SELECT count(*) INTO native_cte
        FROM jsonb_path_query(native_plan, 'strict $.** ? (@."Node Type" == "CTE Scan" && @."CTE Name" == "decoded")');
        SELECT count(*) INTO shared_cte
        FROM jsonb_path_query(plan, 'strict $.** ? (@."Node Type" == "CTE Scan" && @."CTE Name" == "decoded")');

        IF diff <> 0 THEN
            RAISE EXCEPTION 'Negative case % differed from native (% rows)', c.name, diff;
        END IF;
        IF shared_cte <> native_cte OR (c.expect_inlined AND shared_cte <> 0) THEN
            RAISE EXCEPTION 'Negative case % changed decoded CTE sharing (native=%, observed=%)',
                c.name, native_cte, shared_cte;
        END IF;
        DROP TABLE native, observed;
    END LOOP;
END
$neg$;

-- Raising boundary: malformed packet must raise 22023 ONLY when actually read
CREATE TEMP TABLE emitters (seq int PRIMARY KEY, packet jsonb NOT NULL, live boolean NOT NULL);
CREATE TEMP TABLE aliases (k int, label text, priority int, PRIMARY KEY (k, priority));
INSERT INTO aliases SELECT i, 'z' || i, 9 FROM generate_series(1, 31) i;
INSERT INTO aliases SELECT i, 'a' || i, 2 FROM generate_series(1, 31) i;
INSERT INTO emitters
SELECT i, jsonb_build_object('ticks', jsonb_build_array(
          jsonb_build_object('k', i % 37, 'v', i % 5),
          jsonb_build_object('k', (i + 1) % 37, 'v', i % 7))), true
FROM generate_series(1, 4096) i;
INSERT INTO emitters VALUES (0, '{"ticks":42}', false);
CREATE INDEX emit_col ON emitters USING sift_col (seq, live, packet)
WITH (paths = 'packet.ticks[]{k int4, v int4}');
VACUUM (FREEZE, ANALYZE) emitters, aliases;

DO $bnd$
DECLARE
    sql text := $q$
    WITH packets AS MATERIALIZED (SELECT seq FROM emitters GROUP BY seq HAVING count(*) > 0),
    readouts AS NOT MATERIALIZED (
        SELECT e.seq, e.live, a.label, t.v
        FROM emitters e CROSS JOIN LATERAL jsonb_to_recordset(e.packet -> 'ticks') t(k int, v int)
        LEFT JOIN LATERAL (
            SELECT label FROM aliases WHERE k = t.k ORDER BY priority DESC LIMIT 1
        ) a ON true
        WHERE e.seq IN (SELECT seq FROM packets)
    )
    SELECT seq, label, sum(v) AS n FROM readouts WHERE live AND label IS NOT NULL GROUP BY seq, label
    UNION ALL
    SELECT seq, NULL::text, sum(v) FROM readouts WHERE live GROUP BY seq
    UNION ALL
    SELECT seq, NULL::text, count(*) FROM readouts WHERE live AND label IS NULL GROUP BY seq
    $q$;
    accelerated boolean;
    err text;
    n int;
    diff int;
BEGIN
    FOREACH accelerated IN ARRAY ARRAY[false, true] LOOP
        PERFORM set_config('sift.enable_agg', accelerated::text, true);
        PERFORM set_config('sift.enable_scan', accelerated::text, true);
        PERFORM set_config('sift.enable_col_scan', accelerated::text, true);
        EXECUTE 'CREATE TEMP TABLE ' || CASE WHEN accelerated THEN 'observed' ELSE 'native' END || ' AS ' || sql;
        err := NULL;
        BEGIN
            EXECUTE replace(sql, 'WHERE live GROUP BY', 'WHERE true GROUP BY');
        EXCEPTION WHEN invalid_parameter_value THEN
            err := SQLSTATE;
        END;
        IF err IS DISTINCT FROM '22023' THEN
            RAISE EXCEPTION 'Expose the malformed packet only when requested';
        END IF;
    END LOOP;
    SELECT count(*) INTO n FROM observed WHERE label LIKE 'z%';
    SELECT count(*) INTO diff FROM ((TABLE native EXCEPT ALL TABLE observed)
                             UNION ALL (TABLE observed EXCEPT ALL TABLE native)) delta;
    IF n = 0 OR diff <> 0 OR EXISTS (SELECT FROM observed WHERE label LIKE 'a%') THEN
        RAISE EXCEPTION 'Preserve ordered first-match semantics, missing keys and duplicate rows';
    END IF;
    DROP TABLE native, observed;
END
$bnd$;

DROP TABLE emitters, aliases, neg_cases, rls_fact, small_fact, small_dim, pos_checks, bursts, dictionary, receivers;
DROP SEQUENCE tick_seq;
RESET sift.async_maintenance;
\if :needs_extension
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
RESET max_parallel_workers_per_gather;
RESET max_parallel_maintenance_workers;
RESET work_mem;
RESET hash_mem_multiplier;
RESET jit;
RESET timezone;
