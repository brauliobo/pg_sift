#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and testing functions'
	exit 0
fi

. "$SIFT_REPO/test/t/col/f2/scope_cic_fixture.bash"

scope_windows() {
	local layout=$1 granules=$2
	sed -n 's/^.*scope summary //p' <<<"$scope_output" | awk -v g="$granules" -v ids="$scope_pids" -v layout="$layout" '
		BEGIN {
			n = split(ids, pid, ",")
			for (i in pid) live[pid[i]] = 1
			p = layout == "one" ? 1 : g
		}
		/^samples=[0-9]+$/ { split($1, a, "="); samples++; if (a[2] > 8) bad = 1 }
		/^(manifest|shapes|fold) / {
			delete v
			for (i = 2; i <= NF; i++) {
				if ($i !~ /^[a-z]+=[0-9]+$/) bad = 1
				split($i, a, "="); v[a[1]] = a[2] + 0
			}
			if ($1 == "manifest") {
				manifests++
				if (v["parts"] != p || v["max"] <= 0 || v["max"] > 16) bad = 1
				next
			}
			if (v["peak"] <= 0 || v["peak"] > 262144 || v["max"] <= 0 || v["max"] > 64) bad = 1
			if ($1 == "shapes") {
				shapes++
				if (v["parts"] != p || v["dimensions"] != 4*g || v["zones"] != 9*g*24) bad = 1
				count = g
			} else {
				if (!live[v["pid"]] || seen[v["pid"]]++ || !("first" in v) || v["end"] > g || v["first"] in ends) bad = 1
				ends[v["first"]] = v["end"]
				count = v["end"] - v["first"]
				if (count <= 0 || v["spans"] != (p == 1 ? 1 : count) || v["zones"] != 4*count*24) bad = 1
				folds++
			}
			if (v["dir"] != 64*count || v["windows"] != (p == 1 ? int((count+63)/64) : count)) bad = 1
		}
		END {
			for (i = at = 0; i < n; i++) {
				if (!(at in ends)) exit 1
				at = ends[at]
			}
			exit bad || manifests != 1 || samples != 1 || shapes != 1 || folds != n || at != g
		}'
}

scope_measure() {
	local label=$1 granules=$2 mode=$3 leader retained peak shared limit=2097152
	check "$label bounded metadata and contiguous granule coverage" scope_windows "$layout" "$granules"
	leader=$(sed -n 's/.*scope inference pid=[0-9]* leader=\([0-9]*\) retained=.*/\1/p' <<<"$scope_output")
	retained=$(sed -n 's/.*scope inference .* retained=\([0-9]*\)$/\1/p' <<<"$scope_output")
	[[ $leader =~ ^[1-9][0-9]*$ && $retained =~ ^[1-9][0-9]*$ && $retained -le $leader ]] || bail "missing inference readings"
	if [[ $mode == serial ]]; then
		limit=6291456
		grep -qx "summary|$scope_pids|0|build|$granules|0" <<<"$scope_output" || bail "serial work"
		! grep -q 'scope launch' <<<"$scope_output" || bail "serial DSM launch"
	else
		grep -q '^summary|[0-9]*|2|parallel|' <<<"$scope_output" || bail "parallel work"
		shared=$(sed -nE 's/.*scope launch layout=([0-9]+) lengths=([0-9]+) dsm=([0-9]+)$/\1 \2 \3/p' <<<"$scope_output" |
			awk 'NF == 3 && $1 > 0 && $2 > 0 && $3 >= $1 + $2 {print $1 + $2}')
		[[ $shared =~ ^[1-9][0-9]*$ ]] || bail "$label missing DSM sizes"
		peak=$(sed -nE 's/.*id=([0-9]+) pid=([0-9]+) sift scope build: participant granules = ([0-9]+), directory loads = [0-9]+, peak bytes = ([0-9]+), budget = ([0-9]+)$/\1 \2 \3 \4 \5/p' <<<"$scope_output" |
			awk -v ids="$scope_pids" -v g="$granules" '
			BEGIN { if (split(ids, pid, ",") != 3) exit 1; for (i in pid) live[pid[i]]=1 }
			{
				if (!live[$2] || seen[$2]++ || who[$1]++ || $3 != int(g/3) + ($1 < g%3) || $4 <= 0 || $4 > $5 || $5 > 1835008) exit 1
				done += $3
				if ($4 > peak) peak = $4
			}
			END { if (done != g || !who[0] || !who[1] || !who[2]) exit 1; print peak }
		') || bail "$label participant IDs, work or budgets"
		check "$label shared layout and output lengths fit 512 KiB" test "$shared" -le 524288
		if [[ $mode == cic ]]; then
			[[ -z $previous ]] || check "$label participant peak grows by at most a quarter" test "$((4 * peak))" -le "$((5 * previous))" -o \( "$granules" -le 512 -a "$peak" -le 1048576 \)
			previous=$peak
		fi
	fi
	check "$label retained metadata fits 256 KiB" test "$retained" -le 262144
	check "$label leader at inference fits its private share" test "$leader" -le "$limit"
}

done_testing
scope_fixture_init
controls=$(knob SIFT_SCOPE_CONTROL_GRANULES 2048 128)
for layout in many one; do
	previous=
	for granules in 128 512 2048; do
		scope_fixture_base "$layout" "$granules"
		for mode in serial parallel cic; do
			[[ $granules -gt $controls && $mode != cic ]] && continue
			label="$layout $granules $mode"
			scope_fixture_build "$label" "$granules" "$mode"
			scope_fixture_check "$label" Current
			scope_measure "$label" "$granules" "$mode"
			sql mem "DROP INDEX facts_scope" || bail "drop scope"
		done
		sql mem "DROP TABLE facts" || bail "drop facts"
	done
done

scope_fixture_base one 128
scope_fixture_build rollback 128 parallel rollback
scope_fixture_build cancel_scan 128 cic cancel_scan
scope_fixture_build cancel_spill 128 cic cancel_spill
scope_fixture_build online 128 cic edit
scope_fixture_check online 'Corrected with changes'
corrected=$scope_answer
sql mem "DROP INDEX facts_scope" || bail "drop online index"
scope_fixture_build fresh 128 serial
scope_fixture_check fresh Current
check "online correction matches a fresh serial build" test "$corrected" = "$scope_answer"
for group in 0 2 3; do
	scope_fixture_check fresh Current "$group"
done
finish
