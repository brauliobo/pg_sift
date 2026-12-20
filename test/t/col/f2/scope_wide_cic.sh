#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP needs F2 testing'; exit 0; fi

known_red() {
    local desc=$1
    shift
    NTEST=$((NTEST + 1))
    if "$@"; then echo "ok $NTEST - $desc # TODO later lane"
    else echo "not ok $NTEST - $desc # TODO later lane"; fi
}

plan 6
node_init wide 0 "autovacuum = off
sift.async_maintenance = off
maintenance_work_mem = '128MB'
max_parallel_maintenance_workers = 4"
node_start wide || bail "start failed"
D=$(dir wide)
sql wide <<'SQL' >/dev/null || bail "setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE pairs(member int NOT NULL, grp int NOT NULL);
INSERT INTO pairs SELECT i, i % 64 FROM generate_series(1, 4096) i;
CREATE INDEX pairs_idx ON pairs(member, grp);
CREATE INDEX pairs_sift ON pairs USING sift(member, grp);
CREATE TABLE facts WITH (parallel_workers = 4) AS
SELECT i % 4096 + 1 member, timestamptz '2020-01-01' + i * interval '30 seconds' stamp,
    CASE WHEN i % 50 = 0 THEN now() END deleted_at, i % 13 kind, i % 41 product,
    i % 5 a, i % 7 b, (i % 11)::text c,
    jsonb_build_object('a', i % 11, 'b', i % 10, 'c', i % 9, 'd', i % 8,
                       'e', i % 7, 'f', i % 6, 'g', i % 5, 'h', i % 4) ratings
FROM generate_series(1, 65536) i;
VACUUM (FREEZE, ANALYZE) facts, pairs;
CREATE INDEX facts_col ON facts USING sift_col(member, stamp, deleted_at, kind, product, a, b, c, ratings)
    WITH (key_order = 'stamp, member', paths = 'ratings.* float8', preagg = 'off', track_changes = 'ctid');
SQL

spec="ON facts USING sift_scope(member, stamp)
    WITH (base = 'facts_col', pairs = 'pairs(member, grp) using pairs_idx',
          dims = 'kind, a, b, c', measures = 'kind, product, ratings.*: [6, 8]') WHERE deleted_at IS NULL"
temp_bytes() { sql wide "SELECT temp_bytes FROM pg_stat_database WHERE datname = current_database()"; }
before=$(temp_bytes)
sess_open wide build
sess_say build "\set ON_ERROR_STOP on"
sess_say build "\timing on"
sess_say build "SET client_min_messages = debug1;"
sess_say build "CREATE INDEX CONCURRENTLY facts_scope $spec; RESET client_min_messages; SELECT pg_stat_force_next_flush(); SELECT 'built';"
observe() {
    sql wide "SELECT phase, tuples_done, tuples_total FROM pg_stat_progress_create_index
        WHERE relid = 'facts'::regclass" >>"$D/progress"
    grep -qx built "$D/build.out"
}
wait_for observe 15 || bail "build failed: $(tail -10 "$D/build.out")"
sess_close build || bail "build failed"
temp=$(( $(temp_bytes) - before ))
bytes=$(sql wide "SELECT pg_relation_size('facts_scope')")
base=$(sql wide "SELECT pg_relation_size('facts_col')")
diag "scope=$bytes base=$base temp=$temp rows=65536 phases=$(cut -d'|' -f1 "$D/progress" | uniq)"
check "scan reports tuples" grep -Eq '[|][1-9][0-9]*[|]65536$' "$D/progress"
check "progress identifies summary work after scanning" grep -Eiq 'scope|merg' "$D/progress"
check "wide scope fits the 1.6x base size target" test "$((100 * bytes))" -le "$((160 * base))"
check "temporary bytes fit five index copies" test "$temp" -le "$((5 * bytes))"
read -r npart total max_g shares < <(sed -n 's/.*participant granules = \([0-9][0-9]*\).*/\1/p' "$D/build.out" | awk '
    { g = $1 + 0; n++; t += g; if (g > mx) mx = g; s = s (s == "" ? "" : ",") g }
    END { print n+0, t+0, mx+0, s == "" ? "none" : s }
')
diag "participants=$npart total_granules=$total max_granules=$max_g shares=$shares"
if ! check "four workers share wide build work within four fifths on the busiest participant" \
    test "$npart" -eq 5 -a "$total" -gt 0 -a "$((5 * max_g))" -le "$((4 * total))"; then
    diag "expected participants=5 total_granules>0 max_granules<=4/5*total_granules; got participants=$npart total_granules=$total max_granules=$max_g shares=$shares"
fi
known_red "a named sift pair index supports the same build" sql wide "CREATE INDEX CONCURRENTLY other_scope ${spec/pairs_idx/pairs_sift}"
finish
