-- Consumer-proven GROUPING SETS pruning across CTE chains, subqueries, and
-- partition-preserving windows, with positive and negative soundness controls.
SET client_min_messages = error;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname = 'pg_sift') AS needs_extension \gset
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
SET work_mem = '2MB';
SET hash_mem_multiplier = 2;

CREATE TEMP TABLE receivers (id int PRIMARY KEY, firmware text NOT NULL);
CREATE TEMP TABLE dictionary (
    id int PRIMARY KEY, firmware text, lead text, pin text, circuit text, socket text,
    UNIQUE (firmware, lead, pin)
);
CREATE TEMP TABLE bursts (
    seq int PRIMARY KEY, receiver int NOT NULL, stamp date NOT NULL, payload jsonb NOT NULL
);
INSERT INTO receivers SELECT i, 'v' || i % 2 FROM generate_series(1, 6) i;
INSERT INTO dictionary
SELECT 3 * j + i, 'v' || j, 'w' || i, 'p' || i, 'c' || j, 's' || i
FROM generate_series(0, 1) j CROSS JOIN generate_series(1, 3) i;
INSERT INTO bursts
SELECT i, 1 + i % 6, DATE '2011-03-01' + (i / 6) % 92,
       jsonb_build_object('ticks', jsonb_build_array(
           jsonb_build_object('a', 'w' || (1 + i % 3), 'b', 'p' || (1 + i % 3), 'amp', i % 17),
           jsonb_build_object('a', 'w2', 'b', 'p2', 'amp', 2 + i % 19)
       )) || CASE WHEN i % 13 = 0 THEN '{"native":true}'::jsonb ELSE '{}'::jsonb END
FROM generate_series(0, 4607) i;

CREATE INDEX recv_log ON receivers USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX wire_log ON dictionary USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX burst_col ON bursts USING sift_col (seq, receiver, stamp, payload)
WITH (key_order = 'receiver, stamp', paths = 'payload.native astext, payload.ticks[]{a astext, b astext, amp float8}', preagg = 'off');
CREATE INDEX mapped ON bursts USING sift_preagg (receiver, date_trunc('month', stamp::timestamp))
WITH (base = 'burst_col', unnest = 'payload.ticks', dims = 'circuit, socket',
      measures = 'avg(amp), count(amp), per_fact', granularity = 'part',
      list_lookup = 'receiver -> receivers(id, firmware) | dictionary(firmware, lead=a, pin=b) -> (circuit, socket) where circuit IS NOT NULL bypass payload.native');
VACUUM (FREEZE, ANALYZE) bursts, dictionary, receivers;

CREATE TEMP TABLE allowed_banks (bank text PRIMARY KEY);
INSERT INTO allowed_banks VALUES ('u'), ('v');

-- Helper: run query against native PG (sift off) and Sift (sift on), verify exact parity,
-- and inspect Sift Two-Level Aggregate grouping-set count and temp spill status.
CREATE FUNCTION pg_temp.verify_two_level(
    label   text,
    q       text
) RETURNS TABLE (
    case_name  text,
    parity     boolean,
    rows_out   bigint,
    gset_count int,
    zero_temp  boolean
) LANGUAGE plpgsql AS $$
DECLARE
    plan jsonb;
    node jsonb;
    diff bigint;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE ref_out AS ' || q INTO plan;
    IF jsonb_path_exists(plan, 'strict $.** ? (@."Custom Plan Provider" like_regex "^Sift")') THEN
        RAISE EXCEPTION 'unexpected accelerated reference for %', label;
    END IF;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE got_out AS ' || q INTO plan;
    node := jsonb_path_query_first(plan,
        'strict $.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate" && @."Actual Loops" > 0)');
    IF node IS NULL THEN
        RAISE EXCEPTION 'missing Sift Two-Level Aggregate for %', label;
    END IF;

    SELECT count(*) INTO diff
    FROM ((TABLE got_out EXCEPT ALL TABLE ref_out) UNION ALL (TABLE ref_out EXCEPT ALL TABLE got_out)) d;

    case_name  := label;
    parity     := (diff = 0);
    SELECT count(*) INTO rows_out FROM got_out;
    gset_count := jsonb_array_length(node->'Grouping Sets');
    zero_temp  := (coalesce((node->>'Temp Written Blocks')::int, 0) = 0);

    DROP TABLE ref_out, got_out;
    RETURN NEXT;
END
$$;

-- Base CTE prefix for 4-mask two-level rollup scenarios
CREATE FUNCTION pg_temp.rollup_query(
    win_part    text,
    cte_mat     text,
    outer_sql   text,
    extra_sel   text DEFAULT '',
    prod_suffix text DEFAULT ''
) RETURNS text LANGUAGE sql AS $$
    SELECT format($q$
        WITH mux AS NOT MATERIALIZED (
            SELECT id, firmware, 'u'::text AS bank FROM receivers WHERE id < 5
            UNION ALL
            SELECT id, firmware, 'v'::text FROM receivers WHERE id > 3
        ), events AS NOT MATERIALIZED (
            SELECT b.seq, b.receiver, b.payload, r.firmware, r.bank, date_trunc('month', b.stamp::timestamp)::date AS axis
            FROM bursts b JOIN mux r ON r.id = b.receiver
            WHERE b.stamp BETWEEN '2011-03-01' AND '2011-05-31'
        ), decoded AS NOT MATERIALIZED (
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
        ), grouped AS (
            SELECT bank, receiver, axis, lane, tap, round(avg(v)::numeric, 6) AS av, sum(n) AS ns,
                   count(DISTINCT seq) AS pulses, count(DISTINCT receiver) AS recvs,
                   count(DISTINCT seq) FILTER (WHERE v < 6) AS lo,
                   count(DISTINCT seq) FILTER (WHERE v >= 12) AS hi%s
            FROM strata
            GROUP BY GROUPING SETS ((bank,receiver,axis,lane,tap),(bank,axis,lane,tap),(receiver,axis,lane,tap),(axis,lane,tap))
            %s
        ), delayed AS %s (
            SELECT *, lag(pulses) OVER (PARTITION BY %s ORDER BY axis, bank NULLS FIRST) AS previous_pulses
            FROM grouped
        )
        %s
    $q$, extra_sel, prod_suffix, cte_mat, win_part, outer_sql);
$$;

-- 1) Positive: MATERIALIZED CTE + partition-preserving window + UNION ALL strict readers (bank = 'u' / bank = 'v')
--    Prunes 4 grouping sets -> 2 grouping sets and eliminates temp spills (zero_temp = true).
SELECT * FROM pg_temp.verify_two_level(
    'pos_mat_union_eq',
    pg_temp.rollup_query(
        'bank, receiver, lane, tap',
        'MATERIALIZED',
        'SELECT * FROM delayed WHERE bank = ''u'' UNION ALL SELECT * FROM delayed WHERE bank = ''v'''
    )
);

-- 2) Positive: MATERIALIZED CTE + IS NOT NULL + INNER JOIN strict readers
SELECT * FROM pg_temp.verify_two_level(
    'pos_mat_notnull_join',
    pg_temp.rollup_query(
        'bank, receiver, lane, tap',
        'MATERIALIZED',
        'SELECT d.* FROM delayed d WHERE d.bank IS NOT NULL UNION ALL SELECT d.* FROM delayed d JOIN allowed_banks ab ON ab.bank = d.bank'
    )
);

-- 3) Positive: NOT MATERIALIZED CTE + partition-preserving window + IN (...) reader
SELECT * FROM pg_temp.verify_two_level(
    'pos_notmat_in',
    pg_temp.rollup_query(
        'bank, receiver, lane, tap',
        'NOT MATERIALIZED',
        'SELECT * FROM delayed WHERE bank IN (''u'', ''v'')'
    )
);

-- 4) Negative (nullable reader): one reader filters bank = 'u', second reads totals (bank IS NULL) -> MUST NOT prune
SELECT * FROM pg_temp.verify_two_level(
    'neg_reads_totals',
    pg_temp.rollup_query(
        'bank, receiver, lane, tap',
        'MATERIALIZED',
        'SELECT * FROM delayed WHERE bank = ''u'' UNION ALL SELECT * FROM delayed WHERE bank IS NULL'
    )
);

-- 5) Negative (non-preserving window): lag omits bank from PARTITION BY -> MUST NOT prune
SELECT * FROM pg_temp.verify_two_level(
    'neg_cross_bank_window',
    pg_temp.rollup_query(
        'receiver, lane, tap',
        'MATERIALIZED',
        'SELECT * FROM delayed WHERE bank = ''u'' UNION ALL SELECT * FROM delayed WHERE bank = ''v'''
    )
);

-- 6) Negative (genuine overlapping totals): unfiltered reader observes both detailed and total rows -> MUST NOT prune
SELECT * FROM pg_temp.verify_two_level(
    'neg_unfiltered_totals',
    pg_temp.rollup_query(
        'bank, receiver, lane, tap',
        'MATERIALIZED',
        'SELECT * FROM delayed'
    )
);

-- 7) Negative (LIMIT on producer): LIMIT counts NULL-bank rows before consumer filters -> MUST NOT prune
SELECT * FROM pg_temp.verify_two_level(
    'neg_producer_limit',
    pg_temp.rollup_query(
        'bank, receiver, lane, tap',
        'MATERIALIZED',
        'SELECT * FROM delayed WHERE bank = ''u'' UNION ALL SELECT * FROM delayed WHERE bank = ''v''',
        '',
        'ORDER BY bank NULLS FIRST, receiver, axis, lane, tap LIMIT 500'
    )
);

-- 8) Negative (raising expression on producer): 1 / count(*) may raise -> MUST NOT prune
SELECT * FROM pg_temp.verify_two_level(
    'neg_producer_raising',
    pg_temp.rollup_query(
        'bank, receiver, lane, tap',
        'MATERIALIZED',
        'SELECT * FROM delayed WHERE bank = ''u'' UNION ALL SELECT * FROM delayed WHERE bank = ''v''',
        ', 1 / count(*) AS inv_cnt'
    )
);

-- 8b) Positive (safe HAVING count(*) > 0): prunes 4 -> 2 sets, zero_temp = true
SELECT * FROM pg_temp.verify_two_level(
    'pos_having_count',
    pg_temp.rollup_query(
        'bank, receiver, lane, tap',
        'MATERIALIZED',
        'SELECT * FROM delayed WHERE bank = ''u'' UNION ALL SELECT * FROM delayed WHERE bank = ''v''',
        '',
        'HAVING count(*) > 0'
    )
);

-- 8c) Positive (safe HAVING with GROUPING(receiver)): prunes 4 -> 2 sets, zero_temp = true
SELECT * FROM pg_temp.verify_two_level(
    'pos_having_grouping',
    pg_temp.rollup_query(
        'bank, receiver, lane, tap',
        'MATERIALIZED',
        'SELECT * FROM delayed WHERE bank = ''u'' UNION ALL SELECT * FROM delayed WHERE bank = ''v''',
        '',
        'HAVING bank <> ''x'' OR GROUPING(receiver) > 0'
    )
);

-- 8d) Positive (safe HAVING with GROUPING(receiver) rejecting retained groups): 144 rows, prunes 4 -> 2 sets, zero_temp = true
SELECT * FROM pg_temp.verify_two_level(
    'pos_having_selected',
    pg_temp.rollup_query(
        'bank, receiver, lane, tap',
        'MATERIALIZED',
        'SELECT * FROM delayed WHERE bank = ''u'' UNION ALL SELECT * FROM delayed WHERE bank = ''v''',
        '',
        'HAVING bank <> ''u'' OR GROUPING(receiver) > 0'
    )
);

-- 8e) Negative (volatile HAVING): random() >= 0 -> MUST NOT prune
SELECT * FROM pg_temp.verify_two_level(
    'neg_having_volatile',
    pg_temp.rollup_query(
        'bank, receiver, lane, tap',
        'MATERIALIZED',
        'SELECT * FROM delayed WHERE bank = ''u'' UNION ALL SELECT * FROM delayed WHERE bank = ''v''',
        '',
        'HAVING random() >= 0'
    )
);

-- 8f) Negative (HAVING + nullable reader): reads totals -> MUST NOT prune
SELECT * FROM pg_temp.verify_two_level(
    'neg_having_reads_totals',
    pg_temp.rollup_query(
        'bank, receiver, lane, tap',
        'MATERIALIZED',
        'SELECT * FROM delayed WHERE bank = ''u'' UNION ALL SELECT * FROM delayed WHERE bank IS NULL',
        '',
        'HAVING bank <> ''x'' OR GROUPING(receiver) > 0'
    )
);

-- 8g) Negative (HAVING + cross-bank window): non-preserving window -> MUST NOT prune
SELECT * FROM pg_temp.verify_two_level(
    'neg_having_cross_bank',
    pg_temp.rollup_query(
        'receiver, lane, tap',
        'MATERIALIZED',
        'SELECT * FROM delayed WHERE bank = ''u'' UNION ALL SELECT * FROM delayed WHERE bank = ''v''',
        '',
        'HAVING bank <> ''x'' OR GROUPING(receiver) > 0'
    )
);

-- 8h) Positive (passthrough bounded lagged count float8 ratio in JSON): prunes 4 -> 2 sets, zero_temp = true
SELECT * FROM pg_temp.verify_two_level(
    'pos_passthru_guarded_float',
    pg_temp.rollup_query(
        'bank, receiver, lane, tap',
        'MATERIALIZED',
        $outer$
        , padded AS MATERIALIZED (
            SELECT d.*,
                   json_build_object(
                       'sample', json_build_object('n', previous_pulses),
                       'gain', json_build_object('n', 100 * ((pulses::float8 / nullif(previous_pulses::float8, 0)) - 1))
                   )::text AS packet
            FROM delayed d
        )
        SELECT * FROM padded WHERE bank = 'u'
        UNION ALL
        SELECT * FROM padded WHERE bank = 'v'
        $outer$
    )
);

-- 8i) Positive (grouped bounded numeric ratio over filtered DISTINCT count in JSON): prunes 4 -> 2 sets, zero_temp = true
SELECT * FROM pg_temp.verify_two_level(
    'pos_grouped_ratio_numeric',
    pg_temp.rollup_query(
        'bank, receiver, lane, tap',
        'MATERIALIZED',
        'SELECT * FROM delayed WHERE bank = ''u'' UNION ALL SELECT * FROM delayed WHERE bank = ''v''',
        $sel$, json_build_object('low', 100.0 * (count(DISTINCT seq) FILTER (WHERE v < 6)) / nullif(count(DISTINCT seq), 0))::text AS packet$sel$
    )
);

-- 8j) Positive (grouped bounded float8 ratio over filtered DISTINCT count in JSON): prunes 4 -> 2 sets, zero_temp = true
SELECT * FROM pg_temp.verify_two_level(
    'pos_grouped_ratio_float',
    pg_temp.rollup_query(
        'bank, receiver, lane, tap',
        'MATERIALIZED',
        'SELECT * FROM delayed WHERE bank = ''u'' UNION ALL SELECT * FROM delayed WHERE bank = ''v''',
        $sel$, json_build_object('low', 100::float8 * (count(DISTINCT seq) FILTER (WHERE v < 6)) / nullif(count(DISTINCT seq), 0))::text AS packet$sel$
    )
);

-- 8k) Negative (narrowing sum(n)::int cast in producer): may overflow -> MUST NOT prune
SELECT * FROM pg_temp.verify_two_level(
    'neg_narrow_sum',
    pg_temp.rollup_query(
        'bank, receiver, lane, tap',
        'MATERIALIZED',
        'SELECT * FROM delayed WHERE bank = ''u'' UNION ALL SELECT * FROM delayed WHERE bank = ''v''',
        ', sum(n)::int AS narrow_ns'
    )
);

-- Direct single-table / subquery / COALESCE / GROUPING() / OVER () / volatile / raising controls
CREATE TEMP TABLE telemetry (
    bank text,
    node int,
    slot int,
    val  int
);
INSERT INTO telemetry
SELECT CASE WHEN i % 3 = 0 THEN 'u' WHEN i % 3 = 1 THEN 'v' ELSE NULL END,
       i % 4,
       i % 5,
       1 + (i % 10)
FROM generate_series(1, 240) AS t(i);
CREATE INDEX telemetry_col ON telemetry USING sift_col (bank, node, slot, val) WITH (preagg = 'off');
VACUUM (FREEZE, ANALYZE) telemetry;

CREATE FUNCTION pg_temp.verify_parity(label text, q text)
RETURNS TABLE (case_name text, parity boolean, rows_out bigint)
LANGUAGE plpgsql AS $$
DECLARE
    diff bigint;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE ref_p AS ' || q;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'CREATE TEMP TABLE got_p AS ' || q;

    SELECT count(*) INTO diff
    FROM ((TABLE got_p EXCEPT ALL TABLE ref_p) UNION ALL (TABLE ref_p EXCEPT ALL TABLE got_p)) d;

    case_name := label;
    parity := (diff = 0);
    SELECT count(*) INTO rows_out FROM got_p;
    DROP TABLE ref_p, got_p;
    RETURN NEXT;
END
$$;

-- 9) Positive: subquery producer with GROUPING SETS + PARTITION BY bank window + WHERE bank IS NOT NULL
SELECT * FROM pg_temp.verify_parity(
    'pos_subquery_window',
    $q$
    SELECT * FROM (
        SELECT bank, node, count(*) AS cnt,
               lag(count(*)) OVER (PARTITION BY bank ORDER BY node) AS prev_cnt
        FROM telemetry
        GROUP BY GROUPING SETS ((bank, node), (bank), (node), ())
    ) s
    WHERE s.bank IS NOT NULL
    $q$
);

-- 10) Negative: COALESCE(bank, 'ALL') maps NULL grouping key to non-NULL -> MUST NOT prune
SELECT * FROM pg_temp.verify_parity(
    'neg_coalesce_label',
    $q$
    WITH g AS MATERIALIZED (
        SELECT COALESCE(bank, 'ALL') AS bank_lbl, node, count(*) AS cnt
        FROM telemetry
        GROUP BY GROUPING SETS ((bank, node), (node), ())
    )
    SELECT * FROM g WHERE bank_lbl IS NOT NULL
    $q$
);

-- 11) Negative: CASE WHEN GROUPING(bank) = 1 THEN 'ALL' ELSE bank END -> MUST NOT prune
SELECT * FROM pg_temp.verify_parity(
    'neg_grouping_case',
    $q$
    WITH g AS MATERIALIZED (
        SELECT CASE WHEN GROUPING(bank) = 1 THEN 'ALL' ELSE bank END AS bank_lbl,
               node, count(*) AS cnt
        FROM telemetry
        GROUP BY GROUPING SETS ((bank, node), (node), ())
    )
    SELECT * FROM g WHERE bank_lbl IS NOT NULL
    $q$
);

-- 12) Negative: empty PARTITION BY (OVER ()) window -> MUST NOT prune
SELECT * FROM pg_temp.verify_parity(
    'neg_over_empty',
    $q$
    WITH g AS MATERIALIZED (
        SELECT bank, node, count(*) AS cnt,
               sum(count(*)) OVER () AS grand_sum
        FROM telemetry
        GROUP BY GROUPING SETS ((bank, node), (node), ())
    )
    SELECT * FROM g WHERE bank IS NOT NULL
    $q$
);

-- 13) Negative: raising expression on omitted grouping set MUST still raise (division by zero)
DO $$
DECLARE
    raised boolean := false;
BEGIN
    BEGIN
        PERFORM * FROM (
            WITH g AS MATERIALIZED (
                SELECT bank, node,
                       CASE WHEN bank IS NULL THEN 1 / (count(*) - count(*)) ELSE count(*) END AS val
                FROM telemetry
                GROUP BY GROUPING SETS ((bank, node), (node))
            )
            SELECT * FROM g WHERE bank IS NOT NULL
        ) s;
    EXCEPTION WHEN division_by_zero THEN
        raised := true;
    END;
    IF NOT raised THEN
        RAISE EXCEPTION 'expected division_by_zero on omitted grouping set';
    END IF;
END
$$;

-- 14) Negative: volatile function in producer MUST NOT prune (must still be called for omitted sets)
CREATE TEMP SEQUENCE vol_seq;
DO $$
DECLARE
    ref_calls bigint;
    got_calls bigint;
BEGIN
    PERFORM setval('vol_seq', 1, false);
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    PERFORM count(*) FROM (
        WITH g AS MATERIALIZED (
            SELECT bank, node, nextval('vol_seq') AS seq_no, count(*) AS cnt
            FROM telemetry
            GROUP BY GROUPING SETS ((bank, node), (node), ())
        )
        SELECT * FROM g WHERE bank IS NOT NULL
    ) s;
    ref_calls := currval('vol_seq');

    PERFORM setval('vol_seq', 1, false);
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    PERFORM count(*) FROM (
        WITH g AS MATERIALIZED (
            SELECT bank, node, nextval('vol_seq') AS seq_no, count(*) AS cnt
            FROM telemetry
            GROUP BY GROUPING SETS ((bank, node), (node), ())
        )
        SELECT * FROM g WHERE bank IS NOT NULL
    ) s;
    got_calls := currval('vol_seq');

    IF ref_calls IS DISTINCT FROM got_calls THEN
        RAISE EXCEPTION 'volatile call count mismatch: ref=% got=%', ref_calls, got_calls;
    END IF;
END
$$;

-- 15) Positive (1-set with GROUPING() preserved): pruning ((bank, node), (node), ()) -> ((bank, node))
SELECT * FROM pg_temp.verify_parity(
    'pos_1set_having_grouping',
    $q$
    WITH g AS MATERIALIZED (
        SELECT bank, node, count(*) AS cnt
        FROM telemetry
        GROUP BY GROUPING SETS ((bank, node), (node), ())
        HAVING bank <> 'x' OR GROUPING(node) > 0
    )
    SELECT * FROM g WHERE bank IS NOT NULL
    $q$
);

-- 16) Positive (targetlist GROUPING() with raw demanded key): prunes ((bank, node), (bank), (node), ()) -> ((bank, node), (bank))
SELECT * FROM pg_temp.verify_parity(
    'pos_tlist_grouping',
    $q$
    WITH g AS MATERIALIZED (
        SELECT bank, node, GROUPING(node) AS g_node, count(*) AS cnt
        FROM telemetry
        GROUP BY GROUPING SETS ((bank, node), (bank), (node), ())
    )
    SELECT * FROM g WHERE bank IS NOT NULL
    $q$
);

-- 17) Negative (disjoint grouping sets): pruning ((bank), (node), ()) -> ((bank)) would drop node from all sets -> MUST NOT prune
SELECT * FROM pg_temp.verify_parity(
    'neg_disjoint_gsets',
    $q$
    WITH g AS MATERIALIZED (
        SELECT bank, node, GROUPING(node) AS g_node, count(*) AS cnt
        FROM telemetry
        GROUP BY GROUPING SETS ((bank), (node), ())
        HAVING bank <> 'x' OR GROUPING(node) > 0
    )
    SELECT * FROM g WHERE bank = 'u'
    $q$
);

-- 18) P0 safety controls: singleton 2->1 pruning (PG 18 RTE_GROUP varnullingrels) + nested LEFT JOIN ON raising/volatile
CREATE TEMP TABLE readouts (lane text, beam integer);
INSERT INTO readouts VALUES ('u', 4), ('v', 5);
CREATE INDEX readouts_col ON readouts USING sift_col (lane, beam) WITH (preagg = 'off');
VACUUM ANALYZE readouts;
CREATE TEMP TABLE safety_outcomes (
    label text, enabled boolean, state text, rows_out int, visits bigint
);

DO $$
DECLARE
    joined text := $q$
        WITH grouped AS MATERIALIZED (
            SELECT lane, beam, sum(beam) AS total FROM readouts GROUP BY GROUPING SETS ((lane, beam), (lane), ())
        ), padded AS MATERIALIZED (
            SELECT d.*, b.n FROM grouped d LEFT JOIN (VALUES (1), (2)) b(n) ON %s AND b.n = 1
        )
        SELECT * FROM padded WHERE lane = 'u'
    $q$;
    cases text[][] := ARRAY[
        ARRAY['singleton', $q$
            WITH grouped AS MATERIALIZED (
                SELECT lane, sum(beam) AS total FROM readouts GROUP BY GROUPING SETS ((lane), ())
            )
            SELECT * FROM grouped WHERE lane = 'u'
        $q$],
        ARRAY['join_safe', format(joined, 'd.lane IS NOT NULL')],
        ARRAY['join_raises', format(joined, '1 / (d.lane IS NOT NULL)::int > 0')],
        ARRAY['join_volatile', format(joined, 'nextval(''vol_seq'') > 0')]
    ];
    i int;
    enabled boolean;
    res jsonb;
    st text;
BEGIN
    FOR i IN 1..array_length(cases, 1) LOOP
        FOREACH enabled IN ARRAY ARRAY[false, true] LOOP
            PERFORM set_config('sift.enable_agg', enabled::text, true);
            PERFORM set_config('sift.enable_scan', enabled::text, true);
            PERFORM set_config('sift.enable_col_scan', enabled::text, true);
            PERFORM setval('vol_seq', 1, false);
            res := NULL;
            st := '00000';
            BEGIN
                EXECUTE 'SELECT jsonb_agg(to_jsonb(v) ORDER BY to_jsonb(v)) FROM (' || cases[i][2] || ') v' INTO res;
            EXCEPTION WHEN OTHERS THEN
                st := SQLSTATE;
            END;
            INSERT INTO safety_outcomes
            SELECT cases[i][1], enabled, st, jsonb_array_length(res),
                   CASE WHEN is_called THEN last_value ELSE 0 END
            FROM vol_seq;
        END LOOP;
    END LOOP;
END
$$;

SELECT label, enabled, state, rows_out, visits
FROM safety_outcomes
ORDER BY label COLLATE "C", enabled;

-- 19) Error controls: unbounded float8 overflow, raising HAVING, and narrowing sum(bigint)::int overflow on omitted groups
CREATE TEMP TABLE extreme_inputs (bank text, epoch int, amp float8, n bigint);
INSERT INTO extreme_inputs VALUES
    ('u', 1, 1e-290, 1100000000),
    ('u', 2, 1e290, 1100000000),
    ('v', 1, 1e-290, 1100000000),
    ('v', 2, 1e290, 1100000000);

DO $$
DECLARE
    q text;
    st_off text;
    st_on text;
    rec record;
    acc boolean;
    cur text;
BEGIN
    FOR rec IN SELECT * FROM (VALUES
        ('float_guarded_div', $q$
            WITH grouped AS (
                SELECT bank, epoch, CASE WHEN bank IS NULL THEN max(amp) ELSE 1::float8 END AS level
                FROM extreme_inputs GROUP BY GROUPING SETS ((bank, epoch), (epoch))
            ), packets AS MATERIALIZED (
                SELECT bank, 100 * ((level / nullif(prior, 0)) - 1) AS gain FROM (
                    SELECT *, lag(level) OVER (PARTITION BY bank ORDER BY epoch) AS prior FROM grouped
                ) w
            )
            SELECT * FROM packets WHERE bank = 'u' UNION ALL SELECT * FROM packets WHERE bank = 'v'
        $q$, '22003'),
        ('float_mul_overflow', $q$
            WITH grouped AS (
                SELECT bank, epoch, CASE WHEN bank IS NULL THEN max(amp) ELSE 1::float8 END AS level
                FROM extreme_inputs GROUP BY GROUPING SETS ((bank, epoch), (epoch))
            ), packets AS MATERIALIZED (
                SELECT bank, level * 1e90::float8 AS gain FROM (
                    SELECT *, lag(level) OVER (PARTITION BY bank ORDER BY epoch) AS prior FROM grouped
                ) w
            )
            SELECT * FROM packets WHERE bank = 'u' UNION ALL SELECT * FROM packets WHERE bank = 'v'
        $q$, '22003'),
        ('having_div_zero', $q$
            WITH grouped AS (
                SELECT bank, epoch, count(*) AS cnt
                FROM extreme_inputs GROUP BY GROUPING SETS ((bank, epoch), (epoch))
                HAVING 1 / (1 - GROUPING(bank)) > 0
            ), packets AS MATERIALIZED (
                SELECT bank, cnt FROM grouped
            )
            SELECT * FROM packets WHERE bank = 'u' UNION ALL SELECT * FROM packets WHERE bank = 'v'
        $q$, '22012'),
        ('narrow_sum_overflow', $q$
            WITH grouped AS MATERIALIZED (
                SELECT bank, epoch, sum(n)::int AS amplitude
                FROM extreme_inputs GROUP BY GROUPING SETS ((bank, epoch), (bank), (epoch), ())
            )
            SELECT sum(amplitude) FROM grouped WHERE bank IN ('u', 'v')
        $q$, '22003')
    ) AS t(label, sql_text, expected) LOOP
        FOREACH acc IN ARRAY ARRAY[false, true] LOOP
            PERFORM set_config('sift.enable_agg', acc::text, true);
            PERFORM set_config('sift.enable_scan', acc::text, true);
            PERFORM set_config('sift.enable_col_scan', acc::text, true);
            cur := '00000';
            BEGIN
                EXECUTE rec.sql_text;
            EXCEPTION WHEN OTHERS THEN
                cur := SQLSTATE;
            END;
            IF acc THEN st_on := cur; ELSE st_off := cur; END IF;
        END LOOP;
        IF st_off <> rec.expected OR st_on <> st_off THEN
            RAISE EXCEPTION 'error control % failed: off=% on=% expected=%', rec.label, st_off, st_on, rec.expected;
        END IF;
    END LOOP;
END
$$;

DROP TABLE extreme_inputs, safety_outcomes, readouts;
DROP SEQUENCE vol_seq;
DROP FUNCTION pg_temp.verify_two_level(text, text);
DROP FUNCTION pg_temp.rollup_query(text, text, text, text, text);
DROP FUNCTION pg_temp.verify_parity(text, text);
DROP TABLE telemetry, allowed_banks, bursts, dictionary, receivers;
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
