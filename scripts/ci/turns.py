#!/usr/bin/env python3
"""The regression tests of PostgreSQL 17, 19 and AArch64 in turns: a full run takes a third of them on each, PostgreSQL 18 on x86 all of them every time.

  scripts/ci/turns.py select --state DIR --plan FILE    the tests of the run, from the state the last runs left in DIR; the plan goes to FILE, a table to GITHUB_STEP_SUMMARY
  scripts/ci/turns.py record --state DIR --plan FILE --passed DIR    the new state, from the tests that passed (DIR/passed-ENTRY-SHARD, one name a line)
  scripts/ci/turns.py --selftest

A test runs on a version in every run when
  - the test, its expected output or a file it includes changed since the last run of that version,
  - it depends on the version (VERSION_TESTS, scripts/ci/affected.sh), or
  - it did not pass there last time: it failed, or its shard never got to it.
All of them run when code that depends on the version changed (version_code) or the state does not say what ran. The smoke and the behavior tests are a job of their own that runs every time.

select reads CANDIDATES (the regex of the tests of these versions, `compatpush` of ci.yml), VERSION_TESTS and COMPLETE (true: every test, for a dispatch).
"""
import argparse, json, os, re, subprocess, sys, tempfile, zlib


ENTRIES = {'pg17-x86_64': 'PostgreSQL 17', 'pg19-x86_64': 'PostgreSQL 19', 'pg18-arm64': 'PostgreSQL 18 on AArch64'}
TURNS = 3
VERSION_FILES = re.compile(r'^(rust/crates/sift-pg-sys/|postgres/(shim\.c|pg_sys[^/]*|rt/guard\.c)$|scripts/build/|scripts/ci/build\.sh$|Makefile$|rust/crates/[^/]+/build\.rs$)')
VERSION_CODE = r'PG_VERSION_NUM|(^|[^a-z0-9_])pg1[0-9]([^a-z0-9_]|$)'
CODE = ('rust/crates', 'postgres', 'include', 'shaders')
TEST_FILE = re.compile(r'^test/(?:sql|expected)/(.+?)(?:_[0-9])?\.(?:sql|out)$')


def third(test):
    return zlib.crc32(test.encode()) % TURNS + 1


def git(*args, ok=(0,)):
    p = subprocess.run(['git', *args], capture_output=True, text=True)
    if p.returncode not in ok:
        raise RuntimeError(f"git {' '.join(args)}: {p.stderr.strip()}")
    return p.stdout.splitlines()


def is_ancestor(sha):
    return subprocess.run(['git', 'merge-base', '--is-ancestor', sha, 'HEAD'], capture_output=True).returncode == 0


def version_code(base, files):
    """The changed files that depend on the version: by their place, by what they hold now, or by the lines that changed."""
    placed = {f for f in files if VERSION_FILES.search(f)}
    holding = {f.split(':', 1)[1] for f in git('grep', '-lE', VERSION_CODE, 'HEAD', '--', *CODE, ok=(0, 1))} & set(files)
    return sorted(placed | holding | set(git('diff', '--name-only', '--no-renames', '-G', VERSION_CODE, base, 'HEAD', '--', *CODE)))


def changed_tests(files, consumers):
    tests = {m[1] for f in files if (m := TEST_FILE.match(f))}
    return tests | set(consumers([f for f in files if f.startswith('test/') and f.endswith('.sql') and os.path.exists(f)]))


def sql_consumers(paths):
    if not paths:
        return []
    here = os.path.dirname(os.path.abspath(__file__))
    out = subprocess.run([sys.executable, '-I', f'{here}/sql-inputs.py', '--root', '.', '--consumers', *paths], capture_output=True, text=True, check=True).stdout
    return out.split()


def choose(state, candidates, version_tests, complete, consumers=sql_consumers):
    """One version: the plan of its run, {turn, why, tests, always}; turn 0 is a complete run."""
    everything = lambda why: {'turn': 0, 'why': why, 'tests': sorted(candidates), 'always': 0}
    if complete:
        return everything('the run was asked for every test')
    if not state:
        return everything('no earlier run is known')
    if not is_ancestor(state['sha']):
        return everything('the last run was not on a commit before this one')
    files = git('diff', '--name-only', '--no-renames', state['sha'], 'HEAD')
    if code := version_code(state['sha'], files):
        return everything(f'{len(code)} changed files depend on the version, such as {code[0]}')
    turn = state['turn'] % TURNS + 1
    always = (changed_tests(files, consumers) | set(version_tests) | set(state['owed'])) & candidates
    return {'turn': turn, 'why': '', 'tests': sorted(always | {t for t in candidates if third(t) == turn}), 'always': len(always)}


def after(state, plan, passed, sha):
    """The state after a run: a run in which nothing passed changes nothing."""
    if not passed:
        return state
    ran = dict((state or {}).get('ran', {}))
    for t in range(1, TURNS + 1):
        if plan['turn'] in (0, t):
            ran[str(t)] = sha
    return {'sha': sha, 'turn': plan['turn'] or (state or {}).get('turn', TURNS), 'owed': sorted(set(plan['tests']) - passed), 'ran': ran}


def load(directory, entry):
    try:
        with open(os.path.join(directory, entry + '.json')) as f:
            return json.load(f)
    except (FileNotFoundError, json.JSONDecodeError):
        return None


def all_tests():
    return {m[1] for f in git('ls-files', 'test/sql') if (m := TEST_FILE.match(f))}


def table(plans, states):
    rows = ['### Regression tests of the other versions', '', '| version | this run | tests | in every run | last run of third 1 | 2 | 3 | not passed last time |', '|---|---|--:|--:|---|---|---|--:|']
    for entry, plan in plans.items():
        state = states[entry] or {}
        ran = [state.get('ran', {}).get(str(t), '-')[:10] for t in range(1, TURNS + 1)]
        this = f"third {plan['turn']}" if plan['turn'] else f"all: {plan['why']}"
        rows.append(f"| {ENTRIES[entry]} | {this} | {len(plan['tests'])} | {plan['always'] or ''} | {' | '.join(ran)} | {len(state.get('owed', []))} |")
    return '\n'.join(rows) + '\n'


def summary(text):
    print(text)
    if path := os.environ.get('GITHUB_STEP_SUMMARY'):
        with open(path, 'a') as f:
            f.write(text)


def select(a):
    pattern = re.compile(os.environ['CANDIDATES'])
    candidates = {t for t in all_tests() if pattern.search('installcheck-' + t)}
    states = {e: load(a.state, e) for e in ENTRIES}
    plans = {e: choose(states[e], candidates, os.environ.get('VERSION_TESTS', '').split(), os.environ.get('COMPLETE') == 'true') for e in ENTRIES}
    with open(a.plan, 'w') as f:
        json.dump(plans, f)
    summary(table(plans, states))


def record(a):
    with open(a.plan) as f:
        plans = json.load(f)
    sha, states = git('rev-parse', 'HEAD')[0], {}
    os.makedirs(a.state, exist_ok=True)
    for entry, plan in plans.items():
        passed = set()
        for d, _, names in os.walk(a.passed):
            for n in names:
                if entry in os.path.join(d, n):
                    with open(os.path.join(d, n)) as f:
                        passed |= set(f.read().split())
        states[entry] = after(load(a.state, entry), plan, passed, sha)
        if states[entry]:
            with open(os.path.join(a.state, entry + '.json'), 'w') as f:
                json.dump(states[entry], f)
            print(f"{ENTRIES[entry]}: {len(passed)} of {len(plan['tests'])} tests passed, {len(states[entry]['owed'])} run again next time")
        else:
            print(f'{ENTRIES[entry]}: nothing passed, no state')


def selftest():
    sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), '../../bench/steps'))
    import tmpfs  # noqa: F401  (tempfile on tmpfs)

    bad = []

    def check(name, got, want):
        if got != want:
            bad.append(f'FAIL: turns: {name}: got {got}, want {want}')

    with tempfile.TemporaryDirectory() as d:
        os.chdir(d)

        def commit(**files):
            for path, text in files.items():
                path = path.replace('__', '/').replace('_DOT_', '.')
                os.makedirs(os.path.dirname(path) or '.', exist_ok=True)
                with open(path, 'w') as f:
                    f.write(text)
                git('add', path)
            git('-c', 'user.name=t', '-c', 'user.email=t@example.com', 'commit', '-q', '--allow-empty', '-m', 'c')
            return git('rev-parse', 'HEAD')[0]

        git('init', '-q')
        names = [f'a/t{i}' for i in range(30)]
        first = commit(**{f'test__sql__{n.replace("/", "__")}_DOT_sql': 'SELECT 1;\n' for n in names}, rust__crates__x__src__lib_DOT_rs='fn a() {}\n', rust__crates__x__src__v_DOT_rs='#[cfg(feature = "pg17")]\nfn b() {}\n')
        tests, none = set(names), lambda paths: []
        pick = lambda state, version=(), complete=False, consumers=none: choose(state, tests, version, complete, consumers)
        green = after(None, pick(None), tests, first)
        check('the first run takes all', (pick(None)['turn'], len(pick(None)['tests'])), (0, 30))
        check('a complete run owes nothing', (green['owed'], green['ran']), ([], {'1': first, '2': first, '3': first}))
        second = commit(rust__crates__x__src__lib_DOT_rs='fn a() { }\n')
        state, seen = green, []
        for turn in (1, 2, 3):
            plan = pick(state)
            check(f'turn {turn}', plan['turn'], turn)
            seen += plan['tests']
            state = after(state, plan, set(plan['tests']), second)
        check('three runs take every test once', sorted(seen), sorted(names))
        check('the thirds name the commit that ran them', state['ran'], {'1': second, '2': second, '3': second})
        plan = pick(green)
        failed = plan['tests'][0]
        red = after(green, plan, set(plan['tests']) - {failed}, second)
        check('a failed test is owed', red['owed'], [failed])
        for turn in (2, 3):
            plan = pick(red)
            check(f'a failed test runs in turn {turn} too', (plan['turn'], failed in plan['tests']), (turn, True))
            red = after(red, plan, set(plan['tests']) - {failed}, second)
        plan = pick(red)
        red = after(red, plan, set(plan['tests']), second)
        check('until it passes', red['owed'], [])
        plan = pick(green)
        check('a shard that never ran owes its tests', after(green, plan, set(plan['tests'][:3]), second)['owed'], plan['tests'][3:])
        check('a run without a passed test changes nothing', after(green, plan, set(), second), green)
        other = next(n for n in names if third(n) == 2)
        check('a test of the version runs in every turn', other in pick(green, version=[other])['tests'], True)
        check('a dispatch takes all', pick(green, complete=True)['turn'], 0)
        commit(**{f'test__sql__{other.replace("/", "__")}_DOT_sql': 'SELECT 2;\n'})
        check('a changed test runs at once', (pick(green)['turn'], other in pick(green)['tests']), (1, True))
        late = next(n for n in names if third(n) == 3)
        check('so does one with a changed include', late in pick(green, consumers=lambda paths: [late])['tests'], True)
        commit(rust__crates__x__src__v_DOT_rs='#[cfg(feature = "pg17")]\nfn c() {}\n')
        check('a change in code of the version takes all', pick(green)['turn'], 0)
        state = after(green, pick(green), tests, git('rev-parse', 'HEAD')[0])
        commit(rust__crates__x__src__v_DOT_rs='fn c() {}\n')
        check('so does the removal of its condition', pick(state)['turn'], 0)
        state = after(green, pick(green), tests, git('rev-parse', 'HEAD')[0])
        commit(scripts__build__x_DOT_sh='true\n')
        check('and a change of the build', pick(state)['turn'], 0)
        git('checkout', '-q', '-b', 'side', first)
        check('a state from another branch is no base', pick({**green, 'sha': second})['turn'], 0)
        os.chdir('/')
    print('\n'.join(bad) or 'turns selftest: ok')
    return bool(bad)


if __name__ == '__main__':
    if sys.argv[1:] == ['--selftest']:
        raise SystemExit(selftest())
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest='mode', required=True)
    for name, extra in (('select', ()), ('record', ('--passed',))):
        p = sub.add_parser(name)
        for opt in ('--state', '--plan', *extra):
            p.add_argument(opt, required=True)
    args = ap.parse_args()
    (select if args.mode == 'select' else record)(args)
