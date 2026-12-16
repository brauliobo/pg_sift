-- Safe uncorrelated PARAM_EXEC evaluation in map expansion (unnest/where.c):
-- Verifies generic prepared statement execution of board = ANY(ARRAY(SELECT board FROM pins))
-- across changing key sets (including empty and all-NULL arrays -> 0 granules), correlated LATERAL rescan,
-- and 22012 (division_by_zero) error parity.
SET client_min_messages = warning;
BEGIN;
SET LOCAL work_mem = '32MB';
SET LOCAL max_parallel_workers_per_gather = 0;
SET LOCAL max_parallel_maintenance_workers = 0;
SET LOCAL jit = off;
SET LOCAL sift.async_maintenance = off;

CREATE TEMP TABLE pulses(seq int PRIMARY KEY, port int, board int, lane int, volts jsonb);
INSERT INTO pulses
SELECT i, i % 8192, CASE WHEN i <> 65000 THEN (i % 8192) / 256 END, i % 32,
       jsonb_build_object('a', i % 17, 'b', i % 13, 'c', i % 7)
-- 65,536 rows span ~25 granules ordered by port so selective board pruning (25 -> 0-3 granules) is measurable.
FROM generate_series(0, 65535) i;

CREATE INDEX pulse_col ON pulses USING sift_col(seq, port, board, lane, volts)
WITH (key_order = 'port', paths = 'volts.* float8', preagg = 'off');
ANALYZE pulses;

CREATE TEMP TABLE work(label text, mode text, scanned int, hits int, PRIMARY KEY(label, mode));
CREATE TEMP TABLE pins(board int);

SET LOCAL plan_cache_mode = force_generic_plan;
PREPARE pull AS
SELECT k AS tag, count(*) AS hits, count(DISTINCT seq) AS n
FROM pulses CROSS JOIN LATERAL jsonb_each(volts) e(k, v)
WHERE board = ANY(ARRAY(SELECT board FROM pins))
GROUP BY 1;

DO $$
DECLARE
    c record;
    m text;
    q text;
    j jsonb;
    a jsonb;
BEGIN
    FOR c IN SELECT * FROM (VALUES
      ('first', ARRAY[0, 0, NULL]),
      ('empty', '{}'::int[]),
      ('nulls', ARRAY[NULL, NULL]::int[]),
      ('edges', ARRAY[0, 31, NULL]),
      ('last',  ARRAY[31]),
      ('again', ARRAY[0])
    ) t(name, keys) LOOP
      DELETE FROM pins;
      INSERT INTO pins SELECT unnest(c.keys);
      FOREACH m IN ARRAY ARRAY['native', 'expanded', 'bound'] LOOP
        q := format(
          'SELECT k AS tag, count(*) AS hits, count(DISTINCT seq) AS n
           FROM pulses CROSS JOIN LATERAL jsonb_each(volts) e(k, v)
           WHERE board %s GROUP BY 1',
          CASE WHEN m = 'bound' THEN 'IN (SELECT board FROM pins)' ELSE '= ANY(ARRAY(SELECT board FROM pins))' END);
        IF m = 'expanded' THEN
          q := 'EXECUTE pull';
        END IF;
        IF m = 'native' THEN
          SET LOCAL sift.enable_agg = off;
          SET LOCAL sift.enable_col_scan = off;
          SET LOCAL sift.enable_scan = off;
          EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE wanted AS ' || q INTO j;
          SET LOCAL sift.enable_agg = on;
          SET LOCAL sift.enable_col_scan = on;
          SET LOCAL sift.enable_scan = on;
          CONTINUE;
        END IF;
        EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE actual AS ' || q INTO j;
        a := jsonb_path_query_first(j, 'strict $.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Actual Loops" == 1)');
        IF a IS NULL OR jsonb_path_exists(j, 'strict $.** ? (@."Relation Name" == "pulses" && @."Actual Loops" > 0)') THEN
          RAISE EXCEPTION 'Missing active aggregate % %', c.name, m;
        END IF;
        IF EXISTS ((TABLE wanted EXCEPT ALL TABLE actual) UNION ALL (TABLE actual EXCEPT ALL TABLE wanted)) THEN
          RAISE EXCEPTION 'Parity mismatch % %', c.name, m;
        END IF;
        INSERT INTO work SELECT c.name, m, coalesce((a #>> '{Sift,Granules,Scanned}')::int, 0), coalesce(sum(hits), 0) FROM actual;
        DROP TABLE actual;
      END LOOP;
      DROP TABLE wanted;
    END LOOP;

    IF (SELECT generic_plans FROM pg_prepared_statements WHERE name = 'pull') <> 6 THEN
      RAISE EXCEPTION 'Expected 6 generic plan executions';
    END IF;

    -- Raising InitPlan (22012) must remain observable with Sift Aggregate enabled or disabled.
    FOREACH m IN ARRAY ARRAY['on', 'off'] LOOP
      PERFORM set_config('sift.enable_agg', m, true);
      BEGIN
        EXECUTE 'SELECT k, count(*) FROM pulses CROSS JOIN LATERAL jsonb_each(volts) e(k, v)
                 WHERE board = ANY(ARRAY(SELECT 1 / board FROM pins)) GROUP BY 1';
        RAISE EXCEPTION 'Lost array error for %', m;
      EXCEPTION WHEN division_by_zero THEN NULL;
      END;
    END LOOP;
END $$;

SELECT label,
       bool_and(CASE WHEN label IN ('empty', 'nulls') THEN hits = 0 AND scanned = 0 ELSE hits > 0 AND scanned <= 3 END) AS ok
FROM work
GROUP BY label
ORDER BY label;

SELECT count(*) AS excess_granules
FROM work a JOIN work b USING (label)
WHERE a.mode = 'expanded' AND b.mode = 'bound' AND a.scanned > b.scanned;

-- Correlated LATERAL rescan across changing PARAM_EXEC values (0, 31, NULL) must not reuse stale predicates.
SELECT t.b, s.tag, s.hits
FROM (VALUES (0), (31), (NULL)) AS t(b)
CROSS JOIN LATERAL (
  SELECT k AS tag, count(*) AS hits
  FROM pulses CROSS JOIN LATERAL jsonb_each(volts) e(k, v)
  WHERE board = t.b AND lane = 0
  GROUP BY 1
) s
ORDER BY t.b, s.tag;

DEALLOCATE pull;
ROLLBACK;
RESET client_min_messages;
