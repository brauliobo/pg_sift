#!/usr/bin/env bash
# Two new map-measure keys in the last part of a scope larger than one refresh step: the staged build that adds them starts once,
# keeps its progress from step to step and settles, at five amounts of room left in each step
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP Format 2 testing only'; exit 0; fi
. "${SIFT_REPO:?}/test/t/lib/scope_staged.bash"
plan 20
node_init settle 0 "autovacuum = off
sift.async_maintenance = off
max_parallel_maintenance_workers = 0
maintenance_work_mem = '128MB'"
node_start settle || bail "start failed"
in_db() { PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 -h "$(node_sock settle)" -p "$(port settle)" -U postgres -d "$1"; }
for room in 1048576 1310720 1572864 1835008 2097152; do
	sql settle "CREATE DATABASE room_$room" || bail "create database failed"
	out=$({ staged_setup_sql; staged_steps_sql s 1 7 "$room"; staged_parity_sql; } | in_db "room_$room") || bail "budgeted refresh failed"
	while read -r line; do diag "$room: $line"; done <<<"$out"
	check "$room bytes of room: one staged build starts and completes" grep -Fxq 's-work|1|1' <<<"$out"
	check "$room bytes of room: the build settles within six steps and writes nothing after" awk -F'|' '
		$1 == "s" && $3 == "f" && $4 == "f" && !done {done = $2}
		$1 == "s" && done && $2 > done && ($3 != "f" || $5 != 0) {bad = 1}
		END {exit !(done && done <= 6 && !bad)}' <<<"$out"
	check "$room bytes of room: the seven steps write at most 1 MiB of WAL" awk -F'|' '
		$1 == "s" {wal += $5; n++} END {exit !(n == 7 && wal <= 1048576)}' <<<"$out"
	check "$room bytes of room: the answers match PostgreSQL and the scope verifies" grep -Fxq 'parity|0|0' <<<"$out"
done
finish
