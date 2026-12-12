#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 3
G=7900
node_init scope 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = off"
node_start scope || bail "start failed"
sql scope <<'SQL' >/dev/null || bail "setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE groups (member int NOT NULL, grp int NOT NULL, PRIMARY KEY (member, grp));
INSERT INTO groups SELECT i, i % 8 FROM generate_series(1, 64) i;
CREATE TABLE sample (id int, member int NOT NULL, v uuid) WITH (fillfactor = 50);
INSERT INTO sample SELECT i, 1 + (i - 1) % 64, md5(i::text)::uuid FROM generate_series(1, 1024) i;
CREATE INDEX sample_col ON sample USING sift_col (id, member, v)
	WITH (key_order = 'member, id', track_changes = 'id', scope = 'grp: member -> groups(member, grp)');
VACUUM (FREEZE, ANALYZE) sample, groups;
UPDATE sample SET v = '00000000-0000-0000-0000-000000000001' WHERE id = 1;
SQL

delta_pages() { sql scope "SELECT coalesce(sum(nblocks), 0) FROM sift.col_extents('sample_col') WHERE what = 'col_delta'"; }
check "the source part has a column delta" test "$(delta_pages)" -gt 0

tap_tx_hold scope gate "SELECT pg_advisory_lock($((G + $(phase SIFT_F2_GATE_SCOPE_DELTAS))))"
reader_log="$(dir scope)/reader.out"
sql scope "SET sift.test_phase_gate = $G" 'SET sift.agg_force = on' '\set VERBOSITY verbose' \
	"SELECT count(*) FROM sample WHERE sift.in_scope('sample_col', 'grp', member, 1::bigint)
	AND v = '00000000-0000-0000-0000-000000000001'" >"$reader_log" 2>&1 &
reader=$!
tap_tx_wait_blocked scope || bail "the scope reader did not reach the delta check: $(cat "$reader_log")"

out=$(sql scope "SELECT done AND rows_in = rows_out
	FROM sift._test_f2_compact('sample_col', 1, NULL, ARRAY(SELECT part_gen FROM sift.parts('sample_col') WHERE kind = 'immutable'))") || bail "compaction failed"
check "compaction replaced the chain while the router held the old manifest" test "$out|$(delta_pages)" = 't|0'
tap_tx_release gate

rc=0
wait "$reader" || rc=$?
out=$(cat "$reader_log")
check "the routed predicate sees the patched row across compaction" test "$rc|$out" = '0|1'
finish
