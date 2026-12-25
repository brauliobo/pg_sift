#!/usr/bin/env bash
# A scope summary an older library wrote over deleted rows (SIFT_SCOPE_ABSORBED_BASE_REF, default the 6.0 commit before summaries left
# deleted rows out and counted column deltas): this tree reads it as leaving none out and counting no delta, and answers as the heap before
# and after a merge that drops those rows, a refresh that leaves later deletes out, a refresh that counts the cells of later column deltas
# and a merge that folds them, and verifies it; the older library then refuses the summary rather than subtract or patch them in again.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"
REPO=${SIFT_REPO:?}
if ((PG_MAJOR != 18)); then echo '1..0 # SKIP the older libraries build on PostgreSQL 18 only (two library roots)'; exit 0; fi
newroot=$ROOT
build_old "${SIFT_SCOPE_ABSORBED_BASE_REF:-625b3becb5}"; oldroot=$OLDROOT

plan 8
node_init base 24 "autovacuum = off
sift.async_maintenance = off"
on_root() { node_stop base; use_root base "$1"; node_start base || bail "the server does not start on $1"; }

query="SELECT l.k, f.kind, count(*), sum(f.x), min(f.y), max(f.y), sum((f.scores->>'p')::float8)
	FROM facts f JOIN links l ON l.m = f.m AND l.active GROUP BY 1, 2"
hash() { sql base "SET sift.agg_force = $1" "SET sift.enable_agg = $1" "SELECT md5(string_agg(t::text, '|' ORDER BY t::text)) FROM ($query) t"; }
route() {
	sql base 'SET sift.agg_force = on' "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) $query" |
		grep -o '"Scope Source": "[^"]*"' | head -n 1
}
answers_as_heap() {
	local r
	r=$(route)
	[[ $r == *'Stored summary'* && $(hash on) == "$(hash off)" ]] || { diag "route: $r"; return 1; }
}
refuses() { local out; ! out=$(hash on 2>&1) && diag "${out:0:200}"; }
verifies() { test -z "$(sql base "SELECT * FROM sift.check('facts_rollup', true)")"; }
settle() { sql base "$@" 'VACUUM facts' "SELECT status FROM sift.maintain('facts_rollup')" "SELECT status FROM sift.maintain('facts_rollup')" >/dev/null; }

on_root "$oldroot"
sql base 'CREATE EXTENSION pg_sift' \
	'CREATE TABLE links (m int NOT NULL, k int NOT NULL, active bool NOT NULL)' \
	'CREATE UNIQUE INDEX direct ON links (m, k) WHERE active' \
	'INSERT INTO links SELECT m, (m - 1) / 2048, true FROM generate_series(1, 32768) m' \
	"CREATE TABLE facts AS SELECT i id, i m, date '2025-01-01' + i % 31 AS day, i % 5 kind, i % 17 x, i % 19 y,
		jsonb_build_object('p', i % 7) scores FROM generate_series(1, 32768) i" \
	'VACUUM (FREEZE, ANALYZE) links' 'VACUUM (FREEZE, ANALYZE) facts' \
	"CREATE INDEX facts_base ON facts USING sift_col (id, m, day, kind, x, y, scores)
		WITH (key_order = 'm,day', paths = 'scores.* float8', preagg = 'off', track_changes = 'ctid')" \
	"CREATE INDEX facts_rollup ON facts USING sift_scope (m, day)
		WITH (pairs = 'links(m,k) using direct', dims = 'kind', measures = 'x,y,scores.*', refresh = 'manual')" >/dev/null ||
	bail "the older library did not write the index"
settle 'DELETE FROM facts WHERE id IN (1, 8192, 16384, 32767)' 'UPDATE facts SET x = x + 100 WHERE id IN (3, 9000)' ||
	bail "the older library did not refresh its summary"
check "the older library answers from its summary of deleted rows as the heap" answers_as_heap

on_root "$newroot"
check "this tree answers from the older summary as the heap" answers_as_heap
sql base "SELECT sift.merge('facts_base', true)" "SELECT status FROM sift.maintain('facts_rollup')" >/dev/null ||
	bail "the merge of this tree failed"
check "after a merge that drops the deleted rows this tree answers as the heap" answers_as_heap
settle 'DELETE FROM facts WHERE id IN (2, 4096, 20000)' || bail "the refresh of this tree failed"
check "after a refresh that leaves later deletes out this tree answers as the heap" answers_as_heap
settle 'UPDATE facts SET x = x + 100, y = y - 100 WHERE id IN (5, 12000, 30000)' || bail "the refresh of this tree failed"
check "after a refresh that counts the cells of later column deltas this tree answers as the heap" answers_as_heap
check "and verifies the summary" verifies
on_root "$oldroot"
check "the older library refuses the summary that leaves deleted rows out" refuses
on_root "$newroot"
sql base "SELECT sift.merge('facts_base', true)" "SELECT status FROM sift.maintain('facts_rollup')" >/dev/null ||
	bail "the merge of this tree failed"
check "after a merge that folds the counted cells this tree answers as the heap" answers_as_heap
node_stop base
finish
