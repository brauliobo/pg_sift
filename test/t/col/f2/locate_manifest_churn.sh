#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/lifecycle.bash"

lifecycle_start
fixture
locate_probes life
for n in 0 4 16; do
	log="$(dir life)/lookup$n"
	locate_hold life SIFT_F2_GATE_LOCATE_PUBLISHED "$log"
	sql life "SET sift.test_phase_gate=$G" "SET client_min_messages=debug1" \
		"UPDATE facts SET v=v+1 WHERE id=42 RETURNING v" \
		"SELECT 'refs=' || locate_refs(), 'pins=' || locate_pins('facts_col')" >"$log" 2>&1 &
	writer=$!
	locate_publish life facts_col "$n" "$log"
	wait "$writer" || bail "writer"
	locate_check "$log" "manifest $n" 1 1 0
	check "bounded visits across four ranges" awk '
		/sift locate work:/ {
			split($0, a, /attempts=| retries=| parts=/)
			n++
			if (a[2] != 1 || a[3] != 0 || a[4] < 1 || a[4] > 4) exit 1
		}
		END {if (!n) exit 1}' "$log"
done
check "exact updated row" test "$(sql life "SELECT v FROM facts WHERE id=42")" = 45
finish
