#!/usr/bin/env bash
# The lint job of the workflow, `make lint` and a local run before a push all read this list. No check needs a running PostgreSQL server. The checks run side by
# side (at most LINT_JOBS at a time, default half the cores and at least 8); the output of each is shown in the order below with its seconds, a failed one with its log, then the
# five slowest checks; the exit status is 1 when any failed. LINT_TIMES=FILE appends the wall and cpu seconds of every check to FILE.
#
#   scripts/lint.sh            all of them
#   scripts/lint.sh NAME...    only those (the names are the first column below)
#   scripts/lint.sh --macos    only the checks that run the BSD tools and the clang of macOS (MACOS_CHECKS): the others read the same files as the Linux job
#   scripts/lint.sh --without-pg-includes    the checks run by the CI lint job (pg-includes runs in parallel)
#   scripts/lint.sh --selftest the runner itself
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
cd "$(dirname "$0")/.." || exit 2

# the checks go through scripts/check/lint-cache.sh (the ones below with their own inputs, the others with the whole tree: TREE_UNCACHED): a pass is kept per box by the content of the
# check's inputs, and the same check on the same inputs in another run waits for the one that is running and takes its result; CI always runs them.

# bench-cases compares with the base branch: a CI checkout is shallow. Only a shallow one is given the base: in a full clone (fetch-depth 0, the macOS job) a depth-1 fetch makes
# origin/main a shallow commit, its history is cut, and the neutral check then judges every commit of HEAD that main reached before (3 600 instead of 271 on the merge of main)
[[ -z ${CI:-} || $(git rev-parse --is-shallow-repository) != true ]] || git fetch -q --depth=1 origin "${GITHUB_BASE_REF:-main}:refs/remotes/origin/${GITHUB_BASE_REF:-main}" 2>/dev/null || true

# scripts/ci.sh --selftest, cut in parts that run side by side (a part takes seconds to a minute; the whole was minutes of one process), first in the list because they start first. The key of
# a part is the content of the scripts, the tests other than the regression ones, the Makefile, the SQL and the worker that triggers the assertions family, and the names (not the content)
# of the files under test/: a new test is a change of the plan, an edit of a regression test is not. areas-files, which proves that every file of the tree is in a row of scripts/ci/areas.tsv,
# reads every name; portability reads the content of the scripts, the shell tests and every Python file.
PLAN_IN="scripts Makefile test sql pg_sift.control postgres/include/agg/par ':(exclude)test/sql' ':(exclude)test/expected'"
plan_check() { CHECKS+=("plan-$1"$'\t'"scripts/check/lint-cache.sh plan-$1 --names $2 $3 -- scripts/ci.sh --selftest $1"); }   # PART NAMES-OF CONTENT
CHECKS=()
for part in shards-quick spread areas-select tooling budgets flavors formats; do plan_check $part test "$PLAN_IN"; done
plan_check areas-files . "$PLAN_IN"
plan_check portability test/t "scripts test/t '*.py'"
CHECKS+=(
	'syntax		for f in $(git ls-files '\''scripts/*.sh'\'' '\''test/t/*.sh'\'' '\''test/t/lib/*.bash'\'') bench/bench bench/*.sh; do bash -n "$f" || exit 1; done'
	'runner		scripts/lint.sh --selftest'
	'gh-watch		scripts/ci/gh-watch.sh --selftest'
	'path-redundancy	python3 -I scripts/check/path-redundancy.py --selftest && python3 -I scripts/check/path-redundancy.py --spec93 && python3 -I scripts/check/path-redundancy.py'
	'no-version-name	scripts/check/no-version-name.sh --selftest && scripts/check/no-version-name.sh'
	'no-prompt-name	scripts/check/no-prompt-name.sh --selftest && scripts/check/no-prompt-name.sh'
	'tracked	! git ls-files | grep -E "(^|/)__pycache__/|[.]pyc$"'
	'conflict-markers	if git grep -nE "^(<<<<<<< |>>>>>>> |[|]{7} |=======$)"; then echo "Merge conflict markers found in tracked files; resolve the conflict properly and regenerate each affected file from its source or test, rather than deleting the marker lines"; exit 1; fi'
	'portable	scripts/check/lint-cache.sh portable include sqlite scripts/check/portable.sh -- scripts/check/portable.sh'
	'alignment	python3 -I scripts/check/alignment.py --selftest && python3 -I scripts/check/alignment.py'
	'dead-code	python3 -I scripts/check/dead-code.py --selftest && python3 -I scripts/check/dead-code.py'
	'reference	scripts/gen/reference.sh --check'
	'update-drops	scripts/build/sql-parts.sh build && m=$(sed -n "s/^default_version *= *.\([0-9]*[.][0-9]*\).*/\1/p" pg_sift.control) && ! grep -nE "^(DROP|ALTER [A-Z ]* (DROP|RENAME))" sql/pg_sift--[0-9.]*--$m.sql'
	'changelog-summary	[ "$(sed -n "/^## Unreleased/,/^## [^U]/p" CHANGELOG.md | grep -c "things worth reading")" -le 1 ] || { echo "CHANGELOG.md: Unreleased has two summary entries (\"things worth reading\"); a merge left the old wording beside the new one"; exit 1; }'
	'testing-regress	scripts/check/lint-cache.sh testing-regress Makefile test/sql include postgres rust scripts/build/testing-regress.mk scripts/build/testing-regress scripts/ci/sql-inputs.py scripts/check/test-settings.sh scripts/check/testing-regress.sh -- scripts/check/testing-regress.sh'
	'worker-tests	scripts/check/lint-cache.sh worker-tests test/sql scripts/check/worker-tests.sh scripts/check/worker-tests.allow -- scripts/check/worker-tests.sh --selftest && scripts/check/worker-tests.sh'
	'embedded-deps	deps=$(cargo tree --manifest-path rust/Cargo.toml --locked --offline -p sift-sqlite -p sift-mariadb --features extension,plugin --prefix none -e normal) && { if grep -Eq "^sift-(ffi |pg-)" <<<"$deps"; then echo "Keep the embedded extensions independent of the PostgreSQL host by using the shared Rust crates directly"; exit 1; fi; }'
	'depfile-target	scripts/check/depfile-target.sh'
	'unit-compile	scripts/check/unit-compile.sh'
	'neutral	scripts/check/neutral.sh'
	'pgtest-bisect		scripts/test/pgtest-bisect.sh'
	'pgtest-auto-conf	d=$(mktemp -d) && trap "rm -rf $d" EXIT && echo "work_mem = 1GB" >$d/postgresql.auto.conf && scripts/pgtest.sh reset-auto-conf $d 2>/dev/null && [ ! -s $d/postgresql.auto.conf ]'
	'limits		scripts/gen/limits.sh --check'
	'check-limits	scripts/check-limits.sh --selftest && scripts/check-limits.sh'
	'code-id		scripts/build/code-id.sh --selftest'
	'rust-build	scripts/build/rust.sh --selftest'
	'rust-queue	scripts/build/rust-queue.sh --selftest'
	'rust-seed	scripts/build/seed.sh --selftest && python3 -I scripts/build/cargo-mtimes.py --selftest'
	'build-id-template	case $(sed -n 1p BUILD_ID) in \$Format:*\$) ;; *) echo "BUILD_ID must keep its git export-subst placeholder (\$Format:...\$), not an expanded commit id"; exit 1 ;; esac'
	'shlib-magic	scripts/build/magic.sh --selftest'
	'build-context	scripts/check/build-context.sh --selftest && scripts/check/build-context.sh'
	'options		scripts/gen/options.sh --check'
	'options-selftest	scripts/check/lint-cache.sh options-selftest scripts/gen/options scripts/gen/options.sh scripts/release/options.tsv docs/options.tsv include postgres rust/crates/sift-ffi/src rust/crates/sift-pg-runtime/src rust/crates/sift-pg-f1/src rust/crates/sift-pg-agg-exec/src rust/crates/sift-pg-agg-plan/src rust/crates/sift-pg-agg-abi/src rust/crates/sift-pg-core/src rust/crates/sift-pg-col/src rust/crates/sift-pg-table/src rust/crates/sift-pg-f2-storage/src rust/crates/sift-pg-f2-scope/src rust/crates/sift-pg-f2-agg/src rust/crates/sift-table-f2/src/options.rs rust/crates/sift-col-am/src/options/mod.rs bench docs/results -- scripts/gen/options.sh --selftest'
	'docs		scripts/check/lint-cache.sh docs . -- python3 scripts/gen/docs.py --check'
	'docs-steps	scripts/check/docs-steps.sh --selftest && scripts/check/docs-steps.sh'
	'messages	scripts/gen/messages.sh --check && scripts/gen/messages.sh --selftest'
	'errors		scripts/check/errors.sh'
	'paging		scripts/check/paging.sh --selftest && scripts/check/paging.sh'
	'pg-catch	scripts/check/pg-catch.sh --selftest && scripts/check/pg-catch.sh'
	'pg-struct	python3 -I scripts/check/pg-struct.py --selftest && python3 -I scripts/check/pg-struct.py'
	'cache-budget	scripts/check/cache-budget.sh --selftest && scripts/check/cache-budget.sh'
	'null-results	scripts/check/null.sh --selftest && scripts/check/null.sh'
	'locks		scripts/check/locks.sh --selftest && scripts/check/locks.sh'
	'buffer-locks	scripts/check/buffer-locks.sh --selftest && scripts/check/buffer-locks.sh'
	'dir-snapshot	scripts/check/dir-snapshot.sh'
	'focus		scripts/check/focus.sh --selftest && python3 -I scripts/ci/focus-merge.py --selftest && scripts/test/focus-measurement.sh && scripts/check/focus.sh'
	'guards		scripts/check/guards.sh && scripts/check/guards.sh --selftest'
	'refusals	scripts/gen/refusals.sh --check'
	'approx		scripts/check/approx.sh'
	'kernels	python3 scripts/check/kernels.py'
	'memory		scripts/check/memory.sh --strict && scripts/check/memory.sh --selftest'
	'prod-viability-gate	python3 -I scripts/run/prod-viability-gate.py --selftest'
	'bpr-selftest	python3 -I scripts/bpr/run.py --selftest'
	'load-gate-selftest	python3 -I scripts/load/run.py --selftest'
	'mem-growth	scripts/check/mem-growth.sh --selftest && scripts/check/mem-growth.sh && python3 scripts/mem/slope.py selftest && python3 scripts/mem/slope-legacy.py selftest'
	'leak-gate	python3 -I scripts/mem/report.py selftest && python3 -I scripts/mem/report.py check'
	'pg-includes	scripts/check/pg-includes.sh --selftest && scripts/check/pg-includes.sh'
	'alternates	scripts/check/alternates.sh --selftest && scripts/check/alternates.sh && scripts/test/alternate-probes.sh'
	'quick-skip	scripts/check/quick-skip.sh --selftest && scripts/check/quick-skip.sh'
	'undefined-symbols	scripts/check/undefined.sh --selftest'
	'exported-symbols	scripts/build/exports.sh --selftest && scripts/check/sql-symbols.sh --selftest'
	'old-cache	scripts/compat/old-cache.sh --selftest'
	'wt-tmpfs	scripts/build/wt-tmpfs.sh --selftest && python3 -I scripts/build/tmpfs-reap.py --selftest'
	'bench-tests	scripts/test/bench.sh --selftest && scripts/test/bench.sh'
	'bench-resume	scripts/check/lint-cache.sh bench-resume bench/steps bench/test/resume.sh -- bash bench/test/resume.sh'
	'bench-coverage	bench/bench cases --check'
	'slugs		scripts/check/slugs.sh'
	'file-size	scripts/check/file-size.sh'
	'one-statement-per-line	python3 -I scripts/check/one-statement-per-line.py --selftest && python3 -I scripts/check/one-statement-per-line.py --all'
	'header-bodies	python3 -I scripts/check/header-bodies.py --selftest && python3 -I scripts/check/header-bodies.py'
	'sql-parts	scripts/build/sql-parts.sh check'
	'sql-search-path	scripts/check/sql-search-path.sh --selftest && scripts/check/sql-search-path.sh'
	'leakcheck	scripts/mem/leakcheck.sh selftest'
	'leak-hooks	scripts/check/leak-hooks.sh --selftest && scripts/check/leak-hooks.sh'
	'raw-alloc	scripts/check/raw-alloc.sh'
	'f8-pl		scripts/check/f8-pl.sh'
	'f4-carry	scripts/check/f4-carry.sh'
	'arg-order	python3 -I scripts/check/arg-order.py --selftest && python3 -I scripts/check/arg-order.py'
	'upper-paths	scripts/check/upper-paths.sh --selftest && scripts/check/upper-paths.sh'
	'selftest-tools	scripts/check/lint-cache.sh selftest-tools scripts packaging test/corpus/run.py bench/steps/cases.py bench/steps/cases -- bash -c '\''scripts/check/neutral.sh --selftest && scripts/package/run.sh --selftest && scripts/build/apt-install.sh --selftest && scripts/release.sh --selftest && scripts/run/plangate.sh --selftest && scripts/run/corpus.sh --selftest && python3 -I bench/steps/cases.py cpus --selftest'\'
	'tap-versions	v=$(sed -n "s/^default_version *= *.\(.*\).$/\1/p" pg_sift.control) && f=$(git ls-files "test/t/compat/*.sh") && [ -n "$f" ] && ! grep -nE "(extversion|version\(\)).*== *${v//./[.]}( |\"|$)" $f'
	'budgets	scripts/build/dir-kb.sh --selftest && scripts/run/budget.sh --selftest && scripts/check/budgets.sh --selftest && scripts/check/budgets.sh'
	'cache-kinds	n=$(grep -rnE "(^|[^A-Za-z0-9_])SiftCacheKind[[:space:]]+[A-Za-z_][A-Za-z0-9_]*[[:space:]]*=|\(SiftCacheKind\)" include postgres --include=*.c --include=*.h | grep -vcE "^[^:]+:[0-9]+:[[:space:]]*(/?\*|//)") && m=$(sed -n "s/^#define SIFT_CACHE_MAX_KINDS[[:space:]]*//p" include/core/cachebudget.h) && [ "$n" -le "$m" ] && echo "cache-kinds: $n/$m" || { echo "more SiftCacheKind caches ($n) than SIFT_CACHE_MAX_KINDS ($m, core/cachebudget.h): raise it with the new cache"; exit 1; }'
	'gate-phases	scripts/check/gate-phases.sh'
	'tap-timeouts	scripts/check/tap-timeouts.sh --selftest && scripts/check/tap-timeouts.sh'
	'tap-sleeps	scripts/check/tap-sleeps.sh --selftest && scripts/check/tap-sleeps.sh'
	'tap-coproc	scripts/check/tap-coproc.sh --selftest && scripts/check/tap-coproc.sh'
	'copy-program	scripts/check/copy-program.sh --selftest && scripts/check/copy-program.sh'
	'tap-part-locks	scripts/check/tap-part-locks.sh --selftest && scripts/check/tap-part-locks.sh'
	'test-budget	scripts/check/test-budget.sh --selftest && scripts/check/test-budget.sh'
	'port-isa-check	sh scripts/build/port-isa.sh --selftest'
	'isa-scan	scripts/build/isa-scan.sh --selftest'
	'no-ifunc	scripts/check/no-ifunc.sh --selftest'
	'readme-tables	python3 -I scripts/check/readme-tables.py --selftest && python3 -I scripts/check/readme-tables.py'
	'ci-staged-roots	if sed "1,/^ *id: needs$/d" .github/workflows/ci-pg-test.yml | grep -E "(SIFT_PREBUILT_[A-Z_]+|SIFT_SB_DIR|FZ_PREBUILT)(=|: )"; then echo "Set staged roots before shard planning so warm-up and make check select the same jobs"; exit 1; fi'
	'ci-claim	scripts/test/ci-claim.sh'
	'ci-stop	scripts/test/ci-stop.sh'
	'build-id	scripts/test/build-id.sh'
	'tree-build	scripts/test/tree-build.sh'
	'ci-build-fail	scripts/test/ci-build-fail.sh'
	'ci-summary	scripts/test/ci-summary.sh'
	'ci-ready	scripts/test/ci-ready.sh'
	'ci-base	scripts/ci/base.sh --selftest'
	'ci-turns	python3 -I scripts/ci/turns.py --selftest'
	'scaling-lock	scripts/test/scaling-gate.sh'
	'scaling-discovery	scripts/test/scaling-discovery.sh'
	'stability-dispatch	scripts/test/stability-dispatch.sh'
	'fixture-identity	scripts/test/fixture-identity.sh'
	'node-psql	scripts/test/node-psql.sh'
	'tap-rendezvous	scripts/test/tap-rendezvous.sh'
	'topn-param-fixtures	scripts/test/topn-param-fixtures.sh'
	'include-paths	scripts/test/include-paths.sh'
	'unit-linkage	python3 -I scripts/test/unit-linkage.py --selftest'
	'lifecycle-results	scripts/test/lifecycle-results.sh'
	'relcache-slots	scripts/check/relcache-slots.sh --selftest && scripts/check/relcache-slots.sh'
	'rescan		scripts/check/rescan.sh --selftest && scripts/check/rescan.sh'
	'polling	scripts/check/polling.sh --selftest && scripts/check/polling.sh'
	'threads	scripts/check/threads.sh --selftest && scripts/check/threads.sh'
	'empty-arrays	python3 -I scripts/check/empty-arrays.py --selftest && python3 -I scripts/check/empty-arrays.py'
	'pipefail-grep	scripts/check/pipefail-grep.sh --selftest && scripts/check/pipefail-grep.sh'
	'portable-awk	scripts/check/portable-awk.sh --selftest && scripts/check/portable-awk.sh'
	'corrupt-gen	scripts/check/corrupt-gen.sh --selftest && scripts/check/corrupt-gen.sh'
	'pg-bare	scripts/check/pg-bare.sh --selftest && scripts/check/pg-bare.sh'
	'scaling-triggers	scripts/check/scaling-triggers.sh'
	'perf-select	python3 -I scripts/test/perf-select.py'
	'perf-gate	python3 -I scripts/perf/selftest.py'
	'scratch	scripts/check/scratch.sh --selftest && scripts/check/scratch.sh'
	'no-builtin-popcount	if git grep -nwE "__builtin_popcountl{0,2}" -- include postgres ":!include/core/cpu.h" ":!include/bm25/query/query.h"; then echo "__builtin_popcount* in baseline x86-64 code calls libgcc __popcountdi2 (scripts/build/isa.sh fails the CI build): count bits with sift_pc64() of core/cpu.h, or move the loop into a function with the popcnt target"; exit 1; fi'
	'no-raw-nonstrict	if git grep -nw contain_nonstrict_functions -- include postgres; then echo "contain_nonstrict_functions takes JSON queries and domain coercions for strict: ask node_nonstrict_impl or agg_node_null_on_null (agg/engine.h) whether the expression is NULL where its columns are"; exit 1; fi'
	'no-board-term	if git grep -inw "board[a-z_0-9]*" -- test include postgres bounds scripts docs ":!scripts/lint.sh"; then echo "use abstract neutral names (e.g. g1, grp, groups, cal_arm, roll_arm, wide_arm) instead of board* vocabulary"; exit 1; fi'
	'shm-apis	! git grep -nE "GetNamedDSMSegment|sift_get_named_dsm_segment" -- include postgres ":!postgres/include/core/compat.h" ":!postgres/shm/segments.c" && if git grep -nE "^[[:space:]]*before_shmem_exit[[:space:]]*[(]" -- include postgres ":!postgres/include/core/pg.h" ":!postgres/shm_pg.c"; then echo "Register pre-shutdown cleanup through sift_shm_register_before_exit so Sift shares PostgreSQL exit slots"; exit 1; fi'
	'test-settings	scripts/check/test-settings.sh && scripts/check/test-settings.sh --selftest'
	'catalog-writes	scripts/check/catalog-writes.sh'
	'extlock	scripts/check/extlock.sh'
	'damage	scripts/check/damage.sh --selftest && scripts/check/damage.sh'
	'format-isolation	scripts/check/format-isolation.py --selftest && scripts/check/format-isolation.py'
	'ring-counter	scripts/check/ring-counter.sh --selftest && scripts/check/ring-counter.sh'
	'capacity	scripts/check/capacity.sh --selftest && scripts/check/capacity.sh'
	'complexity	scripts/check/complexity.sh --selftest && scripts/check/complexity.sh'
	'rust-format	scripts/check/rust-format.sh --selftest && scripts/check/rust-format.sh'
	'rust-loc	python3 -I scripts/check/rust-loc.py --selftest && python3 -I scripts/check/rust-loc.py'
	'rust-hygiene	python3 -I scripts/check/rust-hygiene.py --selftest && python3 -I scripts/check/rust-hygiene.py'
	'rust-dedup	python3 -I scripts/check/rust-dedup.py --selftest && python3 -I scripts/check/rust-dedup.py --strict'
	'rust-const-dup	python3 -I scripts/check/rust-const-dup.py --selftest && python3 -I scripts/check/rust-const-dup.py'
	'rust-bare-address	python3 -I scripts/check/rust-bare-address.py --selftest && python3 -I scripts/check/rust-bare-address.py'
	'rust-exit-borrow	python3 -I scripts/check/rust-exit-borrow.py --selftest && python3 -I scripts/check/rust-exit-borrow.py'
	'rust-null-ref	python3 -I scripts/check/rust-null-ref.py --selftest && python3 -I scripts/check/rust-null-ref.py'
	'rust-ffi-safety	python3 -I scripts/check/rust-ffi-safety.py --selftest && python3 -I scripts/check/rust-ffi-safety.py'
	'rust-abi	python3 -I scripts/check/rust-abi.py --selftest && python3 -I scripts/check/rust-abi.py'
	'c-raises	python3 -I scripts/check/c-raises.py --selftest && python3 -I scripts/check/c-raises.py'
	'rust-host-edges	scripts/check/rust-host-edges.sh --selftest && scripts/check/rust-host-edges.sh'
	'rust-iface	python3 -I scripts/check/rust-iface.py --selftest && python3 -I scripts/check/rust-iface.py'
	'pg-own	python3 -I scripts/check/pg-own.py --selftest && python3 -I scripts/check/pg-own.py'
	'pg-ports	python3 -I scripts/check/pg-ports.py --selftest && python3 -I scripts/check/pg-ports.py'
	'no-pattern-kill	! git grep -nE "\\b(pkil[l]|killal[l])\\b" -- scripts test bench packaging .github Makefile ":!scripts/test/land.sh"'
	'compat-calls	scripts/check/compat-calls.sh && scripts/check/compat-calls.sh --selftest'
	'package-text	scripts/check/package-text.sh --selftest && scripts/check/package-text.sh'
	'formula-sha	scripts/release/formula-sha.sh --selftest'
	'release-badge	[ "$(sed -n "s/^pkgver=//p" packaging/PKGBUILD)" = "$(grep -o "release-[0-9.]*-blue" README.md | head -n 1 | sed "s/release-\\(.*\\)-blue/\\1/")" ] || { echo "README.md release badge and packaging/PKGBUILD pkgver name different releases (scripts/release.sh bumps both)"; exit 1; }'
	'version-shape	! git grep -nE "version\(\).*cut -d[.] -f1-2|version\(\) ~ .\^\[0-9\]\+\[[.]\]\[0-9\]\+[$]." -- test'
	'format-literals	scripts/check/format-literals.sh && scripts/check/format-literals.sh --selftest'
	'expected-oracle	scripts/check/expected-oracle.py --selftest && scripts/check/expected-oracle.py'
	'codec-bytes	scripts/check/codec-bytes.py --selftest && scripts/check/codec-bytes.py'
	'affected-untracked	scripts/test/affected-untracked.sh'
	'affected-wide	scripts/test/affected-wide.sh'
	'gen-docs-skip	scripts/check/lint-cache.sh gen-docs-skip scripts bench/steps docs README.md -- scripts/test/gen-docs-skip.sh'
	'gen-docs-public	scripts/check/lint-cache.sh gen-docs-public scripts bench/steps docs README.md -- scripts/test/gen-docs-public.sh'
	'land		scripts/check/lint-cache.sh land scripts -- scripts/land.sh --selftest'
	'diff-fuzz	test/fuzz/diff/cli.py --selftest'
	'txn-fuzz	test/fuzz/txn/cli.py --selftest'
	'bm25-fuzz	test/fuzz/bm25.py --selftest'
	'fast-gate	scripts/fast-gate.sh --selftest'
	'fast-gate-select	python3 -I scripts/test/fast-gate-select.py'
	'test-hygiene	python3 -I scripts/check/test-hygiene.py --selftest && python3 -I scripts/check/test-hygiene.py'
	'pdtm		python3 -I scripts/bench/pdtm.py --selftest && scripts/ci/regress-times.sh --selftest'
)

# every other check reads the tree and the tools of the box only: it goes through scripts/check/lint-cache.sh too, keyed by every tracked and untracked file, so a run with no change since a
# pass takes it at once (a warm run spent 20 to 55 s on checks that computed the same answer). The tree is read once: the tracked files, their unstaged changes, and the untracked ones
# with their content (a check that walks a directory sees them; a/ is a nested repository). bench-coverage (the commits since the last tag) and alternates (the commits after NEUTRAL_BASE)
# read the history too: their key adds HEAD, the tags and the commit NEUTRAL_BASE names. Not cached: neutral reads a private vocabulary and the text of the pull request, pg-includes
# remembers each compile with the compiler and the server itself, and unit-compile can skip when PostgreSQL is unavailable.
TREE_UNCACHED=' neutral pg-includes unit-compile ' HISTORY=' bench-coverage alternates '
tree_digest() {
	local u
	git ls-files -s; git diff --no-ext-diff
	u=$(git ls-files --others --exclude-standard | grep -v '/$')
	[[ -z $u ]] || paste <(git hash-object --stdin-paths <<<"$u") - <<<"$u"
}
tree_cache() {
	local i name cmd tree history digest
	tree=$(tree_digest | scripts/build/sha256.sh | cut -c1-64)
	history=$({ echo "$tree"; git rev-parse HEAD; git for-each-ref refs/tags; git rev-parse -q --verify "${NEUTRAL_BASE:-}^{commit}"; } | scripts/build/sha256.sh | cut -c1-64)
	for i in "${!CHECKS[@]}"; do
		name=${CHECKS[i]%%$'\t'*} cmd=${CHECKS[i]##*$'\t'}
		[[ $cmd == scripts/check/lint-cache.sh* || $TREE_UNCACHED == *" $name "* ]] && continue
		[[ $HISTORY == *" $name "* ]] && digest=$history || digest=$tree
		CHECKS[i]=$name$'\t'"scripts/check/lint-cache.sh $name --digest $digest -- bash -c $(printf %q "$cmd")"
	done
}
# A self-test proves the check, not the tree: without a script that differs from 6.0 it gives the answer it gave there. Any changed script runs all of them, because they share helpers. CI always runs all.
scripts_changed() {
	local base
	base=$(git merge-base HEAD origin/6.0 2>/dev/null) || return 0
	[[ -n $(git diff --name-only "$base" -- '*.sh' '*.py' '*.bash'; git ls-files --others --exclude-standard -- '*.sh' '*.py' '*.bash') ]]
}
drop_selftests() {
	local i cmd
	for i in "${!CHECKS[@]}"; do
		cmd=${CHECKS[i]##*$'\t'}
		[[ $cmd != *\'* ]] || continue   # the && of a quoted list is not of this command
		[[ $cmd =~ ^[^\&\|\;]*--selftest\ \&\&\ (.+)$ ]] && cmd=${BASH_REMATCH[1]}
		[[ $cmd =~ ^(.+)\ \&\&\ [^\&\|\;]*--selftest$ ]] && cmd=${BASH_REMATCH[1]}
		[[ ! $cmd =~ ^(python3\ -I\ |sh\ )?[^\ ]+\ --selftest$ ]] || cmd='echo "self-test skipped: no script differs from 6.0"'
		CHECKS[i]=${CHECKS[i]%$'\t'*}$'\t'$cmd
	done
}
# the checks that take longest on a cold box start first (the longest processing time first: launched in the order of the list, gen-docs-skip, land and affected-* came 112th to 116th
# and were the tail of the run); the output keeps the order of the list
FIRST='rust-exit-borrow rust-null-ref rust-ffi-safety rust-abi rust-dedup rust-hygiene pg-includes unit-compile check-limits focus dead-code portable plan-tooling plan-formats plan-shards-quick gen-docs-skip bench-resume land cache-budget plan-areas-files affected-wide affected-untracked options-selftest plan-areas-select plan-spread'

# the checks the macOS job runs: the shell syntax and the portability of the scripts (the BSD paste, stat, seq, wc and sed; bash 4), the portable core and the stubs of the SQLite and MariaDB hosts
# (the clang of macOS), the runner and the helpers of the harness that call those tools. The 100 others (python, documents, policy of the sources) give the same answer on every system
MACOS_CHECKS='syntax exported-symbols runner plan-portability portable embedded-deps pgtest-auto-conf port-isa-check isa-scan no-ifunc ci-claim ci-stop ci-ready ci-build-fail ci-summary build-id leakcheck formula-sha'

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# now NAME: the clock of a check in whole seconds (the selftest sets it per check, so no result depends on the load of the machine)
now() { echo "$SECONDS"; }

# one check: its output in $tmp/NAME, then "exit-status wall-seconds cpu-seconds" in $tmp/NAME.t (the cpu is the user and system time of the processes the check waited for)
run_check() {
	local name=$1 start rc
	start=$(now "$name")
	bash -c "$2" >"$tmp/$name" 2>&1
	rc=$?
	times >"$tmp/$name.cpu"
	echo "$rc $(( $(now "$name") - start )) $(tail -n 1 "$tmp/$name.cpu" | tr , . | awk '{ for (i = 1; i <= 2; i++) { split($i, a, "m"); t += a[1] * 60 + a[2] } print t }')" >"$tmp/$name.t"
	exit "$rc"
}

# at most LINT_JOBS checks at a time (default: half the cores, at least 8: a hosted runner of 4 cores waits on its checks as much as it computes); LINT_TIMES=FILE appends "name wall-seconds cpu-seconds" of every check
run_checks() {
	local cores=$(nproc 2>/dev/null || sysctl -n hw.ncpu) jobs c name rc wall cpu bad=0 sel=() order=() walls=()
	local -A cmd=()
	jobs=${LINT_JOBS:-$(( cores / 2 > 8 ? cores / 2 : 8 ))}
	for c in "${CHECKS[@]}"; do
		name=${c%%$'\t'*}
		[[ $# == 0 || " $* " == *" $name "* ]] || continue
		sel+=("$name") cmd[$name]=${c##*$'\t'}
	done
	for name in $FIRST; do [[ -z ${cmd[$name]:-} ]] || order+=("$name"); done
	for name in "${sel[@]}"; do [[ " $FIRST " == *" $name "* ]] || order+=("$name"); done
	for name in "${order[@]}"; do
		while (( $(jobs -rp | wc -l) >= jobs )); do wait -n; done
		( run_check "$name" "${cmd[$name]}" ) &
	done
	wait
	for name in "${sel[@]}"; do
		read -r rc wall cpu <"$tmp/$name.t"
		walls+=("$wall $name")
		[[ -z ${LINT_TIMES:-} ]] || printf '%s\t%s\t%s\n' "$name" "$wall" "$cpu" >>"$LINT_TIMES"
		if (( rc == 0 )); then echo "ok    $name (${wall}s): $(tail -n 1 "$tmp/$name" | cut -c1-150)"
		else bad=1; echo "FAIL  $name (exit $rc, ${wall}s)"; [[ -s $tmp/$name ]] && tail -n 25 "$tmp/$name" || echo "(the check printed nothing: a defect of the check)"; fi
	done
	printf '%s\n' "${walls[@]}" | sort -rn | head -n 5 | awk 'BEGIN { printf "slowest" } { printf "%s %s (%ss)", (NR > 1 ? "," : ""), $2, $1 } END { print "" }'
	return "$bad"
}

if [[ ${1:-} == --selftest ]]; then
	unset LINT_TIMES
	for name in $MACOS_CHECKS; do
		[[ -n $(printf '%s\n' "${CHECKS[@]}" | grep -m1 "^$name"$'\t') ]] || { echo "FAIL: lint.sh --macos runs $name, which is no check"; exit 1; }
	done
	now() { cat "$tmp/$1.clock" 2>/dev/null || echo 0; }
	CHECKS=($'quick\ttrue' "slow"$'\t'"echo 1 >$tmp/slow.clock; echo slept" $'broken\techo boom; exit 3' $'silent\texit 4')
	out=$(LINT_JOBS=2 run_checks); rc=$?
	want=$'ok    quick (Ns): \nok    slow (Ns): slept\nFAIL  broken (exit 3, Ns)\nboom\nFAIL  silent (exit 4, Ns)\n(the check printed nothing: a defect of the check)'
	[[ $rc == 1 ]] || { echo "FAIL: lint.sh exits $rc with two failed checks, want 1"; exit 1; }
	[[ $(sed -E 's/[0-9]+s\)/Ns)/' <<<"$out" | head -n 6) == "$want" ]] || { echo "FAIL: lint.sh output differs: $out"; exit 1; }
	[[ $out == *'ok    quick (0s)'* && $out == *'ok    slow (1s)'* && $out == *$'\nslowest slow (1s), '* ]] || { echo "FAIL: the slow check does not show its second and lead the slowest line: $out"; exit 1; }
	CHECKS=($'work\tawk "BEGIN { for (i = 0; i < 5000000; i++) s += i }"')
	LINT_TIMES=$tmp/times run_checks >/dev/null
	[[ $(cut -f1,3 "$tmp/times" | awk '$2 > 0') == work* ]] || { echo "FAIL: LINT_TIMES does not record the cpu seconds of a check that computes: $(cat "$tmp/times")"; exit 1; }
	mkdir "$tmp/at-once"
	CHECKS=(); for i in 1 2 3 4 5 6; do CHECKS+=("w$i"$'\t'"mkdir $tmp/at-once/$i; ls $tmp/at-once | wc -l >>$tmp/seen; sleep 0.2; rmdir $tmp/at-once/$i"); done
	LINT_JOBS=2 run_checks >/dev/null
	[[ $(sort -n "$tmp/seen" | tail -n 1) -le 2 ]] || { echo "FAIL: LINT_JOBS=2 ran $(sort -n "$tmp/seen" | tail -n 1) checks at once"; exit 1; }
	CHECKS=($'early\techo early >>'"$tmp/order" $'late\techo late >>'"$tmp/order")
	out=$(FIRST=late LINT_JOBS=1 run_checks)
	[[ $(cat "$tmp/order") == $'late\nearly' && $out == $'ok    early'*$'\nok    late'* ]] || { echo "FAIL: a check of FIRST does not start first, or the output leaves the order of the list: $(cat "$tmp/order") / $out"; exit 1; }
	CHECKS=($'plain\ttrue' $'bench-coverage\ttrue' $'neutral\ttrue' $'own\tscripts/check/lint-cache.sh own x -- true')
	tree_cache
	digest() { local d=${CHECKS[$1]#*--digest }; echo "${d%% *}"; }
	[[ ${CHECKS[0]} == $'plain\tscripts/check/lint-cache.sh plain --digest '*' -- bash -c true' && ${CHECKS[1]} == *' --digest '* && $(digest 0) != "$(digest 1)" &&
		${CHECKS[2]} == $'neutral\ttrue' && ${CHECKS[3]} == $'own\tscripts/check/lint-cache.sh own x -- true' ]] ||
		{ echo "FAIL: tree_cache keys a check by the tree, a check of the history by the history, and leaves neutral and a check with its own inputs: ${CHECKS[*]}"; exit 1; }
	CHECKS=($'both\tpython3 -I a.py --selftest && python3 -I a.py --strict' $'last\ta.sh && a.sh --selftest' $'only\t\ta.sh --selftest' $'data\tcache.sh x -- a.sh --selftest quick' $'none\ttrue && false' $'list\tcache.sh y -- bash -c \'a.sh --selftest && b.sh --selftest\'')
	drop_selftests
	[[ $(printf '%s\n' "${CHECKS[@]}") == $'both\tpython3 -I a.py --strict\nlast\ta.sh\nonly\t\techo "self-test skipped: no script differs from 6.0"\ndata\tcache.sh x -- a.sh --selftest quick\nnone\ttrue && false\nlist\tcache.sh y -- bash -c \'a.sh --selftest && b.sh --selftest\'' ]] || { echo "FAIL: drop_selftests keeps every check and drops only self-tests: ${CHECKS[*]}"; exit 1; }
	echo "lint.sh: seconds of each check, the slowest five, the log of a failure, the cap on parallel checks (LINT_JOBS), the slow checks first (FIRST) and the keys of the cache"
	exit 0
fi

case ${1:-} in
	--macos) set -- $MACOS_CHECKS ;;
	--without-pg-includes)
		mapfile -t checks < <(printf '%s\n' "${CHECKS[@]}" | cut -f1 | grep -vx pg-includes)
		set -- "${checks[@]}" ;;
esac
[[ -n ${CI:-} || -n ${SIFT_LINT_NOCACHE:-} ]] || { scripts_changed || drop_selftests; tree_cache; }
run_checks "$@"
