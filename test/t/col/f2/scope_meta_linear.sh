#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# Linear O(P) scope metadata assembly and lookup:
# 1. Scaling synthetic part/partition count 8x (1000 -> 8000) stays linear (no O(P^2) blowup).
# 2. End-to-end multi-partition sift_scope build, refresh, and query parity pass sift.check().
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and SIFT_TESTING=1'
	exit 0
fi

plan 4

node_init m3d 0 "autovacuum = off
sift.async_maintenance = off
jit = off"
node_start m3d || bail "start failed"

sql m3d "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "setup failed"

# 1. Linear scaling check: 1000 vs 8000 parts (8x scale; O(P^2) would be ~64x).
out=$(sql m3d <<'SQL'
WITH s1 AS (SELECT * FROM sift._test_scope_meta_linear(1000)),
	 s2 AS (SELECT * FROM sift._test_scope_meta_linear(8000))
SELECT s1.ok, s2.ok, s1.elapsed_us, s2.elapsed_us
FROM s1, s2;
SQL
) || bail "linear probe failed: $out"
IFS='|' read -r ok1 ok2 us1 us2 <<<"$out"
check "scope metadata lookups and visibility pass for 1000 and 8000 parts" \
	test "$ok1|$ok2" == "t|t"
# Guard against sub-ms timer floor on fast CPUs (floor us1 at 500 us for ratio check).
base_us=$((us1 > 500 ? us1 : 500))
check "8x part count scales linearly without quadratic blowup (1000=${us1}us, 8000=${us2}us)" \
	test "$((us2 < base_us * 24 && us2 < 500000))" == "1"

# 2. End-to-end multi-partition sift_scope build + incremental refresh + query parity.
out=$(sql m3d <<'SQL'
SET sift.test_limits = 'f2_granule_rows=64';
CREATE TABLE events (id int, member_id int, day date, metric int);
INSERT INTO events
SELECT i, i % 256, date '2025-01-01' + (i / 128), (i % 50) + 1
FROM generate_series(0, 4095) i;
VACUUM (FREEZE, ANALYZE) events;
CREATE INDEX events_base ON events USING sift_col (id, member_id, day, metric)
	WITH (key_order = 'day, id', preagg = 'off', track_changes = 'ctid');

CREATE TABLE memberships (member_id int NOT NULL, bucket_id int NOT NULL);
INSERT INTO memberships SELECT i, i % 8 FROM generate_series(0, 255) i;
CREATE UNIQUE INDEX memberships_pk ON memberships (bucket_id, member_id);
VACUUM (FREEZE, ANALYZE) memberships;

CREATE INDEX events_scope ON events USING sift_scope (member_id, day)
	WITH (pairs = 'memberships(member_id, bucket_id) using memberships_pk', measures = 'metric', refresh = 'manual');

INSERT INTO events
SELECT i, i % 256, date '2025-02-15' + ((i - 4096) / 128), (i % 50) + 1
FROM generate_series(4096, 5119) i;
DELETE FROM events WHERE id % 29 = 0;
SELECT sift.maintain('events_base');
SELECT sift.maintain('events_scope');

SET sift.agg_force = on;
CREATE TEMP TABLE scope_res AS
	SELECT m.bucket_id, count(*) AS cnt, sum(e.metric) AS total
	FROM events e JOIN memberships m USING (member_id) GROUP BY m.bucket_id;
SET sift.enable_agg = off;
SET sift.enable_scan = off;
CREATE TEMP TABLE heap_res AS
	SELECT m.bucket_id, count(*) AS cnt, sum(e.metric) AS total
	FROM events e JOIN memberships m USING (member_id) GROUP BY m.bucket_id;
RESET sift.enable_agg;
RESET sift.enable_scan;

SELECT 'parity',
	NOT EXISTS (TABLE scope_res EXCEPT ALL TABLE heap_res) AND
	NOT EXISTS (TABLE heap_res EXCEPT ALL TABLE scope_res),
	NOT EXISTS (SELECT FROM sift.check('events_scope'));
SQL
) || bail "e2e scope failed: $out"
check "end-to-end multi-partition scope build and refresh match heap" \
	grep -qx 'parity|t|t' <<<"$out"
check "scope metadata probe completes under 0.5s at 8000 parts" \
	test "$us2" -lt 500000

finish
