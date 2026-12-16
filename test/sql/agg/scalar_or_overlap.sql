-- Bounded necessary key-restriction extraction across scalar OR disjunctions with overlapping IN lists (zones.c + unnest/where.c).
-- Verifies granule pruning matches explicit key bounds for tuple IN, commuted equalities, mixed ranges,
-- overlapping IN arms, duplicate and NULL IN elements, uncovered arms, NULL-preserving arms, proven-empty ORs,
-- and observable division-by-zero errors.
SET client_min_messages = warning;
BEGIN;
SET LOCAL work_mem = '32MB';
SET LOCAL max_parallel_workers_per_gather = 0;
SET LOCAL max_parallel_maintenance_workers = 0;
SET LOCAL jit = off;
SET LOCAL sift.async_maintenance = off;

CREATE TEMP TABLE pulses(seq int PRIMARY KEY, port int, board int, lane int);
INSERT INTO pulses
SELECT i, i % 8192, CASE WHEN i <> 65000 THEN (i % 8192) / 256 END, i % 32
-- 65,536 rows span 8 granules ordered by port so selective board pruning (8 -> 2 granules) is measurable.
FROM generate_series(0, 65535) i;

CREATE INDEX pulse_col ON pulses USING sift_col(seq, port, board, lane)
WITH (key_order = 'port', preagg = 'off');
ANALYZE pulses;

CREATE TEMP TABLE work(label text, mode text, scanned int, hits int, PRIMARY KEY(label, mode));

DO $$
DECLARE
    c record;
    m text;
    q text;
    j jsonb;
    a jsonb;
BEGIN
    FOR c IN SELECT * FROM (VALUES
      ('tuple',    '(board, lane) IN ((0, 0), (31, 31))',                                      'board IN (0, 31)'),
      ('commute',  '(0 = lane AND board = 0) OR (31 = board AND lane = 31)',                   'board IN (0, 31)'),
      ('range',    '(board = 0 AND lane < 8) OR (board = 31 AND lane > 29)',                   'board IN (0, 31)'),
      ('overlap',  '(board IN (0, 1) AND lane = 0) OR (board IN (0, 31) AND lane IN (0, 1))',  'board IN (0, 1, 31)'),
      ('repeated', '(board IN (0, 1, 1, NULL) AND lane = 0) OR (board IN (31, 0, 0) AND lane IN (0, 1))', 'board IN (0, 1, 31)'),
      ('mixed',    '(board = 0 AND lane = 0) OR (board = 31 AND lane = 31) OR lane = 28',      NULL),
      ('nullable', '(board = 0 AND lane = 0) OR (board IS NULL AND lane < 16) OR (board = 31 AND lane = 31)', NULL),
      ('empty_or', '(board = NULL AND lane = 0) OR (board = ANY(''{}''::int[]) AND lane = 31)', NULL)
    ) t(name, pred, bound) LOOP
      FOREACH m IN ARRAY ARRAY['native', 'scalar', 'bound'] LOOP
        CONTINUE WHEN m = 'bound' AND c.bound IS NULL;
        q := format(
          'SELECT lane AS tag, count(*) AS hits, count(DISTINCT seq) AS n
           FROM pulses WHERE (%s) %s GROUP BY 1',
          c.pred, CASE WHEN m = 'bound' THEN 'AND ' || c.bound ELSE '' END);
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
    FOREACH m IN ARRAY ARRAY['off', 'on'] LOOP
      PERFORM set_config('sift.enable_agg', m, true), set_config('sift.enable_scan', m, true),
              set_config('sift.enable_col_scan', m, true);
      BEGIN
        EXECUTE 'SELECT lane, count(*) FROM pulses WHERE (board IN (0, 1) AND lane = 0)
                 OR (board IN (0, 31) AND lane IN (0, 1)) OR 1 / (seq - 4096) = 2 GROUP BY lane';
        RAISE EXCEPTION 'Expected division by zero with %', m;
      EXCEPTION WHEN division_by_zero THEN NULL;
      END;
    END LOOP;
END $$;

SELECT label,
       bool_and(hits = CASE label
         WHEN 'tuple'    THEN 128
         WHEN 'commute'  THEN 128
         WHEN 'range'    THEN 640
         WHEN 'overlap'  THEN 320
         WHEN 'repeated' THEN 320
         WHEN 'mixed'    THEN 2176
         WHEN 'nullable' THEN 129
         WHEN 'empty_or' THEN 0
       END) AS hits_ok,
       bool_and(CASE
         WHEN label = 'empty_or' THEN scanned = 0
         WHEN mode = 'bound' THEN scanned <= 3
         WHEN label IN ('tuple', 'commute', 'range', 'overlap', 'repeated', 'nullable') THEN scanned <= 3
         ELSE scanned > 0
       END) AS prune_ok
FROM work
GROUP BY label
ORDER BY label;

SELECT count(*) AS excess_granules
FROM work a JOIN work b USING (label)
WHERE a.mode = 'scalar' AND b.mode = 'bound' AND a.scanned > b.scanned;

ROLLBACK;
RESET client_min_messages;
