#!/usr/bin/env bash
# The report of a build about the text columns it gave to LZ4: it names a dictionary a dictionary and long strings long strings, and the format minor only for the first.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 4
node_init tr 23 "sift.test_create_format1 = on
autovacuum = off
max_parallel_maintenance_workers = 0"
node_start tr || bail "start failed"
sql tr "CREATE EXTENSION pg_sift_test CASCADE" "CREATE FUNCTION words(seed int, n int) RETURNS text LANGUAGE sql IMMUTABLE AS \$\$
	SELECT string_agg(substr(md5('w' || (400 * power((hashint8extended(w, seed) & 65535) / 65536.0, 2))::int), 1, 6 + w % 6), ' ') FROM generate_series(1, n) w \$\$" \
	"CREATE TABLE t (id int, word text, body text) WITH (autovacuum_enabled = off)" \
	"INSERT INTO t SELECT g, words(g % 3000, 20), words(g, 80) FROM generate_series(1, 6000) g" \
	"VACUUM (FREEZE, ANALYZE) t" >/dev/null || bail "setup failed"
report() {
	sql tr "SET client_min_messages = debug1" "SET sift.backend_cache_kb = 1" "CREATE INDEX t_$1 ON t USING sift_col (id, $1)" 2>&1 | grep -A3 'takes lz4 for'
}
WORD=$(report word)
BODY=$(report body)
check "a column of few values is a dictionary" grep -q 'word (dictionary): ' <<<"$WORD"
check "... whose LZ4 blocks need a format minor" grep -q 'column format minor 29' <<<"$WORD"
check "a column of long values holds long strings" grep -q 'body (long strings): ' <<<"$BODY"
check "... which every release reads" bash -c '! grep -q "format minor" <<<"$1"' _ "$BODY"
[[ -n $WORD && -n $BODY ]] || printf '# %s\n# %s\n' "$WORD" "$BODY"
finish
