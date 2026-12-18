#!/usr/bin/env bash
# A granule preaggregate over a two-hop list lookup keeps the raw cubes of its lookup (SEC_LOOKUP_RAW_CUBE) in the layout the library that wrote it chose:
# the older library (SIFT_RAW_CUBE_BASE_REF, default the last 6.0 commit with one raw cube per output cube) writes the index, and the refreshes of this tree
# copy its clean granules forward and answer as the plain aggregate; an index this tree writes stays the same across its own refreshes.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"
REPO=${SIFT_REPO:?}
if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }
if ((PG_MAJOR != 18)); then echo '1..0 # SKIP the older libraries build on PostgreSQL 18 only (two library roots)'; exit 0; fi
newroot=$ROOT
build_old "${SIFT_RAW_CUBE_BASE_REF:-6dd4e4e9b5}"; oldroot=$OLDROOT

plan 10
node_init base 23 "autovacuum = off
sift.async_maintenance = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0"
on_root() { node_stop base; use_root base "$1"; node_start base || bail "the server does not start on $1"; }

lookup="parent_id -> dim_a(parent_id, group_key) | dim_b(group_key, raw_k1=raw_k1, raw_k2=raw_k2) -> (out1, out2) where active = true bypass doc.mapped"
create_preagg() {
	sql base "SET sift.format_version = '2.4'" \
		"CREATE INDEX $1 ON facts USING sift_preagg (parent_id) WITH (unnest = 'doc.items', dims = 'out1, out2',
		 measures = 'avg(score), count(score), per_fact', granularity = 'granule', refresh = 'manual', list_lookup = '$lookup')"
}
answer='SELECT CASE WHEN f.doc ? '\''mapped'\'' THEN NULL ELSE m.out1 END, CASE WHEN f.doc ? '\''mapped'\'' THEN NULL ELSE m.out2 END,
	count((e->>'\''score'\'')::float8), sum((e->>'\''score'\'')::float8)
FROM facts f JOIN dim_a da ON da.parent_id = f.parent_id CROSS JOIN LATERAL jsonb_array_elements(f.doc->'\''items'\'') e
LEFT JOIN dim_b m ON NOT (f.doc ? '\''mapped'\'') AND m.group_key = da.group_key AND m.raw_k1 = e->>'\''raw_k1'\''
	AND m.raw_k2 = e->>'\''raw_k2'\'' AND m.active
GROUP BY 1, 2 ORDER BY 1, 2'
same_as_plain() {
	local stored plain
	stored=$(sql base 'SET enable_seqscan = off' "$answer" 2>&1)
	plain=$(sql base 'SET sift.enable_agg = off' "$answer")
	[[ -n $plain && $stored == "$plain" ]] || { diag "stored: ${stored//$'\n'/ } / plain: ${plain//$'\n'/ }"; return 1; }
}
# refresh INDEX ID: renames the outputs of the lookup row ID and rewrites the scores of four facts, then refreshes INDEX; prints whether it
# succeeded and, in the same session, how many of the three owners of the copy of the raw cubes it visited
refresh() {
	sql base "UPDATE dim_b SET out1 = out1 || 'x' WHERE id = $2" \
		"UPDATE facts SET doc = jsonb_set(doc, '{items,0,score}', '9') WHERE id BETWEEN 2000 * $2 AND 2000 * $2 + 3" 'VACUUM facts' \
		"SELECT sift.maintain('$1') IS NOT NULL" \
		"SELECT count(*) FILTER (WHERE backend_visits > 0) FROM sift._test_phases()
		 WHERE phase_id = 'col.lookup.raw_copy' AND unit = 'count'
		   AND resource_id IN ('copy_granule.visits', 'order_copied_dims.visits', 'source_view.visits')" 2>&1
}
copied() { [[ $(sed -n 2p <<<"$out") == 3 ]] || { diag "visited owners: ${out//$'\n'/ }"; return 1; }; }

on_root "$oldroot"
sql base 'CREATE EXTENSION pg_sift' >/dev/null || bail "the older library does not load"
sql base >/dev/null <<'SQL' || bail "the older library did not write the index"
CREATE TABLE dim_a (parent_id int PRIMARY KEY, group_key text NOT NULL);
CREATE TABLE dim_b (id int PRIMARY KEY, group_key text NOT NULL, raw_k1 text NOT NULL, raw_k2 text NOT NULL,
	active boolean NOT NULL, out1 text, out2 text);
CREATE INDEX dim_a_j ON dim_a USING sift_col (parent_id) WITH (track_changes = 'parent_id');
CREATE INDEX dim_b_j ON dim_b USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX dim_b_key ON dim_b (group_key, raw_k1, raw_k2);
INSERT INTO dim_a SELECT g, 'g0' FROM generate_series(1, 16) g;
INSERT INTO dim_b SELECT g + 1, 'g0', 'k' || g, 's0', true, 'a' || (g % 4), 'b' || (g % 2) FROM generate_series(0, 15) g;
CREATE TABLE facts (id int PRIMARY KEY, parent_id int NOT NULL, event_date date NOT NULL, doc jsonb NOT NULL);
INSERT INTO facts SELECT i, 1 + (i - 1) / 2048, date '2025-01-01',
	CASE WHEN i % 16 = 0 THEN '{"mapped": true}'::jsonb ELSE '{}'::jsonb END ||
	jsonb_build_object('items', jsonb_build_array(jsonb_build_object('raw_k1', 'k' || ((i - 1) / 4) % 16, 'raw_k2', 's0', 'score', (i % 5) + 1)))
FROM generate_series(1, 32768) i;
VACUUM (FREEZE, ANALYZE) dim_a, dim_b, facts;
CREATE INDEX facts_col ON facts USING sift_col (event_date, parent_id, id, doc)
WITH (key_order = 'parent_id, event_date', time_slice = '1 day', preagg = 'off', track_changes = 'ctid',
	paths = 'doc.mapped bool, doc.items[]{raw_k1 astext, raw_k2 astext, score float8}');
SQL
create_preagg facts_pa >/dev/null || bail "the older library did not write the preaggregate"

on_root "$newroot"
sql base 'CREATE EXTENSION pg_sift_test' >/dev/null || bail "pg_sift_test does not load"
out=$(refresh facts_pa 2)
check "the refresh of the index of the older library succeeds (${out//$'\n'/ })" test "${out%%$'\n'*}" = t
check "it copies the clean granules of the raw cubes from the stored layout" copied
check "the index of the older library answers as the plain aggregate" same_as_plain
out=$(refresh facts_pa 5)
check "the next refresh succeeds as well (${out//$'\n'/ })" test "${out%%$'\n'*}" = t
check "the index of the older library still answers as the plain aggregate" same_as_plain

sql base 'DROP INDEX facts_pa' >/dev/null || bail "DROP INDEX failed"
create_preagg facts_pa >/dev/null || bail "this tree did not write the preaggregate"
out=$(refresh facts_pa 9)
check "the refresh of the index of this tree succeeds (${out//$'\n'/ })" test "${out%%$'\n'*}" = t
check "it copies the clean granules of the raw cubes as well" copied
check "the index of this tree answers as the plain aggregate" same_as_plain
out=$(refresh facts_pa 13)
check "the next refresh of the index of this tree succeeds (${out//$'\n'/ })" test "${out%%$'\n'*}" = t
check "the index of this tree still answers as the plain aggregate" same_as_plain
node_stop base
finish
