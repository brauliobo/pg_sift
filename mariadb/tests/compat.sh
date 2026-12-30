#!/usr/bin/env bash
# The files of one build read and extended by another, in both directions: indexes made by the library of OTHER_BUILD (the build output
# of the other version) answer the same with this one, take writes and merges, and go back.
#   OTHER_BUILD=<dir> SIFT_BUILD=<dir> mariadb/tests/compat.sh        exit status 1 if any check fails
set -uo pipefail
. "$(dirname "$0")/lib.sh"
NAME=compat
: "${OTHER_BUILD:?the build output of the other version}" "${SIFT_BUILD:?the build output of this version}"
THIS=$SIFT_BUILD
use() { "$SRV" stop; SIFT_BUILD=$1 "$SRV" start; }
QUERIES=("common" "word5" "common AND word7" "\\\"word3 common\\\"" "wor*" "w?rd9" "word1~1" "common AND NOT word2" "/word[1-3]/" "title:alpha OR body:beta" "tail12^3 OR common")
answers() {
  local i q
  for i in cp cp_plain cp_fields; do for q in "${QUERIES[@]}"; do
    echo "$i $q $(sqlerr "SELECT sift_count('$i', '$q'), MD5(sift_topk('$i', '$q', 100)), MD5(sift_matches('$i', '$q'))")"
  done; done
}
files() { (cd "$SIFT_MDB_ROOT/data/.sift" && cksum cp/seg-* cp/events-* cp_plain/seg-* cp_plain/events-* cp_fields/seg-* cp_fields/events-*); }
make_indexes() {
  fresh_db cp cp_plain cp_fields
  sql "CREATE TABLE cp (id BIGINT PRIMARY KEY, title TEXT, body TEXT)"
  sql "INSERT INTO cp SELECT seq, ELT(1 + seq % 3, 'alpha', 'gamma', 'delta'), CONCAT('common word', seq % 211, ' common tail', seq % 1009, REPEAT(' beta', seq % 5)) FROM seq_1_to_20000"
  sql "CALL sift_attach('cp', 'cp', 'id', 't.body', 32)" >/dev/null
  sql "CALL sift_attach_opts('cp_plain', 'cp', 'id', 't.body', '{\"positions\":false,\"prefix_index\":3,\"stemmer\":\"en\"}')" >/dev/null
  sql "CALL sift_attach_opts('cp_fields', 'cp', 'id', 't.title', '{\"fields\":[{\"name\":\"title\",\"expr\":\"t.title\"},{\"name\":\"body\",\"expr\":\"t.body\"}]}')" >/dev/null
  for i in cp cp_plain cp_fields; do sync "$i"; done
}
change() {
  sql "UPDATE cp SET body = CONCAT(body, ' common word$1') WHERE id % 50 = $1; DELETE FROM cp WHERE id % 301 = $1; INSERT INTO cp SELECT 100000 * $1 + seq, 'alpha', CONCAT('common new', seq % 17) FROM seq_1_to_500"
  for i in cp cp_plain cp_fields; do sync "$i"; done
}

declare -A made after
for build in "$OTHER_BUILD" "$THIS"; do
  use "$build"
  make_indexes
  made[$build]=$(files)
  change 1
  after[$build]=$(answers)
done
check "both builds write the same bytes" "${made[$OTHER_BUILD]}" "${made[$THIS]}"
check "both builds answer the same" "${after[$OTHER_BUILD]}" "${after[$THIS]}"
for from in "$OTHER_BUILD" "$THIS"; do
  to=$([[ $from == "$THIS" ]] && echo "$OTHER_BUILD" || echo "$THIS")
  way=$([[ $from == "$THIS" ]] && echo "this build to the other" || echo "the other build to this")
  use "$from"; make_indexes; change 1; want=$(answers)
  use "$to"
  check "$way: same answers" "$want" "$(answers)"
  change 2
  for i in cp cp_plain cp_fields; do sql "SELECT sift_merge('$i', 'full')" >/dev/null; done
  want=$(answers)
  use "$from"
  check "$way: and back after writes and a merge" "$want" "$(answers)"
done
use "$THIS"
fresh_db cp cp_plain cp_fields
finish
