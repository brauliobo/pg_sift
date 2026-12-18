#!/usr/bin/env bash
# The corpus gate (test/corpus/README.md): the statements of test/corpus/cases/*.sql on the lab of test/corpus/lab.sql (20000 events), each in a new backend with sift off
# and on, the rows equal, and the plan slug of each (the Custom Scan (Sift...) nodes and the verdict of sift.explain_why per arm) the one pinned in test/corpus/plans.tsv.
#
#   scripts/run/corpus.sh [--format f2|f1|release] [--table] [--only GLOB[|GLOB...]] [--rows N] [--update] [--keep]
#
#   --format F    the format of the indexes the lab creates: f2 (default: Format 2.0 on the testing library), f1 (Format 1 on the testing library, the pins of plans-f1.tsv) or release
#                 (the release library, Format 2.0, no test setting: refused on a testing library, so that the run is the one of the binary users install)
#   --table       the base tables of the lab as sift_table (test/corpus/table.sql): the rows must agree as ever, the plans are not pinned
#   --only GLOB   only the statements whose slug matches (a focused run: the lab is loaded as ever); several globs separated by | or , match a statement when any of them does
#   --rows N      events of the lab (default 20000, the size the plans are pinned at: another size checks the rows only)
#   --update      rewrites the pins of the format (test/corpus/plans.tsv, plans-f1.tsv for f1) from this run: read the diff, a statement that left the engaged set is a regression unless the change says so
#   --keep        keeps the database sift_corpus
#   CORPUS_ON_SET='set sift.x=off;'   SQL run in each sift-on session after its settings: what a setting does to the rows and the plans
# Runs on the cluster of scripts/pgtest.sh (SIFT_TMP, SIFT_PORT; installed and started) like scripts/run/exec-budget.sh; scripts/run/corpus-local.sh brings its own.
set -euo pipefail
REPO=$(cd "$(dirname "$0")/../.." && pwd)
ROWS=20000 ONLY='*' UPDATE= KEEP= FORMAT=f2 TABLE= SELFTEST=
while (( $# )); do
	case $1 in
		--only) ONLY=$2; shift ;; --rows) ROWS=$2; shift ;; --update) UPDATE=1 ;; --keep) KEEP=1 ;; --format) FORMAT=$2; shift ;; --table) TABLE=1 ;; --selftest) SELFTEST=1 ;;
		*) sed -n 2,16p "$0"; exit 1 ;;
	esac
	shift
done
if [[ -n $SELFTEST ]]; then
	bad_cli() {
		local msg=$1; shift
		if "$0" "$@" >/dev/null 2>&1; then
			echo "corpus selftest: $msg" >&2
			exit 1
		fi
	}
	bad_cli "--table --update was accepted" --table --update
	bad_cli "--rows 1000 --update was accepted" --rows 1000 --update
	bad_cli "--only foo --update was accepted" --only foo --update
	bad_cli "--rows 0 was accepted" --rows 0
	bad_cli "unknown --format was accepted" --format bogus
	python3 -I "$REPO/test/corpus/run.py" --selftest
	echo "corpus selftest: ok"
	exit 0
fi
case $FORMAT in
	f2) CREATE_FORMAT1=off PLANS=plans.tsv ;;
	f1) CREATE_FORMAT1=on PLANS=plans-f1.tsv ;;
	release) CREATE_FORMAT1= PLANS=plans.tsv ;;
	*) echo "corpus: unknown format $FORMAT (f2, f1 or release)" >&2; exit 1 ;;
esac
[[ $ROWS =~ ^[1-9][0-9]*$ ]] || { echo "corpus: --rows must be a positive integer (got $ROWS)" >&2; exit 1; }
[[ -z $TABLE || -z $UPDATE ]] || { echo "corpus: --table pins no plans, --update has nothing to record" >&2; exit 1; }
[[ $ROWS == 20000 || -z $UPDATE ]] || { echo "corpus: --rows $ROWS pins no plans, --update needs --rows 20000" >&2; exit 1; }
[[ $ONLY == '*' || -z $UPDATE ]] || { echo "corpus: --update with --only changes nothing (the whole corpus is recorded together)" >&2; exit 1; }
eval "$("$REPO/scripts/pgtest.sh" env)"
export PGUSER=postgres PGDATABASE=postgres
pg_isready -q -t 2 || { echo "corpus: no server at SIFT_TMP=$SIFT_TMP SIFT_PORT=${SIFT_PORT:-} (scripts/run/corpus-local.sh installs and starts a throwaway one)" >&2; exit 1; }
DB=sift_corpus
cleanup() {
	[[ -n $KEEP ]] || PGDATABASE=postgres psql -X -qAt -c "DROP DATABASE IF EXISTS $DB WITH (FORCE)" -c "DROP ROLE IF EXISTS corpus_rls" >/dev/null 2>&1 || true
}
trap cleanup EXIT
t0=$SECONDS
psql -X -qAt -c "DROP DATABASE IF EXISTS $DB WITH (FORCE)" -c "CREATE DATABASE $DB" >/dev/null
export PGDATABASE=$DB PGOPTIONS="${PGOPTIONS:-} -c client_min_messages=warning"
testing=$(psql -X -qAt -c "CREATE EXTENSION pg_sift" -c "SELECT current_setting('sift.test_create_format1', true) IS NOT NULL" | tail -1)
if [[ $FORMAT == release && $testing == t ]]; then
	echo "corpus: --format release needs the release library (SIFT_TESTING= scripts/pgtest.sh install), this cluster has the testing one" >&2; exit 1
elif [[ $FORMAT != release && $testing != t ]]; then
	echo "corpus: --format $FORMAT needs the testing library (scripts/pgtest.sh install), this cluster has the release one" >&2; exit 1
fi
[[ -z $CREATE_FORMAT1 ]] || export PGOPTIONS="$PGOPTIONS -c sift.test_create_format1=$CREATE_FORMAT1"
psql -X -q -v ON_ERROR_STOP=1 -v n_events="$ROWS" -f "$REPO/test/corpus/lab.sql" ${TABLE:+-f "$REPO/test/corpus/table.sql"} >/dev/null
echo "corpus: lab of $ROWS events (${FORMAT}${TABLE:+, sift_table}) loaded in $((SECONDS - t0)) s" >&2
t1=$SECONDS
args=(--only "$ONLY" --plans "$PLANS"); [[ -z $UPDATE ]] || args+=(--update); [[ $ROWS == 20000 && -z $TABLE ]] || args+=(--no-plans)
rc=0
python3 -I "$REPO/test/corpus/run.py" "${args[@]}" || rc=$?
echo "corpus: statements run in $((SECONDS - t1)) s" >&2
exit $rc
