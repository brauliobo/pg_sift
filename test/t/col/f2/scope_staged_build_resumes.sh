#!/usr/bin/env bash
# A staged scope build across a cancelled step, new backends and inserts made while it runs: the build resumes where its last committed
# step left it and publishes the parts it started from; the parts inserted later (one with two keys the build lacks) follow in a refresh of that summary
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP Format 2 testing only'; exit 0; fi
. "${SIFT_REPO:?}/test/t/lib/scope_staged.bash"
plan 5
node_init resume 0 "autovacuum = off
sift.async_maintenance = off
max_parallel_maintenance_workers = 0
maintenance_work_mem = '128MB'"
node_start resume || bail "start failed"
room=1572864
started=$({ staged_setup_sql; staged_steps_sql a 1 2 $room; } | sql resume) || bail "first steps failed"
cancelled=$({ echo 'BEGIN;'; staged_steps_sql b 3 3 $room; echo 'ROLLBACK;'; } | sql resume) || bail "cancelled step failed"
{ echo "SET sift.test_limits='f2_granule_rows=128';"; staged_insert_sql 16512 64 '{"p":1}'; staged_insert_sql 16576 64 '{"t":5,"u":6}'; } | sql resume ||
	bail "inserts failed"
resumed=$({ staged_steps_sql c 4 12 $room; staged_parity_sql; } | sql resume) || bail "resumed steps failed"
out=$started$'\n'$cancelled$'\n'$resumed
while read -r line; do diag "$line"; done <<<"$out"
check "the first two steps start one staged build and keep it" grep -Fxq 'a-work|1|0' <<<"$out"
check "the cancelled step starts nothing" grep -Fxq 'b-work|0|0' <<<"$out"
check "the build resumes and completes without starting again; the late parts need no other build" grep -Fxq 'c-work|0|1' <<<"$out"
check "the refresh settles within the nine resumed steps and writes nothing after" awk -F'|' '
	$1 == "c" && $3 == "f" && $4 == "f" && !done {done = $2}
	$1 == "c" && done && $2 > done && ($3 != "f" || $5 != 0) {bad = 1}
	END {exit !(done && done < 12 && !bad)}' <<<"$out"
check "the answers match PostgreSQL and the scope verifies" grep -Fxq 'parity|0|0' <<<"$out"
finish
