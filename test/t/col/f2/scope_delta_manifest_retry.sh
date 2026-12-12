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
CREATE TABLE sample (id int, member int NOT NULL, v int);
INSERT INTO sample SELECT i, 1 + (i - 1) % 64, i % 100 FROM generate_series(1, 4096) i;
CREATE INDEX sample_col ON sample USING sift_col (id, member, v)
	WITH (key_order = 'member, id', track_changes = 'ctid', scope = 'grp: member -> groups(member, grp)');
VACUUM (FREEZE, ANALYZE) sample, groups;
SQL

Q="SELECT count(*), sum(s.v) FROM sample s JOIN groups g ON g.member = s.member WHERE g.grp = 1"
version() { sql scope "SELECT manifest_version FROM sift._test_f2_meta('sample_col')"; }
before=$(version)

tap_tx_hold scope gate "SELECT pg_advisory_lock($((G + $(phase SIFT_F2_GATE_SCOPE_DELTAS))))"
reader_log="$(dir scope)/reader.out"
sql scope "SET sift.test_phase_gate = $G" 'SET sift.enable_agg = on' 'SET sift.agg_force = on' \
	"EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) $Q" >"$reader_log" 2>&1 &
reader=$!
tap_tx_wait_blocked scope || bail "the scope reader did not reach the delta check: $(cat "$reader_log")"

sql scope "INSERT INTO sample SELECT i, 1 + (i - 1) % 64, i % 100 FROM generate_series(5001, 5100) i" \
	"SELECT sift._test_f2_slab_flush('sample_col', part_id, key_lo) FROM sift._test_f2_partitions('sample_col')" >/dev/null ||
	bail "the slab flush failed"
check "a flush published a manifest while the reader held its plan ($before -> $(version))" test "$(version)" -gt "$before"
tap_tx_release gate

rc=0
wait "$reader" || rc=$?
out=$(tr -d '\n' <"$reader_log")
check "the reader planned again and read the stored summary" \
	grep -q '"Scope Source": "Stored summary"' <<<"$out"
check "the reader did not fall back" test "$rc|$(grep -c 'Scope Fallback' <<<"$out")" = '0|0'
finish
