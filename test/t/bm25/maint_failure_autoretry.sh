#!/usr/bin/env bash
# Format 1 BM25 background auto-retry after maint_failures backoff expires:
# injects maint_failures = 1 with expired backoff on an index with sealed L0
# buffers, enables background maintenance with NO manual sift.maintain() and NO
# new DML, and asserts the background sweep promotes the buffers and clears
# failing state.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 5

node_init f1ar 72 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off
sift.maintenance_naptime = 200
sift.max_maint_workers = 2"
node_start f1ar || bail "start failed"
D=$(dir f1ar)
sql f1ar "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" >/dev/null || bail "setup failed"

sql f1ar "CREATE TABLE docs (id serial, body text) WITH (autovacuum_enabled = off)" \
	"CREATE INDEX docs_idx ON docs USING sift (body) WITH (write_buffer_limit = 64)" \
	"CREATE FUNCTION big(n int) RETURNS text LANGUAGE sql AS \$\$ SELECT string_agg('r' || n || 'x' || g, ' ') FROM generate_series(1, 12000) g \$\$" \
	"SET sift.test_fail_pages = 1" \
	"SET client_min_messages = error" \
	"DO \$\$ BEGIN FOR i IN 1..4 LOOP INSERT INTO docs (body) SELECT 'retry ' || big(i); END LOOP; END \$\$" \
	"RESET sift.test_fail_pages" \
	"SELECT sift._test_meta_note('docs_idx', 'expired')" >/dev/null || bail "failure injection failed"

before=$(sql f1ar "SELECT state || '|' || maint_failures || '|' || l0_parts FROM sift.status('docs_idx')")
IFS='|' read -r b_state b_fail b_l0 <<<"$before"
diag "before autoretry: state=${b_state}, maint_failures=${b_fail}, l0_parts=${b_l0}"
check "index starts in failing state with maint_failures = 1 and sealed L0 buffers" \
	test "${b_state}" == "failing" -a "${b_fail}" == "1" -a "${b_l0:-0}" -ge 2

# Turn background maintenance on without any manual sift.maintain() or new DML.
sql f1ar "ALTER SYSTEM SET sift.async_maintenance = on" >/dev/null || bail "alter system failed"
pg_ctl -D "$D/data" reload >/dev/null || bail "reload failed"

healed() {
	local out
	out=$(sql f1ar "SELECT (l0_parts = 0 AND l1_parts >= 1 AND maint_failures = 0 AND state <> 'failing') FROM sift.status('docs_idx')")
	[[ $out == t ]]
}

check "background maintenance auto-retries, promotes sealed buffers, and clears failing state" wait_for healed 20
check "maint_failures is 0 after auto-retry" test "$(sql f1ar "SELECT sift._test_maint_failures('docs_idx')")" == "0"
check "all inserted documents remain searchable" test "$(sql f1ar "SELECT count(*) FROM docs WHERE body @@> 'retry'")" == "4"
check "index passes sift.verify after auto-retry" sql f1ar "SELECT sift.verify('docs_idx', true)"

finish
