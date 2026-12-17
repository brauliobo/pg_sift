#!/usr/bin/env bash
# Format 1 BM25 background auto-retry after maint_failures backoff expires:
# injects maint_failures = 1 with expired backoff on an index with sealed L0
# buffers, enables background maintenance with NO manual sift.maintain() and NO
# new DML, and asserts the background sweep promotes the buffers and clears
# failing state.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 10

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

# Part 2: Merge-only consecutive failures (0 sealed L0 buffers, multiple L1 segments):
# verify retry deadline uses the merge backoff (> 30s L0 cap) and incurs 0 early claims across the 5s defer window.
sql f1ar "ALTER SYSTEM SET sift.async_maintenance = off" >/dev/null
pg_ctl -D "$D/data" reload >/dev/null
sql f1ar \
	"DO \$\$ BEGIN FOR i IN 1..5 LOOP INSERT INTO docs (body) SELECT 'mergeonly ' || big(100 + i); PERFORM sift.promote('docs_idx'); END LOOP; END \$\$" \
	>/dev/null || bail "merge-only setup failed"

# Drive 3 consecutive background merge-only failures under naptime = 200ms (total backoff ~2.8s),
# then raise naptime = 5000ms so failure #4 computes an 80s merge backoff (> 30s L0 cap).
sql f1ar \
	"ALTER SYSTEM SET sift.maintenance_naptime = 200" \
	"ALTER SYSTEM SET sift.test_fail_pages = 1" \
	"ALTER SYSTEM SET sift.async_maintenance = on" >/dev/null
pg_ctl -D "$D/data" reload >/dev/null
sql f1ar "SELECT sift._test_maint_enqueue('docs_idx', 5)" >/dev/null

wait_for 'test "$(sql f1ar "SELECT maint_failures FROM sift.status('\''docs_idx'\'')")" -ge 3' 80 || bail "3 consecutive merge failures did not occur"

m_before=$(sql f1ar "SELECT l0_parts || '|' || l1_parts || '|' || maint_failures FROM sift.status('docs_idx')")
IFS='|' read -r mb_l0 mb_l1 mb_fail <<<"$m_before"
diag "before 4th merge-only failure watch: l0_parts=${mb_l0}, l1_parts=${mb_l1}, maint_failures=${mb_fail}"
check "merge-only setup has 0 sealed L0 buffers, multiple L1 segments, and >= 3 consecutive failures" \
	test "${mb_l0}" == "0" -a "${mb_l1:-0}" -ge 4 -a "${mb_fail:-0}" -ge 3

sql f1ar "ALTER SYSTEM SET sift.maintenance_naptime = 5000" >/dev/null
pg_ctl -D "$D/data" reload >/dev/null
sql f1ar "SELECT sift._test_maint_rel_stats('docs_idx', true)" >/dev/null

got_one_claim() {
	local att
	att=$(sql f1ar "SELECT attempts FROM sift._test_maint_rel_stats('docs_idx', false)")
	[[ ${att:-0} -ge 1 ]]
}
check "4th queued merge-only job is claimed once and fails into 80s merge backoff" wait_for got_one_claim 50
att_after_fail=$(sql f1ar "SELECT attempts FROM sift._test_maint_rel_stats('docs_idx', false)")
fail_after=$(sql f1ar "SELECT maint_failures FROM sift.status('docs_idx')")
diag "after 4th queued failure: attempts=${att_after_fail}, maint_failures=${fail_after}"

# Sleep 6s (past the 5s SIFT_MAINT_DEFER_US early-wake window): must have 0 additional claims before the merge deadline.
sleep 6
att_after_wait=$(sql f1ar "SELECT attempts FROM sift._test_maint_rel_stats('docs_idx', false)")
diag "after 6s wait: attempts=${att_after_wait}"
check "zero early claims across 6s window during merge-only backoff (${att_after_wait} == ${att_after_fail})" test "${att_after_wait}" == "${att_after_fail}"

# Clear failure injection and recover via sift.maintain('docs_idx') -> clears failing state cleanly.
sql f1ar "ALTER SYSTEM RESET sift.test_fail_pages" "ALTER SYSTEM SET sift.maintenance_naptime = 200" >/dev/null
pg_ctl -D "$D/data" reload >/dev/null
sql f1ar "SELECT sift.maintain('docs_idx')" >/dev/null || bail "recovery maintain failed"

healed_merge() {
	local out
	out=$(sql f1ar "SELECT (maint_failures = 0 AND state <> 'failing') FROM sift.status('docs_idx')")
	[[ $out == t ]]
}
check "merge-only index heals once failure clears" healed_merge
check "index passes sift.verify after merge-only recovery" sql f1ar "SELECT sift.verify('docs_idx', true)"

finish
