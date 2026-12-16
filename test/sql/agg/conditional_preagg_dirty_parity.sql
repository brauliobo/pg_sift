SET client_min_messages=warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname='pg_sift') AS install_sift \gset
\if :install_sift
CREATE EXTENSION pg_sift;
\endif
LOAD 'pg_sift';
SET jit=off;
SET max_parallel_workers_per_gather=0;
SET max_parallel_maintenance_workers=0;
SET sift.async_maintenance=off;
SET maintenance_work_mem='96MB';

CREATE SCHEMA cond_dirty_parity;
SET search_path=cond_dirty_parity, public;

CREATE TABLE pulses(seq int PRIMARY KEY, rack int, tick int, volts int);
INSERT INTO pulses
SELECT i, CASE WHEN i % 19 <> 0 THEN i % 9 END, i / 1024, i % 71
FROM generate_series(1, 32768) i;
VACUUM (FREEZE, ANALYZE) pulses;

CREATE INDEX pulse_col ON pulses USING sift_col(seq, rack, tick, volts)
WITH (key_order='tick,seq', preagg='off', track_changes='ctid');
CREATE INDEX pulse_cond ON pulses USING sift_preagg(rack, tick) INCLUDE (volts)
WITH (base='pulse_col', measures='count(*),sum(volts) FILTER (WHERE volts>5)', granularity='granule', refresh='manual');

CREATE TEMP TABLE probes(ord serial, phase text, stored int, scanned int, diff int);

CREATE FUNCTION probe(stage text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
  q text := 'SELECT rack, sum(volts) FILTER (WHERE volts > 5) FROM pulses GROUP BY 1';
  j jsonb;
  a jsonb;
BEGIN
  SET LOCAL sift.enable_agg=off;
  SET LOCAL sift.enable_scan=off;
  SET LOCAL sift.enable_col_scan=off;
  EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE wanted AS ' || q INTO j;
  IF jsonb_path_exists(j, 'strict $.** ? (exists(@."Custom Plan Provider") || @."Index Name"=="pulse_col")') THEN
    RAISE EXCEPTION 'Accelerated reference %', stage;
  END IF;
  SET LOCAL sift.enable_agg=on;
  SET LOCAL sift.enable_scan=on;
  SET LOCAL sift.enable_col_scan=on;
  EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE got AS ' || q INTO j;
  a := jsonb_path_query_first(j, 'strict $.** ? (@."Custom Plan Provider"=="Sift Aggregate" && @."Actual Loops"==1)');
  IF a->>'Derived Index' IS DISTINCT FROM 'pulse_cond' THEN
    RAISE EXCEPTION 'No active stored summary %', stage;
  END IF;
  INSERT INTO probes(phase, stored, scanned, diff)
  SELECT stage,
         coalesce((a#>>'{Sift,Granules,Answered From Stored Aggregates}')::int, 0),
         coalesce((a#>>'{Sift,Granules,Scanned}')::int, 0),
         count(*)
  FROM ((TABLE got EXCEPT ALL TABLE wanted) UNION ALL (TABLE wanted EXCEPT ALL TABLE got)) d;
  DROP TABLE got, wanted;
END $$;

DO $$ BEGIN PERFORM probe('clean'); END $$;

UPDATE pulses SET volts = 7777 WHERE seq = 7;
DELETE FROM pulses WHERE seq = 8;
DO $$ BEGIN PERFORM probe('dirty_1'); END $$;

INSERT INTO pulses VALUES (99991, 12, 90, 991);
UPDATE pulses SET volts = 0 WHERE seq = 11;
DO $$ BEGIN PERFORM probe('dirty_2'); END $$;

VACUUM pulses;
DO $$ BEGIN
  PERFORM sift.maintain('pulse_col'::regclass);
  PERFORM sift.merge('pulse_col'::regclass, true);
END $$;
DO $$ BEGIN PERFORM sift.maintain('pulse_cond'::regclass); END $$;
DO $$ BEGIN PERFORM probe('maintained'); END $$;

DO $$ BEGIN
  IF (SELECT count(*) FROM probes) <> 4
     OR EXISTS (SELECT FROM probes WHERE diff <> 0)
     OR EXISTS (SELECT FROM probes WHERE phase = 'clean' AND (stored <> 4 OR scanned <> 0))
     OR EXISTS (SELECT FROM probes WHERE phase IN ('dirty_1', 'dirty_2') AND (stored <> 3 OR scanned <> 1))
     OR EXISTS (SELECT FROM probes WHERE phase = 'maintained' AND (stored < 4 OR scanned <> 0)) THEN
    RAISE EXCEPTION 'Unexpected dirty conditional preagg parity probes';
  END IF;
END $$;

SELECT phase, stored, scanned, diff FROM probes ORDER BY ord;

DROP TABLE probes;
DROP FUNCTION probe(text);
DROP TABLE pulses;
DROP SCHEMA cond_dirty_parity;
RESET search_path;
RESET maintenance_work_mem;
RESET sift.async_maintenance;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET jit;
\if :install_sift
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
