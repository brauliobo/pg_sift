((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# Shared by upgrade_compat.sh and upgrade_compat_standby.sh (sourced after common.bash): the zoo of objects one library writes and another opens, and the
# checks of one object kind (it verifies with sift.check and answers as the heap).
CONF="autovacuum = off
sift.async_maintenance = off
max_prepared_transactions = 8
sift.on_corruption = quarantine
wal_level = replica"

# KIND|INDEX|QUERY through the sift paths|QUERY through the heap (empty: the same text with every sift path off)
OBJECTS=(
	"bm25|docs_idx|SELECT count(*), sum(n) FROM docs WHERE body @@> 'alpha3 beta4'"
	"col|docs_col|SELECT g, count(*), sum(n) FROM docs GROUP BY g ORDER BY g"
	"key-cut|kc_cut|SELECT k, count(*), sum(v) FROM kc GROUP BY k ORDER BY k"
	"key-auto|kc_auto|SELECT k, sum(v) FROM kc GROUP BY k ORDER BY k"
	"partitioned|pt_col|SELECT g, count(*), sum(n) FROM pt GROUP BY g ORDER BY g"
	"scope|events_col|SELECT count(*), sum(v), min(id) FROM events e WHERE e.dim_a_id IN (SELECT dim_a_id FROM tenant_scope WHERE tenant_id = 5)"
	"connect|fact_col|SELECT d.id % 7, count(*), sum(f.v) FROM fact f JOIN dim d ON d.id = f.dim_id GROUP BY 1 ORDER BY 1"
	"track-ctid|trk_c_col|SELECT g, count(*), sum(v) FROM trk_c GROUP BY g ORDER BY g"
	"track-id|trk_i_col|SELECT g, count(*), sum(v) FROM trk_i GROUP BY g ORDER BY g"
	"sift_table|tbl|SELECT g, count(*), sum(n) FROM tbl GROUP BY g ORDER BY g"
	"value-store|vs_1|SELECT n, count(*), count(DISTINCT a) FROM vs GROUP BY n ORDER BY n"
	"value-store-2|vs_2|SELECT b, count(*) FROM vs WHERE n < 5 GROUP BY b ORDER BY b LIMIT 20"
)
COLIDX="'docs_col','kc_cut','kc_auto','events_col','fact_col','dim_col','trk_c_col','trk_i_col','vs_1','vs_2'"

D=$TAPDIR/compat_snap
trap '[[ $NFAIL -ne 0 ]] || rm -rf "$D"; cleanup' EXIT
ON=("SET sift.enable_agg = on" "SET seq_page_cost = 10000")
OFF=("SET sift.enable_agg = off" "SET sift.enable_scan = off" "SET sift.enable_col_scan = off" "SET enable_indexscan = off" "SET enable_bitmapscan = off")
answer() { sql "$1" "${@:2}" 2>&1 | tr '\n' ' '; }
# agree NODE INDEX QUERY [HEAPQUERY]: the answer through the sift paths is the heap's
agree() { local n=$1 want got; want=$(answer "$n" "${OFF[@]}" "${4:-$3}"); got=$(answer "$n" "${ON[@]}" "$3"); out="sift: $got / heap: $want"; [[ $got == "$want" && $got != *ERROR* && -n $got ]]; }
SIFT_RELS="(SELECT array_agg(c.oid::regclass) FROM pg_class c JOIN pg_am a ON a.oid = c.relam WHERE a.amname IN ('sift', 'sift_col', 'sift_table') AND c.relkind IN ('i', 'r'))"
# old_verify_fns NODE: compat_old.check_rows(relations), the verification of the library an older standby of NODE runs. The standby has the catalog of NODE, whose sift.check is this tree's
# function, and a library of an older release may not have its entry point: the entry points of the older library's own verification are bound here, while this tree's library runs
# (a C function is looked up at its first call)
old_verify_fns() {
	sql "$1" "SET check_function_bodies = off" "CREATE SCHEMA compat_old" \
		"CREATE FUNCTION compat_old.verify(regclass, bool) RETURNS void LANGUAGE C STRICT AS 'pg_sift', 'sift_verify'" \
		"CREATE FUNCTION compat_old.col_verify(regclass, bool) RETURNS void LANGUAGE C STRICT AS 'pg_sift', 'sift_col_verify'" \
		"CREATE FUNCTION compat_old.table_verify(regclass) RETURNS bigint LANGUAGE C STRICT AS 'pg_sift', 'sift_table_verify'" "RESET check_function_bodies" \
		"CREATE FUNCTION compat_old.check_rows(regclass[]) RETURNS SETOF text LANGUAGE plpgsql AS \$f\$ DECLARE r regclass; am text; BEGIN FOREACH r IN ARRAY \$1 LOOP
			SELECT a.amname INTO am FROM pg_class c JOIN pg_am a ON a.oid = c.relam WHERE c.oid = r;
			BEGIN CASE am WHEN 'sift' THEN PERFORM compat_old.verify(r, true); WHEN 'sift_col' THEN PERFORM compat_old.col_verify(r, true); ELSE PERFORM compat_old.table_verify(r); END CASE;
			EXCEPTION WHEN OTHERS THEN RETURN NEXT r::text || ' ' || SQLERRM; END; END LOOP; END \$f\$" >/dev/null
}
# on_older_library NODE: the node runs a library older than this tree's over a catalog that has compat_old
on_older_library() { [[ ${NODE_ROOT[$1]:-$newroot} != "$newroot" && $(sql "$1" "SELECT to_regprocedure('compat_old.check_rows(regclass[])') IS NOT NULL") == t ]]; }
old_problem_sql() { echo "SELECT p FROM compat_old.check_rows($1) p"; }
problem_sql() { echo "SELECT c.index::text || ' ' || c.problem || ' ' || coalesce(c.detail, '') FROM unnest($1) u, LATERAL sift.check(u) c"; }
relations() { printf -v "$1" 'coalesce((SELECT array_agg(inhrelid::regclass) FROM pg_inherits WHERE inhparent = %s::regclass), ARRAY[%s::regclass])' "$2" "$2"; }
problems() {
	if on_older_library "$1"; then sql "$1" "$(old_problem_sql "$2")" 2>&1
	else sql "$1" "$(problem_sql "$2")" 2>&1; fi
}
sound() { local rels; relations rels "$2"; out=$(problems "$1" "$rels"); [[ -z $out ]]; }
sound_all() {
	if on_older_library "$1"; then out=$(sql "$1" "$(old_problem_sql "$SIFT_RELS")" 2>&1); [[ -z ${2:-} ]] || out=$(grep -vE "^(${2//,/|}) " <<<"$out" || true)
	else out=$(sql "$1" "SELECT index::text || ' ' || problem FROM sift.check() WHERE index::text <> ALL ('{${2:-}}')" 2>&1); fi
	[[ -z $out ]]
}
compat_statements() {
	local mode=$1 older=$2 o kind ix q p rels
	printf '%s\n' '\set ON_ERROR_STOP off'
	if [[ $mode == check || $mode == restore ]]; then
		printf 'SELECT %s AS compat_old \\gset\n' "$older"
		for o in "${OBJECTS[@]}"; do
			IFS='|' read -r kind ix q p <<<"$o"
			[[ " ${REFUSED_KINDS:-} " != *" $kind "* ]] || continue
			relations rels "'$ix'"
			printf '\\echo compat_verify_%s\n\\if :compat_old\n' "$kind"
			old_problem_sql "$rels"
			printf ';\n\\else\n'
			problem_sql "$rels"
			printf ';\n\\endif\n'
		done
	fi
	printf '%s\n' '\echo compat_setup'
	if [[ $mode == check ]]; then printf '%s;\n' "${OFF[@]}"; else printf '%s;\n' "${ON[@]}"; fi
	for o in "${OBJECTS[@]}"; do
		IFS='|' read -r kind ix q p <<<"$o"
		[[ $mode == read || " ${REFUSED_KINDS:-} " != *" $kind "* ]] || continue
		[[ $mode != check ]] || q=${p:-$q}
		printf '\\echo compat_answer_%s\n%s;\n' "$kind" "$q"
	done
}
compat_collect() {
	local -n result=$1
	local mode=$2 node=$3 runner=${4:-sql} older=false line key=setup
	if [[ ${NODE_ROOT[$node]:-$newroot} != "$newroot" ]]; then older="to_regprocedure('compat_old.check_rows(regclass[])') IS NOT NULL"; fi
	while IFS= read -r line; do
		if [[ $line == compat_setup ]]; then
			key=setup
		elif [[ $line =~ ^compat_(verify|answer)_([a-z0-9_-]+)$ ]]; then
			key=${BASH_REMATCH[1]}_${BASH_REMATCH[2]}
		else
			result[$key]+="$line "
		fi
	done < <(compat_statements "$mode" "$older" | "$runner" "$node" 2>&1)
}
compat() { # DIRECTION VARIANT NODE [report] [ANSWERS]: one COMPAT line per kind, with optional captured answers
	local dir=$1 var=$2 n=$3 o kind ix q p ok got want
	local -A heap=() answers=()
	local -n sift=${5:-answers}
	compat_collect heap check "$n"
	compat_collect "${5:-answers}" read "$n"
	for o in "${OBJECTS[@]}"; do
		IFS='|' read -r kind ix q p <<<"$o"
		ok=FAIL got=${sift[answer_$kind]:-} want=${heap[answer_$kind]:-}
		if [[ " ${REFUSED_KINDS:-} " == *" $kind "* ]]; then
			[[ -z ${sift[setup]:-} && $got =~ ERROR.*this\ build.*reads && $got == *REINDEX* && $got != *corrupted* ]] && ok=PASS
			echo "# COMPAT $kind $dir $var refused $ok"
			check "$dir/$var: $kind ($ix) is refused with the format error" test "$ok" == PASS
			[[ $ok == PASS ]] || diag "$got"
			continue
		fi
		out="verify: ${heap[verify_$kind]:-} sift: $got / heap: $want"
		[[ -z ${sift[setup]:-}${heap[setup]:-}${heap[verify_$kind]:-} && -n $got && $got != *ERROR* && $got == "$want" ]] && ok=PASS
		echo "# COMPAT $kind $dir $var $ok"
		[[ ${4:-} == report ]] || check "$dir/$var: $kind ($ix) verifies and answers as the heap" test "$ok" == PASS
		[[ $ok == PASS ]] || diag "$out"
	done
}
heap_counts() { sql "$1" "SELECT 'docs=' || count(*) FROM docs" "SELECT 'tbl=' || count(*) FROM tbl" "SELECT 'trk=' || count(*) FROM trk_c" "SELECT 'vs=' || count(*) FROM vs" | tr '\n' ' '; }


# zoo_create NODE [DOWNGRADE_ROWS]: every index kind of the matrix on generic data
zoo_create() {
	local downgrade_rows=${2:-$ROWS}
	sql "$1" "CREATE EXTENSION pg_sift" \
	"CREATE TABLE docs (id int PRIMARY KEY, g int, n int, body text)" \
	"INSERT INTO docs SELECT i, i % 9, i % 100, 'alpha' || i % 5 || ' beta' || i % 11 FROM generate_series(1, $downgrade_rows) i" \
	"CREATE INDEX docs_idx ON docs USING sift (body)" "CREATE INDEX docs_col ON docs USING sift_col (id, g, n)" \
	"CREATE TABLE kc (id int PRIMARY KEY, k int, v int)" "INSERT INTO kc SELECT i, i % 20, i % 50 FROM generate_series(1, $ROWS) i" \
	"CREATE INDEX kc_cut ON kc USING sift_col (id, k, v) WITH (key_cut = 'k')" "CREATE INDEX kc_auto ON kc USING sift_col (k, v)" \
	"CREATE TABLE pt (id int, g int, n int) PARTITION BY RANGE (id)" \
	"CREATE TABLE pt1 PARTITION OF pt FOR VALUES FROM (0) TO ($((ROWS / 2)))" "CREATE TABLE pt2 PARTITION OF pt DEFAULT" \
	"INSERT INTO pt SELECT i, i % 9, i % 100 FROM generate_series(1, $ROWS) i" "CREATE INDEX pt_col ON pt USING sift_col (id, g, n)" \
	"CREATE TABLE tenant_scope (dim_a_id int NOT NULL, tenant_id int NOT NULL, PRIMARY KEY (dim_a_id, tenant_id))" \
	"INSERT INTO tenant_scope SELECT m, 1 + (m * 31 + j * 13) % 12 FROM generate_series(1, 400) m, generate_series(0, 5) j WHERE j < m % 7 ON CONFLICT DO NOTHING" \
	"CREATE TABLE events (id int PRIMARY KEY, dim_a_id int, created_at timestamptz, v int)" \
	"INSERT INTO events SELECT i, 1 + (i * 7919) % 420, timestamptz '2026-01-01' + (i % 300) * interval '1 day', i % 10 FROM generate_series(1, $ROWS) i" \
	"CREATE INDEX events_col ON events USING sift_col (id, dim_a_id, created_at, v) WITH (scope = 'tenant_id: dim_a_id -> tenant_scope(dim_a_id, tenant_id) max_multiplicity(64)')" \
	"CREATE TABLE dim (id int PRIMARY KEY, name text)" "INSERT INTO dim SELECT i, 'd' || i FROM generate_series(1, 50) i" "CREATE INDEX dim_col ON dim USING sift_col (id, name)" \
	"CREATE TABLE fact (id int PRIMARY KEY, dim_id int REFERENCES dim (id), v int)" "INSERT INTO fact SELECT i, 1 + i % 50, i % 30 FROM generate_series(1, $ROWS) i" \
	"CREATE INDEX fact_col ON fact USING sift_col (id, dim_id, v)" \
	"CREATE TABLE trk_c (id int PRIMARY KEY, g int, v int)" "INSERT INTO trk_c SELECT i, i % 8, i % 60 FROM generate_series(1, $ROWS) i" \
	"CREATE INDEX trk_c_col ON trk_c USING sift_col (id, g, v) WITH (track_changes = 'ctid')" \
	"CREATE TABLE trk_i (id int PRIMARY KEY, g int, v int)" "INSERT INTO trk_i SELECT i, i % 8, i % 60 FROM generate_series(1, $downgrade_rows) i" \
	"CREATE INDEX trk_i_col ON trk_i USING sift_col (id, g, v) WITH (track_changes = 'id')" \
	"CREATE TABLE tbl (id int, g int, n int) USING sift_table" "INSERT INTO tbl SELECT i, i % 9, i % 100 FROM generate_series(1, $ROWS) i" "VACUUM tbl" \
	"CREATE TABLE vs (id int, a text, b text, n int)" \
	"INSERT INTO vs SELECT i, md5(i::text) || md5((i + 1)::text), 'b' || i % 13, i % 10 FROM generate_series(1, $ROWS) i" "ANALYZE vs" \
	"CREATE INDEX vs_1 ON vs USING sift_col (id, a, n)" "CREATE INDEX vs_2 ON vs USING sift_col (a, b, n)" >/dev/null
}
