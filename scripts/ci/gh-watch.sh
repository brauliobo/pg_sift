#!/usr/bin/env bash
# scripts/ci/gh-watch.sh [--repo REPO] [--branch BRANCH] [--interval SEC]
#                        [--triage] [--once] [--state FILE] [--selftest]
#
# Poll GitHub Actions on a branch, following the newest run as new pushes arrive:
#   WATCH <run-id> <sha10>
#   FAIL <conclusion> <job-id> <job-name>
#   DONE <run-id> <sha10> <status> <conclusion>
#
# With --triage, fetch the log of each newly reported job with conclusion
# "failure" (skipping "cancelled") and print a compact indented summary without
# retaining the log file. Failed jobs are deduplicated through --state FILE
# (default under ${XDG_STATE_HOME:-$HOME/.local/state}/pg_sift).
set -uo pipefail

repo=""
branch="6.0"
interval=90
triage=0
once=0
state_file=""
selftest=0

usage() {
	cat <<'EOF'
usage: scripts/ci/gh-watch.sh [options]

  --repo REPO       owner/repo (default: gh repo view or origin remote)
  --branch BRANCH   branch to watch (default: 6.0)
  --interval SEC    poll interval in seconds (default: 90)
  --triage          fetch logs for failure jobs (not cancelled) and summarize
  --once            run one poll pass and exit
  --state FILE      seen-file for deduplicating FAIL lines
  --selftest        run deterministic offline self-test and exit
  -h, --help        show this help
EOF
}

while (( $# )); do
	case $1 in
		--repo) repo=${2:?--repo requires a value}; shift ;;
		--branch) branch=${2:?--branch requires a value}; shift ;;
		--interval) interval=${2:?--interval requires a value}; shift ;;
		--triage) triage=1 ;;
		--once) once=1 ;;
		--state) state_file=${2:?--state requires a value}; shift ;;
		--selftest) selftest=1 ;;
		-h|--help) usage; exit 0 ;;
		*) printf 'gh-watch: unknown option: %s\n' "$1" >&2; usage >&2; exit 2 ;;
	esac
	shift
done

triage_log() {
	python3 -I -c '
import re
import sys

ansi_re = re.compile(r"\x1b\[[0-9;?]*[A-Za-z]")
ts_re = re.compile(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d+Z ?")
failed_list_re = re.compile(r"\bfailed:\s+\S")
not_ok_re = re.compile(r"^\s*not ok\b")
leak_re = re.compile(
    r"(leakcheck|memory leak|bytes leaked|terminated by signal \d+)",
    re.IGNORECASE,
)
ledger_re = re.compile(
    r"(case[-_ ]ledger|proof(\.py)?\b.*(error|fail|missing|mismatch|invalid)|ERROR:\s+.*(case|ledger|proof))",
    re.IGNORECASE,
)
diff_hdr_re = re.compile(r"^diff -U3\s+(.+)$")

seen_diff_tests = set()
seen_lines = set()

def emit(line):
    line = line.rstrip()
    if not line or line in seen_lines:
        return
    seen_lines.add(line)
    print(f"  {line}", flush=True)

for raw in sys.stdin:
    line = ansi_re.sub("", raw.rstrip("\r\n"))
    line = ts_re.sub("", line)
    if not line.strip():
        continue

    m = diff_hdr_re.match(line)
    if m:
        key = m.group(1).split()[0]
        if key not in seen_diff_tests:
            seen_diff_tests.add(key)
            emit(line)
        continue

    if (
        failed_list_re.search(line)
        or not_ok_re.search(line)
        or leak_re.search(line)
        or ledger_re.search(line)
    ):
        emit(line)
'
}

run_selftest() {
	local base tmpdir bin state out1 out2
	base=${SIFT_TMP:-${TMPDIR:-${XDG_RUNTIME_DIR:-${HOME}/.local/state}}}
	mkdir -p "$base" || return 1
	tmpdir=$(mktemp -d "${base%/}/gh-watch-test.XXXXXX") || return 1
	trap 'rm -rf "$tmpdir"' RETURN

	bin="$tmpdir/bin"
	state="$tmpdir/seen.txt"
	mkdir -p "$bin"

	cat >"$bin/gh" <<'FAKEGH'
#!/usr/bin/env bash
set -euo pipefail
cmd="${1:-}"
sub="${2:-}"
if [[ $cmd == "run" && $sub == "list" ]]; then
	cat <<'JSON'
[
  {"databaseId":1001,"headSha":"0123456789abcdef0123","status":"completed","conclusion":"failure","workflowName":"ci"},
  {"databaseId":1002,"headSha":"0123456789abcdef0123","status":"completed","conclusion":"success","workflowName":"ci-proof"},
  {"databaseId":1000,"headSha":"fedcba9876543210fedc","status":"in_progress","conclusion":"","workflowName":"ci-proof"},
  {"databaseId":999,"headSha":"aaaaaaaaaaaaaaaaaaaa","status":"completed","conclusion":"success","workflowName":"ci"}
]
JSON
	exit 0
fi
if [[ $cmd == "run" && $sub == "view" ]]; then
	run_id="${3:-}"
	if [[ $run_id == "1001" ]]; then
		cat <<'JSON'
{
  "status": "completed",
  "conclusion": "failure",
  "jobs": [
    {"databaseId": 2001, "name": "build", "status": "completed", "conclusion": "success"},
    {"databaseId": 2002, "name": "docs", "status": "completed", "conclusion": "skipped"},
    {"databaseId": 2003, "name": "cancel-job", "status": "completed", "conclusion": "cancelled"},
    {"databaseId": 2004, "name": "test-job", "status": "completed", "conclusion": "failure"}
  ]
}
JSON
		exit 0
	fi
	if [[ $run_id == "1002" ]]; then
		cat <<'JSON'
{
  "status": "completed",
  "conclusion": "success",
  "jobs": [
    {"databaseId": 3001, "name": "Coverage-equivalence proof (PG18)", "status": "completed", "conclusion": "success"}
  ]
}
JSON
		exit 0
	fi
	if [[ $run_id == "1000" ]]; then
		cat <<'JSON'
{
  "status": "in_progress",
  "conclusion": "",
  "jobs": [
    {"databaseId": 3000, "name": "Coverage-equivalence proof (PG18)", "status": "in_progress", "conclusion": ""}
  ]
}
JSON
		exit 0
	fi
fi
if [[ $cmd == "api" ]]; then
	endpoint="${*: -1}"
	if [[ $endpoint == *"jobs/2003/logs" ]]; then
		echo "SHOULD_NOT_FETCH_CANCELLED" >&2
		exit 99
	fi
	if [[ $endpoint == *"jobs/2004/logs" ]]; then
		printf '2026-01-02T03:04:05.1234567Z \033[31mfailed: alpha beta\033[0m\n'
		printf '2026-01-02T03:04:06.1234567Z not ok 1 - sample failure\n'
		printf '2026-01-02T03:04:07.1234567Z leakcheck: backend terminated by signal 11\n'
		printf '2026-01-02T03:04:08.1234567Z case-ledger: missing proof for sample_case\n'
		printf '2026-01-02T03:04:09.1234567Z diff -U3 expected/sample.out results/sample.out\n'
		printf '2026-01-02T03:04:10.1234567Z diff -U3 expected/sample.out results/sample.out.2\n'
		printf '2026-01-02T03:04:11.1234567Z diff -U3 expected/other.out results/other.out\n'
		printf '2026-01-02T03:04:12.1234567Z unrelated noise line\n'
		exit 0
	fi
fi
echo "unexpected fake gh call: $*" >&2
exit 1
FAKEGH
	chmod +x "$bin/gh"

	out1=$(PATH="$bin:$PATH" bash "$0" --repo owner/repo --branch 6.0 --triage --once --state "$state") || return 1
	out2=$(PATH="$bin:$PATH" bash "$0" --repo owner/repo --branch 6.0 --triage --once --state "$state") || return 1

	local fail=0
	check_has() {
		local label=$1 hay=$2 needle=$3
		if [[ $hay != *"$needle"* ]]; then
			printf 'gh-watch selftest FAIL (%s): missing: %s\n' "$label" "$needle" >&2
			fail=1
		fi
	}
	check_not_has() {
		local label=$1 hay=$2 needle=$3
		if [[ $hay == *"$needle"* ]]; then
			printf 'gh-watch selftest FAIL (%s): unexpected: %s\n' "$label" "$needle" >&2
			fail=1
		fi
	}

	check_has "watch" "$out1" "WATCH 1001 0123456789"
	check_has "watch-proof-head" "$out1" "WATCH 1002 0123456789"
	check_has "watch-proof-inflight" "$out1" "WATCH 1000 fedcba9876"
	check_not_has "skip-old-completed" "$out1" "WATCH 999"
	check_has "cancel-line" "$out1" "FAIL cancelled 2003 cancel-job"
	check_has "fail-line" "$out1" "FAIL failure 2004 test-job"
	check_has "failed-list" "$out1" "  failed: alpha beta"
	check_has "not-ok" "$out1" "  not ok 1 - sample failure"
	check_has "leak" "$out1" "  leakcheck: backend terminated by signal 11"
	check_has "ledger" "$out1" "  case-ledger: missing proof for sample_case"
	check_has "diff1" "$out1" "  diff -U3 expected/sample.out results/sample.out"
	check_has "diff2" "$out1" "  diff -U3 expected/other.out results/other.out"
	check_not_has "diff-dedup" "$out1" "results/sample.out.2"
	check_not_has "noise" "$out1" "unrelated noise line"
	check_not_has "cancelled-triaged" "$out1" "SHOULD_NOT_FETCH_CANCELLED"
	check_has "done" "$out1" "DONE 1001 0123456789 completed failure"
	check_has "done-proof-head" "$out1" "DONE 1002 0123456789 completed success"
	check_not_has "inflight-not-done" "$out1" "DONE 1000"

	check_has "dedup-watch" "$out2" "WATCH 1001 0123456789"
	check_has "dedup-watch-proof" "$out2" "WATCH 1002 0123456789"
	check_not_has "dedup-fail" "$out2" "FAIL failure 2004 test-job"
	check_not_has "dedup-cancel" "$out2" "FAIL cancelled 2003 cancel-job"
	check_has "dedup-done" "$out2" "DONE 1001 0123456789 completed failure"

	if (( fail )); then
		return 1
	fi
	printf 'gh-watch selftest: ok\n'
}

if (( selftest )); then
	run_selftest
	exit $?
fi

detect_repo() {
	local r url
	if r=$(gh repo view --json nameWithOwner -q .nameWithOwner 2>/dev/null) && [[ -n $r ]]; then
		printf '%s\n' "$r"
		return 0
	fi
	if url=$(git remote get-url origin 2>/dev/null) && [[ -n $url ]]; then
		url=${url%.git}
		url=${url#https://github.com/}
		url=${url#http://github.com/}
		url=${url#git@github.com:}
		url=${url#ssh://git@github.com/}
		if [[ $url == */* ]]; then
			printf '%s\n' "$url"
			return 0
		fi
	fi
	return 1
}

if [[ -z $repo ]]; then
	if ! repo=$(detect_repo); then
		printf 'gh-watch: could not determine --repo; pass --repo owner/name\n' >&2
		exit 2
	fi
fi

if [[ -z $state_file ]]; then
	state_dir=${XDG_STATE_HOME:-${HOME}/.local/state}/pg_sift
	mkdir -p "$state_dir" || exit 1
	safe_repo=${repo//\//_}
	safe_branch=${branch//\//_}
	state_file="${state_dir}/gh-watch-${safe_repo}-${safe_branch}.seen"
else
	mkdir -p "$(dirname "$state_file")" || exit 1
fi
touch "$state_file" || exit 1

emit_line() {
	printf '%s\n' "$1"
}

is_seen() {
	local id=$1
	grep -qxF "$id" "$state_file" 2>/dev/null
}

mark_seen() {
	local id=$1
	printf '%s\n' "$id" >>"$state_file"
}

declare -A watched_runs=()
declare -A done_runs=()

poll_run() {
	local run_id=$1 sha10=$2
	local view_json jobs_tsv run_status="" run_conclusion=""
	local job_id job_status job_conclusion job_name

	if [[ -z ${watched_runs[$run_id]:-} ]]; then
		watched_runs[$run_id]=$sha10
		emit_line "WATCH ${run_id} ${sha10}"
	fi

	if ! view_json=$(gh run view "$run_id" -R "$repo" --json status,conclusion,jobs 2>/dev/null); then
		return 0
	fi

	jobs_tsv=$(printf '%s' "$view_json" | python3 -I -c '
import json, sys
data = json.load(sys.stdin)
print("RUN", data.get("status", ""), data.get("conclusion") or "", sep="\t")
for j in data.get("jobs") or []:
    name = (j.get("name") or "").replace("\t", " ").replace("\n", " ")
    print("JOB", j.get("databaseId", ""), j.get("status", ""), j.get("conclusion") or "", name, sep="\t")
' 2>/dev/null) || return 0

	while IFS=$'\t' read -r kind a b c d; do
		if [[ $kind == "RUN" ]]; then
			run_status=$a
			run_conclusion=$b
			continue
		fi
		job_id=$a
		job_status=$b
		job_conclusion=$c
		job_name=$d
		[[ $job_status == "completed" ]] || continue
		case $job_conclusion in
			success|skipped|"") continue ;;
		esac
		if is_seen "$job_id"; then
			continue
		fi
		mark_seen "$job_id"
		emit_line "FAIL ${job_conclusion} ${job_id} ${job_name}"
		if (( triage )) && [[ $job_conclusion == "failure" ]]; then
			gh api --allow-escape-sequences "repos/${repo}/actions/jobs/${job_id}/logs" 2>/dev/null | triage_log
		fi
	done <<<"$jobs_tsv"

	if [[ $run_status == "completed" && -z ${done_runs[$run_id]:-} ]]; then
		done_runs[$run_id]=1
		emit_line "DONE ${run_id} ${sha10} ${run_status} ${run_conclusion}"
	fi
}

poll_once() {
	local runs_json runs_tsv run_id sha10
	local -A polled=()

	if ! runs_json=$(gh run list -R "$repo" -b "$branch" -L 20 --json databaseId,headSha,status,conclusion,workflowName 2>/dev/null); then
		return 0
	fi
	runs_tsv=$(printf '%s' "$runs_json" | python3 -I -c '
import json, sys
data = json.load(sys.stdin)
if not data:
    sys.exit(0)
head_sha = data[0].get("headSha") or ""
seen = set()
for r in data:
    rid = str(r.get("databaseId") or "")
    if not rid or rid in seen:
        continue
    sha = r.get("headSha") or ""
    status = r.get("status") or ""
    if sha == head_sha or status != "completed":
        seen.add(rid)
        print(rid, sha[:10], sep="\t")
' 2>/dev/null) || return 0

	while IFS=$'\t' read -r run_id sha10; do
		[[ -n $run_id ]] || continue
		polled[$run_id]=1
		poll_run "$run_id" "$sha10"
	done <<<"$runs_tsv"

	# Finish any previously watched run that completed on an older SHA between polls.
	for run_id in "${!watched_runs[@]}"; do
		if [[ -z ${polled[$run_id]:-} && -z ${done_runs[$run_id]:-} ]]; then
			poll_run "$run_id" "${watched_runs[$run_id]}"
		fi
	done
}

while :; do
	poll_once
	if (( once )); then
		break
	fi
	sleep "$interval"
done
