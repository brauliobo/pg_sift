#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and testing functions'
	exit 0
fi

. "$SIFT_REPO/test/t/col/f2/scope_cic_fixture.bash"

fanout_base() {
	local g=$1 geometry
	geometry=$(sql mem <<SQL
SET sift.test_limits = '$scope_limits';
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '256MB';
CREATE TABLE facts WITH (parallel_workers = 2) AS
	SELECT i AS id, (i - 1) % 4 AS entity_id, date '2025-01-01' + i % 7 AS day,
	i % 2 AS a, i % 3 AS b, i % 4 AS c, i % 5 AS d, i % 97 AS amount, i % 23 AS score,
	jsonb_build_object('x', i % 10, 'y', i % 11) AS j, NULL::timestamp AS deleted_at,
	date '2025-01-01' AS bucket FROM generate_series(1, $((64 * g))) i;
VACUUM (FREEZE, ANALYZE) facts;
SET sift.test_par_workers = 0;
CREATE INDEX facts_base ON facts USING sift_col(id, entity_id, day, a, b, c, d, amount, score, j, deleted_at, bucket)
	WITH (key_order = 'bucket, id', time_slice = '1 day', paths = 'j.* float8', preagg = 'off', track_changes = 'ctid');
SELECT count(*), sum(granules), max(granules), sum(rows), bool_and(level > 0), current_setting('sift.test_par_workers')
	FROM sift.parts('facts_base');
SQL
	) || bail "base failed"
	[[ $geometry == "1|$g|$g|$((64 * g))|t|0" ]] || bail "base geometry $geometry"
}

fanout_metrics() {
	awk -v g="$1" -v k="$2" -v workers="$3" '
		/scope (fanout|directory) (transition )?pid=/ {
			for (i = 1; i <= NF; i++) {
				if (split($i, a, "=") == 2) v[a[1]] = a[2]
			}
			pid = v["pid"]
			if ($4 == "transition") {
				if (v["bytes"] <= 0 || v["bytes"] > 16384) bad++
				transitions++
				delete v
				next
			}
			if (pid <= 0 || v["memberships"] <= 0 || !("hash" in v)) bad++
			if ($2 == "scope" && $3 == "fanout") {
				n = v["granules"]
				if (seen[pid]++ || n <= 0 || v["decodes"] != n || v["slices"] != n*k ||
					v["memberships"] != 64*n*k || v["scratch"] <= 0 || v["scratch"] > 65536) bad++
				digest[pid] = "hash" v["hash"]
				producers++
				fold += n
				runs += v["runs"]
				spills += v["spills"]
			} else {
				n = v["visited"]
				if (n <= 0 || v["memberships"] != 64*n || v["bytes"] <= 0 || v["bytes"] > 16384 ||
					v["written"] != (v["merge"] ? 0 : n*32) || v["read"] != n*32) bad++
				if (!v["merge"] && digest[pid] != "hash" v["hash"]) bad++
				merged += v["merge"]
				files += v["spill"]
				directories++
				entries += n
				if (n == g*k) final++
			}
			delete v
		}
		END {
			if (files != transitions || merged != (workers>0)) bad++
			if (k == 1024 && runs < 2) bad++
			if (spills != (k > 128 ? g : 0)) bad++
			exit bad || producers != workers+1 || fold != g || directories != producers+(workers>0) ||
				final != 1 || entries != (1+(workers>0))*g*k
		}'
}

fanout() {
	local g=$1 k=$2 mode=$3 workers=2 label="G=$1 K=$2 $3" result
	[[ $mode == serial ]] && workers=0
	sql mem "TRUNCATE links" "INSERT INTO links SELECT i, j, true FROM generate_series(0, 3) i,
		generate_series(1, $k) j" "VACUUM (FREEZE, ANALYZE) links" || bail "pairs"
	if [[ $g == 128 && $mode == cic ]]; then
		if [[ $k == 16 ]]; then
			scope_fixture_build "$label scan" "$g" cic cancel_scan
			scope_fixture_build "$label spill" "$g" cic cancel_spill
		fi
		scope_fixture_build "$label" "$g" cic
		result=$(cat "$(dir mem)/build.out")
	else
		result=$(sql mem 2>&1 <<SQL
$(scope_fixture_ddl "$workers")
SELECT 'workers', current_setting('sift.test_par_workers'), sift._test_mem_admitted();
SQL
		) || bail "$result"
		grep -qx "workers|$workers|0" <<<"$result" || bail "$label workers or admission"
	fi
	diag "$label"
	diag "$(grep -E 'scope (fanout|directory|summary) (transition )?pid=' <<<"$result")"
	check "$label stores all keys and slices" test "$(sql mem "SELECT nkeys, l0_slices
		FROM sift.scope_stats('facts_scope')")" = "$k|$((g*k))"
	check "$label one fold, bounded scratch and one visit per directory stage" fanout_metrics "$g" "$k" "$workers" <<<"$result"
	scope_fixture_check "$label" Current
	if [[ $mode == cic && $k == 16 ]]; then
		scope_fixture_check "$label" Current 16
		sql mem "DELETE FROM links WHERE entity_id = 1 AND group_id = 1" || bail "membership edit"
		scope_fixture_check "$label edited" 'Corrected with changes'
		local corrected=$scope_answer
		sql mem "DROP INDEX facts_scope" || bail "drop edited index"
		scope_fixture_ddl 0 | sql mem >/dev/null 2>&1 || bail "serial rebuild"
		scope_fixture_check "$label rebuilt" Current
		check "$label journal matches rebuild" test "$scope_answer" = "$corrected"
	fi
	sql mem "DROP INDEX facts_scope" || bail "drop scope"
}

done_testing
scope_fixture_init
for g in 8 32 128; do
	fanout_base "$g"
	fanout "$g" 4 serial
	if ((g == 128)); then
		for k in 1 4 16; do fanout "$g" "$k" cic; done
		fanout "$g" 16 parallel
		fanout "$g" 16 serial
	elif ((g == 8)); then
		for k in 33 128 129; do fanout "$g" "$k" serial; done
		fanout "$g" 1024 serial
	fi
	sql mem "DROP TABLE facts" || bail "drop facts"
done
finish
