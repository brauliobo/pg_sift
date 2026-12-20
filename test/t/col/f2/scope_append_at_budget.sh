#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP Format 2 testing only'; exit 0; fi
plan 4
node_init da 0 "autovacuum = off
sift.async_maintenance = off
max_parallel_maintenance_workers = 0
sift.test_limits = 'f2_granule_rows=256'"
node_start da || bail "start failed"

out=$(sql da <<'SQL'
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE members(parent_id int, team int, PRIMARY KEY(parent_id, team));
INSERT INTO members SELECT i, i%4 FROM generate_series(1,64) i;

CREATE TABLE facts(
  id int PRIMARY KEY,
  parent_id int NOT NULL,
  day date NOT NULL,
  dim_a int,
  dim_b text,
  dim_c text,
  dim_d varchar(2),
  null_meas int,
  ratings jsonb,
  deleted_at timestamptz
);

INSERT INTO facts
SELECT
  i,
  1 + i % 64,
  date '2025-01-01' + (i / 64 % 90),
  i % 30,
  CASE WHEN i % 100 < 28 THEN 'b' || (i % 8) END,
  CASE WHEN i % 100 < 21 THEN 'c' || (i % 7) END,
  CASE WHEN i % 100 < 13 THEN chr(97 + (i % 250) / 26) || chr(97 + (i % 250) % 26) END,
  NULL::int,
  jsonb_build_object(
    'r1', (i % 10)::numeric,
    'r2', ((i + 1) % 10)::numeric,
    'r3', ((i + 2) % 10)::numeric,
    'r4', ((i + 3) % 10)::numeric,
    'r5', ((i + 4) % 10)::numeric,
    'r6', ((i + 5) % 10)::numeric
  ),
  NULL::timestamptz
FROM generate_series(1, 16384) i;

VACUUM (FREEZE, ANALYZE) facts, members;

CREATE INDEX facts_col ON facts USING sift_col(id, parent_id, day, dim_a, dim_b, dim_c, dim_d, null_meas, ratings, deleted_at)
  WITH (key_order='parent_id,day', time_slice='1 month', track_changes='ctid', preagg='off')
  WHERE deleted_at IS NULL;

CREATE INDEX team_scope ON facts USING sift_scope(parent_id, day)
  WITH (base='facts_col', pairs='members(parent_id,team)', dims='dim_a,dim_b,dim_c,dim_d', measures='null_meas,dim_a', refresh='manual')
  WHERE deleted_at IS NULL;

SELECT full_builds FROM sift._test_f2_scope_refresh_stats(true) \g /dev/null

DO $$
DECLARE
  r int;
  base_id int;
BEGIN
  FOR r IN 1..5 LOOP
    base_id := 100000 + r * 1000;
    -- ~570 inserts with existing dim values only
    INSERT INTO facts
    SELECT
      base_id + g,
      1 + g % 64,
      date '2025-02-01' + (g % 28),
      g % 30,
      CASE WHEN g % 100 < 28 THEN 'b' || (g % 8) END,
      CASE WHEN g % 100 < 21 THEN 'c' || (g % 7) END,
      CASE WHEN g % 100 < 13 THEN chr(97 + (g % 250) / 26) || chr(97 + (g % 250) % 26) END,
      NULL::int,
      jsonb_build_object('r1', (g % 10)::numeric, 'r2', ((g + 1) % 10)::numeric),
      NULL::timestamptz
    FROM generate_series(1, 570) g;

    -- ~1300 updates
    UPDATE facts SET dim_a = (dim_a + 1) % 30
    WHERE id BETWEEN (r * 200) AND (r * 200 + 1299) AND deleted_at IS NULL;

    -- soft deletes (set partial-index predicate column)
    UPDATE facts SET deleted_at = now()
    WHERE id BETWEEN (15000 + r * 20) AND (15000 + r * 20 + 19) AND deleted_at IS NULL;

    PERFORM sift.merge('facts_col', true);
    PERFORM sift.maintain('team_scope');
  END LOOP;
END $$;

SELECT 'append', full_builds, COALESCE(rebuild_reason, '')
  FROM sift._test_f2_scope_refresh_stats(false);

CREATE TEMP TABLE actual AS
  SELECT dim_b, count(*) FROM facts
  WHERE deleted_at IS NULL AND parent_id IN (SELECT parent_id FROM members WHERE team = 1)
  GROUP BY 1;
SET sift.enable_agg = off;
SET sift.enable_scan = off;
SET sift.enable_col_scan = off;
CREATE TEMP TABLE expected AS
  SELECT dim_b, count(*) FROM facts
  WHERE deleted_at IS NULL AND parent_id IN (SELECT parent_id FROM members WHERE team = 1)
  GROUP BY 1;
RESET sift.enable_agg;
RESET sift.enable_scan;
RESET sift.enable_col_scan;
SELECT 'parity', count(*) FROM (
  (TABLE expected EXCEPT ALL TABLE actual) UNION ALL (TABLE actual EXCEPT ALL TABLE expected)
) d;
SELECT 'errors', count(*) FROM sift.check('team_scope', true);
SQL
) || bail "test query failed"

while read -r line; do diag "$line"; done <<<"$out"
check "5 rounds with zero new dim values never hit dims_append" bash -c "! grep -q 'dims_append' <<<\"\$1\"" _ "$out"
check "append stats emitted" grep -q '^append|' <<<"$out"
check "parity holds after 5 rounds" grep -Fxq 'parity|0' <<<"$out"
check "scope check passes after 5 rounds" grep -Fxq 'errors|0' <<<"$out"
finish
