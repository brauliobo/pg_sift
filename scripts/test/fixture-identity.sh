#!/usr/bin/env bash
# Differential fixture identity and manifest selection checks for scripts/run/coldiff.sh.
# Needs no PostgreSQL server: runs coldiff.sh --duplicates and --list against synthetic fixture
# sandboxes and the real test/col/fixtures tree.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
set -uo pipefail

REPO=$(cd "$(dirname "$0")/../.." && pwd)
bad=0
fail() { echo "FAIL: $*" >&2; bad=1; }

T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT

# sandbox NAME: creates a fresh coldiff.sh tree under $T/NAME with its own test/col/fixtures
sandbox() {
	local d="$T/$1"
	rm -rf "$d"
	mkdir -p "$d/scripts/run" "$d/test/col/fixtures" "$d/tmp"
	ln -s "$REPO/scripts/run/coldiff.sh" "$d/scripts/run/coldiff.sh"
	ln -s "$REPO/test/col/format.sh" "$d/test/col/format.sh"
}

run_dups() {
	local d="$T/$1"
	SIFT_TMP="$d/tmp" "$d/scripts/run/coldiff.sh" --duplicates
}

expect_distinct() {
	local name=$1 out rc
	out=$(run_dups "$name" 2>&1)
	rc=$?
	if (( rc != 0 )); then
		fail "$name: expected distinct (exit 0), got exit $rc: $out"
	fi
}

expect_duplicate() {
	local name=$1 a=$2 b=$3 out rc
	out=$(run_dups "$name" 2>&1)
	rc=$?
	if (( rc == 0 )); then
		fail "$name: expected duplicate (exit 1), got exit 0"
	elif [[ $out != *"$a"* || $out != *"$b"* ]]; then
		fail "$name: duplicate output did not name $a and $b: $out"
	fi
}

# 1. Two fixtures differing only in expect_f1 must stay distinct
sandbox expect_f1_missing_vs_set
cat >"$T/expect_f1_missing_vs_set/test/col/fixtures/a.sql" <<'SQL'
-- first
-- shape: s1
-- expect: agg
-- expect_f1: plain
-- key: 1
SELECT count(*) FROM orders
SQL
cat >"$T/expect_f1_missing_vs_set/test/col/fixtures/b.sql" <<'SQL'
-- second
-- shape: s1
-- expect: agg
-- key: 1
SELECT count(*) FROM orders
SQL
expect_distinct expect_f1_missing_vs_set

sandbox expect_f1_values
cat >"$T/expect_f1_values/test/col/fixtures/a.sql" <<'SQL'
-- shape: s1
-- expect: agg
-- expect_f1: plain
-- key: 1
SELECT count(*) FROM orders
SQL
cat >"$T/expect_f1_values/test/col/fixtures/b.sql" <<'SQL'
-- shape: s1
-- expect: agg
-- expect_f1: any
-- key: 1
SELECT count(*) FROM orders
SQL
expect_distinct expect_f1_values

# 2. Exact duplicate (different title comment, shape label, unquoted whitespace, trailing semicolon) must fail
sandbox exact_dup
cat >"$T/exact_dup/test/col/fixtures/a.sql" <<'SQL'
-- first title
-- shape: s1
-- expect: agg
-- expect_f1: plain
-- key: 1
SELECT  count(*)
FROM	orders;
SQL
cat >"$T/exact_dup/test/col/fixtures/b.sql" <<'SQL'
-- second title
-- shape: s2
-- expect: agg
-- expect_f1: plain
-- key: 1
SELECT count(*) FROM orders
SQL
expect_duplicate exact_dup a.sql b.sql

# 3. Ordered GUCs and requires
sandbox guc_order_diff
cat >"$T/guc_order_diff/test/col/fixtures/a.sql" <<'SQL'
-- shape: s1
-- expect: agg
-- key: 1
-- guc: work_mem = 64kB
-- guc: work_mem = 4MB
SELECT count(*) FROM orders
SQL
cat >"$T/guc_order_diff/test/col/fixtures/b.sql" <<'SQL'
-- shape: s1
-- expect: agg
-- key: 1
-- guc: work_mem = 4MB
-- guc: work_mem = 64kB
SELECT count(*) FROM orders
SQL
expect_distinct guc_order_diff

sandbox guc_order_same
cat >"$T/guc_order_same/test/col/fixtures/a.sql" <<'SQL'
-- shape: s1
-- expect: agg
-- key: 1
-- guc: work_mem = 64kB
-- guc: work_mem = 4MB
SELECT count(*) FROM orders
SQL
cat >"$T/guc_order_same/test/col/fixtures/b.sql" <<'SQL'
-- shape: s1
-- expect: agg
-- key: 1
-- guc: work_mem = 64kB
-- guc: work_mem = 4MB
SELECT count(*) FROM orders
SQL
expect_duplicate guc_order_same a.sql b.sql

sandbox requires_order_diff
cat >"$T/requires_order_diff/test/col/fixtures/a.sql" <<'SQL'
-- shape: s1
-- expect: agg
-- key: 1
-- requires: SELECT true
-- requires: SELECT 1 = 1
SELECT count(*) FROM orders
SQL
cat >"$T/requires_order_diff/test/col/fixtures/b.sql" <<'SQL'
-- shape: s1
-- expect: agg
-- key: 1
-- requires: SELECT 1 = 1
-- requires: SELECT true
SELECT count(*) FROM orders
SQL
expect_distinct requires_order_diff

# 4. Directive parsing alignment with coldiff.header
sandbox directive_spacing_and_override
cat >"$T/directive_spacing_and_override/test/col/fixtures/a.sql" <<'SQL'
--expect: plain
--  expect:   agg  
-- key: 1
SELECT count(*) FROM orders
SQL
cat >"$T/directive_spacing_and_override/test/col/fixtures/b.sql" <<'SQL'
-- expect: agg
-- key: 1
SELECT count(*) FROM orders
SQL
expect_duplicate directive_spacing_and_override a.sql b.sql

sandbox directive_after_body
cat >"$T/directive_after_body/test/col/fixtures/a.sql" <<'SQL'
-- expect: agg
-- key: 1
SELECT count(*)
-- expect: plain
FROM orders
SQL
cat >"$T/directive_after_body/test/col/fixtures/b.sql" <<'SQL'
-- expect: plain
-- key: 1
SELECT count(*)
FROM orders
SQL
expect_distinct directive_after_body

# 5. Marked sections (--@ pg vs other sections)
sandbox marked_other_ignored
cat >"$T/marked_other_ignored/test/col/fixtures/a.sql" <<'SQL'
-- expect: agg
-- key: 1
--@ setup
CREATE TABLE x (id int);
--@ pg
SELECT count(*) FROM orders
--@ other
SELECT 999
SQL
cat >"$T/marked_other_ignored/test/col/fixtures/b.sql" <<'SQL'
-- expect: agg
-- key: 1
SELECT count(*) FROM orders
SQL
expect_duplicate marked_other_ignored a.sql b.sql

sandbox marked_pg_diff
cat >"$T/marked_pg_diff/test/col/fixtures/a.sql" <<'SQL'
-- expect: agg
-- key: 1
--@ pg
SELECT count(*) FROM orders WHERE id > 1
SQL
cat >"$T/marked_pg_diff/test/col/fixtures/b.sql" <<'SQL'
-- expect: agg
-- key: 1
--@ pg
SELECT count(*) FROM orders WHERE id > 2
SQL
expect_distinct marked_pg_diff

# 6. Literal whitespace preservation (single-quoted, E'...', double-quoted, dollar-quoted)
sandbox literal_sq_ws
cat >"$T/literal_sq_ws/test/col/fixtures/a.sql" <<'SQL'
-- expect: agg
-- key: 1
SELECT 'a  b' FROM orders
SQL
cat >"$T/literal_sq_ws/test/col/fixtures/b.sql" <<'SQL'
-- expect: agg
-- key: 1
SELECT 'a b' FROM orders
SQL
expect_distinct literal_sq_ws

sandbox literal_esq_ws
cat >"$T/literal_esq_ws/test/col/fixtures/a.sql" <<'SQL'
-- expect: agg
-- key: 1
SELECT E'a\'  b' FROM orders
SQL
cat >"$T/literal_esq_ws/test/col/fixtures/b.sql" <<'SQL'
-- expect: agg
-- key: 1
SELECT E'a\' b' FROM orders
SQL
expect_distinct literal_esq_ws

sandbox literal_dq_ws
cat >"$T/literal_dq_ws/test/col/fixtures/a.sql" <<'SQL'
-- expect: agg
-- key: 1
SELECT "a  b" FROM orders
SQL
cat >"$T/literal_dq_ws/test/col/fixtures/b.sql" <<'SQL'
-- expect: agg
-- key: 1
SELECT "a b" FROM orders
SQL
expect_distinct literal_dq_ws

sandbox literal_dollar_ws
cat >"$T/literal_dollar_ws/test/col/fixtures/a.sql" <<'SQL'
-- expect: agg
-- key: 1
SELECT $q$a  b$q$ FROM orders
SQL
cat >"$T/literal_dollar_ws/test/col/fixtures/b.sql" <<'SQL'
-- expect: agg
-- key: 1
SELECT $q$a b$q$ FROM orders
SQL
expect_distinct literal_dollar_ws

# 7. Every remaining execution tag distinguishes fixtures when differing
for spec in \
	'sets|K10|K400' \
	'key|1|-' \
	'tol|1e-6|1e-9' \
	'name|q_a|q_b' \
	'expect|agg|plain' \
	'scenario|yes|no' \
	'prepare|(int)|(bigint)' \
	'args|10|20' \
	'wrap|subquery|none' \
	'error|yes|either' \
	'isolation|serializable|repeatable read' \
	'runs|5|10'
do
	IFS='|' read -r tag v1 v2 <<<"$spec"
	sandbox "tag_${tag}"
	cat >"$T/tag_${tag}/test/col/fixtures/a.sql" <<SQL
-- shape: s1
-- expect: agg
-- key: 1
-- ${tag}: ${v1}
SELECT count(*) FROM orders
SQL
	cat >"$T/tag_${tag}/test/col/fixtures/b.sql" <<SQL
-- shape: s1
-- expect: agg
-- key: 1
-- ${tag}: ${v2}
SELECT count(*) FROM orders
SQL
	expect_distinct "tag_${tag}"
done

# Real corpus has zero duplicates under the aligned key
SIFT_TMP="$T/real" "$REPO/scripts/run/coldiff.sh" --duplicates || fail "real corpus has unexpected duplicates"

# 8. Synthetic full and fast manifests before filtering and slicing
sandbox manifest_select
cat >"$T/manifest_select/test/col/fixtures/a_plain.sql" <<'SQL'
-- shape: s1
-- expect: agg
-- key: 1
SELECT count(*) FROM orders
SQL
cat >"$T/manifest_select/test/col/fixtures/b_scen.sql" <<'SQL'
-- shape: s1
-- expect: agg
-- key: 1
-- scenario: yes
SELECT sum(total) FROM orders
SQL
cat >"$T/manifest_select/test/col/fixtures/c_other_tbl.sql" <<'SQL'
-- shape: s1
-- expect: agg
-- key: 1
SELECT count(*) FROM t_int
SQL
cat >"$T/manifest_select/test/col/fixtures/d_other_tbl_2.sql" <<'SQL'
-- shape: s1
-- expect: agg
-- key: 1
SELECT sum(i4) FROM t_int
SQL

syn_full=$(SIFT_TMP="$T/manifest_select/tmp" "$T/manifest_select/scripts/run/coldiff.sh" --list | paste -sd',' -)
[[ $syn_full == 'a_plain.sql,b_scen.sql,c_other_tbl.sql,d_other_tbl_2.sql' ]] || fail "synthetic full manifest mismatch: $syn_full"
syn_fast=$(SIFT_TMP="$T/manifest_select/tmp" "$T/manifest_select/scripts/run/coldiff.sh" --list --fast | paste -sd',' -)
[[ $syn_fast == 'b_scen.sql,c_other_tbl.sql' ]] || fail "synthetic fast manifest mismatch: $syn_fast"
syn_filt=$(SIFT_TMP="$T/manifest_select/tmp" "$T/manifest_select/scripts/run/coldiff.sh" --list --corpus 'other_tbl' | paste -sd',' -)
[[ $syn_filt == 'c_other_tbl.sql,d_other_tbl_2.sql' ]] || fail "synthetic filtered manifest mismatch: $syn_filt"
syn_s1=$(SIFT_TMP="$T/manifest_select/tmp" "$T/manifest_select/scripts/run/coldiff.sh" --list --slice 1/2 | paste -sd',' -)
syn_s2=$(SIFT_TMP="$T/manifest_select/tmp" "$T/manifest_select/scripts/run/coldiff.sh" --list --slice 2/2 | paste -sd',' -)
[[ $syn_s1 == 'a_plain.sql,c_other_tbl.sql' && $syn_s2 == 'b_scen.sql,d_other_tbl_2.sql' ]] || fail "synthetic slices mismatch: ($syn_s1) ($syn_s2)"

# 9. Real corpus full and fast manifests before filtering and slicing
SIFT_TMP="$T/real" "$REPO/scripts/run/coldiff.sh" --list >"$T/full.txt"
SIFT_TMP="$T/real" "$REPO/scripts/run/coldiff.sh" --list --fast >"$T/fast.txt"

full_n=$(wc -l <"$T/full.txt")
fast_n=$(wc -l <"$T/fast.txt")
(( full_n == 1008 )) || fail "expected 1008 full fixtures, got $full_n"
(( fast_n == 125 )) || fail "expected 125 fast fixtures, got $fast_n"

(cd "$REPO/test/col/fixtures" && find . -name '*.sql' | sed 's|^\./||' | LC_ALL=C sort) >"$T/find.txt"
diff -u "$T/find.txt" "$T/full.txt" || fail "full manifest order differs from sorted fixture tree"

(( $(sort -u "$T/fast.txt" | wc -l) == fast_n )) || fail "fast manifest has duplicate entries"
LC_ALL=C comm -23 <(LC_ALL=C sort "$T/fast.txt") <(LC_ALL=C sort "$T/full.txt") >"$T/fast_extra.txt"
[[ ! -s $T/fast_extra.txt ]] || fail "fast manifest has entries outside full manifest: $(cat "$T/fast_extra.txt")"

got_pins=$(SIFT_TMP="$T/real" "$REPO/scripts/run/coldiff.sh" --list --corpus '^topn/param/(limit_int4|custom_null)$' | paste -sd',' -)
[[ $got_pins == 'topn/param/custom_null.sql,topn/param/limit_int4.sql' ]] || fail "unexpected pinned fixture selection: $got_pins"

for k in 1 2 3; do
	SIFT_TMP="$T/real" "$REPO/scripts/run/coldiff.sh" --list --slice "$k/3" >>"$T/slices.txt"
done
(( $(wc -l <"$T/slices.txt") == full_n )) || fail "slices count $(wc -l <"$T/slices.txt") != $full_n"
diff -u "$T/full.txt" <(LC_ALL=C sort "$T/slices.txt") || fail "sorted union of slices differs from full manifest"

(( bad )) || echo "fixture-identity: ok"
exit "$bad"
