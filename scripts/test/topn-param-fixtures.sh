#!/usr/bin/env bash
# Characterization of the 15 parameterized Top-N LIMIT/OFFSET fixtures in test/col/fixtures/topn/param/.
# Needs no PostgreSQL server: checks fixture inventory, shared SQL bodies, execution-tag identity,
# manifest/fast/slice selection, negative controls on prepare type and expected error, and the
# physical-file discovery contract enforced by docs/coverage.tsv and fixture-identity.sh.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -uo pipefail

REPO=$(cd "$(dirname "$0")/../.." && pwd)
bad=0
fail() { echo "FAIL: $*" >&2; bad=1; }

T=$(mktemp -d "$([[ -d /dev/shm ]] && echo /dev/shm || echo "${TMPDIR:-/tmp}")/topn-param-fixtures.XXXXXX") || exit 1
trap 'rm -rf "$T"' EXIT

LIMIT_NAMES=(
	custom
	custom_cap1
	custom_null
	limit_0
	limit_1
	limit_10
	limit_cap
	limit_cap1
	limit_int4
	limit_negative
	limit_null
)

OFFSET_NAMES=(
	offset
	offset_negative
	offset_null
	offset_past
)

LIMIT_BODY='SELECT id, tenant_id, total FROM orders ORDER BY total, id LIMIT $1'
OFFSET_BODY="SELECT id, tenant_id, total FROM orders WHERE memo @@> 'cable OR wire' ORDER BY placed_at DESC, id DESC LIMIT \$1 OFFSET \$2"

# 1. All 15 physical fixtures exist and share their group's exact SQL body.
check_group() {
	local want_body=$1; shift
	local n f body
	for n in "$@"; do
		f="$REPO/test/col/fixtures/topn/param/$n.sql"
		if [[ ! -f $f ]]; then
			fail "missing physical fixture: $f"
			continue
		fi
		body=$(grep -v '^--' "$f" | sed '/^[[:space:]]*$/d')
		if [[ $body != "$want_body" ]]; then
			fail "unexpected SQL body in topn/param/$n.sql: $body"
		fi
	done
}

check_group "$LIMIT_BODY" "${LIMIT_NAMES[@]}"
check_group "$OFFSET_BODY" "${OFFSET_NAMES[@]}"

# 2. Manifest order, corpus selection, fast representative, and disjoint slices.
REGEX='^topn/param/(custom(|_cap1|_null)|limit_(0|1|10|cap|cap1|int4|negative|null)|offset(|_negative|_null|_past))$'
printf 'topn/param/%s.sql\n' "${LIMIT_NAMES[@]}" "${OFFSET_NAMES[@]}" | LC_ALL=C sort >"$T/want15.txt"

SIFT_TMP="$T/real" "$REPO/scripts/run/coldiff.sh" --list --corpus "$REGEX" >"$T/got15.txt"
diff -u "$T/want15.txt" "$T/got15.txt" || fail "corpus selection mismatch for 15 topn/param fixtures"

fast_pick=$(SIFT_TMP="$T/real" "$REPO/scripts/run/coldiff.sh" --list --fast | grep '^topn/param/' || true)
[[ $fast_pick == 'topn/param/custom.sql' ]] || fail "expected fast representative topn/param/custom.sql, got: $fast_pick"

: >"$T/slices.txt"
for k in 1 2 3; do
	SIFT_TMP="$T/real" "$REPO/scripts/run/coldiff.sh" --list --corpus "$REGEX" --slice "$k/3" >>"$T/slices.txt"
done
diff -u "$T/want15.txt" <(LC_ALL=C sort "$T/slices.txt") || fail "union of 3 slices differs from 15 topn/param fixtures"
(( $(wc -l <"$T/slices.txt") == 15 )) || fail "slices contain duplicates or missing entries"

SIFT_TMP="$T/real" "$REPO/scripts/run/coldiff.sh" --duplicates || fail "real corpus has duplicate fixtures"

# 3. Negative controls in synthetic sandboxes: prepared type and expected negative LIMIT error.
sandbox() {
	local d="$T/$1"
	rm -rf "$d"
	mkdir -p "$d/scripts/run" "$d/test/col/fixtures/topn/param" "$d/tmp"
	ln -s "$REPO/scripts/run/coldiff.sh" "$d/scripts/run/coldiff.sh"
	ln -s "$REPO/test/col/format.sh" "$d/test/col/format.sh"
}

sandbox neg_prepare_type
cp "$REPO/test/col/fixtures/topn/param/limit_int4.sql" "$T/neg_prepare_type/test/col/fixtures/topn/param/a.sql"
sed 's/^-- prepare: (int)/-- prepare: (bigint)/' "$REPO/test/col/fixtures/topn/param/limit_int4.sql" \
	>"$T/neg_prepare_type/test/col/fixtures/topn/param/b.sql"
SIFT_TMP="$T/neg_prepare_type/tmp" "$T/neg_prepare_type/scripts/run/coldiff.sh" --duplicates \
	|| fail "changing prepare type (int) -> (bigint) was not distinguished"

sandbox neg_prepare_dup
cp "$REPO/test/col/fixtures/topn/param/limit_int4.sql" "$T/neg_prepare_dup/test/col/fixtures/topn/param/a.sql"
cp "$REPO/test/col/fixtures/topn/param/limit_int4.sql" "$T/neg_prepare_dup/test/col/fixtures/topn/param/b.sql"
if SIFT_TMP="$T/neg_prepare_dup/tmp" "$T/neg_prepare_dup/scripts/run/coldiff.sh" --duplicates >/dev/null 2>&1; then
	fail "identical limit_int4 copies were not rejected as duplicates"
fi

sandbox neg_error_tag
cp "$REPO/test/col/fixtures/topn/param/limit_negative.sql" "$T/neg_error_tag/test/col/fixtures/topn/param/a.sql"
grep -v '^-- error: yes$' "$REPO/test/col/fixtures/topn/param/limit_negative.sql" \
	>"$T/neg_error_tag/test/col/fixtures/topn/param/b.sql"
SIFT_TMP="$T/neg_error_tag/tmp" "$T/neg_error_tag/scripts/run/coldiff.sh" --duplicates \
	|| fail "removing expected error tag on limit_negative was not distinguished"

# 4. Physical-file discovery contract: docs/coverage.tsv W09 cites physical files validated by coverage.sh.
for req in limit_10 limit_cap1 limit_null; do
	grep -q "fixture:topn/param/$req" "$REPO/docs/coverage.tsv" \
		|| fail "docs/coverage.tsv no longer cites fixture:topn/param/$req"
done
SIFT_TMP="$T/cov" "$REPO/scripts/run/coverage.sh" --docs >/dev/null \
	|| fail "coverage.sh --docs failed physical-file validation"

(( bad )) || echo "topn-param-fixtures: ok"
exit "$bad"
