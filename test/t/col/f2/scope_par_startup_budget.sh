#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP needs Format 2 and pg_sift_test'; exit 0; fi

plan 4
node_init scope 0 "autovacuum = off
sift.async_maintenance = off
max_worker_processes = 8
max_parallel_workers = 4
max_parallel_maintenance_workers = 2
log_line_prefix = '[%p] '
statement_timeout = '120s'"
node_start scope || bail "start failed"
D=$(dir scope)

sql scope <<'SQL' >/dev/null || bail "fixture setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE items (entity_id text NOT NULL, scope_key int NOT NULL, PRIMARY KEY (entity_id, scope_key));
INSERT INTO items SELECT 'item-' || g, g % 4 FROM generate_series(1, 33000) g;
SET sift.test_create_format1 = on;
CREATE INDEX items_journal ON items USING sift_col (entity_id, scope_key) WITH (track_changes = 'ctid', connect = 'off');
RESET sift.test_create_format1;
CREATE TABLE facts (id int, entity_id text, amount int) WITH (parallel_workers = 2);
CREATE INDEX facts_base ON facts USING sift_col (id, entity_id, amount) WITH (key_order = 'id', preagg = 'off');
SELECT sift._test_f2_split_many('facts_base', 1, NULL, 7, 4096);
INSERT INTO facts SELECT g, 'item-' || g, g % 97 FROM generate_series(1, 36000) g;
VACUUM (FREEZE, ANALYZE) facts, items;
SQL

canceled=$(sql scope <<'SQL'
BEGIN;
SET LOCAL maintenance_work_mem = '2MB';
SET LOCAL sift.test_limits = 'scope_build_mem_min=524288';
SET LOCAL sift.test_dsm_fail = 'parallel_attach';
SAVEPOINT attach;
\set ON_ERROR_STOP off
CREATE INDEX canceled_scope ON facts USING sift_scope (entity_id) WITH
 (base = 'facts_base', pairs = 'items(entity_id, scope_key)', measures = 'amount', refresh = 'manual');
\echo :SQLSTATE
\set ON_ERROR_STOP on
ROLLBACK TO attach;
SELECT current_setting('sift.test_par_workers')::int = 2 AND to_regclass('canceled_scope') IS NULL;
COMMIT;
SQL
) || bail "cancel check failed"
check "cancel during attach rolls back the parallel scope build" test "$canceled" = $'57014\nt'

gate=6200
lookup_gate=$((gate + $(phase SIFT_F2_GATE_SCOPE_LOOKUP)))
tap_tx_hold scope lookup_gate "SELECT pg_advisory_lock($lookup_gate)"
sess_open scope build
sess_say build "\\set ON_ERROR_STOP on"
sess_say build "SET application_name = 'scope_build'; SET client_min_messages = warning; SET maintenance_work_mem = '2MB';" \
	"SET sift.test_limits = 'scope_build_mem_min=524288'; SET sift.test_phase_gate = $gate;" \
	"CREATE INDEX facts_scope ON facts USING sift_scope (entity_id) WITH
	 (base = 'facts_base', pairs = 'items(entity_id, scope_key)', measures = 'amount', refresh = 'manual');" \
	"SELECT (sift._test_f2_scope_build_stats(false)).last_mode;"

workers="FROM pg_stat_activity JOIN pg_locks USING (pid)
 WHERE application_name = 'scope_build' AND backend_type = 'parallel worker'
 AND locktype = 'advisory' AND classid = 0 AND objid = $lookup_gate AND objsubid = 1 AND NOT granted"
wait_for '[[ $(sql scope "SELECT count(*) $workers") == 2 ]] || ! kill -0 "${SESS_PID[build]}" 2>/dev/null' 30 ||
	bail "scope workers did not reach the lookup gate"
pids=$(sql scope "SELECT pid $workers ORDER BY pid")
check "two workers process a granule with a published build specification" test "$(wc -w <<<"$pids")" -eq 2

worker_bytes() {
	node_log scope | awk -F ': +|; ' -v prefix="[$1] LOG" '
		$1 != prefix { next; }
		$2 == "level" {
			level = $3 + 0;
			omitted_children = sub(/^[0-9]+ more child contexts containing /, "", $4);
			if (omitted_children) level++;
			if (level <= view_level) in_view = 0;
			if ($4 == "sift cache scope key store run") runs++
			if ($4 == "sift cache scope key store run" || $4 == "sift key runs" || $4 == "sift key view") {
				view_level = level;
				in_view = 1;
			}
			if (in_view) bytes += (omitted_children ? $4 : $5);
		}
		$2 == "Grand total" { total = 1; }
		END { if (total) print runs ? bytes : 0; }
	'
}
budget_ok=true
for pid in $pids; do
	sql scope "SELECT pg_log_backend_memory_contexts($pid)" >/dev/null
	wait_for '[[ -n $(worker_bytes "$pid") ]]' 30 || bail "worker did not report memory"
	bytes=$(worker_bytes "$pid")
	diag "worker keystore uses $bytes bytes"
	(( bytes > 0 && bytes <= 2 * 1024 * 1024 / 3 )) || budget_ok=false
done
check "each worker's keystore lookup fits its share of 2MB" test -n "$pids" -a "$budget_ok" = true
tap_tx_release lookup_gate
sess_close build || diag "$(cat "$D/build.out")"

check "the parallel build finishes and its index checks clean" test "$(cat "$D/build.out")" = parallel \
	-a "$(sql scope "SELECT count(*) FROM sift.check('facts_scope')")" = 0
finish
