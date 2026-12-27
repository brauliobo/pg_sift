#!/usr/bin/env bash
# sift.approx_count_distinct is an opt-in: an estimate is never what a query gets without asking for it by name (docs/ANALYTICS.md "Approximate Distinct Counts"). No
# measurement, no server (a grep, about a second). Fails when
#   - a setting or a reloption of src/ turns an exact aggregate into an estimate (a DefineCustom*Variable or add_*_reloption named approx*, other than hll_columns, which only
#     stores sketches for the aggregate that asks),
#   - the count(DISTINCT) compilers (agg/plan_agg.c, agg/dist/, agg/spec_dist.c) or the planner hook mention the sketch or the estimate,
#   - the test col_approx lacks the proof that count(DISTINCT) is exact with the option on, or the docs lack the error bound, the NULL rule and the merge rule.
set -euo pipefail
R=$(cd "$(dirname "$0")/../.." && pwd)
bad=0
fail() { echo "check-approx: $*"; bad=1; }

hits=$(grep -rnE '(DefineCustom[A-Za-z]*Variable|add_[a-z]*_reloption)\(\s*"[^"]*(approx|hll)' "$R/postgres" "$R/rust/crates" | grep -v '"hll_columns"' || true)
[[ -z $hits ]] || fail "a setting or option other than hll_columns names the estimate: $hits"
for f in $(cd "$R" && git ls-files 'rust/crates/sift-pg-agg-exec/src/distinct/*.rs' 'rust/crates/sift-pg-agg-exec/src/par/distinct*.rs' 'rust/crates/sift-pg-agg-plan/src/plan/group/distinct*.rs' 'rust/crates/sift-pg-agg-plan/src/plan/agg/*.rs'); do
	[[ -f $R/$f ]] || continue
	hits=$(grep -nEi 'approx|hll|sketch' "$R/$f" || true)
	[[ -z $hits ]] || fail "$f is on the path of count(DISTINCT) and names the estimate: $hits"
done
grep -q 'count(DISTINCT' "$R/test/sql/col/approx.sql" && grep -q 'exact_with_option' "$R/test/sql/col/approx.sql" || fail "test/sql/col/approx.sql does not prove count(DISTINCT) exact with hll_columns on"
for p in '0\.81%' 'not counted' 'mergeable' 'is exact in every plan'; do
	grep -qE "$p" "$R/docs/ANALYTICS.md" || fail "docs/ANALYTICS.md lacks '$p' in its section on approximate distinct counts"
done
exit $bad
