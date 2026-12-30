#!/usr/bin/env bash
# Single entry point for the test suites, with a pass/fail/skip summary.
#
#   scripts/ci.sh [quick]             (make check)
#   scripts/ci.sh affected [--list|--github] [BASE]   quick, only the jobs the diff against BASE (default origin/main, with the working tree) can break
#                                     (scripts/ci/areas.tsv; --list prints them, --github the outputs of the workflow's `changes` job)
#   scripts/ci.sh affected --regress SECS [BASE]   the regression tests of that diff the smoke does not run, changed ones first, then the cheapest, up to SECS measured seconds (ci-fast.yml)
#   scripts/ci.sh stop [DIR]          ends the run of the scratch directory DIR (default $SIFT_CI_TMP) by the pid it recorded in DIR/run.pid, never by a name
#   scripts/ci.sh --times [RESULTS]   the per-job wall and CPU seconds of a kept run (KEEP=1), longest first
#   scripts/ci.sh --profile JOB [--json|--tsv]   the seconds of each phase of one job (scripts/bench/pdtm.py profile): the statements of installcheck-X, the commands of tap-shell-X
#   scripts/ci.sh summary [FILE...]   the jobs of the last runs by state and every job that skipped with its reasons, from the one-line-per-job files a run retains in
#                                     $TMPDIR/sift-ci-summary (default: all of them); fails when a skip gives no reason
#   scripts/ci.sh --scratch [FILE...] scripts/ci/scratch.tsv (the scratch each job measured, which the scheduler trusts) updated by retained summaries, on stdout
#   scripts/ci.sh --plan [quick]      the jobs and whether each runs in the pool or after it; --selftest checks that on every PostgreSQL major
#   scripts/ci.sh --toolchain [quick]        yes when a job of the shard (SIFT_CI_SHARD) compiles, else no: the workflow installs the compiler and its cache only for yes
#   scripts/ci.sh --history [quick]          yes when a job of the shard reads a release tag or builds an older release, else no: the workflow fetches the tag history only for yes
#   scripts/ci.sh --old-libs [quick]         the older libraries the jobs of the shard name for build_old, one a line: the workflow builds them before the tests
#   SIFT_FORMAT=1 scripts/ci.sh ...   the Format 1.0 run: the testing library creates Format 1.0 (scripts/pgtest.sh), jobs of scripts/ci/format1-skip.txt are not queued (default 2)
#   SIFT_CI_SKIP=REGEX                jobs whose names match are not queued (the workflow runs `hardened` as a job of its own)
#
# quick (default, about a minute on 8 free cores): non-ASan build, small corpora and short runs. installcheck (also against the
#   release library, without the test-only functions: scripts/release/library.sh), isolation (emulated and real), the Perl and shell TAP tests (sift only, fewer crash
#   iterations), a 2 500 document differential test and 8 of the 16 mutants of the harness (the
#   fast-to-detect ones), the differential test of the aggregate pushdown and its self-test (scripts/run/coldiff.sh, docs/AGG.md), the proof of
#   the coverage table, a 15 s soak, an 18 s column-index soak (scripts/run/colsoak.sh) and a
#   fuzz pass with shorter loops (scripts/run/fuzz.sh).
# SANITIZE=1 makes quick run on the ASan build too (the asan-ubsan job of ci-san.yml runs the fuzzers and the leak set that way, one seed each). The long soaks (scripts/run/soak.sh, scripts/run/colsoak.sh), the 250,000 row
# plan gates (scripts/run/plangate.sh --rows 250000) and the exhaustive fault matrix (SIFT_CI_JOBS=fault/matrix) are run by hand.
#
# The suites are cut into jobs (a regression test, a TAP file, a differential test...) that a pool of lanes takes from one
# queue, longest first: SIFT_LANES lanes (default: the cores, at most 16), each with its own cluster (started when its first
# job needs one) and one shared install, at nice 19. A lane starts a job when the scratch estimated for the jobs running (EST_MB,
# JOB_MB) plus its own fits CI_BUDGET_MB (1800; the first job always runs), so the run stays under 3 GB
# however many lanes there are. The scratch directory is $SIFT_CI_TMP (default /dev/shm/sift-ci-<pid> on local Linux with >= 4 GiB free tmpfs, else $TMPDIR/sift-ci-<pid>, /tmp when unset and on macOS), removed
# when everything passed or the run was interrupted (INT, TERM; KEEP=1 keeps it; a failure keeps it for the logs, a day); a job that passed leaves it at once. On exit, and at the start of
# the next run (the directories of dead pids), every postmaster under the directory is stopped and the directory removed: no run leaves a cluster behind. The ports are
# SIFT_PORT (default 56130) and up, a block for each lane (lane_ports of scripts/ci/lane.sh). A watchdog stops the run when the directory exceeds CI_MAX_MB (3072, the shard fails). SIFT_CI_STATS=1 prints the footprint of the run (peak by component, lane and job, and the
# memory of the postgres processes) and is how EST_MB is kept up to date. SIFT_CI_JOBS, a regex on the job names
# (installcheck-bm25/facets, tap-bm25/crash, tap-shell-bm25/store/crash, difftest-mutants, soak, fuzz...), runs just those (the regression tests of
# SLOW_REGRESS and the tests of roles and of the extension's recreation are jobs of their own, the others run 24 to a job, installcheck-batch1..., each one pg_regress run with one leak and
# leftover check that names the failing test: scripts/pgtest.sh regress NAME... runs them).
# SIFT_CI_AFFECTED, a regex on the job names, keeps the jobs that match (`affected` sets it from scripts/ci/areas.tsv); SIFT_CI_SHARD=K/N runs the Kth of N slices of the queue.
# `affected --focus [--list] [BASE]` narrows the regression tests of a change in src/ to the ones that execute the functions the diff touched (scripts/focus/NAME.tsv, made by
# scripts/ci/focus-gen.sh with gcov): a function every test executes, or a change outside functions, runs the tests of the area as in the fast tier; the other jobs only run in CI.
# SIFT_PREBUILT_ROOT (the testing or ASan root of scripts/ci/build.sh), SIFT_PREBUILT_RELEASE and SIFT_PREBUILT_HARDENED: the staged flavors a shard installs instead of compiling (the workflow's build job
# makes them once for every shard of a major); the jobs that check the build tree (isa-baseline, tools-build) then report what the build job recorded.
# SIFT_CI_NO_HARNESS=1 skips the checks of the harness that shard 1 runs (the workflow sets it: its `lint` job runs them once for every run). Logs:
# <scratch>/logs/<suite>.log, and <job>.log for each job of a split suite. Stages whose sift code has not landed are skipped, not
# failed. Exit 1 if any suite fails.
#
# hardened (scripts/run/hardened.sh) builds the tree with SIFT_HARDEN=1 (docs/SAFETY.md: stack protector, FORTIFY_SOURCE=3, zero-initialized locals, trap-mode
# UBSan) in a private copy and runs the regression tests of the decoders on it (six tests with --quick, all of them without); span-test runs the unit tests of
# the bounds-checked reader (src/core/span.h) plain and under ASan+UBSan.
#
# assert (scripts/run/assert.sh) and valgrind (scripts/mem/valgrind/run.sh) are not part of quick: they run a PostgreSQL built from source with assertions and
# memory-context checking (and USE_VALGRIND) on the regression subset, plus two TAP tests for assert, when SIFT_CI_JOBS names them (SIFT_CI_JOBS=assert).
#
# The last stage, leakcheck, is the leak gate over everything the lanes ran (scripts/mem/leakcheck.sh): the
# server logs of every cluster and node, the sanitizer and LeakSanitizer reports, and the cluster checks
# recorded when each one stopped. The harness checks (scripts/lint.sh, the span tests) run beside the lanes in shard 1; the leakcheck selftest in lint proves that the gate fails on each kind of leak.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }   # first: bash 3.2 (stock macOS) fails on the syntax below and exits 0
set -uo pipefail

REPO=$(cd "$(dirname "$0")/.." && pwd)
# a copy outside a checkout (REPO is then /) must stop, not run the harness on nothing, and a run that starts itself again and again must stop at some depth
[[ -f $REPO/scripts/ci.sh && -f $REPO/Makefile ]] || { echo "ci.sh runs from the scripts/ of a checkout, not from $(dirname "$0")" >&2; exit 2; }
export SIFT_CI_DEPTH=$(( ${SIFT_CI_DEPTH:-0} + 1 ))
(( SIFT_CI_DEPTH <= 8 )) || { echo "ci.sh started from itself $SIFT_CI_DEPTH levels deep, stopping" >&2; exit 2; }
MAIN=$$
MODE=${1:-quick}
# the header above, for -h/--help of every subcommand and for an unknown one (config.sh): printed before anything starts
usage() { awk 'NR > 1 && /^#/ { print; next } NR > 1 { exit }' "$0"; }
[[ " $* " != *' -h '* && " $* " != *' --help '* ]] || { usage; exit 0; }
# --times [RESULTS]: the per-job table of a kept run (KEEP=1; default the newest $TMPDIR/sift-ci-*), longest first: job, wall seconds, CPU
# seconds (client plus server processes), lane, status
# stop [DIR]: ends the run whose scratch directory is DIR (default $SIFT_CI_TMP) by the pid it recorded there (stop_run in scripts/ci/procs.sh); no other process is looked up or touched
if [[ $MODE == stop ]]; then
	source "$REPO/scripts/ci/procs.sh"
	stop_run "${2:-${SIFT_CI_TMP:-}}"
	exit
fi
[[ $MODE != --profile ]] || exec python3 -I "$REPO/scripts/bench/pdtm.py" profile "${@:2}"
if [[ $MODE == --times ]]; then
	R=${2:-$(ls -td /dev/shm/sift-ci-*/logs/results "${TMPDIR:-/tmp}"/sift-ci-*/logs/results 2>/dev/null | head -1)}
	sort -k4,4nr "$R" | awk 'BEGIN { printf "%-44s %7s %7s  %-6s %s\n", "job", "wall_s", "cpu_s", "lane", "status" }
		{ printf "%-44s %7d %7.1f  %-6s %s\n", $1, $4, $9, $6, $3; w += $4; c += $9 } END { printf "%-44s %7d %7.1f\n", "total", w, c }'
	exit
fi
if [[ $MODE == summary || $MODE == --scratch ]]; then
	source "$REPO/scripts/ci/skips.sh"
	shift
	files=("$@")
	(( ${#files[@]} )) || files=(/dev/shm/sift-ci-summary/*.tsv "${TMPDIR:-/tmp}"/sift-ci-summary/*.tsv)
	files=($(for f in ${files[@]+"${files[@]}"}; do [[ -f $f ]] && printf '%s\n' "$f"; done))
	[[ ${#files[@]} -gt 0 ]] || { echo "ci: no retained summary (a run writes one to /dev/shm/sift-ci-summary or ${TMPDIR:-/tmp}/sift-ci-summary)" >&2; exit 2; }
	if [[ $MODE == summary ]]; then summary_report ${files[@]+"${files[@]}"}; else scratch_table "$REPO/scripts/ci/scratch.tsv" ${files[@]+"${files[@]}"}; fi
	exit
fi
# the rest of the run, in the order it needs: each part is a piece of this script, sourced into this shell (scripts/ci/NAME.sh)
source "$REPO/scripts/ci/affected.sh"
source "$REPO/scripts/ci/weights.sh"
source "$REPO/scripts/ci/procs.sh"
source "$REPO/scripts/ci/skips.sh"
source "$REPO/scripts/ci/selftest.sh"
source "$REPO/scripts/ci/config.sh"
source "$REPO/scripts/ci/needs.sh"
source "$REPO/scripts/ci/jobs.sh"
source "$REPO/scripts/ci/plan.sh"
source "$REPO/scripts/ci/shards.sh"
source "$REPO/scripts/ci/claim.sh"
source "$REPO/scripts/ci/lane.sh"
source "$REPO/scripts/ci/scratch.sh"
source "$REPO/scripts/ci/run.sh"
source "$REPO/scripts/ci/summary.sh"
