-- Homogeneous same-key constant OR equality runs normalize into compact
-- = ANY(...) membership predicates before alternative copying and costing,
-- bounding planning memory and keeping Sift Aggregate on dense probes while
-- preserving NULL, reversed-operand, mixed-key/type, and error-order semantics.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.async_maintenance = off;
SET default_statistics_target = 300;

CREATE TEMP TABLE pulses (seq int PRIMARY KEY, bank int, lane int, volts int);
INSERT INTO pulses
SELECT i, CASE WHEN i % 509 <> 0 THEN i % 64 END, i % 100, CASE WHEN i % 31 <> 0 THEN i % 500 END
FROM generate_series(1, 16384) i;
CREATE INDEX pulse_col ON pulses USING sift_col (seq, bank, lane, volts) WITH (key_order = 'bank,seq');
VACUUM (FREEZE, ANALYZE) pulses;

BEGIN;
CREATE TEMP TABLE samples (
    label text,
    shape text,
    kib int NOT NULL,
    agg int,
    heap int,
    col int,
    records int,
    PRIMARY KEY (label, shape)
);

CREATE FUNCTION pg_temp.measure(tag text, original text, compact text DEFAULT NULL)
RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    kind text;
    dest text;
    j jsonb;
    cfg text;
    cmd text;
    records int;
BEGIN
    FOREACH kind IN ARRAY ARRAY['native', 'original', 'compact'] LOOP
        IF kind = 'compact' AND compact IS NULL THEN
            CONTINUE;
        END IF;
        dest := CASE WHEN kind = 'native' THEN 'expected' ELSE 'actual' END;
        cfg := CASE WHEN kind = 'native' THEN 'off' ELSE 'on' END;
        PERFORM set_config('sift.enable_agg', cfg, true),
                set_config('sift.enable_scan', cfg, true),
                set_config('sift.enable_col_scan', cfg, true);
        cmd := CASE WHEN kind = 'compact' THEN compact ELSE original END;
        EXECUTE 'EXPLAIN (ANALYZE, MEMORY, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE ' || dest || ' AS ' || cmd INTO j;
        EXECUTE 'SELECT count(*) FROM ' || dest INTO records;
        IF kind = 'native' AND jsonb_path_exists(j, 'strict $.** ? (@."Custom Plan Provider" like_regex "^Sift" || @."Index Name"=="pulse_col")') THEN
            RAISE EXCEPTION '%: accelerated reference', tag;
        END IF;
        INSERT INTO samples
        SELECT tag, kind,
               (j#>>'{0,Planning,Memory Used}')::int,
               jsonb_array_length(jsonb_path_query_array(j, 'strict $.** ? (@."Custom Plan Provider" like_regex "^Sift .*Aggregate$" && @."Actual Loops" > 0)')),
               jsonb_array_length(jsonb_path_query_array(j, 'strict $.** ? (@."Relation Name"=="pulses" && @."Actual Loops" > 0 && @."Node Type"=="Seq Scan")')),
               jsonb_array_length(jsonb_path_query_array(j, 'strict $.** ? (@."Index Name"=="pulse_col" && @."Actual Loops" > 0)')),
               records;
        IF kind <> 'native' THEN
            IF EXISTS ((TABLE actual EXCEPT ALL TABLE expected) UNION ALL (TABLE expected EXCEPT ALL TABLE actual)) THEN
                RAISE EXCEPTION '%/%: rows differ', tag, kind;
            END IF;
            DROP TABLE actual;
        END IF;
    END LOOP;
    DROP TABLE expected;
END $$;

DO $$
DECLARE
    c record;
    chain text;
    list text;
    q text := 'SELECT lane, count(*) n, sum(volts) power FROM pulses WHERE %s GROUP BY lane';
    mode text;
    n int;
BEGIN
    FOR c IN SELECT * FROM (VALUES
        ('small', 4, 4), ('medium', 64, 64), ('wide', 512, 512), ('repeat', 256, 4),
        ('reversed', 256, 256), ('mixed', 256, 256), ('nullable', 256, 256), ('negated', 32, 32)
    ) v(label, n, span)
    LOOP
        SELECT string_agg(CASE WHEN c.label = 'reversed' THEN format('%s=bank', k) ELSE format('bank=%s', k) END, ' OR '),
               string_agg(k::text, ',')
        INTO chain, list
        FROM (SELECT i % c.span k FROM generate_series(1, c.n) i) s;
        list := 'bank IN (' || list || CASE WHEN c.label IN ('nullable', 'negated') THEN ',NULL)' ELSE ')' END;
        IF c.label = 'mixed' THEN
            chain := chain || ' OR lane=4';
            list := list || ' OR lane=4';
        ELSIF c.label IN ('nullable', 'negated') THEN
            chain := '(' || chain || ' OR bank=NULL::int) IS NOT TRUE';
            list := '(' || list || ') IS NOT TRUE';
            IF c.label = 'negated' THEN
                chain := 'NOT (' || chain || ')';
                list := 'NOT (' || list || ')';
            END IF;
        END IF;
        PERFORM pg_temp.measure(c.label, format(q, chain), format(q, list));
    END LOOP;

    PERFORM pg_temp.measure('cast', format(q, 'bank=2 OR bank=3::bigint OR bank::numeric=4.50 OR bank IS NULL'));

    -- Error order: trailing raising disjunct must still raise, and a run after a raising disjunct must not short-circuit ahead of it.
    FOREACH mode IN ARRAY ARRAY['off', 'on'] LOOP
        PERFORM set_config('sift.enable_agg', mode, true),
                set_config('sift.enable_scan', mode, true),
                set_config('sift.enable_col_scan', mode, true);
        BEGIN
            EXECUTE format(q, chain || ' OR 1/(seq-55)=2');
            RAISE EXCEPTION 'expected error with %', mode;
        EXCEPTION WHEN division_by_zero THEN NULL;
        END;
        BEGIN
            EXECUTE format(q, 'bank=1 OR bank=2 OR 1/(seq-55)=2 OR bank=55 OR bank=56');
            RAISE EXCEPTION 'expected mid-OR error with %', mode;
        EXCEPTION WHEN division_by_zero THEN NULL;
        END;
        EXECUTE 'SELECT count(*) FROM (' || format(q, 'bank=55 OR bank=56 OR 1/(seq-55)=2') || ') t' INTO n;
        IF n = 0 THEN
            RAISE EXCEPTION 'expected short-circuit rows with %', mode;
        END IF;
    END LOOP;
END $$;

SELECT count(*) AS total_samples,
       bool_and(records > 0 AND kib > 0) AS all_positive,
       bool_and(CASE WHEN shape = 'compact' AND label IN ('small', 'medium', 'wide', 'repeat', 'reversed') THEN agg = 1 ELSE true END) AS compact_agg_ok
FROM samples;

SELECT a.label,
       a.agg,
       a.col,
       a.records,
       a.kib <= 2 * greatest(n.kib, b.kib) + 128 AS within_budget
FROM samples a
JOIN samples b USING (label)
JOIN samples n USING (label)
WHERE a.shape = 'original' AND b.shape = 'compact' AND n.shape = 'native'
ORDER BY a.label;

ROLLBACK;
DROP TABLE pulses;
