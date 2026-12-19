#!/usr/bin/env bash
# The coverage table (docs/COVERAGE.md): what sift accelerates and what falls back to the normal PostgreSQL plan, generated from one file,
# docs/coverage.tsv, and proven by running its sample queries on a test cluster.
#
#   scripts/run/coverage.sh [--check] [--rows REGEX] [--keep] [-v] [--format F]         run the proofs of the rows (--check also proves the proofs);
#                                                                                   F: f2 (default, Format 2.0), f1 (Format 1, the testing build) or release (the release build:
#                                                                                   no test setting is set or read; test/col/format.sh)
#   scripts/run/coverage.sh --gen                                                       write docs/COVERAGE.md and the coverage block of README.md when it has one
#   scripts/run/coverage.sh --docs                                                      the checks that need no cluster: the table, the results file, the generated docs
#   scripts/run/coverage.sh --pct [--tier quick|full] [--baseline REF]                  run the variant matrices (test/matrix/run.py) on this build and on the
#                                                                                   build of REF (default: the newest release tag), write docs/results/coverage-pct.tsv
#   scripts/run/coverage.sh --pct --verify                                              recompute this build's counts and fail when they differ from the file (nightly)
#
# Each row of docs/coverage.tsv that has a sample query runs with EXPLAIN on a private fixture database (test/col/fixture.sql,
# test/col/coverage_data.sql): the plan must have the node it claims (Sift aggregate provider, Sift BM25 Search, Sift BM25 Count, a bitmap scan on the
# sift index) or none (the normal plan), and the result must equal the one of the same query with every sift plan off
# (sift.enable_agg and enable_scan off, no btree or bitmap scans). A row claiming an error runs its statement and
# expects that SQLSTATE, and, when the row names a setting that avoids it, the statement without the error under that setting. Rows
# without a query are "doc only" (none left: a claim about a setting, a catalog or a replica has a query that observes it, `true`, or an
# `external:` proof on a second cluster). --check exits 1 when a claim is wrong, a sample query returns another result than the normal plan, the
# table is malformed, or docs/COVERAGE.md and the coverage block of README.md are not the ones --gen writes (the docs would drift).
#
# A row with a `since` feature is the claim of a branch that is not merged yet. The file declares the feature in a line
# `#feature<TAB>id<TAB>branch<TAB>marker file[<TAB>regex]`; the feature is in the build when the marker file (a fixture the branch adds, or one
# whose `-- expect:` it changes: the regex) is in the tree. Until
# then the table says "pending merge" and --check expects the claim NOT to hold (the result must still equal the normal plan); once the marker
# is in the tree the same row is a plain row that must hold, so a merge needs no edit but `scripts/run/coverage.sh --gen` for the docs.
#
# Needs the scripts/pgtest.sh cluster installed and started (SIFT_TMP, SIFT_PORT); scripts/ci.sh runs it as the job `coverage`.
# Columns of docs/coverage.tsv (tab separated, no tab or newline inside a field; `\n` in a query is a newline):
#   1 id  2 area  3 query/feature  4 status (Yes|Partly|No|Error)  5 condition or reason (the setting that avoids an Error)  6 engine
#   7 example  8 notes  9 proof (fixture or test)  10 check  11 query (or @fixture name; `\n` is a newline; a line `-- pre: PSQL` runs first)
#   12 since (a #feature id)  13 avoid ("name = value", Error rows)  14 README family ("NN:short SQL": the rows with the same NN are one row of the
#      table in README.md, in the order of NN; its status is the one they share, Partly when they differ; its engine, the first of its first row)
# check: agg | plain | scan | count | bitmap | noscan | ok | true | error:SQLSTATE | external:NAME (a proof on a second cluster, below), each of
#   the first six optionally followed by " ~ REGEX" or " !~ REGEX" on the plan (test/col/coverage.sql)
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -euo pipefail

REPO=$(cd "$(dirname "$0")/../.." && pwd)
export SIFT_TMP=${SIFT_TMP:-/tmp/sift-arch}
TSV=${COVERAGE_TSV:-$REPO/docs/coverage.tsv}
OUT=$SIFT_TMP/coverage
DB=sift_coverage
PCT=${COVERAGE_PCT:-$REPO/docs/results/coverage-pct.tsv}
FORMAT= CHECK= GEN= DOCS= DOPCT= VERIFY= TIER=full BASELINE= ROWS= KEEP= VERBOSE= FIXROWS=${COVERAGE_ROWS:-2000}

while (( $# )); do
	case $1 in
		--check) CHECK=1 ;; --gen) GEN=1 ;; --docs) DOCS=1 ;; --pct) DOPCT=1 ;; --verify) VERIFY=1 ;; --keep) KEEP=1 ;; -v|--verbose) VERBOSE=1 ;;
		--tier) TIER=$2; shift ;; --baseline) BASELINE=$2; shift ;;
		--rows) ROWS=$2; shift ;; --format) FORMAT=$2; shift ;;
		*) sed -n '2,36p' "$0"; exit 1 ;;
	esac
	shift
done
. "$REPO/test/col/format.sh"
: "${FORMAT:=$(format_default)}"
format_valid "$FORMAT" || { sed -n '2,36p' "$0"; exit 1; }

log() { printf '[coverage %s] %s\n' "$(date +%T)" "$*" >&2; }
sql() { PGOPTIONS='-c client_min_messages=warning -c lc_messages=C' SIFT_DB=${SQLDB:-$DB} "$REPO/scripts/pgtest.sh" psql -v ON_ERROR_STOP=1 -qAt "$@"; }

# ---------- the table ----------
# the features of the rows that are not in this tree yet: " id id ", from the #feature lines (id, branch, marker file that the branch adds), in P; found once per table file
declare -A PENDING=()
pending_features() {
	[[ -n ${PENDING[$TSV]+x} ]] || PENDING[$TSV]=$(awk -F'\t' -v repo="$REPO" '$1 == "#feature" { f = repo "/" $4; if (system("test -e \"" f "\"" ($5 == "" ? "" : " && grep -Eq -e \"" $5 "\" \"" f "\"")) != 0) p = p " " $2 } END { print p " " }' "$TSV")
	P=${PENDING[$TSV]}
}

# tree_files: the paths under test/col/fixtures, test/sql, test/t and scripts, relative to the tree, that the proofs and tests of the files name
tree_files() { (cd "$REPO" && find test/col/fixtures test/sql test/t scripts -mindepth 1); }
# the awk functions on the names of tree_files (the first file of the awk run): fixture(NAME), test(NAME) (test/sql/NAME.sql or test/t/NAME.*) and script(NAME)
TREE_AWK='
	FNR == NR { have[$0] = 1; tn = split($0, tpart, "/"); tb = tpart[tn]; td = substr($0, 1, length($0) - length(tb))
	            for (ti = 1; ti <= length(tb); ti++) if (substr(tb, ti, 1) == ".") tprefix[td substr(tb, 1, ti - 1)] = 1; next }
	function fixture(x) { return ("test/col/fixtures/" x ".sql") in have }
	function test(x) { return ("test/sql/" x ".sql") in have || ("test/t/" x) in tprefix }
	function script(x) { return ("scripts/" x ".sh") in have || ("scripts/run/" x ".sh") in have }
'

# validate: the rules of the file; prints the errors and returns 1 when there is one
validate() {
	pending_features
	awk -F'\t' "$TREE_AWK"'
		function bad(m) { printf "docs/coverage.tsv:%d: %s: %s\n", FNR, $1, m; n++ }
		$1 == "#feature" { if (NF < 4 || NF > 5 || $2 == "" || $4 == "") bad("a #feature line is #feature, id, branch, marker file, optional regex of the file"); feat[$2] = 1; next }
		/^#/ || $1 == "id" { next }
		NF != 14 { bad("expected 14 tab separated fields, found " NF); next }
		rows != "" && $1 !~ rows { next }
		{
			pend = $12 != "" && index(P, " " $12 " ")
			if ($12 != "") used[$12] = $1
			if ($1 !~ /^[A-Z]+[0-9]+$/) bad("id must look like A01")
			if ($1 in seen) bad("duplicate id"); seen[$1] = 1
			if ($4 !~ /^(Yes|Partly|No|Error)$/) bad("status must be Yes, Partly, No or Error")
			if ($2 == "" || $3 == "" || $6 == "" || $7 == "") bad("area, feature, engine and example are required")
			if ($9 == "") bad("a row names its proof (fixture:, test:, script: or scenario:)")
			if ($4 != "Yes" && $5 == "") bad("a Partly, No or Error row says why (condition, reason, or the setting to avoid)")
			if ($10 !~ /^((agg|plain|scan|count|bitmap|noscan|ok)( !?~ .+)?|true|error:[0-9A-Z][0-9A-Z][0-9A-Z][0-9A-Z][0-9A-Z]|external:[a-z-]+)$/) bad("unknown check " $10)
			if ($11 == "-" || $11 == "") bad("every row has a proof query")
			if ($4 == "Yes" && $10 !~ /^(agg|scan|count|bitmap|ok|true|external:)/) bad("a Yes row claims a sift plan, a result or a probe")
			if ($4 == "No" && $10 !~ /^(plain|noscan|ok|true)/) bad("a No row claims the normal plan")
			if ($4 == "Error" && $10 !~ /^(error:|true|external:)/) bad("an Error row claims a SQLSTATE")
			if ($10 !~ /^error:/ && $13 != "") bad("only an error row has an avoid setting")
			if ($14 != "" && $14 !~ /^[0-9][0-9]:./) bad("README family must be NN:short SQL")
			if ($14 != "") { k = substr($14, 1, 2); if (k in famname && famname[k] != $14) bad("README family " k " has two names"); famname[k] = $14 }
			if ($11 ~ /^@/ && !pend && !fixture(substr($11, 2))) bad("no fixture " substr($11, 2))
			np = split($9, pf, ",")
			for (i = 1; i <= np && !pend; i++) {
				k = index(pf[i], ":"); kind = substr(pf[i], 1, k - 1); name = substr(pf[i], k + 1)
				if (kind == "fixture" && !fixture(name)) bad("no fixture " name)
				else if (kind == "test" && !test(name)) bad("no test " name)
				else if (kind == "script" && !script(name)) bad("no script " name)
				else if (kind == "scenario" && name !~ /^(insert|update|delete|abort|vacuum|hot|recycle|held|maint)$/) bad("no scenario " name)
				else if (kind !~ /^(fixture|test|script|scenario)$/) bad("proof must be fixture:NAME, test:NAME, script:NAME or scenario:NAME, not " pf[i])
			}
		}
		END { for (u in used) if (!(u in feat)) bad("since " u " (" used[u] ") is no #feature"); exit n > 0 }
	' rows="$ROWS" P="$P" <(tree_files) "$TSV"
}

# ---------- generation ----------
# status of a row as the table shows it
STATUS_AWK='
	function md(s) { gsub(/\|/, "\\|", s); return s }
	function pend(f) { return f != "" && index(P, " " f " ") }
	function status(st, cond, since) {
		if (pend(since)) cond = (cond == "" ? "" : cond "; ") "in a branch, pending merge"
		return st (cond == "" ? "" : " (" md(cond) ")")
	}
	function code(s) { return s == "" ? "" : "`" md(s) "`" }
	function proofs(p,   a, n, i, k, out) {
		n = split(p, a, ",")
		for (i = 1; i <= n; i++) { k = index(a[i], ":"); out = out (i > 1 ? ", " : "") substr(a[i], 1, k - 1) " `" substr(a[i], k + 1) "`" }
		return out
	}
'

# the variant matrices (docs/results/coverage-pct.tsv, written by --pct): the share of each family the pushdown answers, before and now
gen_pct() {
	[[ -s $PCT ]] || return 0
	awk -F'\t' -v tsv="$TSV" "$STATUS_AWK"'
		BEGIN { while ((getline l < tsv) > 0) { split(l, c, "\t"); if (c[14] ~ /^[0-9][0-9]:/) nm[substr(c[14], 1, 2)] = substr(c[14], 4) } }
		$1 == "family" || /^#/ { next }
		{
			k = $1 SUBSEP $2
			if ($8 ~ /^v[0-9]/) { bp[k] = $7; bb = $8; next }
			ap[k] = $7; ab = $8; dt = $9; v[k] = $3; d[k] = $5; test[$1] = $10; key[++n] = k; fam[n] = $1; sub_[n] = $2
		}
		END {
			print "## Variant matrices\n"
			print "A percentage is the share of a generated matrix of query variants (`test/matrix/run.py`) that the pushdown answers with the rows of the normal plan:"
			print "covered / (variants - by design). The variants come from the server and the source (key types from `pg_type`, aggregates from `pg_aggregate`,"
			print "functions from `pg_proc`, sizes from `src/agg/topn/tourn.h`, join kinds from the grammar); a variant that keeps the normal plan is named by its refusal"
			print "slug (`SET sift.explain_refusals = on`), and the registry of `src/agg/refuse.h` says which slugs are by design. `scripts/run/coverage.sh --pct` recomputes"
			print "them (the nightly job `coverage-pct` verifies the file), measured on " ab " (" dt ") against " bb ".\n"
			for (i = 1; i <= n; i++) {
				if (!(fam[i] in done)) {
					done[fam[i]] = 1
					printf "### %s\n\nTests: %s.\n\n| Sub-family | Variants | By design | Covered at %s | Covered at %s |\n|---|---|---|---|---|\n", nm[fam[i]], proofs(test[fam[i]]), bb, ab
					for (j = 1; j <= n; j++) if (fam[j] == fam[i] && sub_[j] !~ /^refused:/)
						printf "| %s | %s | %s | %s%% | %s%% |\n", (sub_[j] == "*" ? "**all**" : md(sub_[j])), v[key[j]], d[key[j]], bp[key[j]], ap[key[j]]
					g = ""
					for (j = 1; j <= n; j++) if (fam[j] == fam[i] && sub_[j] ~ /^refused:/)
						g = g (g == "" ? "" : ", ") "`" substr(sub_[j], 9) "` " v[key[j]] (d[key[j]] > 0 ? " (by design)" : "")
					if (g != "") printf "\nVariants that keep the normal plan, by refusal slug: %s.\n", g
					print ""
				}
			}
		}' "$PCT"
}

gen_full() {
	cat <<'EOF'
# What sift covers

Generated from [coverage.tsv](coverage.tsv) by `scripts/run/coverage.sh --gen`; `scripts/run/coverage.sh --check` runs the sample query of each row with
`EXPLAIN` on a test cluster and fails when a row claims what the plan does not do (the job `coverage` of `scripts/ci.sh`). Edit the `.tsv`,
never this file.

- **Yes**: the query runs on a sift index or table (`Sift aggregate provider` for aggregates on a `sift_col` index or a `sift_table`,
  `Custom Scan (Sift BM25 Search)` / `Sift BM25 Count` for the BM25 `sift` index) when the planner can prove the result equals the normal plan's and the cost
  says it pays. A table of a few thousand rows is cheaper on the normal plan: the check raises `seq_page_cost` so that the shape, not the size,
  decides. The proof of a row is its fixture (`test/col/fixtures/<name>.sql`, run by `scripts/run/coldiff.sh` against `sift.enable_agg = off`
  on every variant and heap state) or a regress test.
- **Partly (condition)**: Yes when the condition holds; otherwise the row below it, or the normal plan.
- **No (reason)**: the query keeps the normal PostgreSQL plan. It is correct, never wrong and never an error, only not accelerated.
  `SET sift.enable_agg = off` shows that plan for any query.
- **Error (setting)**: sift raises an error (SQLSTATE `0A000` unless the row says so) instead of a result; the row names the setting or the
  rewrite that avoids it.
- **in a branch, pending merge**: the feature is on a branch that is not in this tree yet; the build of this tree falls back to the normal plan
  for it, and the check fails when that stops being true. The check finds the feature by a file the branch adds (the `#feature` lines of
  the `.tsv`), so after the merge the same row is checked as a plain Yes and only `scripts/run/coverage.sh --gen` is left to run.
- Every row has a sample query. A `true` query is a self-check (same result as the normal plan inside a transaction, with a second
  session writing, at several worker counts, a catalog or a setting); a few run on a second cluster (a hot standby, a logical publisher).

To see what a query does: `EXPLAIN (COSTS OFF) <query>`; a `Sift aggregate provider` with `Aggregates`, `Group Key` and `Lookup Joins`
lines is the column index at work, `Sift BM25 Search` / `Sift BM25 Count` is the BM25 index, anything else is the normal plan.

EOF
	gen_pct
	pending_features
	awk -F'\t' -v P="$P" "$STATUS_AWK"'
		/^#/ || $1 == "id" { next }
		{ n[$4]++; total++; if (pend($12)) npend++; if ($10 ~ /^external:/) ext++; row[++r] = $0 }
		END {
			printf "%d rows: %d Yes, %d Partly, %d No, %d Error; every row has a sample query (%d run on a second cluster); %d pending merge.\n\n", total, n["Yes"], n["Partly"], n["No"], n["Error"], ext, npend
			print "| Id | Area | Query / feature | Covered by sift? | Index or engine | Example | Notes |"
			print "|---|---|---|---|---|---|---|"
			for (i = 1; i <= r; i++) {
				split(row[i], f, "\t")
				notes = md(f[8]); if (f[9] != "") notes = notes (notes == "" ? "" : " ") "Proof: " proofs(f[9]) "."
				printf "| %s | %s | %s | %s | %s | %s | %s |\n", f[1], md(f[2]), md(f[3]), status(f[4], f[5], f[12]), md(f[6]), code(f[7]), notes
			}
		}' "$TSV"
}

# the coverage block of README.md: the counts and one row per README family (column 14) of docs/coverage.tsv
gen_block() {
	echo '<!-- coverage:start (generated by `scripts/run/coverage.sh --gen` from docs/coverage.tsv; do not edit by hand) -->'
	awk -F'\t' -v pct="$PCT" '
		BEGIN { while ((getline l < pct) > 0) { split(l, c, "\t"); if (c[2] == "*" && c[8] !~ /^v[0-9]/) now[c[1]] = c[7] "%" } }
		/^#/ || $1 == "id" { next }
		{ n[$4]++; total++ }
		$14 != "" {
			k = $14 + 0; name[k] = substr($14, index($14, ":") + 1); max = k > max ? k : max
			if (!((k, $4) in seen)) { seen[k, $4] = 1; kinds[k]++; st[k] = $4 }
			if (!(k in eng)) { eng[k] = $6; sub(/[ ,+].*/, "", eng[k]) }
		}
		END {
			printf "[docs/COVERAGE.md](docs/COVERAGE.md) lists %d query shapes with a sample each (%d Yes, %d Partly, %d No, %d Error), checked on a test cluster by `scripts/run/coverage.sh --check`. The analytics shapes by family (a percentage is the share of a generated matrix of query variants the pushdown answers with the rows of the normal plan, see [variant matrices](docs/COVERAGE.md#variant-matrices)):\n\n", total, n["Yes"], n["Partly"], n["No"], n["Error"]
			print "| query shape | covered | engine |"
			print "|---|---|---|"
			for (k = 1; k <= max; k++) if (k in name) printf "| %s | %s | %s |\n", name[k], (sprintf("%02d", k) in now ? now[sprintf("%02d", k)] : kinds[k] > 1 ? "Partly" : st[k]), eng[k]
		}' "$TSV"
	echo; echo '<!-- coverage:end -->'
}

# README.md with its coverage block replaced by the generated one
readme_with_block() {
	local blk
	blk=$(mktemp "${TMPDIR:-/tmp}/sift-coverage-block.XXXXXX")
	gen_block >"$blk"
	awk 'FNR == NR { b = b $0 "\n"; next } /^<!-- coverage:start/ { printf "%s", b; skip = 1; next } /^<!-- coverage:end -->/ { skip = 0; next } !skip' "$blk" "$REPO/README.md"
	rm -f "$blk"
}

generate() { gen_full >"$1/COVERAGE.md"; readme_with_block >"$1/README.md"; }

# ---------- the proofs ----------
# the database of the proofs: the format setting first (a new session reads it), then the fixtures in one session (n and seed are fixture.sql's only: coverage_data.sql
# has its own default size), then VACUUM (FREEZE, ANALYZE) after their commit
setup_db() {
	SQLDB=postgres sql -c "DROP DATABASE IF EXISTS $DB WITH (FORCE)" -c "DROP ROLE IF EXISTS sift_cov_user" -c "CREATE DATABASE $DB"
	sql -c "CREATE EXTENSION pg_sift"
	format_apply "$FORMAT"
	sql -f "$REPO/test/col/run.sql" -f "$REPO/test/col/coverage.sql" -c '\o /dev/null' -c "\\set n $FIXROWS" -c '\set seed 0' -f "$REPO/test/col/fixture.sql" \
		-c '\o' -c '\unset n' -c '\unset seed' -f "$REPO/test/col/coverage_data.sql"
	sql -c "VACUUM (FREEZE, ANALYZE)"
}

# the psql script that runs every selected row, one RESET ALL and one coverage.check each; the query (a fixture's text, or the row's without its `-- pre:` lines) inline,
# without the last newline, as a backquoted cat gives it
write_script() {
	awk -F'\t' -v fx="$REPO/test/col/fixtures" -v rows="$ROWS" '
		function lit(s) { gsub(/\047/, "\047\047", s); return "\047" s "\047" }
		function quote(s) { if (index(s, "$cov$")) { print "coverage: the query of " $1 " has the quote $cov$ of the proofs script" > "/dev/stderr"; exit 1 }; return "$cov$" s "$cov$" }
		/^#/ || $1 == "id" || $10 ~ /^external:/ { next }
		rows != "" && $1 !~ rows { next }
		{
			pre = ""; body = ""
			if ($11 ~ /^@/) { src = fx "/" substr($11, 2) ".sql"; while ((getline l < src) > 0) body = body l "\n"; close(src) }
			else {
				q = $11; gsub(/\\n/, "\n", q); n = split(q, ln, "\n")
				for (i = 1; i <= n; i++) if (ln[i] ~ /^-- pre: /) pre = pre substr(ln[i], 9) "\n"; else body = body ln[i] "\n"
			}
			printf "%s", pre
			print "RESET ALL;"
			print "SELECT coverage.check(" lit($1) ", " lit($10) ", " quote(substr(body, 1, length(body) - 1)) ", " ($13 == "" ? "NULL" : lit($13)) ");"
		}' "$TSV" >"$OUT/rows.sql.body" || return 1
	{ echo "\\set ON_ERROR_STOP 0"; echo "LOAD 'pg_sift';"; echo "\\o /dev/null"; echo "TRUNCATE coverage.results;"; cat "$OUT/rows.sql.body"; echo "\\o"; } >"$OUT/rows.sql"
}

# ---------- proofs on a second cluster (check external:NAME: the function ext_NAME_prep runs beside the rows, ext_NAME_run, when there is one, after them) ----------
# side NAME ARGS: scripts/pgtest.sh on the cluster $SIFT_TMP/side-NAME (own data, socket and leak gate; the install and port of this run)
side() { local n=$1 root=${SIFT_ROOT:-$SIFT_TMP/root}; shift; SIFT_FORMAT=$(format_num "$FORMAT") SIFT_TMP=$SIFT_TMP/side-$n SIFT_ROOT=$root SIFT_PORT=${SIFT_PORT:-56100} "$REPO/scripts/pgtest.sh" "$@"; }
# side_conf NAME LINES...: the postgresql.conf of a fresh side cluster, small enough to run beside the others
side_conf() {
	local n=$1; shift
	{ echo "port = ${SIFT_PORT:-56100}"; echo "listen_addresses = ''"; echo "unix_socket_directories = '$SIFT_TMP/side-$n/sock'"; echo "shared_buffers = 32MB"; side "$n" conf; printf '%s\n' "$@"; } \
		>>"$SIFT_TMP/side-$n/data/postgresql.conf"
}

# L10: publishing a sift_table under wal_level = logical raises 0A000 at CREATE PUBLICATION without pg_sift in shared_preload_libraries
ext_logical_prep() {
	local out
	side logical new-data "$SIFT_TMP/side-logical/data" || return 1
	side_conf logical "wal_level = logical" || return 1
	side logical start || return 1
	side logical psql -qAt -c "CREATE EXTENSION pg_sift" -c "CREATE TABLE cv_pub (id int PRIMARY KEY, v int) USING sift_table" >/dev/null || return 1
	out=$(side logical psql -v VERBOSITY=sqlstate -qAt -c "CREATE PUBLICATION cv_p FOR TABLE cv_pub" 2>&1 || true)
	[[ $out == *0A000* ]] || { echo "CREATE PUBLICATION of a sift_table raised: ${out:-nothing}"; return 1; }
	side logical stop || return 1
	echo "shared_preload_libraries = 'pg_sift'" >>"$SIFT_TMP/side-logical/data/postgresql.conf"
	side logical start || return 1
	side logical psql -qAt -c "CREATE PUBLICATION cv_p FOR TABLE cv_pub" -c "INSERT INTO cv_pub VALUES (1, 1)" >/dev/null || { echo "the publication or the INSERT still fails with pg_sift in shared_preload_libraries"; return 1; }
}

# D07: a hot standby (pg_basebackup of this cluster, then WAL replay of later changes) serves the primary's result from a SiftAgg plan on a
# sift_col index and on a sift_table, and a BM25 match from a Sift BM25 Search / Sift BM25 Count plan
ext_standby_prep() {
	pg_basebackup -h "$SIFT_TMP/sock" -p "${SIFT_PORT:-56100}" -U postgres -D "$SIFT_TMP/side-standby/data" -X stream -c fast -R || return 1
	# pgtest.sh start empties postgresql.auto.conf, where -R wrote primary_conninfo: the standby would stay at the state of the base backup
	side_conf standby "primary_conninfo = 'host=$SIFT_TMP/sock port=${SIFT_PORT:-56100} user=postgres'" || return 1
	side standby start
}
ext_standby_run() {
	local lsn q want got bm="SELECT count(*) FROM orders WHERE memo @@> 'damaged'"
	local aggs=('SELECT grp, count(*), sum(v) FROM cv_dml GROUP BY grp' 'SELECT grp, count(*), sum(i4) FROM cv_tt GROUP BY grp')
	sql -c "INSERT INTO cv_dml SELECT 9000 + i, i % 5, i, i, 'r' FROM generate_series(1, 300) i" -c "INSERT INTO cv_tt SELECT * FROM cv_types WHERE id <= 60" || return 1
	lsn=$(sql -c "SELECT pg_current_wal_lsn()")
	for _ in $(seq 150); do
		[[ $(SIFT_DB=$DB side standby psql -qAt -c "SELECT pg_last_wal_replay_lsn() >= '$lsn'") == t ]] && break
		sleep 0.2
	done
	for q in "${aggs[@]}"; do
		want=$(sql -c "SELECT coverage.rows_text(\$\$$q\$\$)")
		got=$(SIFT_DB=$DB side standby psql -qAt -c "LOAD 'pg_sift'" -c "SELECT CASE WHEN pg_is_in_recovery() AND coverage.same(\$\$$q\$\$) THEN coverage.rows_text(\$\$$q\$\$) END" | grep -v '^LOAD$')
		[[ -n $got && $got == "$want" ]] || { echo "the standby returned [${got:-no SiftAgg plan or not in recovery}] for $q, the primary [$want]"; return 1; }
	done
	want=$(sql -c "$bm")
	got=$(SIFT_DB=$DB side standby psql -qAt -c "LOAD 'pg_sift'" -c "SELECT CASE WHEN coverage.plan_of(\$q\$$bm\$q\$) ~ 'Custom Scan \\(Sift BM25 (Search|Count)\\)' THEN ($bm)::text END" | grep -v '^LOAD$')
	[[ -n $got && $got == "$want" ]] || { echo "the standby returned [${got:-no Sift BM25 Search plan}] for the BM25 match, the primary [$want]"; return 1; }
}

ext_record() {
	sql -v id="$1" -v ok="$2" -v detail="$3" <<<"SELECT coverage.record(:'id', 'external', :'ok'::boolean, CASE WHEN :'ok'::boolean THEN 'ok' ELSE 'plan' END, nullif(:'detail', ''), NULL)" >/dev/null
}

# the external rows of this run: id, side name, function prefix
external_rows() {
	local id check name
	while IFS=$'\t' read -r id check; do
		[[ -z $ROWS || $id =~ $ROWS ]] || continue
		check=${check#external:}; name=ext_${check//-/_}
		printf '%s\t%s\t%s\n' "$id" "$check" "$name"
	done < <(awk -F'\t' '$10 ~ /^external:/ { print $1 "\t" $10 }' "$TSV")
}
# external_start: the prep of each external row in the background (its status in $OUT/ext-ID.rc, its messages in $OUT/ext-ID.msg)
EXT_PIDS=()
external_start() {
	local id side name
	while IFS=$'\t' read -r id side name; do
		rm -rf "$SIFT_TMP/side-$side"; mkdir -p "$SIFT_TMP/side-$side"
		{ rc=0; "${name}_prep" >"$OUT/ext-$id.msg" 2>&1 || rc=1; echo $rc >"$OUT/ext-$id.rc"; } &
		EXT_PIDS+=($!)
	done < <(external_rows)
}
# external_finish: after the rows, the run of each external row whose prep held, its side cluster stopped and its verdict recorded
external_finish() {
	local id side name msg ok p
	for p in ${EXT_PIDS[@]+"${EXT_PIDS[@]}"}; do wait "$p" || true; done
	EXT_PIDS=()
	while IFS=$'\t' read -r id side name; do
		ok=true
		if [[ $(<"$OUT/ext-$id.rc") != 0 ]]; then ok=false msg=$(<"$OUT/ext-$id.msg")
		elif declare -F "${name}_run" >/dev/null; then msg=$(cat "$OUT/ext-$id.msg"; "${name}_run" 2>&1) || ok=false
		else msg=$(<"$OUT/ext-$id.msg"); fi
		side "$side" stop >/dev/null 2>&1 || true
		rm -rf "$SIFT_TMP/side-$side" "$OUT/ext-$id".*
		ext_record "$id" "$ok" "$msg"
	done < <(external_rows)
}

# run: the verdict of every row; exit status 1 when a claim is wrong
run_proofs() {
	local fails pend
	write_script || return 1
	external_start
	sql -f "$OUT/rows.sql" >/dev/null 2>"$OUT/rows.err" || true
	external_finish
	pending_features; pend=$P
	sql -F $'\t' -c "SELECT id, ok, kind, coverage.nodes(plan), replace(coalesce(detail, ''), E'\n', ' ') FROM coverage.results ORDER BY id" >"$OUT/results.tsv"
	fails=$(awk -F'\t' -v P="$pend" -v verbose="$VERBOSE" -v rows="$ROWS" '
		FILENAME == ARGV[1] { if ($0 !~ /^#/ && $1 != "id" && (rows == "" || $1 ~ rows)) { claim[$1] = $10; since[$1] = $12; status[$1] = $4 } ; next }
		{ got[$1] = 1
		  ok = ($2 == "t"); kind = $3; nodes = $4; detail = $5
		  pending = (since[$1] != "" && index(P, " " since[$1] " "))
		  if (pending && ok) { verdict = "FAIL"; msg = "the claim holds in a tree without the feature " since[$1] ": fix its marker file in the #feature line" }
		  else if (pending && !ok && kind == "plan") { verdict = "pend"; msg = "not in this build yet (" since[$1] "): " detail }
		  else if (ok) { verdict = "ok"; msg = "" }
		  else { verdict = "FAIL"; msg = detail }
		  nv[verdict]++
		  if (verdict == "FAIL" || verbose != "") printf "%-4s %-5s %-34s [%s] %s\n", verdict, $1, claim[$1], nodes, msg > "/dev/stderr"
		}
		END {
			for (id in claim) if (!(id in got)) { printf "FAIL %-5s %-34s no result (the check itself raised an error: see rows.err)\n", id, claim[id] > "/dev/stderr"; nv["FAIL"]++ }
			printf "coverage: %d rows run: %d ok, %d pending merge (claim not in this build), %d FAIL\n", length(claim), nv["ok"], nv["pend"], nv["FAIL"] > "/dev/stderr"
			print nv["FAIL"] + 0
		}' "$TSV" "$OUT/results.tsv")
	# a psql error outside coverage.check (a failing `-- pre:` line) is a broken proof, not a pass
	! grep -q 'ERROR' "$OUT/rows.err" || { grep -E 'ERROR|LINE' "$OUT/rows.err" | head -10 >&2; fails=$((fails + 1)); }
	[[ $fails == 0 ]] || { grep -v -E 'NOTICE|skipping' "$OUT/rows.err" | head -20 >&2; return 1; }
}

cleanup() {
	[[ -n $KEEP ]] && { log "kept: database $DB, files in $OUT"; return; }
	SQLDB=postgres sql -c "DROP DATABASE IF EXISTS $DB WITH (FORCE)" -c "DROP ROLE IF EXISTS sift_cov_user" >/dev/null 2>&1 || true
	rm -rf "$OUT"
}

# --check proves the proofs themselves: a table with wrong claims must fail on exactly those rows
selftest() {
	local mut=$OUT/mutated.tsv out n
	awk -F'\t' -v OFS='\t' '$1 == "A01" { $10 = "plain" } $1 == "T18" { $10 = "agg" } $1 == "T05" { $10 = "error:42601" } $1 == "A02" { $12 = "selftest" } $1 == "X03" { $11 = "SELECT false" } { print } END { print "#feature\tselftest\tnone\tno/such/marker" }' "$TSV" >"$mut"
	out=$(TSV=$mut ROWS='^(A01|T18|T05|A02|X03)$' run_proofs 2>&1 >/dev/null || true)
	n=$(grep -c '^FAIL' <<<"$out" || true)
	(( n == 5 )) || { echo "coverage: selftest: 5 wrong claims (a plan that is not there, a node that is, a SQLSTATE, a feature that is not there, a probe that is false) must fail, $n did:" >&2; echo "$out" >&2; return 1; }
	log "selftest: the 5 wrong claims failed as they should"
}

# ---------- the percentages ----------
# validate_pct: the results file names tests that exist, and no variant the pushdown answers differs from the normal plan
validate_pct() {
	[[ -s $PCT ]] || return 0
	awk -F'\t' "$TREE_AWK"'
		function bad(m) { printf "%s:%d: %s\n", FILENAME, FNR, m; n++ }
		$1 == "family" || /^#/ { next }
		NF != 10 { bad("expected 10 tab separated fields, found " NF); next }
		$6 != 0 { bad($1 " " $2 ": " $6 " variants answer differently than the normal plan") }
		{
			np = split($10, pf, ",")
			for (i = 1; i <= np; i++) {
				k = index(pf[i], ":"); kind = substr(pf[i], 1, k - 1); name = substr(pf[i], k + 1)
				if (kind == "test" && !test(name)) bad("no test " name)
				else if (kind == "script" && !script(name)) bad("no script " name)
				else if (kind !~ /^(test|script)$/) bad("tests are test:NAME or script:NAME, not " pf[i])
			}
		}
		END { exit n > 0 }' <(tree_files) "$PCT"
}

# pct: the matrices on this build and, unless --verify, on the last release; the file is written by the full tier only
pct() {
	local out=$OUT/pct tip base root port=$((${SIFT_PORT:-56100} + 10)) m="$REPO/test/matrix/run.py" rows=$OUT/pct/rows.tsv
	mkdir -p "$out"
	# the file is measured on PostgreSQL 18; the plans of another major differ in places the matrices see
	[[ -z $VERIFY ]] || (( $(SQLDB=postgres sql -c "SHOW server_version_num") / 10000 == 18 )) || { log "docs/results/coverage-pct.tsv is measured on PostgreSQL 18: not verified here"; return 0; }
	tip=$(git -C "$REPO" rev-parse --short HEAD)
	log "variant matrices on $tip, tier $TIER"
	"$REPO/scripts/run/coldiff.sh" --format "$FORMAT" --suite fixtures --scenarios none --variants on --capability --fixture-rows 1500 --keep >"$out/coldiff.log" 2>&1 || true
	"$m" run --format "$FORMAT" --tier "$TIER" --out "$out/tip.tsv" --save "$out/matrix.json" --fixtures sift_coldiff_fix || return 1
	: >"$rows"
	"$m" tsv "$out/tip.tsv" --build "$tip" >"$out/tip.rows"
	if [[ -z $VERIFY && $TIER == full ]]; then
		base=${BASELINE:-$(git -C "$REPO" tag -l 'v[0-9]*' --sort=-v:refname | head -1)}
		# the last release does not change: its rows stay while the matrix is the same (the variants of each family) unless --baseline names another ref
		if [[ -z $BASELINE ]] && [[ $(awk -F'\t' -v b="$base" '$8 == b && $2 == "*" { print $1, $3 }' "$PCT" 2>/dev/null) == "$(awk -F'\t' '$2 == "*" { print $1, $3 }' "$out/tip.rows")" ]]; then
			awk -F'\t' -v b="$base" '$8 == b' "$PCT" >"$rows"
		else
			root=$(SIFT_OLD_REF=$base "$REPO/scripts/compat/old-lib.sh" build | tail -1)
			log "variant matrices on $base"
			SIFT_TMP=$out/base SIFT_ROOT=$root SIFT_FOREIGN_ROOT=$base SIFT_PORT=$port "$REPO/scripts/pgtest.sh" start >/dev/null
			SIFT_TMP=$out/base SIFT_PORT=$port "$REPO/scripts/run/coldiff.sh" --format release --suite fixtures --scenarios none --variants on --capability --fixture-rows 1500 --keep >"$out/coldiff-base.log" 2>&1 || true
			SIFT_MATRIX_BASELINE=1 SIFT_TMP=$out/base SIFT_PORT=$port "$m" run --format release --out "$out/base.tsv" --from "$out/matrix.json" --by-design "$out/tip.tsv" --fixtures sift_coldiff_fix || true
			SIFT_TMP=$out/base SIFT_ROOT=$root SIFT_PORT=$port "$REPO/scripts/pgtest.sh" destroy >/dev/null || true
			"$m" tsv "$out/base.tsv" --build "$base" >"$rows"
		fi
	fi
	cat "$out/tip.rows" >>"$rows"
	if [[ -n $VERIFY ]]; then
		if diff <(awk -F'\t' 'NR > 1 && $8 !~ /^v[0-9]/ { print $1, $2, $3, $4, $5, $6 }' "$PCT") <(awk -F'\t' '{ print $1, $2, $3, $4, $5, $6 }' "$rows"); then
			log "docs/results/coverage-pct.tsv matches this build"
		else echo "coverage: docs/results/coverage-pct.tsv is not what this build measures (lines above: committed -, measured +): run scripts/run/coverage.sh --pct, then --gen" >&2; return 1; fi
	elif [[ $TIER == full ]]; then
		{ printf 'family\tsub-family\tvariants\tpushed\tby design\twrong\tpercent\tbuild\tdate\ttests\n'; cat "$rows"; } >"$PCT"
		log "wrote ${PCT#"$REPO"/}"
	else column -t -s "$(printf '\t')" "$rows"; fi
	! awk -F'\t' '$6 != 0 { bad = 1 } END { exit !bad }' "$rows" || { echo "coverage: a pushed variant returns other rows than the normal plan" >&2; return 1; }
}

# docs_agree: the docs are what docs/coverage.tsv and the results file generate
docs_agree() {
	local tmp status=0
	tmp=$(mktemp -d "${TMPDIR:-/tmp}/sift-coverage.XXXXXX")
	generate "$tmp"
	cmp -s "$tmp/COVERAGE.md" "$REPO/docs/COVERAGE.md" || { echo "coverage: docs/COVERAGE.md is not what docs/coverage.tsv and the results file generate: run scripts/run/coverage.sh --gen" >&2; status=1; }
	cmp -s "$tmp/README.md" "$REPO/README.md" || { echo "coverage: the coverage block of README.md is not what docs/coverage.tsv and the results file generate: run scripts/run/coverage.sh --gen" >&2; status=1; }
	rm -rf "$tmp"
	return $status
}

# ---------- main ----------
validate || { echo "coverage: docs/coverage.tsv is malformed" >&2; exit 1; }
validate_pct || { echo "coverage: $PCT is malformed" >&2; exit 1; }
if [[ -n $GEN ]]; then
	tmp=$(mktemp -d "${TMPDIR:-/tmp}/sift-coverage.XXXXXX")
	generate "$tmp"
	cp "$tmp/COVERAGE.md" "$REPO/docs/COVERAGE.md"
	cp "$tmp/README.md" "$REPO/README.md"
	rm -rf "$tmp"
	log "wrote docs/COVERAGE.md and the coverage block of README.md ($(grep -c -v -E '^(#|id	)' "$TSV") rows)"
	exit 0
fi
[[ -z $DOCS ]] || { docs_agree; exit; }
status=0
if [[ -n $DOPCT ]]; then
	trap 'rm -rf "$OUT"' EXIT
	mkdir -p "$OUT"
	pct || status=1
	exit $status
fi
[[ -z $CHECK ]] || docs_agree || status=1
trap cleanup EXIT
mkdir -p "$OUT"
log "database: $FIXROWS orders"
setup_db
run_proofs || status=1
[[ -z $CHECK || -n $ROWS ]] || selftest || status=1
[[ -n $CHECK ]] || exit 0
exit $status
