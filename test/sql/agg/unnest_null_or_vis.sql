-- Pre-vetting necessary-mask derivation for nullable OR disjunctions in map expansion (unnest/where.c + unnest/rows.c).
-- Verifies pre-vacuum heap visibility checks match equivalent disjoint arms for single, reversed, NULL-element IN,
-- duplicate-element IN, and all-NULL IN arms; guards unconstrained mixed OR terms, MVCC visibility on uncommitted
-- deletes, and lazy division-by-zero evaluation (SQLSTATE 22012).
SET client_min_messages = warning;
BEGIN;
SET LOCAL work_mem = '32MB';
SET LOCAL max_parallel_workers_per_gather = 0;
SET LOCAL max_parallel_maintenance_workers = 0;
SET LOCAL jit = off;
SET LOCAL sift.async_maintenance = off;

CREATE TEMP TABLE pulses(seq int PRIMARY KEY, port int, board int, bank int, amps int, signs jsonb);
INSERT INTO pulses
SELECT i, i % 8192, CASE WHEN i <> 65000 THEN (i % 8192) / 256 END, i % 32, hashint4(i),
       jsonb_build_object('v1', i % 31, 'v2', i % 23)
-- 65,536 rows span 16 granules ordered by port so pre-vacuum heap visibility reduction (65,536 -> 2,049) is measurable.
FROM generate_series(0, 65535) i;

CREATE INDEX pulse_col ON pulses USING sift_col(seq, port, board, bank, amps, signs)
WITH (key_order = 'port', paths = 'signs.* float8', preagg = 'off');
ANALYZE pulses;

CREATE TEMP TABLE work(label text, mode text, raw int, checked int, n int, PRIMARY KEY(label, mode));

DO $$
DECLARE
    t record;
    m text;
    q text;
    cfg text;
    j jsonb;
    a jsonb;
    visits int;
    checks int;
    base text := 'SELECT k, count(*) AS n, count(DISTINCT seq) AS h FROM pulses CROSS JOIN LATERAL jsonb_each(signs) e(k, v) WHERE %s GROUP BY 1';
BEGIN
    FOR t IN SELECT * FROM (VALUES
      ('single',       'board = 0',               'board IS NULL', true),
      ('reversed',     'board IS NULL',           'board = 0',     true),
      ('list',         'board IN (0, 1, 1, NULL)','board IS NULL', true),
      ('duplicate',    'board IN (0, 0, 1, 1)',   'board IS NULL', true),
      ('all_null_arr', 'board IN (NULL, NULL) OR board = 0', 'board IS NULL', false),
      ('mixed',        'board = 0 OR bank = 7',   'board IS NULL', false)
    ) v(name, left_term, right_term, has_ctrl) LOOP
      FOREACH m IN ARRAY ARRAY['native', 'original', 'control'] LOOP
        CONTINUE WHEN m = 'control' AND NOT t.has_ctrl;
        q := CASE WHEN m = 'control' THEN
               format('WITH a AS MATERIALIZED (%s), b AS MATERIALIZED (%s) SELECT k, coalesce(a.n, 0) + coalesce(b.n, 0) AS n, coalesce(a.h, 0) + coalesce(b.h, 0) AS h FROM a FULL JOIN b USING (k)',
                      format(base, t.left_term), format(base, t.right_term))
             ELSE
               format(base, t.left_term || ' OR (' || t.right_term || ')')
             END;
        cfg := CASE WHEN m = 'native' THEN 'off' ELSE 'on' END;
        PERFORM set_config('sift.enable_agg', cfg, true),
                set_config('sift.enable_scan', cfg, true),
                set_config('sift.enable_col_scan', cfg, true);
        IF m = 'native' THEN
          EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE wanted AS ' || q INTO j;
          IF jsonb_path_exists(j, 'strict $.** ? (exists(@."Custom Plan Provider") || @."Index Name" == "pulse_col")') THEN
            RAISE EXCEPTION 'Expected native reference %', t.name;
          END IF;
          CONTINUE;
        END IF;
        EXECUTE 'CREATE TEMP TABLE got AS ' || q;
        IF EXISTS ((TABLE wanted EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE wanted)) THEN
          RAISE EXCEPTION 'Parity mismatch % %', t.name, m;
        END IF;
        EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) ' || q INTO j;
        a := jsonb_path_query_first(j, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Actual Loops" == 1)');
        IF a IS NULL OR jsonb_path_exists(j, 'strict $.** ? (@."Relation Name" == "pulses" && @."Actual Loops" > 0)') THEN
          RAISE EXCEPTION 'Missing active aggregate % %', t.name, m;
        END IF;
        SELECT sum(coalesce((x #>> '{Sift,Granules,Scanned}')::int, 0) * (x ->> 'Actual Loops')::int),
               sum(coalesce((x #>> '{Sift,Scope Work,Rows Checked Against Heap}')::int, 0) * (x ->> 'Actual Loops')::int)
          INTO visits, checks
          FROM jsonb_path_query(j, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Actual Loops" > 0)') x;
        INSERT INTO work SELECT t.name, m, visits, checks, count(*) FROM got;
        DROP TABLE got;
      END LOOP;
      DROP TABLE wanted;
    END LOOP;

    -- Lazy error evaluation: division by zero in a reachable OR arm must still raise SQLSTATE 22012.
    FOREACH cfg IN ARRAY ARRAY['off', 'on'] LOOP
      PERFORM set_config('sift.enable_agg', cfg, true),
              set_config('sift.enable_scan', cfg, true),
              set_config('sift.enable_col_scan', cfg, true);
      BEGIN
        EXECUTE format(base, 'board = 0 OR board IS NULL OR 1 / (seq - 4096) = 2');
        RAISE EXCEPTION 'Expected division by zero with %', cfg;
      EXCEPTION WHEN division_by_zero THEN NULL;
      END;
    END LOOP;
END $$;

SELECT label,
       bool_and(raw > 0 AND n = 2) AS shape_ok,
       bool_and(CASE
         WHEN label IN ('single', 'reversed', 'all_null_arr') THEN checked <= 2049
         WHEN label IN ('list', 'duplicate') THEN checked <= 4097
         ELSE checked = 4033 AND raw = 16
       END) AS checks_ok
FROM work
GROUP BY label
ORDER BY label;

SELECT count(*) AS excess_checks
FROM work a JOIN work b USING (label)
WHERE a.mode = 'original' AND b.mode = 'control' AND a.checked > 2 * b.checked + 8;

-- MVCC visibility check: uncommitted deletes on matching rows must remain invisible to the snapshot.
DELETE FROM pulses WHERE seq IN (0, 65000);
SELECT k, count(*) AS n, count(DISTINCT seq) AS h
FROM pulses CROSS JOIN LATERAL jsonb_each(signs) e(k, v)
WHERE board = 0 OR (board IS NULL)
GROUP BY 1
ORDER BY 1;

ROLLBACK;
RESET client_min_messages;
