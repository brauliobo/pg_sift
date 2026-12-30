#!/usr/bin/env bash
# What every function of the library answers at its edges: the number and the types of the arguments, NULL, empty and wrong values,
# names, filters, and several sessions at once. Against the private server of mariadb/server.sh (already started).
#   mariadb/tests/functions.sh        exit status 1 if any check fails
set -uo pipefail
. "$(dirname "$0")/lib.sh"
NAME=functions
one() { sql "SELECT IFNULL($1, 'NULL')"; }
refuses() { check_match "$1" "$2" "$(sqlerr "SELECT $3")"; }   # name regex expression

fresh_db fn fn2 bare
sql "CREATE TABLE fn (id BIGINT PRIMARY KEY, body TEXT)"
sql "INSERT INTO fn VALUES (-5, 'apple minus'), (1, 'apple pie'), (2, 'apple tart tart'), (3, 'pear'), (9223372036854775807, 'apple max')"
sql "CALL sift_attach('fn', 'fn', 'id', 't.body', 32)" >/dev/null

while IFS='|' read -r call usage; do
  refuses "usage of $call" "usage: $usage" "$call"
done <<'CALLS'
sift_create('x')|sift_create\(index, config\)
sift_exists()|sift_exists\(index\)
sift_drop('x', 'y')|sift_drop\(index\)
sift_topk('fn', 'apple')|sift_topk\(index, query, k \[, filter\]\)
sift_count('fn')|sift_count\(index, query \[, filter\]\)
sift_matches('fn')|sift_matches\(index, query \[, filter\]\)
sift_idset(1, 2)|sift_idset\(key\)
sift_drain('fn', 1, 'I', 1)|sift_drain\(index, seq, op, key, text\)
sift_load('fn', 1, 1)|sift_load\(index, watermark, key, text\)
sift_merge()|sift_merge\(index \[, 'full'\]\)
sift_stats()|sift_stats\(index\)
sift_watermark()|sift_watermark\(index\)
sift_tokens('fn')|sift_tokens\(index, text\)
sift_version(1)|sift_version\(\)
sift_ping()|sift_ping\(k\)
CALLS

for state in queue segment; do
  [[ $state == queue ]] || sync fn
  check "$state: top-k is JSON, best first" '[{"id":2,"s":' "$(one "sift_topk('fn', 'tart', 5)" | cut -c1-13)"
  check "$state: count" 4 "$(one "sift_count('fn', 'apple')")"
  check "$state: negative and largest keys" "-5,1,2,9223372036854775807" "$(idx apple fn)"
  check "$state: k limits the hits" 2 "$(sql "SELECT JSON_LENGTH(sift_topk('fn', 'apple', 2))")"
  check "$state: no hit" "[]" "$(one "sift_topk('fn', 'nothing', 5)")"
  check "$state: no match" "[]" "$(one "sift_matches('fn', 'nothing')")"
  check "$state: filter as JSON, unordered, with repeats and other keys" "[-5,2]" "$(one "sift_matches('fn', 'apple', '[2, -5, 2, 77, 3]')")"
  check "$state: empty filter" "0" "$(one "sift_count('fn', 'apple', '[]')")"
  check "$state: filter as a set" "2" "$(sql "SELECT sift_count('fn', 'apple', (SELECT sift_idset(id) FROM fn WHERE id BETWEEN 1 AND 3))")"
  check "$state: set of no rows" "0" "$(sql "SELECT sift_count('fn', 'apple', (SELECT sift_idset(id) FROM fn WHERE id = 50))")"
done

check "NULL query" "NULL NULL NULL" "$(sql "SELECT IFNULL(sift_topk('fn', NULL, 5), 'NULL'), IFNULL(sift_count('fn', NULL), 'NULL'), IFNULL(sift_matches('fn', NULL), 'NULL')" | tr '\t' ' ')"
check "k NULL, 0 and negative" "NULL NULL NULL" "$(sql "SELECT IFNULL(sift_topk('fn', 'a', NULL), 'NULL'), IFNULL(sift_topk('fn', 'a', 0), 'NULL'), IFNULL(sift_topk('fn', 'a', -1), 'NULL')" | tr '\t' ' ')"
check "NULL filter is no filter" 4 "$(one "sift_count('fn', 'apple', NULL)")"
check "NULL text has no tokens" NULL "$(one "sift_tokens('fn', NULL)")"
check "tokens" "the quick brown" "$(one "sift_tokens('fn', 'The  quick, BROWN!')")"
check "tokens of nothing" "" "$(one "sift_tokens('fn', '')")"
check "ping" '[{"id":1000,"s":20},{"id":1037,"s":19.63}]' "$(one "sift_ping(2)")"
check "ping of none, of NULL" "[] NULL" "$(sql "SELECT sift_ping(0), IFNULL(sift_ping(NULL), 'NULL')" | tr '\t' ' ')"
check "exists" "1 0" "$(sql "SELECT sift_exists('fn'), sift_exists('nope')" | tr '\t' ' ')"
check_match "version" '^sift-mariadb [0-9.]+[a-z0-9]* \(format 2, pages [0-9]+\.[0-9]+ layout 2097152, built for MariaDB ' "$(one "sift_version()")"
check "statistics" "1 5 0 5 0 32 2" "$(sql "SELECT JSON_VALUE(s, '\$.segments'), JSON_VALUE(s, '\$.docs'), JSON_VALUE(s, '\$.dead'), JSON_VALUE(s, '\$.live'), JSON_VALUE(s, '\$.pending'), JSON_VALUE(s, '\$.dpp'), JSON_VALUE(s, '\$.format') FROM (SELECT sift_stats('fn') AS s) x" | tr '\t' ' ')"
check "statistics keys" '["segments", "docs", "dead", "live", "drained", "pending", "bytes", "dpp", "docbase", "merges", "format"]' "$(sql "SELECT JSON_KEYS(sift_stats('fn'))")"

refuses "top-k: k over the limit" "sift: sift_topk takes k from 1 to 1000000" "sift_topk('fn', 'apple', 1000001)"
refuses "ping: k out of range" "sift: sift_ping takes k from 0 to 1000000" "sift_ping(-1)"
refuses "filter that is no array" "sift: the filter is a sift_idset or a JSON array of keys" "sift_count('fn', 'apple', '1,2')"
refuses "set with a wrong count" "sift: the filter is not a sift_idset" "sift_count('fn', 'apple', CONCAT('SIFTIDS1', REPEAT('a', 16)))"
refuses "query with a syntax error" "ERROR 1105" "sift_count('fn', '(apple')"
for f in "sift_topk('nope', 'a', 1)" "sift_count('nope', 'a')" "sift_matches('nope', 'a')" "sift_stats('nope')" "sift_merge('nope')" "sift_tokens('nope', 'a')" "sift_watermark('nope')"; do
  refuses "no such index: $f" 'sift: index "nope" does not exist' "$f"
done
refuses "drop of no index" 'sift: index "nope" does not exist' "sift_drop('nope')"
for n in "''" "NULL" "'a-b'" "'../x'" "'a/b'" "REPEAT('n', 64)"; do
  refuses "index name $n" "sift: an index name is 1 to 63 letters, digits or underscores" "sift_exists($n)"
done
refuses "definition NULL" "sift: an index needs a definition" "sift_create('bare', NULL)"
refuses "index that exists" 'sift: index "fn" already exists' "sift_create('fn', 'dpp=32')"
refuses "documents per page" "sift: documents per page must be between 1 and 256" "sift_create('bare', 'dpp=0')"
refuses "merge fan-in" "sift: merge_fanin must be at least 2" "sift_create('bare', 'merge_fanin=1')"

# an index without a table: the rows are fed by hand
check "create without a table" "created bare" "$(one "sift_create('bare', 'dpp=16')")"
check "drain of three rows" 3 "$(sql "SELECT sift_drain('bare', s, 'I', k, t) FROM (SELECT 1 s, 10 k, 'red fox' t UNION ALL SELECT 2, 20, 'red hen' UNION ALL SELECT 3, 30, NULL) r")"
check "a row without text is no document" "10,20" "$(idx red bare)"
check "watermark" 3 "$(one "sift_watermark('bare')")"
check "rows up to the watermark are skipped" 0 "$(sql "SELECT sift_drain('bare', 2, 'D', 10, NULL)")"
check "update and delete" 2 "$(sql "SELECT sift_drain('bare', s, o, k, t) FROM (SELECT 4 s, 'I' o, 10 k, 'blue fox' t UNION ALL SELECT 5, 'D', 20, NULL) r")"
check "after update and delete" " 10" "$(idx red bare) $(idx fox bare)"
refuses "drain out of order" 'sift: queue rows must be fed in ascending seq \(6 after 7\)' "sift_drain('bare', s, 'I', 1, 'x') FROM (SELECT 7 s UNION ALL SELECT 6) r"
refuses "drain of an unknown operation" "sift: unknown queue operation 'X'" "sift_drain('bare', 9, 'X', 1, 'x')"
refuses "drain of a NULL key" "sift: seq and the key of a row are never NULL" "sift_drain('bare', 9, 'I', NULL, 'x')"
check "a refused drain changes nothing" "5 10" "$(one "sift_watermark('bare')") $(idx fox bare)"
check "a barrier moves the watermark" "0 8" "$(sql "SELECT sift_drain('bare', 8, 'B', 0, NULL)") $(one "sift_watermark('bare')")"
check "groups are drains of their own" "1 1" "$(sql "SELECT sift_drain('bare', s, 'I', s, 'group') FROM (SELECT 9 s UNION ALL SELECT 10) r GROUP BY s ORDER BY s" | xargs)"
check "a text used in a derived table is whole" 1 "$(sql "SELECT s = sift_ping(2) FROM (SELECT sift_ping(2) AS s) x")"
check "merge" "1 0" "$(sql "SELECT JSON_VALUE(m, '\$.segments'), JSON_VALUE(m, '\$.dead') FROM (SELECT sift_merge('bare', 'full') AS m) x" | tr '\t' ' ')"
refuses "load with a NULL watermark" "sift: the watermark" "sift_load('bare', NULL, 1, 'x')"
check "load replaces the documents" "2 7,8" "$(sql "SELECT sift_load('bare', 50, k, 'red again') FROM (SELECT 7 k UNION ALL SELECT 8) r") $(idx red bare)"
check "load of no rows empties the index" "0 0" "$(sql "SELECT sift_load('bare', 60, id, body) FROM fn WHERE id = 50") $(cnt red bare)"
check "drop" "dropped bare" "$(one "sift_drop('bare')")"
refuses "a dropped index is gone" 'sift: index "bare" does not exist' "sift_count('bare', 'red')"

# sessions at once: readers never see an error or a count other than a committed one while another session writes, drains and merges
sql "INSERT INTO fn SELECT seq, 'steady word' FROM seq_1000_to_3999"
sync fn
OUT=$(mktemp -d /tmp/sift-mdb-functions.XXXXXX)
trap 'rm -rf "$OUT"' EXIT
for r in 1 2 3 4; do
  (for _ in $(seq 40); do sqle "SELECT sift_count('fn', 'steady'), JSON_LENGTH(sift_topk('fn', 'steady', 20)), JSON_LENGTH(sift_matches('fn', 'steady'))"; done >"$OUT/$r") &
done
for i in $(seq 12); do
  sql "UPDATE fn SET body = CONCAT('steady word ', $i) WHERE id BETWEEN 1000 + $i * 20 AND 1200 + $i * 20"
  sync fn
  ((i % 4)) || sql "SELECT sift_merge('fn', 'full')" >/dev/null
done
wait
check "readers beside writers" "3000 20 3000" "$(cat "$OUT"/[1-4] | sort -u | tr '\t' ' ')"
(for i in $(seq 20); do sqle "SELECT sift_create('fn2', 'dpp=32')"; sqle "SELECT sift_drop('fn2')"; done >"$OUT/a") &
(for i in $(seq 20); do sqle "SELECT sift_create('fn2', 'dpp=32')"; sqle "SELECT sift_drop('fn2')"; done >"$OUT/b") &
wait
check "two sessions create and drop one index" "" "$(cat "$OUT/a" "$OUT/b" | grep -vE '^(created|dropped) fn2$|"fn2" (already exists|does not exist)|^-+$|^SELECT|^$|could not')"
sqle "SELECT sift_drop('fn2')" >/dev/null
"$SRV" restart
check "after a restart" "3000 4" "$(cnt steady fn) $(cnt apple fn)"
finish
