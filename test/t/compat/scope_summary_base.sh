#!/usr/bin/env bash
# The scope summary an older library wrote (SIFT_SCOPE_BASE_REF, default the 6.0 commit before the summary build kept its keys in runs): this tree reads it
# and answers every measure kind (count, sum, avg, min and max of an int, a float8 with NULLs and NaN, the values and buckets of a JSON map, by month) from
# the stored summary as the heap does, before and after its own writes and promotion, and verifies it.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"
REPO=${SIFT_REPO:?}
if ((PG_MAJOR != 18)); then echo '1..0 # SKIP the older libraries build on PostgreSQL 18 only (two library roots)'; exit 0; fi
newroot=$ROOT
build_old "${SIFT_SCOPE_BASE_REF:-45f61f64cb}"; oldroot=$OLDROOT

plan 5
node_init base 22 "autovacuum = off
sift.async_maintenance = off"
on_root() { node_stop base; use_root base "$1"; node_start base || bail "the server does not start on $1"; }

join='FROM facts f JOIN members s ON s.member_id = f.member_id'
cases=(
	"SELECT f.kind, count(*), count(f.iv), sum(f.iv), avg(f.iv), min(f.iv), max(f.iv) $join WHERE s.key_id = 1 AND f.gone IS NULL GROUP BY 1"
	"SELECT f.kind, count(f.fv), sum(f.fv), avg(f.fv), min(f.fv), max(f.fv) $join WHERE s.key_id = 1 AND f.gone IS NULL GROUP BY 1"
	"SELECT f.kind, sum((f.metrics->>'m0')::float8), min((f.metrics->>'m0')::float8), max((f.metrics->>'m1')::float8),
		avg((f.metrics->>'m1')::float8) $join WHERE s.key_id = 1 AND f.gone IS NULL GROUP BY 1"
	"SELECT count(*) FILTER (WHERE (f.metrics->>'m0')::float8 < 1.0), count(*) FILTER (WHERE (f.metrics->>'m0')::float8 >= 4.0)
		$join WHERE s.key_id = 1 AND f.gone IS NULL"
	"SELECT date_trunc('month', f.at), count(*), sum(f.iv), sum(f.fv) $join WHERE s.key_id = 6 GROUP BY 1"
	"SELECT s.key_id, count(*), sum(f.iv), min(f.fv), max(f.fv) $join WHERE f.gone IS NULL GROUP BY 1"
)
hash() { sql base 'SET TimeZone = UTC' "SET sift.enable_agg = $1" "SELECT md5(string_agg(t::text, '|' ORDER BY t::text)) FROM ($2) t"; }
route() {
	sql base 'SET TimeZone = UTC' "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) $1" |
		grep -o '"Scope Source": "[^"]*"' | head -n 1
}
# every case: the heap's answer, read from the stored summary
answers_as_heap() {
	local q r
	for q in "${cases[@]}"; do
		r=$(route "$q")
		[[ $r == *'Stored summary'* && $(hash on "$q") == "$(hash off "$q")" ]] || { diag "case: ${q:0:80}... route: $r"; return 1; }
	done
}

on_root "$oldroot"
sql base 'CREATE EXTENSION pg_sift' \
	'CREATE TABLE members (member_id int, key_id int, PRIMARY KEY (member_id, key_id))' \
	'INSERT INTO members SELECT m, 1 + (m * 5 + j * 7) % 12 FROM generate_series(1, 300) m, generate_series(0, m % 4) j ON CONFLICT DO NOTHING' \
	"CREATE INDEX members_journal ON members USING sift_col (member_id, key_id) WITH (track_changes = 'ctid')" \
	'CREATE TABLE facts (id int, member_id int, at timestamptz, gone timestamptz, kind int2, iv int, fv float8, metrics jsonb)' \
	"INSERT INTO facts SELECT i, 1 + (i * 7919) % 300, timestamptz '2025-01-01 UTC' + (i % 400) * interval '1 day',
		CASE WHEN i % 13 = 0 THEN timestamptz '2026-06-01 UTC' END, (i % 4)::int2, CASE WHEN i % 11 = 0 THEN NULL ELSE (i * 37) % 1000 - 500 END,
		CASE WHEN i % 17 = 0 THEN NULL WHEN i % 23 = 0 THEN 'NaN'::float8 ELSE ((i * 13) % 200) / 8.0 - 10 END,
		CASE WHEN i % 5 = 0 THEN jsonb_build_object('m0', (i % 16) * 0.5) ELSE jsonb_build_object('m0', (i % 16) * 0.5, 'm1', (i % 9) - 2.5) END
		FROM generate_series(1, 12000) i" \
	"CREATE INDEX facts_col ON facts USING sift_col (id, member_id, at, gone, kind, iv, fv, metrics) WITH (key_order = 'id',
		paths = 'metrics.* float8', buckets = 'metrics.*: [1.0, 4.0]', scope = 'key_id: member_id -> members(member_id, key_id)')" \
	'VACUUM (FREEZE, ANALYZE) facts' 'VACUUM (ANALYZE) members' >/dev/null || bail "the older library did not write the index"
check "the older library answers from its summary as the heap" answers_as_heap

on_root "$newroot"
check "this tree answers from the older summary as the heap" answers_as_heap
check "this tree verifies the older index" sql base "SELECT sift.col_verify('facts_col', true)"
sql base "INSERT INTO facts SELECT 20000 + i, 1 + (i * 31) % 300, timestamptz '2025-09-01 UTC' + i % 30 * interval '1 day', NULL, (i % 4)::int2,
		i - 200, CASE WHEN i % 7 = 0 THEN 'NaN'::float8 ELSE i / 4.0 END, jsonb_build_object('m0', (i % 10) * 0.5) FROM generate_series(1, 400) i" \
	'INSERT INTO members VALUES (300, 6) ON CONFLICT DO NOTHING' "SELECT sift.col_promote('facts_col') IS NOT NULL" >/dev/null ||
	bail "the writes of this tree failed"
check "after its writes and a promotion this tree answers as the heap" answers_as_heap
check "and verifies the index" sql base "SELECT sift.col_verify('facts_col', true)"
node_stop base
finish
