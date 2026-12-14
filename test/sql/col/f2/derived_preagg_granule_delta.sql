\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION dblink;
\ir test/common/sql/col/f2/derived.sql
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.enable_agg = on;
SET sift.enable_scan = on;
SET sift.agg_force = on;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=128';
SET maintenance_work_mem = '16MB';

CREATE SCHEMA gd_test;
SET search_path = gd_test, public;

SELECT dblink_connect('writer', format('dbname=%L user=%L port=%L host=%L',
  current_database(), current_user, current_setting('port'),
  split_part(current_setting('unix_socket_directories'), ',', 1))) \g /dev/null
SELECT dblink_exec('writer', 'SET sift.async_maintenance = off') \g /dev/null

CREATE FUNCTION pg_temp.maintain_rescanned(idx regclass) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
  before_rows bigint;
  after_rows bigint;
BEGIN
  SELECT coalesce(value, 0) INTO before_rows
  FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
  PERFORM sift.maintain(idx);
  SELECT coalesce(value, 0) INTO after_rows
  FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
  RETURN after_rows - before_rows;
END $$;

CREATE TABLE gd_events (
  id int PRIMARY KEY,
  grp int NOT NULL,
  val int NOT NULL,
  extra int NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO gd_events
SELECT i, i % 8, i, 0
FROM generate_series(1, 2048) i;

VACUUM (FREEZE, ANALYZE) gd_events;

CREATE INDEX gd_col ON gd_events USING sift_col (id, grp, val, extra)
  WITH (key_order = 'id', preagg = 'off', track_changes = 'id');

SELECT 'base_part', count(*) = 1, max(granules) = 16
FROM sift.parts('gd_col') WHERE kind = 'immutable';

CREATE INDEX gd_pa_gran ON gd_events USING sift_preagg (grp) INCLUDE (val)
  WITH (base = 'gd_col', refresh = 'manual',
        measures = 'count(*), sum(val), avg(val), min(val), max(val)',
        granularity = 'granule');
CREATE INDEX gd_pa_part ON gd_events USING sift_preagg (grp) INCLUDE (val)
  WITH (base = 'gd_col', refresh = 'manual',
        measures = 'count(*), sum(val), avg(val), min(val), max(val)',
        granularity = 'part');
CREATE INDEX gd_pa_global ON gd_events USING sift_preagg (grp) INCLUDE (val)
  WITH (base = 'gd_col', refresh = 'manual',
        measures = 'count(*), sum(val), avg(val), min(val), max(val)',
        granularity = 'global');

SELECT $$
SELECT grp, count(*), sum(val), round(avg(val)::numeric, 6), min(val), max(val)
FROM gd_events GROUP BY grp ORDER BY grp
$$ AS q \gset

SELECT 'initial', pg_temp.derived_same(:'q'),
  pg_temp.derived_clean('gd_pa_gran'),
  pg_temp.derived_clean('gd_pa_part'),
  pg_temp.derived_clean('gd_pa_global');

-- 1. Irrelevant col_delta (column extra not referenced by any preagg): 0 rescans
UPDATE gd_events SET extra = extra + 1 WHERE id = 10;
SELECT 'irrelevant_status', relation::text, dirty_granules
FROM sift.status()
WHERE relation IN ('gd_pa_gran'::regclass, 'gd_pa_part'::regclass, 'gd_pa_global'::regclass)
ORDER BY relation::text;

SELECT 'irrelevant_maintain',
  pg_temp.maintain_rescanned('gd_pa_gran') = 0 AS gran_zero,
  pg_temp.maintain_rescanned('gd_pa_part') = 0 AS part_zero,
  pg_temp.maintain_rescanned('gd_pa_global') = 0 AS global_zero,
  pg_temp.derived_same(:'q') AS exact;

-- 1b. Settled DV delete of unique min(val) extreme (id = 1, grp = 1, val = 1) on clean part:
-- must refresh <= 1 granule (128 rows) even for part/global (granule partials beneath rollup)
DELETE FROM gd_events WHERE id = 1;
VACUUM gd_events;
SELECT sift.maintain('gd_col') \g /dev/null
SELECT 'settled_dv_extreme_clean',
  pg_temp.maintain_rescanned('gd_pa_gran') BETWEEN 1 AND 128 AS gran_one,
  pg_temp.maintain_rescanned('gd_pa_part') BETWEEN 1 AND 128 AS part_one,
  pg_temp.maintain_rescanned('gd_pa_global') BETWEEN 1 AND 128 AS global_one,
  pg_temp.derived_same(:'q') AS exact;

SELECT 'noop_after_dv_clean',
  pg_temp.maintain_rescanned('gd_pa_gran') = 0 AS gran_zero,
  pg_temp.maintain_rescanned('gd_pa_part') = 0 AS part_zero,
  pg_temp.maintain_rescanned('gd_pa_global') = 0 AS global_zero;

-- 2. 1 relevant col_delta (new max in 1 granule): <= 1 granule (128 rows) rescanned
UPDATE gd_events SET val = 99999 WHERE id = 200;
SELECT 'relevant1_status', relation::text, dirty_granules > 0 AS dirty
FROM sift.status()
WHERE relation IN ('gd_pa_gran'::regclass, 'gd_pa_part'::regclass, 'gd_pa_global'::regclass)
ORDER BY relation::text;

SELECT 'relevant1_maintain',
  pg_temp.maintain_rescanned('gd_pa_gran') BETWEEN 1 AND 128 AS gran_one,
  pg_temp.maintain_rescanned('gd_pa_part') BETWEEN 1 AND 128 AS part_one,
  pg_temp.maintain_rescanned('gd_pa_global') BETWEEN 1 AND 128 AS global_one,
  pg_temp.derived_same(:'q') AS exact;

-- 3. No-op 2nd maintain after relevant col_delta: 0 rescans
SELECT 'noop_after_cd1',
  pg_temp.maintain_rescanned('gd_pa_gran') = 0 AS gran_zero,
  pg_temp.maintain_rescanned('gd_pa_part') = 0 AS part_zero,
  pg_temp.maintain_rescanned('gd_pa_global') = 0 AS global_zero,
  pg_temp.derived_same(:'q') AS exact;

-- 4. 2nd relevant col_delta on a different granule (new min in 1 granule): <= 1 granule rescanned
UPDATE gd_events SET val = -99999 WHERE id = 1500;
SELECT 'relevant2_maintain',
  pg_temp.maintain_rescanned('gd_pa_gran') BETWEEN 1 AND 128 AS gran_one,
  pg_temp.maintain_rescanned('gd_pa_part') BETWEEN 1 AND 128 AS part_one,
  pg_temp.maintain_rescanned('gd_pa_global') BETWEEN 1 AND 128 AS global_one,
  pg_temp.derived_same(:'q') AS exact;

SELECT 'noop_after_cd2',
  pg_temp.maintain_rescanned('gd_pa_gran') = 0 AS gran_zero,
  pg_temp.maintain_rescanned('gd_pa_part') = 0 AS part_zero,
  pg_temp.maintain_rescanned('gd_pa_global') = 0 AS global_zero;

-- 5. Settled DV delete of the min(val) extreme row: <= 1 granule rescanned even for part/global
DELETE FROM gd_events WHERE id = 1500;
VACUUM gd_events;
SELECT sift.maintain('gd_col') \g /dev/null
SELECT 'settled_dv_maintain',
  pg_temp.maintain_rescanned('gd_pa_gran') BETWEEN 1 AND 128 AS gran_one,
  pg_temp.maintain_rescanned('gd_pa_part') BETWEEN 1 AND 128 AS part_one,
  pg_temp.maintain_rescanned('gd_pa_global') BETWEEN 1 AND 128 AS global_one,
  pg_temp.derived_same(:'q') AS exact;

-- 6. No-op 2nd maintain after settled DV: 0 rescans
SELECT 'noop_after_dv',
  pg_temp.maintain_rescanned('gd_pa_gran') = 0 AS gran_zero,
  pg_temp.maintain_rescanned('gd_pa_part') = 0 AS part_zero,
  pg_temp.maintain_rescanned('gd_pa_global') = 0 AS global_zero,
  pg_temp.derived_same(:'q') AS exact;

-- 7. MVCC isolation: older REPEATABLE READ snapshot must not see baked-in newer col_delta
BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT 'mvcc_before', pg_temp.derived_same(:'q');
SELECT dblink_exec('writer', 'UPDATE gd_test.gd_events SET val = 77777 WHERE id = 500') \g /dev/null
SELECT dblink_exec('writer', 'DO $$ BEGIN PERFORM sift.maintain(''gd_test.gd_pa_gran''); PERFORM sift.maintain(''gd_test.gd_pa_part''); PERFORM sift.maintain(''gd_test.gd_pa_global''); END $$') \g /dev/null
SELECT 'mvcc_old_snap', pg_temp.derived_same(:'q');
COMMIT;
SELECT 'mvcc_new_snap', pg_temp.derived_same(:'q');

-- 8. sift_table with granularity = 'granule'
CREATE TABLE gd_tbl (
  id int,
  grp int,
  val int,
  extra int
) USING sift_table;

INSERT INTO gd_tbl
SELECT i, i % 8, (i % 500) + 10, 0
FROM generate_series(1, 2048) i;
SELECT sift.maintain('gd_tbl') \g /dev/null
ANALYZE gd_tbl;

CREATE INDEX gd_tbl_pa ON gd_tbl USING sift_preagg (grp) INCLUDE (val)
  WITH (refresh = 'manual',
        measures = 'count(*), sum(val), avg(val), min(val), max(val)',
        granularity = 'granule');

SELECT $$
SELECT grp, count(*), sum(val), round(avg(val)::numeric, 6), min(val), max(val)
FROM gd_tbl GROUP BY grp ORDER BY grp
$$ AS tq \gset

UPDATE gd_tbl SET extra = extra + 1 WHERE id = 10;
SELECT 'tbl_irrelevant',
  pg_temp.maintain_rescanned('gd_tbl_pa') = 0 AS zero,
  pg_temp.derived_same(:'tq') AS exact;

UPDATE gd_tbl SET val = 88888 WHERE id = 300;
SELECT 'tbl_relevant',
  pg_temp.maintain_rescanned('gd_tbl_pa') BETWEEN 1 AND 128 AS one_gran,
  pg_temp.maintain_rescanned('gd_tbl_pa') = 0 AS noop_second,
  pg_temp.derived_same(:'tq') AS exact;

DELETE FROM gd_tbl WHERE id = 300;
VACUUM gd_tbl;
SELECT sift.maintain('gd_tbl') \g /dev/null
SELECT 'tbl_settled_dv',
  pg_temp.maintain_rescanned('gd_tbl_pa') BETWEEN 1 AND 128 AS one_gran,
  pg_temp.maintain_rescanned('gd_tbl_pa') = 0 AS noop_second,
  pg_temp.derived_same(:'tq') AS exact;

SELECT 'owners', count(*) = 13 AND bool_and(backend_visits >= 0) AND
  count(*) FILTER (WHERE backend_visits > 0) >= 9
FROM sift._test_phases()
WHERE phase_id = 'col.preagg.refresh' AND unit = 'count' AND resource_id IN (
  'apply_rowbuf.visits', 'begin.visits', 'dicts_match.visits', 'dirty_granules.visits',
  'granule_digest.visits', 'image_deletes.visits', 'load_part.visits',
  'part_dv.visits', 'record_current.visits', 'same_dictionary.visits',
  'serialize.visits', 'slot.visits', 'source_current.visits');

SELECT dblink_disconnect('writer') \g /dev/null
DROP SCHEMA gd_test CASCADE;
DROP EXTENSION dblink;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
