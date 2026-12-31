#!/usr/bin/env bash
# sift.status tells an index that is being built from one that a failed build left behind
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 3
node_init build 41 "autovacuum = off
sift.async_maintenance = off"
node_start build || bail "start failed"
sql build "CREATE EXTENSION pg_sift" "CREATE TABLE facts (id int PRIMARY KEY, k1 int)" "INSERT INTO facts SELECT g, g % 7 FROM generate_series(1, 1000) g" >/dev/null || bail "setup failed"
state() { sql build "SELECT coalesce((SELECT state FROM sift.status(i.oid::regclass)), 'none') FROM pg_class i WHERE relname = 'facts_c'"; }
builds() { [[ $(sql build "SELECT count(*) FROM pg_stat_progress_create_index WHERE phase LIKE 'waiting for writers%'") == 1 ]]; }

sess_open build writer
sess_say writer "BEGIN; UPDATE facts SET k1 = 8 WHERE id = 1;"
wait_for "[[ \$(sql build \"SELECT count(*) FROM pg_stat_activity WHERE state = 'idle in transaction'\") == 1 ]]" 60 || bail "the writer did not start"
sess_open build builder
sess_say builder "CREATE INDEX CONCURRENTLY facts_c ON facts USING sift_col (id, k1);"
check "the build waits for the writer" wait_for builds 60
out=$(state)
check "an index that is being built is reported as building" test "$out" = building
sess_say writer "COMMIT;"
sess_close writer
sess_close builder
out=$(state)
check "and as ready when the build ends" test "$out" != building -a "$out" != invalid -a "$out" != none

finish
