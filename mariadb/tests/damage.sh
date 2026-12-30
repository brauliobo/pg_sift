#!/usr/bin/env bash
# Damaged files of an index: whatever is in MANIFEST, the event log or a segment, a statement ends with an answer or an SQL error and
# the server keeps running. Against the private server of mariadb/server.sh (already started).
#   mariadb/tests/damage.sh        exit status 1 if any check fails
set -uo pipefail
. "$(dirname "$0")/lib.sh"
NAME=damage
OUT=$(mktemp -d /tmp/sift-mdb-damage.XXXXXX)
trap 'rm -rf "$OUT"' EXIT
ROOT=$SIFT_MDB_ROOT/data/.sift
CASES=0

fresh_db dm
sql "SELECT sift_create('dm', 'dpp=32\nmerge_fanin=100')" >/dev/null
sql "SELECT sift_drain('dm', seq, 'I', seq, CONCAT('common word', seq % 97, ' tail', seq)) FROM seq_1_to_4000" >/dev/null
sql "SELECT sift_drain('dm', 4000 + seq, IF(seq % 3, 'I', 'D'), seq, 'common second') FROM seq_1_to_900" >/dev/null
cp -a "$ROOT/dm" "$OUT/good"

# put FILE OFFSET FORMAT VALUE: little endian, as python's struct packs it
put() { python3 -I -c 'import struct,sys
f = open(sys.argv[1], "r+b"); f.seek(int(sys.argv[2])); f.write(struct.pack("<" + sys.argv[3], int(sys.argv[4])) if sys.argv[3] != "s" else sys.argv[4].encode())' "$@"; }
# An index of its own for each case, opened by its first query: the server restarts only when a case took it down
damage() {   # name regex command...
  local pid index out
  CASES=$((CASES + 1)) index=dm$CASES DIR=$ROOT/dm$CASES pid=$(cat "$SIFT_MDB_ROOT/started.pid")
  rm -rf "$DIR"
  cp -a "$OUT/good" "$DIR"
  (cd "$DIR" && "${@:3}")
  out=$(sqlerr "SELECT sift_count('$index', 'common'), sift_count('$index', 'word5 OR tail7*'), LENGTH(sift_topk('$index', 'common tail12', 50)), LENGTH(sift_matches('$index', 'second')), JSON_VALUE(sift_merge('$index', 'full'), '\$.segments')")
  if [[ $out == *"Lost connection"* ]] || ! kill -0 "$pid" 2>/dev/null; then
    check "$1" "a running server" "server down"
    "$SRV" stop; "$SRV" start
  else
    check_match "$1" "$2" "$out"
  fi
  rm -rf "$DIR"
}

SEG=$(cd "$OUT/good" && ls seg-*.sift | head -1)
LOG=$(cd "$OUT/good" && ls events-*.log | head -1)
HEAD=80   # the header of the manifest: the segments follow, 48 bytes of file name at the end of each
SEGLEN=$(python3 -I -c 'import os,struct,sys
b = open(sys.argv[1], "rb").read(); n, _, cfg = struct.unpack_from("<III", b, 64); print((len(b) - 80 - cfg) // n)' "$OUT/good/MANIFEST")
check "layout of the manifest" "$SEG" "$(tail -c +$((HEAD + SEGLEN - 48 + 1)) "$OUT/good/MANIFEST" | head -c ${#SEG})"
ANY='^[0-9]|^ERROR 1105'
damage "nothing changed" '^3700' true
damage "manifest: magic" 'ERROR 1105.*manifest .* is corrupted' put MANIFEST 0 s XXXX
damage "manifest: empty" 'ERROR 1105.*manifest .* is corrupted' truncate -s 0 MANIFEST
damage "manifest: cut in the segments" 'ERROR 1105.*manifest .* is corrupted' truncate -s 200 MANIFEST
damage "manifest: other version" 'ERROR 1105.*incompatible version' put MANIFEST 7 s 1
damage "manifest: newer pages" 'ERROR 1105.*page format' put MANIFEST 12 I 99999999
damage "manifest: page layout" 'ERROR 1105.*page layout' put MANIFEST 16 I 1
damage "manifest: no documents per page" 'ERROR 1105.*manifest .* is corrupted' put MANIFEST 20 I 0
damage "manifest: too many documents per page" 'ERROR 1105.*manifest .* is corrupted' put MANIFEST 20 I 100000
damage "manifest: number of segments" 'ERROR 1105.*manifest .* is corrupted' put MANIFEST 64 I 4000000
damage "manifest: slot of a segment" 'ERROR 1105.*manifest .* is corrupted' put MANIFEST $((HEAD + SEGLEN - 56)) I 70000
damage "manifest: two segments in one slot" 'ERROR 1105.*manifest .* is corrupted' put MANIFEST $((HEAD + 2 * SEGLEN - 56)) I 0
damage "manifest: file name outside the index" 'ERROR 1105.*manifest .* is corrupted' put MANIFEST $((HEAD + SEGLEN - 48)) s ../../../x
damage "manifest: file name without an end" 'ERROR 1105.*manifest .* is corrupted' put MANIFEST $((HEAD + SEGLEN - 48)) s "$(printf 'x%.0s' $(seq 48))"
damage "event log: gone" 'ERROR 1105.*event log .* is missing' rm "$LOG"
damage "event log: cut" 'ERROR 1105.*event log .* is truncated' truncate -s 1000 "$LOG"
damage "event log: keys and documents are noise" "$ANY" dd if=/dev/urandom of="$LOG" bs=24 count=500 seek=100 conv=notrunc status=none
damage "segment: gone" 'ERROR 1105.*could not open segment file' rm "$SEG"
damage "segment: empty" 'ERROR 1105.*could not map a segment file' truncate -s 0 "$SEG"
PAGES=$(($(wc -c <"$OUT/good/$SEG") / 8192))
damage "segment: half" '^ERROR 1105' truncate -s $((PAGES / 2 * 8192)) "$SEG"
for p in $(seq 1 $((PAGES / 12 + 1)) $((PAGES - 1))); do
  damage "segment: page $p zeroed" "$ANY" dd if=/dev/zero of="$SEG" bs=8192 count=1 seek="$p" conv=notrunc status=none
  damage "segment: bytes of page $p are 0xff" "$ANY" sh -c "head -c 64 /dev/zero | tr '\\0' '\\377' | dd of='$SEG' bs=1 seek=$((p * 8192 + 600)) conv=notrunc status=none"
done
# an error in the middle of a search whose rows are being read: without positions every document of a phrase is checked on the text of its row
sql "CREATE TABLE dm_text (id BIGINT PRIMARY KEY, body TEXT)"
sql "INSERT INTO dm_text SELECT seq, CONCAT('grey fox', seq % 13, ' and hen', seq) FROM seq_1_to_3000"
sql "CALL sift_attach_opts('dm_text', 'dm_text', 'id', 't.body', '{\"dpp\":32,\"positions\":false}')" >/dev/null
sync dm_text
"$SRV" stop
cp -a "$ROOT/dm_text" "$OUT/text"
TEXTSEG=$(cd "$OUT/text" && ls seg-*.sift)
PAGES=$(($(wc -c <"$OUT/text/$TEXTSEG") / 8192)) broken=0
"$SRV" start
phrase() { sqlerr "SELECT sift_count('dm_text', '\"fox5 and\"'), JSON_LENGTH(sift_topk('dm_text', '\"fox5 and\"', 3000)), JSON_LENGTH(sift_matches('dm_text', 'grey OR \"fox5 and\"'))"; }
check "phrases read their rows" "231 231 3000" "$(phrase | tr '\t' ' ')"
for p in $(seq 1 $((PAGES / 8 + 1)) $((PAGES - 1))); do
  "$SRV" stop
  rm -rf "$ROOT/dm_text" && cp -a "$OUT/text" "$ROOT/dm_text"
  dd if=/dev/zero of="$ROOT/dm_text/$TEXTSEG" bs=8192 count=1 seek="$p" conv=notrunc status=none
  "$SRV" start
  pid=$(cat "$SIFT_MDB_ROOT/started.pid") out=$(phrase)
  check_match "search over a table: page $p zeroed" '^231|^ERROR 1105' "$out"
  [[ $out != ERROR* ]] || broken=$((broken + 1))
  check "and the server answers after it" "$pid 3700" "$(cat "$SIFT_MDB_ROOT/started.pid") $(cnt common dm)"
done
check "some of these pages stopped a search" 1 "$((broken > 0))"
"$SRV" stop
rm -rf "$ROOT/dm_text" && cp -a "$OUT/text" "$ROOT/dm_text"
"$SRV" start
sql "RENAME TABLE dm_text TO dm_away"
check_match "a table that is gone stops the search it answers" 'ERROR 1105.*sift: reading the table failed: ' "$(phrase)"
sql "RENAME TABLE dm_away TO dm_text"
check "and the next search is whole" "231 231 3000" "$(phrase | tr '\t' ' ')"
sql "CALL sift_detach('dm_text')" >/dev/null

# a merge that cannot write its file gives everything back: the index takes drains afterwards, however often it failed
sql "SELECT sift_create('dm_full', 'dpp=32')" >/dev/null
for i in 1 2; do sql "SELECT sift_drain('dm_full', $i, 'I', $i, 'word')" >/dev/null; done
chmod 555 "$ROOT/dm_full"
for _ in $(seq 260); do echo "SELECT sift_merge('dm_full', 'full');"; done | "$SRV" sql -f >"$OUT/merges" 2>&1
chmod 755 "$ROOT/dm_full"
check "merges that failed" 260 "$(grep -c 'could not create' "$OUT/merges")"
check "a drain after them" 1 "$(sqlerr "SELECT sift_drain('dm_full', 3, 'I', 3, 'word')")"
check "a merge after them" 1 "$(sql "SELECT JSON_VALUE(sift_merge('dm_full', 'full'), '\$.segments')")"
sql "SELECT sift_drop('dm_full')" >/dev/null
check "the index beside them" 3700 "$(cnt common dm)"
sql "SELECT sift_drop('dm')" >/dev/null
finish
