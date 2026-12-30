#!/usr/bin/env bash
# Two builds over the same generated corpus (tools/corpus.py): the segments have the same bytes, every query has the same count, order and
# scores, and the instructions of the server for each part are printed side by side.
#   OTHER_BUILD=<dir> SIFT_BUILD=<dir> mariadb/tests/corpus.sh        DOCS (default 50000), QUERIES (default 1400), PASSES (default 3)
set -uo pipefail
. "$(dirname "$0")/lib.sh"
NAME=corpus
: "${OTHER_BUILD:?the build output of the other version}" "${SIFT_BUILD:?the build output of this version}"
THIS=$SIFT_BUILD DOCS=${DOCS:-50000} QUERIES=${QUERIES:-1400} PASSES=${PASSES:-3}
TMP=$(mktemp -d "${TMPDIR:-/tmp}/sift-mdb-corpus.XXXXXX")
trap 'rm -rf "$TMP"' EXIT
python3 -I "$HERE/tools/corpus.py" docs "$DOCS" >"$TMP/docs.tsv"
python3 -I "$HERE/tools/corpus.py" queries "$QUERIES" >"$TMP/queries"
python3 -I - "$TMP" <<'PY'
import sys
work = sys.argv[1]
queries = [q.rstrip("\n").replace("\\", "\\\\").replace("'", "''") for q in open(work + "/queries", encoding="utf-8")]
for name, form in {"answers": "SELECT sift_count('co', '{0}'), sift_topk('co', '{0}', 20), MD5(sift_matches('co', '{0}'))",
                   "topk": "SELECT sift_topk('co', '{0}', 10)", "count": "SELECT sift_count('co', '{0}')",
                   "filtered": "SELECT sift_topk('co', '{0}', 10, @keys)"}.items():
    with open(f"{work}/{name}.sql", "w", encoding="utf-8") as out:
        out.writelines(form.format(q) + "\n" for q in queries)
PY
sed -i "1i SET @keys = (SELECT sift_idset(id) FROM co WHERE id % 7 = 0)" "$TMP/filtered.sql"
timed() {   # part command...: the instructions the server takes for it, in millions; they do not depend on what else the machine does
  if command -v perf >/dev/null; then
    perf stat -x, -e instructions:u -o "$TMP/perf" -p "$(cat "$SIFT_MDB_ROOT/started.pid")" -- bash -c '"$@"' - "${@:2}" >"$TMP/out"
    echo "$1 $(awk -F, '/instructions/ {printf "%.0f", $1 / 1e6}' "$TMP/perf")" >>"$TMP/times.$BUILD"
  else
    "${@:2}" >"$TMP/out"; echo "$1 0" >>"$TMP/times.$BUILD"
  fi
}
mq() { "$SIFT_BUILD/mdbq" "$SIFT_MDB_ROOT/mysql.sock" "$DB" "$@"; }
update() { sql "UPDATE co SET body = CONCAT(body, ' again') WHERE id % 40 = $1; DELETE FROM co WHERE id % 997 = $1"; }
live() { for i in $(seq 1 60); do sql "INSERT INTO co VALUES (1000000 + $i, 'live again row $i'); SELECT sift_count('co', 'again')"; done; }
export -f mq sql sync live
export SRV DB SIFT_MDB_ROOT
for BUILD in other this; do
  "$SRV" stop
  SIFT_BUILD=$([[ $BUILD == this ]] && echo "$THIS" || echo "$OTHER_BUILD")
  export SIFT_BUILD
  "$SRV" start
  fresh_db co
  sql "CREATE TABLE co (id BIGINT PRIMARY KEY, body MEDIUMTEXT)"
  sql "LOAD DATA INFILE '$TMP/docs.tsv' INTO TABLE co CHARACTER SET utf8mb4"
  sql "CALL sift_attach('co', 'co', 'id', 't.body', 32)" >/dev/null
  timed "drain" sync co
  cksum "$SIFT_MDB_ROOT"/data/.sift/co/{seg,events}-* | sed 's|/.*/||' >"$TMP/files.$BUILD"
  timed "answers" mq print "$TMP/answers.sql"; cp "$TMP/out" "$TMP/first.$BUILD"
  for part in topk count filtered; do timed "$part" mq time "$TMP/$part.sql" "$PASSES"; done
  update 1; mq print "$TMP/answers.sql" >"$TMP/queued.$BUILD"
  timed "live rows" live; cp "$TMP/out" "$TMP/live.$BUILD"
  timed "second drain" sync co; update 2; sync co
  mq print "$TMP/answers.sql" >"$TMP/parts.$BUILD"
  timed "full merge" sql "SELECT sift_merge('co', 'full')"
  cksum "$SIFT_MDB_ROOT"/data/.sift/co/{seg,events}-* | sed 's|/.*/||' >>"$TMP/files.$BUILD"
  mq print "$TMP/answers.sql" >"$TMP/merged.$BUILD"
done
same() { check "$1" "" "$(diff "$TMP/$2.other" "$TMP/$2.this" | head -4 | cut -c1-300)"; }
check "every query has an answer" "$QUERIES 0" "$(wc -l <"$TMP/first.this") $(grep -c '^error' "$TMP/first.this")"
same "the files have the same bytes" files
same "answers after the first drain" first
same "answers with rows in the queue" queued
same "answers while rows arrive" live
same "answers over several segments" parts
same "answers after a full merge" merged
echo "instructions of the server, millions ($DOCS documents, $QUERIES queries, $PASSES passes)"
paste -d' ' "$TMP/times.other" "$TMP/times.this" | awk '{ n = NF / 2; a = $n; b = $NF; name = $1; for (i = 2; i < n; i++) name = name " " $i; printf "%-14s other %7d   this %7d   %+.1f%%\n", name, a, b, a ? (b - a) * 100 / a : 0 }'
finish
