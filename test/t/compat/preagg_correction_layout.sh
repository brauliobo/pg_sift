#!/usr/bin/env bash
# The row corrections that VACUUM leaves for a granule preaggregate (SEC_TRANSFORM_CORRECTIONS) keep the layout of the library that wrote them:
# the older library (SIFT_CORR_PACKED_REF, default the last 6.0 commit that packed them back to back) folds updates of rows with text of every
# length, and the refresh of this tree applies those corrections without rescanning the base, answering as the plain aggregate with a clean
# sift.check; then this tree does the same with corrections of its own. Under SANITIZE a misaligned read of a correction aborts the backend.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"
REPO=${SIFT_REPO:?}
if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }
if ((PG_MAJOR != 18)); then echo '1..0 # SKIP the older libraries build on PostgreSQL 18 only (two library roots)'; exit 0; fi
newroot=$ROOT
build_old "${SIFT_CORR_PACKED_REF:-72827e1549}"; oldroot=$OLDROOT

plan 6
node_init base 23 "autovacuum = off
sift.async_maintenance = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0"
on_root() { node_stop base; use_root base "$1"; node_start base || bail "the server does not start on $1"; }

# fold FROM TO TEXT: rewrites the text and the value of the rows FROM..TO, and VACUUM folds the updates into corrections for the next refresh
fold() {
	sql base "UPDATE facts SET note = repeat('$3', id % 7 + 1), val = val + 1 WHERE id BETWEEN $1 AND $2" 'VACUUM (FREEZE) facts' >/dev/null
}
# refresh: refreshes the preaggregate; prints whether it succeeded, whether it read no base row and whether it read the corrections
refresh() {
	sql base 'SELECT sift.stats_reset()' "SELECT sift.maintain('facts_pa') IS NOT NULL" \
		"SELECT bool_and(value = 0) FROM sift.stats(local => true) WHERE name IN ('base_rows_rescanned', 'base_granules_decoded')" \
		"SELECT backend_visits > 0 FROM sift._test_phases() WHERE phase_id = 'col.compact.transform_log' AND unit = 'count'
		   AND resource_id = 'parse_corr_bytes.visits'" 2>&1
}
applied() { [[ $(sed -n 2,4p <<<"$out" | tr '\n' ' ') == 't t t ' ]] || { diag "refresh: ${out//$'\n'/ }"; return 1; }; }
answer='SELECT grp, count(*), sum(val), sum(length(note)) FROM facts GROUP BY grp ORDER BY grp'
same_as_plain() {
	local stored plain
	stored=$(sql base 'SET enable_seqscan = off' "$answer" 2>&1)
	plain=$(sql base 'SET sift.enable_agg = off' "$answer")
	[[ -n $plain && $stored == "$plain" ]] || { diag "stored: ${stored//$'\n'/ } / plain: ${plain//$'\n'/ }"; return 1; }
}
clean() { [[ $(sql base "SELECT count(*) FROM sift.check('facts_pa')") == 0 ]]; }

on_root "$oldroot"
sql base 'CREATE EXTENSION pg_sift' >/dev/null || bail "the older library does not load"
sql base >/dev/null <<'SQL' || bail "the older library did not write the index"
CREATE TABLE facts (id int PRIMARY KEY, grp int, val int, note text) USING sift_table;
INSERT INTO facts SELECT i, i % 16, i % 100, repeat('n', i % 13) FROM generate_series(1, 16384) i;
VACUUM (FREEZE, ANALYZE) facts;
CREATE INDEX facts_pa ON facts USING sift_preagg (grp) INCLUDE (val) WITH (granularity = 'granule', refresh = 'manual');
SQL
fold 1 50 p || bail "the older library did not fold the updates"

on_root "$newroot"
sql base 'CREATE EXTENSION pg_sift_test' >/dev/null || bail "pg_sift_test does not load"
out=$(refresh)
check "this tree applies the corrections of the older library without rescanning the base" applied
check "the preaggregate answers as the plain aggregate" same_as_plain
check "sift.check finds no fault" clean
fold 101 150 q || bail "this tree did not fold the updates"
out=$(refresh)
check "this tree applies its own corrections without rescanning the base" applied
check "the preaggregate still answers as the plain aggregate" same_as_plain
check "sift.check still finds no fault" clean
node_stop base
finish
