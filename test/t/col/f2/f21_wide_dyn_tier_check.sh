#!/usr/bin/env bash
# Format 2.1 wide (SIFT_PART_F21_WIDE) and dynamic JSONB (SEC_DYN_JSONB) sift_table parts tiered to file://, beside a Format 2.0 control:
#   sift.check() = 0 before and after tiering, the remote wide descriptors drop SIFT_PART_DESC_F21_WIDE with their local extents,
#   the remote dynamic JSONB parts keep SEC_DYN_JSONB and still prune, and projected answers match a SeqScan exactly.
#   sift.check() finds a flipped byte of a non-key wide stream block and of a SEC_DYN_JSONB payload.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 17
node_init wdt 1 "shared_preload_libraries = 'pg_sift'
sift.format_version = '2.1'
sift.test_create_format1 = off
sift.async_maintenance = off
autovacuum = off
max_parallel_workers_per_gather = 0"
node_start wdt || bail "start failed"
STORE="$(dir wdt)/tier_store"
mkdir -p "$STORE"

WIDE_COLS=$(for k in $(seq 1 119); do printf ', c%s int NOT NULL' "$k"; done)
WIDE_VALS=$(for k in $(seq 1 119); do printf ', ((i * %s) %% 10000) + %s' $((k % 19 + 1)) "$k"; done)
wide_table() {
	echo "CREATE TABLE $1 (id int PRIMARY KEY, event_date timestamp NOT NULL$WIDE_COLS) USING sift_table WITH (autovacuum_enabled = false)"
	echo "INSERT INTO $1 SELECT i, timestamp '2020-01-01' + i * interval '1 minute'$WIDE_VALS FROM generate_series(1, $2) i"
	echo "SELECT sift.promote('$1')"
}
DYN_DOC="jsonb_build_object('score', i * 10, 'tag', 'cat_' || (i % 8), 'k_' || (i % 300), i)"
dyn_table() {
	echo "CREATE TABLE $1 (id int PRIMARY KEY, event_date timestamp NOT NULL, entity_id int NOT NULL, dims jsonb NOT NULL) USING sift_table WITH (autovacuum_enabled = false)"
	echo "SELECT sift.table_set_option('$1', 'skip_index', 'entity_id: bloom')"
	echo "INSERT INTO $1 SELECT i, timestamp '2020-01-01' + i * interval '1 minute', (i % 50) * 2, $DYN_DOC FROM generate_series(1, 2000) i"
	echo "SELECT sift.promote('$1')"
}
setup=()
while IFS= read -r line; do setup+=("$line"); done < <(wide_table facts_wide 2000; dyn_table docs_dyn_tier)
sql wdt "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE FUNCTION wide_part_bytes(regclass) RETURNS int8 AS 'pg_sift', 'sift_test_wide_part_bytes' LANGUAGE C STRICT" \
	"CREATE FUNCTION part_desc_flags(regclass, OUT part_gen int8, OUT remote bool, OUT section_flags int4) RETURNS SETOF record
		AS 'pg_sift', 'sift_test_part_desc_flags' LANGUAGE C STRICT" \
	"CREATE FUNCTION part_corrupt(regclass, text) RETURNS int8 AS 'pg_sift', 'sift_test_part_corrupt' LANGUAGE C STRICT" \
	"SET sift.test_limits = 'f2_granule_rows=256'" \
	"${setup[@]}" \
	"SET sift.format_version = '2.0'" \
	"CREATE TABLE facts_f20 (id int PRIMARY KEY, event_date timestamp NOT NULL, dims jsonb NOT NULL) USING sift_table WITH (autovacuum_enabled = false)" \
	"INSERT INTO facts_f20 SELECT i, timestamp '2020-01-01' + i * interval '1 minute', jsonb_build_object('score', i) FROM generate_series(1, 2000) i" \
	"SELECT sift.promote('facts_f20')" >/dev/null || bail "setup failed"

kinds() { sql wdt "SELECT bool_and(hdr_version = 2 AND (fmt21_flags & $2) = $2) FROM sift._test_f2_part_versions('$1')"; }
f20_flags() { sql wdt "SELECT (count(*) > 0) || ':' || bool_and(fmt21_flags = 0 AND NOT desc_f21) FROM sift._test_f2_part_versions('facts_f20')"; }
errors() { sql wdt "SELECT count(*) FROM sift.check('$1', true)"; }
check "facts_wide parts are wide and docs_dyn_tier parts carry SEC_DYN_JSONB" test "$(kinds facts_wide 1):$(kinds docs_dyn_tier 2)" == "t:t"
check "facts_f20 parts stay Format 2.0 ($(f20_flags))" test "$(f20_flags)" == "true:true"
check "local parts pass sift.check" test "$(errors facts_wide):$(errors docs_dyn_tier):$(errors facts_f20)" == "0:0:0"
sql wdt "SET sift.test_limits = 'f2_granule_rows=256'" "VACUUM (FREEZE) facts_wide, docs_dyn_tier, facts_f20" >/dev/null || bail "freeze failed"

Q_WIDE="SELECT event_date::date AS d, sum(c1::int8 + c60 + c119) AS s FROM facts_wide GROUP BY 1"
Q_DYN="SELECT entity_id, count(*) AS n, sum((dims->>'score')::int8) AS s, max(dims->>'k_7') AS k FROM docs_dyn_tier WHERE (dims->>'score')::int8 > 9000 OR dims->>'tag' = 'cat_3' GROUP BY 1"
diff_rows() {
	sql wdt "CREATE TEMP TABLE _on AS $1" "SET sift.enable_agg = off" "SET sift.enable_col_scan = off" "CREATE TEMP TABLE _off AS $1" \
		"SELECT count(*) FROM ((TABLE _on EXCEPT ALL TABLE _off) UNION ALL (TABLE _off EXCEPT ALL TABLE _on)) d"
}
ref_wide=$(sql wdt "SELECT md5(string_agg(r::text, ',' ORDER BY r.d)) FROM ($Q_WIDE) r")

sql wdt "SELECT sift.set_tier_policy('facts_wide', 'file://$STORE', '30 days')" \
	"SELECT sift.set_tier_policy('docs_dyn_tier', 'file://$STORE', '30 days')" \
	"VACUUM facts_wide" "VACUUM docs_dyn_tier" >/dev/null || bail "tiering failed"
tiered() { sql wdt "SELECT count(*) FROM sift.tier_status WHERE relation = '$1'::regclass"; }
remote() { sql wdt "SELECT count(*) FILTER (WHERE remote) || ':' || count(*) FILTER (WHERE NOT remote) || ':' || count(*) FILTER (WHERE remote AND section_flags & $2 <> 0) FROM part_desc_flags('$1')"; }
w_remote=$(remote facts_wide 512)
d_remote=$(remote docs_dyn_tier 1024)
d_same=$(sql wdt "SELECT count(*) || ':' || bool_and(d.section_flags & 1024 <> 0 AND (v.fmt21_flags & 2) = 2) FROM part_desc_flags('docs_dyn_tier') d
	JOIN sift._test_f2_part_versions('docs_dyn_tier') v USING (part_gen) WHERE d.remote")
diag "tier_status: facts_wide=$(tiered facts_wide) docs_dyn_tier=$(tiered docs_dyn_tier); remote:local:flagged facts_wide=$w_remote docs_dyn_tier=$d_remote"
check "both Format 2.1 tables are tiered" test "$(tiered facts_wide)" -ge 1 -a "$(tiered docs_dyn_tier)" -ge 1
check "the local wide extents are released" test "$(sql wdt "SELECT wide_part_bytes('facts_wide')")" == 0
check "remote wide descriptors drop SIFT_PART_DESC_F21_WIDE ($w_remote)" test "${w_remote%%:*}" -ge 1 -a "${w_remote##*:}" == 0 -a "$(cut -d: -f2 <<<"$w_remote")" == 0
check "remote docs_dyn_tier parts keep SEC_DYN_JSONB active ($d_remote $d_same)" \
	test "${d_remote%%:*}" -ge 1 -a "${d_remote%%:*}" == "${d_remote##*:}" -a "$d_same" == "${d_remote%%:*}:true"

check "remote wide projection matches the SeqScan and the local answer" \
	test "$(diff_rows "$Q_WIDE"):$(sql wdt "SELECT md5(string_agg(r::text, ',' ORDER BY r.d)) FROM ($Q_WIDE) r")" == "0:$ref_wide"
check "remote dynamic JSONB answer matches the SeqScan" test "$(diff_rows "$Q_DYN")" == 0
pruned() {
	sql wdt "SELECT coalesce(sum((n->'Sift'->'Granules'->>'$1')::int8), 0) FROM jsonb_path_query(
		sift_explain_json(\$q\$$2\$q\$), 'strict \$.**') n WHERE jsonb_typeof(n) = 'object' AND n ? 'Sift'"
}
sql wdt "CREATE FUNCTION sift_explain_json(q text) RETURNS jsonb LANGUAGE plpgsql AS \$\$
	DECLARE j jsonb; BEGIN EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO j; RETURN j; END \$\$" >/dev/null
zone=$(pruned 'Pruned By Zone Map' "SELECT count(*), sum(id) FROM docs_dyn_tier WHERE event_date > '2020-01-02 08:00'")
skip=$(pruned 'Pruned By Bloom Filter' "SELECT count(*), sum(id) FROM docs_dyn_tier WHERE entity_id = 51")
check "remote docs_dyn_tier parts prune by zone map ($zone) and skip index ($skip)" test "${zone:-0}" -gt 0 -a "${skip:-0}" -gt 0
Q_DYN_ZONE="SELECT count(*), sum(id) FROM docs_dyn_tier WHERE jsonb_typeof(dims->'score') = 'number' AND (dims->>'score')::bigint > 18000"
Q_DYN_SKIP="SELECT count(*), sum(id) FROM docs_dyn_tier WHERE dims->>'tag' = 'missing_tag'"
dyn_zone=$(pruned 'Pruned By Zone Map' "$Q_DYN_ZONE")
dyn_skip=$(pruned 'Pruned By Skip Index' "$Q_DYN_SKIP")
dyn_diff="$(diff_rows "$Q_DYN_ZONE"):$(diff_rows "$Q_DYN_SKIP")"
check "remote dynamic JSONB keys prune by zone map ($dyn_zone) and skip index ($dyn_skip) and match the SeqScan ($dyn_diff)" \
	test "${dyn_zone:-0}" -gt 0 -a "${dyn_skip:-0}" -gt 0 -a "$dyn_diff" == "0:0"
check "remote Format 2.1 tables pass sift.check" test "$(errors facts_wide):$(errors docs_dyn_tier)" == "0:0"

setup=()
while IFS= read -r line; do setup+=("$line"); done < <(wide_table facts_wide_bad 1500; dyn_table docs_dyn_bad)
sql wdt "SET sift.test_limits = 'f2_granule_rows=256'" "${setup[@]}" >/dev/null || bail "corruption fixture failed"
check "fresh local wide and SEC_DYN_JSONB parts pass sift.check" test "$(kinds facts_wide_bad 1):$(kinds docs_dyn_bad 2):$(errors facts_wide_bad):$(errors docs_dyn_bad)" == "t:t:0:0"
corrupted=$(sql wdt "SELECT part_corrupt('facts_wide_bad', 'wide') IS NOT NULL AND part_corrupt('docs_dyn_bad', 'dyn') IS NOT NULL")
[[ $corrupted == t ]] || bail "corrupt failed"
node_stop wdt
node_start wdt || bail "restart failed"
found() { sql wdt "SELECT count(*) FROM sift.check('$1', true) c WHERE c::text ~ '$2'"; }
check "sift.check finds the flipped block of a non-key wide stream" test "$(found facts_wide_bad 'Wide block')" -ge 1
check "sift.check finds the flipped SEC_DYN_JSONB payload" test "$(found docs_dyn_bad 'Section 0x|dynamic JSONB')" -ge 1
check "facts_f20 is untouched and sound ($(f20_flags))" test "$(f20_flags):$(errors facts_f20)" == "true:true:0"
traps=$(grep -cE 'TRAP:|PANIC:|terminated by signal' "$(dir wdt)/postgres.log" || true)
check "no TRAP/PANIC/signal in the server log ($traps)" test "$traps" -eq 0

finish
