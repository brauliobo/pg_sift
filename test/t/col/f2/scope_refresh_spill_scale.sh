#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# Fixed localized dirty mutation on 1x vs 4x cold history:
# written_bytes_4x <= 1.5 * written_bytes_1x + meta and
# temp_bytes_4x <= 1.5 * temp_bytes_1x + meta,
# exact bidirectional parity & sift.check() = 0.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
. "${SIFT_REPO:?}/test/t/lib/scope_cow_fixture.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and SIFT_TESTING=1'
	exit 0
fi

plan 5

node_init cowscale 0 "autovacuum = off
sift.async_maintenance = off
sift.format_24_compat = 'base'
jit = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0"
node_start cowscale || bail "start failed"

sql cowscale "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "setup failed"

run_case() {
	local tag=$1 scale=$2
	scope_cow_build_fixture cowscale "$tag" "$scale" >/dev/null || bail "fixture $tag failed"
	sql cowscale 2>&1 <<SQL
SET sift.test_limits = 'f2_granule_rows=64';
INSERT INTO facts_${tag} VALUES
	(950001, 1, DATE '2025-11-15', 1, 2, 3, 1, 19, '{"a": 8.0, "b": 2.0}');
SELECT sift._test_f2_slab_flush('facts_${tag}_base', part_id, key_lo)
FROM sift._test_f2_partitions('facts_${tag}_base') WHERE has_slab;

SET client_min_messages = debug1;
SELECT 'maint_begin_${tag}';
SELECT sift.maintain('facts_${tag}_scope');
SELECT 'maint_end_${tag}';
RESET client_min_messages;
SQL
}

out1=$(run_case s1 1) || bail "1x failed: $out1"
out4=$(run_case s4 4) || bail "4x failed: $out4"

m1=$(awk '/maint_begin_s1/{p=1} /maint_end_s1/{p=0} p' <<<"$out1")
m4=$(awk '/maint_begin_s4/{p=1} /maint_end_s4/{p=0} p' <<<"$out4")

w1=$(scope_cow_extract "$m1" "scope derived cow:" "written")
w4=$(scope_cow_extract "$m4" "scope derived cow:" "written")
t1=$(scope_cow_extract "$m1" "scope derived cow:" "packed_temp")
t4=$(scope_cow_extract "$m4" "scope derived cow:" "packed_temp")
c1=$(scope_cow_extract "$m1" "scope derived cow:" "clean_reencoded")
c4=$(scope_cow_extract "$m4" "scope derived cow:" "clean_reencoded")

# Allow bounded metadata overhead for 4x key directory/header (256 KiB).
meta=262144
w_lim=$(( (w1 * 3) / 2 + meta ))
t_lim=$(( (t1 * 3) / 2 + meta ))

check "spill scale: clean_payload_bytes_reencoded = 0 on both 1x and 4x (1x=$c1 4x=$c4)" test "$c1" -eq 0 -a "$c4" -eq 0
check "spill scale: written_bytes_4x <= 1.5 * written_bytes_1x + meta (1x=$w1 4x=$w4 lim=$w_lim)" test "$w1" -gt 0 -a "$w4" -le "$w_lim"
check "spill scale: temp_bytes_4x <= 1.5 * temp_bytes_1x + meta (1x=$t1 4x=$t4 lim=$t_lim)" test "$t1" -gt 0 -a "$t4" -le "$t_lim"

p1=$(scope_cow_check_parity cowscale s1 1 1) || bail "parity 1x failed: $p1"
p4=$(scope_cow_check_parity cowscale s4 1 1) || bail "parity 4x failed: $p4"
check "spill scale 1x: exact bidirectional parity and sift.check() = 0" grep -qx 'parity_s1|t|t|t' <<<"$p1"
check "spill scale 4x: exact bidirectional parity and sift.check() = 0" grep -qx 'parity_s4|t|t|t' <<<"$p4"

finish
