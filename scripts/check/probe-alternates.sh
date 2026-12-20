#!/usr/bin/env bash
# Which majors of PostgreSQL need an alternate output (test/expected/NAME_N.out), found by running the tests without any: a test that passes on a major does not need one
# there, and one that fails shows its real output there (the diff of regression.diffs applied to the main output). Removing or changing an alternate is judged on every major
# the CI runs (17, 18, 18-arm64, 19), never on some of them: an alternate that looks dead on 17 and 19 can be the one 18 reads.
#
#   scripts/check/probe-alternates.sh make                  a local branch probe-alternates: HEAD without its alternate outputs (nothing is pushed; push it as a CI branch)
#   scripts/check/probe-alternates.sh collect --offline DIR parses local job-logs/ and raw/ artifacts into DIR/{ran,actual}
#   scripts/check/probe-alternates.sh report RUN_ID [--out DIR] [--formats 2,1] [--write]
#   scripts/check/probe-alternates.sh report --offline DIR [--formats 2,1] [--write]
#                                                     the same for a run that was dispatched already (on the probe branch), or offline from DIR
#   scripts/check/probe-alternates.sh run CI_BRANCH [--pg 17,18,19] [--formats 2,1] [--out DIR] [--write]
#                                                     dispatches ci.yml on CI_BRANCH (the probe branch, on the repository GH_REPO or the one gh names) for the tests that had
#                                                     an alternate, waits, and prints for each test and major: pass | needs an alternate (= which existing alternate) | not run.
#                                                     --write makes the alternates the probe shows (the existing file name when the output equals one, else the next number) and
#                                                     prints the scripts/check/alternates.sh --accept / --removed lines that list them and the majors they were probed on
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -euo pipefail
SCRIPT_DIR=$(cd "$(dirname "$0")" && pwd)
INVENTORY=$SCRIPT_DIR/alternate-inventory.py
cd "$(git rev-parse --show-toplevel)"
PROBE=probe-alternates
IDX=$(git rev-parse --git-dir)/probe-alternates.index
trap 'rm -f "$IDX"' EXIT
ALL_MAJORS=17,18,19

alternate_tests() { python3 -I "$INVENTORY" bases --rev HEAD; }

make_probe() {
	local tests tree
	local -a alts=()
	mapfile -t alts < <(python3 -I "$INVENTORY" alternates --rev HEAD)
	(( ${#alts[@]} > 0 )) || { echo "probe-alternates: the tree has no alternate output"; exit 1; }
	tests=$(alternate_tests | xargs)
	GIT_INDEX_FILE=$IDX git read-tree HEAD
	GIT_INDEX_FILE=$IDX git rm -q --cached -- "${alts[@]}"
	tree=$(GIT_INDEX_FILE=$IDX git write-tree)
	git update-ref "refs/heads/$PROBE" "$(git commit-tree "$tree" -p HEAD -m "probe: no alternate outputs" -m "tests: $tests")"
	echo "branch $PROBE: HEAD without its alternates, for the tests: $tests"
	echo "snapshot it as a CI branch, then: scripts/check/probe-alternates.sh run CI_BRANCH"
}

dispatch() {
	local branch=$1 pg=$2 tests regex t0 id
	tests=$(git log -1 --format=%b "$PROBE" | sed -n 's/^tests: //p' | tr ' ' '|')
	[[ -n $tests ]] || { echo "probe-alternates: no branch $PROBE with its tests: scripts/check/probe-alternates.sh make"; exit 1; }
	regex="^installcheck-(($tests)|batch[0-9]+)\$"; t0=$(date -u +%Y-%m-%dT%H:%M:%SZ)
	gh workflow run ci.yml ${GH_REPO:+-R "$GH_REPO"} --ref "$branch" -f "versions=${pg//,/ }" -f "only=$regex" >&2
	for _ in $(seq 20); do
		sleep 15
		id=$(gh run list ${GH_REPO:+-R "$GH_REPO"} --workflow ci.yml --branch "$branch" --event workflow_dispatch --limit 5 --json databaseId,createdAt --jq "[.[] | select(.createdAt >= \"$t0\")] | last | .databaseId // empty")
		[[ -z $id ]] || break
	done
	[[ -n $id ]] || { echo "probe-alternates: the dispatch did not start"; exit 1; }
	echo "run $id" >&2
	until [[ $(gh run view "$id" ${GH_REPO:+-R "$GH_REPO"} --json status --jq .status) == completed ]]; do sleep 60; done
	echo "$id"
}

# collect RUN OUT: downloads job logs and artifacts, then runs collect_offline
collect() {
	local id=$1 out=$2 jobs j name target repo
	mkdir -p "$out/job-logs" "$out/raw"
	repo=${GH_REPO:-$(gh repo view --json nameWithOwner --jq .nameWithOwner)}
	jobs=$(gh run view "$id" ${GH_REPO:+-R "$GH_REPO"} --json jobs --jq '.jobs[] | "\(.databaseId)\t\(.name)"')
	while IFS=$'\t' read -r j name; do
		[[ -n $j ]] || continue
		target=$(python3 -I - "$name" <<'PY'
import re, sys
tail = sys.argv[1].rsplit(' / ', 1)[-1].strip()
if '(assertions)' in tail or 'headers' in tail or not tail.startswith('PostgreSQL '):
    sys.exit(0)
m = re.match(r'^PostgreSQL (\d+)( arm64)?( Format ([12]))?(?: |$)', tail)
if m:
    print(f'{m.group(1)}{"-arm64" if m.group(2) else ""}-f{m.group(4) or "2"}')
PY
		)
		[[ -n $target ]] || continue
		mkdir -p "$out/job-logs/$target"
		[[ -s "$out/job-logs/$target/$j.log" ]] || gh api --allow-escape-sequences "repos/$repo/actions/jobs/$j/logs" >"$out/job-logs/$target/$j.log"
	done <<<"$jobs"
	[[ -d $out/raw/. && -n $(ls -A "$out/raw") ]] || gh run download "$id" ${GH_REPO:+-R "$GH_REPO"} -D "$out/raw"
	collect_offline "$out"
}

# collect_offline OUT: parses OUT/job-logs/<target>/*.log and OUT/raw/* into OUT/ran/<target> and OUT/actual/<target>/<test>.out
collect_offline() {
	local out=$1
	mkdir -p "$out"
	rm -rf "$out/ran" "$out/actual"
	mkdir -p "$out/ran" "$out/actual"
	python3 -I - "$out" <<'PY'
import collections, glob, os, re, subprocess, sys, tempfile

out = sys.argv[1]
probe = os.environ['PROBE']
DIRECT_AFTER = re.compile(r'ci:\s+(installcheck-[^\s]+)\s+(PASS|FAIL|SKIP)\b')
DIRECT_BEFORE = re.compile(r'ci:\s+(PASS|FAIL|SKIP)\s+(installcheck-[^\s]+)\b')
BATCH_JOB = re.compile(r'^installcheck-batch\d+$')
TAP_LINE = re.compile(r'^(not )?ok\s+\d+\s+-\s+(\S+)(.*)$')
SKIP_NOTE = re.compile(r'#\s*SKIP\b', re.I)
ART_RE = re.compile(r'^pg_sift-test-logs-pg(\d+)(-arm64)?(?:-f([12]))?(?:-|$)')

statuses = collections.defaultdict(lambda: collections.defaultdict(set))
targets = set()

job_logs_dir = os.path.join(out, 'job-logs')
if os.path.isdir(job_logs_dir):
    for target in sorted(os.listdir(job_logs_dir)):
        tdir = os.path.join(job_logs_dir, target)
        if not os.path.isdir(tdir):
            continue
        targets.add(target)
        for log in sorted(glob.glob(os.path.join(tdir, '*.log'))):
            with open(log, encoding='utf-8', errors='replace') as fh:
                for line in fh:
                    m = DIRECT_AFTER.search(line)
                    if m:
                        job, st = m.group(1), m.group(2)
                    else:
                        m = DIRECT_BEFORE.search(line)
                        if not m:
                            continue
                        st, job = m.group(1), m.group(2)
                    if not BATCH_JOB.match(job):
                        statuses[target][job].add(st)

raw_dir = os.path.join(out, 'raw')
with tempfile.TemporaryDirectory() as tmpdir:
    if os.path.isdir(raw_dir):
        for art in sorted(glob.glob(os.path.join(raw_dir, '*'))):
            m = ART_RE.match(os.path.basename(art))
            if not m or not os.path.isdir(art):
                continue
            target = f'{m.group(1)}{m.group(2) or ""}-f{m.group(3) or "2"}'
            targets.add(target)
            for log in sorted(glob.glob(os.path.join(art, '**', 'logs', 'installcheck-batch*.log'), recursive=True)):
                with open(log, encoding='utf-8', errors='replace') as fh:
                    for line in fh:
                        tm = TAP_LINE.match(line)
                        if not tm:
                            continue
                        test = tm.group(2)
                        if SKIP_NOTE.search(tm.group(3)):
                            st = 'SKIP'
                        elif tm.group(1):
                            st = 'FAIL'
                        else:
                            st = 'PASS'
                        statuses[target]['installcheck-' + test].add(st)
            for diff_path in sorted(glob.glob(os.path.join(art, '**', 'regression.diffs'), recursive=True)):
                parts = diff_path.split(os.sep)
                if 'isolation' in parts:
                    continue
                test = os.path.basename(os.path.dirname(diff_path)).replace('__', '/')
                show = subprocess.run(
                    ['git', 'show', f'{probe}~1:test/expected/{test}.out'],
                    capture_output=True,
                )
                if show.returncode != 0:
                    continue
                main_tmp = os.path.join(tmpdir, test.replace('/', '__') + '.main.out')
                out_tmp = os.path.join(tmpdir, test.replace('/', '__') + '.patched.out')
                with open(main_tmp, 'wb') as fh:
                    fh.write(show.stdout)
                if os.path.exists(out_tmp):
                    os.unlink(out_tmp)
                res = subprocess.run(
                    ['patch', '-s', '-o', out_tmp, main_tmp, diff_path],
                    capture_output=True,
                )
                if res.returncode != 0 or not os.path.isfile(out_tmp):
                    continue
                with open(out_tmp, 'rb') as fh:
                    patched = fh.read()
                dst = os.path.join(out, 'actual', target, f'{test}.out')
                os.makedirs(os.path.dirname(dst), exist_ok=True)
                if os.path.isfile(dst):
                    with open(dst, 'rb') as fh:
                        if fh.read() != patched:
                            statuses[target]['installcheck-' + test].add('CONFLICT')
                            os.unlink(dst)
                elif 'CONFLICT' not in statuses[target]['installcheck-' + test]:
                    with open(dst, 'wb') as fh:
                        fh.write(patched)

for target in sorted(targets):
    ran_path = os.path.join(out, 'ran', target)
    with open(ran_path, 'w', encoding='utf-8') as fh:
        for job, st_set in sorted(statuses[target].items()):
            st = next(iter(st_set)) if len(st_set) == 1 else 'CONFLICT'
            fh.write(f'{job} {st}\n')
PY
}

report() {
	local out=$1 write=$2 formats=${3:-}
	SCRIPT_DIR=$SCRIPT_DIR python3 -I - "$out" "$write" "$formats" <<'PY'
import collections, glob, importlib.util, os, subprocess, sys

out, write, formats_arg = sys.argv[1], sys.argv[2] == '1', sys.argv[3]
probe = os.environ['PROBE']
REQUIRED_MAJORS = ['17', '18', '18-arm64', '19']

spec = importlib.util.spec_from_file_location(
    'alternate_inventory', os.path.join(os.environ['SCRIPT_DIR'], 'alternate-inventory.py')
)
inv = importlib.util.module_from_spec(spec)
spec.loader.exec_module(inv)


def show(path):
    return subprocess.run(['git', 'show', f'{probe}~1:{path}'], capture_output=True, text=True, check=True).stdout


def load_f1_skip():
    res = subprocess.run(['git', 'show', f'{probe}~1:scripts/ci/format1-skip.txt'], capture_output=True, text=True)
    if res.returncode == 0:
        text = res.stdout
    elif os.path.isfile('scripts/ci/format1-skip.txt') or os.path.isdir('scripts/ci/format1-skip.txt.d'):
        sys.path.insert(0, 'scripts/lib')
        from fragments import read_fragments
        text = read_fragments('scripts/ci/format1-skip.txt')
    else:
        return None
    pats = []
    for line in text.splitlines():
        line = line.split('#', 1)[0].strip()
        if line:
            pats.extend(line.split())
    return pats


def f1_skipped(test, pats):
    if not pats:
        return False
    job = 'installcheck-' + test
    for pat in pats:
        if pat.endswith('*'):
            if job.startswith(pat[:-1]):
                return True
        elif job == pat:
            return True
    return False


def major_key(m):
    return (int(m.split('-')[0]), m)


def target_key(t):
    base, _, fmt = t.rpartition('-f')
    if not base:
        return (999, 0, t)
    return (int(fmt) if fmt.isdigit() else 999, int(base.split('-')[0]), base)


f1_skip_pats = load_f1_skip()
if formats_arg:
    req_formats = [f.strip() for f in formats_arg.replace(' ', ',').split(',') if f.strip()]
    for f in req_formats:
        if f not in ('1', '2'):
            print(f'probe-alternates: unsupported format {f!r}', file=sys.stderr)
            sys.exit(2)
else:
    req_formats = ['2', '1'] if f1_skip_pats is not None else ['2']

ran = {}
for p in glob.glob(os.path.join(out, 'ran', '*')):
    with open(p, encoding='utf-8') as fh:
        ran[os.path.basename(p)] = dict(l.split() for l in fh if l.strip())

body = subprocess.run(['git', 'log', '-1', '--format=%b', probe], capture_output=True, text=True, check=True).stdout
tests = sorted(body.split('tests: ', 1)[1].split())

info = inv.classify(rev=f'{probe}~1')
existing = collections.defaultdict(dict)
for base, nums in info['alternates'].items():
    for num, path in nums.items():
        existing[base][num] = show(path)
all_exp_stems = info['exp_stems']
all_sql_stems = info['sql_stems']

blocked = False
for t in tests:
    app_formats = [f for f in req_formats if not (f == '1' and f1_skipped(t, f1_skip_pats))]
    req_targets = [f'{m}-f{f}' for f in app_formats for m in REQUIRED_MAJORS]
    extra_targets = [l for l in ran if ('installcheck-' + t) in ran[l] and l not in req_targets]
    targets = sorted(req_targets + extra_targets, key=target_key)

    groups = collections.defaultdict(list)
    cells = []
    block_reasons = []
    for l in targets:
        st = ran.get(l, {}).get('installcheck-' + t)
        if st is None:
            cells.append(f'{l}: not run')
            block_reasons.append(f'{l} not run')
            continue
        if st == 'PASS':
            cells.append(f'{l}: pass')
            continue
        if st == 'SKIP':
            cells.append(f'{l}: skipped')
            block_reasons.append(f'{l} skipped')
            continue
        if st == 'CONFLICT':
            cells.append(f'{l}: contradictory results across shards/logs')
            block_reasons.append(f'{l} contradictory')
            continue
        p = os.path.join(out, 'actual', l, f'{t}.out')
        if not os.path.exists(p):
            cells.append(f'{l}: FAILS and shows no diff (read its log)')
            block_reasons.append(f'{l} unrecovered failure')
            continue
        with open(p, encoding='utf-8') as fh:
            txt = fh.read()
        groups[txt].append(l)
        eq = [n for n, c in existing[t].items() if c == txt]
        cells.append(f'{l}: needs an alternate' + (f' (= {t}_{eq[0]}.out)' if eq else ' (not equal to any alternate of the tree)'))

    print(f'{t}\n    ' + '\n    '.join(cells))
    if not write:
        continue
    if block_reasons:
        blocked = True
        print(f'{t}: writes blocked ({", ".join(block_reasons)})')
        continue
    used = {}
    for txt, ls in groups.items():
        eq = [n for n, c in existing[t].items() if c == txt]
        if eq:
            n = eq[0]
        else:
            n = max([*existing[t], *used.values(), 0]) + 1
            while (
                f'{t}_{n}' in all_exp_stems
                or f'{t}_{n}' in all_sql_stems
                or os.path.exists(f'test/expected/{t}_{n}.out')
                or os.path.exists(f'test/sql/{t}_{n}.sql')
            ):
                n += 1
        used[txt] = n
        dst = f'test/expected/{t}_{n}.out'
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        with open(dst, 'w', encoding='utf-8') as fh:
            fh.write(txt)
        majors = sorted({l.rsplit('-f', 1)[0] for l in ls}, key=major_key)
        print(f'scripts/check/alternates.sh --accept --on {",".join(majors)} {dst}')
    for n in sorted(existing[t]):
        if n not in used.values():
            subprocess.run(['git', 'rm', '-q', '--ignore-unmatch', f'test/expected/{t}_{n}.out'], check=True)
            print(f'scripts/check/alternates.sh --removed --on {",".join(REQUIRED_MAJORS)} test/expected/{t}_{n}.out')

if write and blocked:
    sys.exit(1)
PY
}

case ${1:-} in
	make) make_probe ;;
	collect)
		[[ ${2:-} == --offline && -n ${3:-} ]] || { echo "usage: scripts/check/probe-alternates.sh collect --offline DIR" >&2; exit 2; }
		export PROBE
		collect_offline "$3" ;;
	report)
		offline=0 id= out= write=0 formats=
		if [[ ${2:-} == --offline ]]; then
			offline=1
			out=${3:?"usage: scripts/check/probe-alternates.sh report --offline DIR [--formats 2,1] [--write]"}
			shift 3
		else
			id=${2:?"usage: scripts/check/probe-alternates.sh report RUN_ID [--out DIR] [--formats 2,1] [--write]"}
			out=${TMPDIR:-/tmp}/probe-alternates-$id
			shift 2
		fi
		while [[ $# -gt 0 ]]; do case $1 in --out) out=$2; shift ;; --formats) formats=$2; shift ;; --write) write=1 ;; *) echo "unknown argument $1" >&2; exit 2 ;; esac; shift; done
		export PROBE
		if (( offline )); then collect_offline "$out"; else collect "$id" "$out"; fi
		report "$out" "$write" "$formats"
		echo "outputs of the probe: $out" ;;
	run)
		branch=${2:?"usage: scripts/check/probe-alternates.sh run CI_BRANCH [--pg 17,18,19] [--formats 2,1] [--out DIR] [--write]"}; shift 2
		pg=$ALL_MAJORS out=${TMPDIR:-/tmp}/probe-alternates-$$ write=0 formats=
		while [[ $# -gt 0 ]]; do case $1 in --pg) pg=$2; shift ;; --formats) formats=$2; shift ;; --out) out=$2; shift ;; --write) write=1 ;; *) echo "unknown argument $1" >&2; exit 2 ;; esac; shift; done
		export PROBE
		id=$(dispatch "$branch" "$pg" | tail -1)
		collect "$id" "$out"
		report "$out" "$write" "$formats"
		echo "outputs of the probe: $out" ;;
	*) sed -n '2,16p' "$0" | sed 's/^# \{0,1\}//'; exit 2 ;;
esac
