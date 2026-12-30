#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# Deletes of rows that still wait in the shards of a hot partition fill several pages of pending deletes: no deleted row comes back, neither at once nor after a restart, a crash and VACUUM.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi

plan 10
node_init pd 0 "autovacuum = off
sift.async_maintenance = off"
node_start pd || bail "start failed"
sql pd "CREATE EXTENSION pg_sift_test CASCADE" "CREATE EXTENSION pageinspect" \
	"CREATE TABLE stored (id int, v int) USING sift_table WITH (autovacuum_enabled = false)" \
	"CREATE TABLE facts (id int, v int) WITH (autovacuum_enabled = false)" "CREATE INDEX facts_idx ON facts USING sift_col (id, v)" \
	"INSERT INTO stored SELECT i, i FROM generate_series(1, 12000) i" "INSERT INTO facts SELECT i, i FROM generate_series(1, 12000) i" >/dev/null || bail "setup failed"
out=$(sql pd "SELECT sift._test_f2_l0_hot_promote('stored', false)::text || sift._test_f2_l0_hot_promote('facts_idx', true)")
[[ $out == truetrue ]] || bail "no hot partition: $out"
for ((i = 20000; i < 26000; i += 200)); do
	for t in stored facts; do echo "INSERT INTO $t SELECT g, 0 FROM generate_series($i + 1, $i + 200) g;"; done
done >"$(dir pd)/writes.sql"
for ((i = 20000; i < 24000; i += 200)); do
	for t in stored facts; do echo "DELETE FROM $t WHERE id > $i AND id <= $i + 200;"; done
done >>"$(dir pd)/writes.sql"
node_psql pd -v ON_ERROR_STOP=1 -f "$(dir pd)/writes.sql" >/dev/null || bail "writes failed"
pending_pages() {
	sql pd "SELECT count(*) FROM generate_series(1, pg_relation_size('$1') / 8192 - 1) b WHERE substr(get_raw_page('$1', b::int), 25, 4) = '\\x4c454450'"
}
for r in stored facts_idx; do
	out=$(pending_pages $r)
	check "$r: the deletes wait on more than one page ($out)" test "$out" -gt 1
done
WANT="14000 1 122007000"
rows_are_right() {
	local t out
	for t in stored facts; do
		out=$(sql pd "SET enable_seqscan = $([[ $t == facts ]] && echo off || echo on)" "SELECT count(*) || ' ' || min(id) || ' ' || sum(id) FROM $t WHERE id > 0")
		check "$t $1: no deleted row is back" test "$out" == "$WANT"
	done
}
rows_are_right "after the deletes"
node_stop pd; node_start pd || bail "restart failed"
rows_are_right "after a restart"
crash pd; node_start pd || bail "recovery failed"
rows_are_right "after a crash"
sql pd "VACUUM stored" "VACUUM facts" >/dev/null || bail "vacuum failed"
rows_are_right "after VACUUM"
finish
