#!/usr/bin/env bash
# Format 2.1 dynamic sharded TID lease overflow (src/core/shm/tid_dyn.c):
# Exercises >32 concurrent active write transactions (> SIFT_TID_PER_SHARD) on one
# sift_table, verifying dynamic DSA overflow allocation in sift.shared_memory(),
# concurrent DELETE + VACUUM + sift.merge while writers hold active leases,
# fail-closed behavior on DSM failure, 0 duplicate ctids, exact EXCEPT ALL parity,
# no post-commit floor=0 stall, and sift.check() = 0.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi

plan 9
node_init td 1 "shared_preload_libraries = 'pg_sift'
sift.format_version = '2.1'
sift.test_create_format1 = off
sift.async_maintenance = off
autovacuum = off
max_connections = 80"
node_start td || bail "start failed"
D=$(dir td)

psql_sess() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock td)" -p "$(port td)" -U postgres -d "$(node_db td)" "$@"
}

sql td "CREATE EXTENSION pg_sift" >/dev/null || bail "extension failed"
has_test=$(sql td "SELECT count(*) FROM pg_settings WHERE name = 'sift.test_dsm_fail'")
if [[ ${has_test:-0} -ge 1 ]]; then
	sql td "CREATE FUNCTION lease_floor(regclass, int8) RETURNS int8 AS 'pg_sift', 'sift_test_vm_lease_floor' LANGUAGE C STRICT" >/dev/null \
		|| bail "lease_floor function failed"
fi

sql td \
	"CREATE TABLE facts (
		id int PRIMARY KEY,
		entity_id int NOT NULL,
		metric int NOT NULL,
		tag text NOT NULL
	) USING sift_table WITH (autovacuum_enabled = false)" \
	"INSERT INTO facts
	 SELECT i, 1 + (i % 50), i % 100, 'seed_' || (i % 10)
	 FROM generate_series(1, 2000) i" \
	"VACUUM facts" >/dev/null || bail "setup failed"

base_dyn_bytes=$(sql td "SELECT coalesce((SELECT mapped_bytes FROM sift.shared_memory() WHERE name IN ('sift_shm_tid_dyn', 'sift_shm_tid_dyn_1') LIMIT 1), 0)")

# Hold an exclusive advisory lock so all 38 writers finish INSERT and stay open concurrently (> SIFT_TID_PER_SHARD = 32)
mkfifo "$D/hold.in" "$D/hold.ready"
psql -X -At -q -v ON_ERROR_STOP=1 -h "$(node_sock td)" -p "$(port td)" -U postgres -d "$(node_db td)" \
	<"$D/hold.in" >"$D/hold.out" 2>"$D/hold.err" &
hold_pid=$!
exec 3>"$D/hold.in"
cat >&3 <<SQL
SELECT pg_advisory_lock(91001);
\\! echo ok > '$D/hold.ready'
SQL
read -r _ <"$D/hold.ready"

WRITERS=38
wpids=()
for w in $(seq 1 "$WRITERS"); do
	psql_sess >"$D/w.$w.out" 2>"$D/w.$w.err" <<-SQL &
		BEGIN;
		INSERT INTO facts
		SELECT 10000 + ($w * 100) + g, 1 + (g % 25), ($w * 10) + g, 'w_' || $w
		FROM generate_series(1, 20) g;
		SELECT pg_advisory_lock_shared(91001);
		SELECT pg_advisory_unlock_shared(91001);
		COMMIT;
		SELECT 'W_OK';
	SQL
	wpids+=($!)
done

wait_for "test \"\$(sql td \"SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND objid = 91001 AND NOT granted\")\" -eq $WRITERS" 60 \
	|| bail "not all $WRITERS writers reached advisory wait"

dyn_bytes=$(sql td "SELECT coalesce((SELECT mapped_bytes FROM sift.shared_memory() WHERE name IN ('sift_shm_tid_dyn', 'sift_shm_tid_dyn_1') LIMIT 1), 0)")
diag "sift_shm_tid_dyn mapped_bytes: before=$base_dyn_bytes during=$dyn_bytes"
check "sift.shared_memory() reports sift_shm_tid_dyn with dynamic overflow DSA allocated ($base_dyn_bytes -> $dyn_bytes)" \
	test "${dyn_bytes:-0}" -gt "${base_dyn_bytes:-0}"

# Concurrent DELETE + VACUUM + sift.merge while all 38 writers hold open transactions & dynamic TID leases
maint_err=$(sql td \
	"DELETE FROM facts WHERE id <= 1000" \
	"VACUUM facts" \
	"SELECT sift.merge('facts')" 2>&1 >/dev/null || true)
check "concurrent DELETE + VACUUM + sift.merge succeeded while $WRITERS writers held open leases" \
	test -z "$maint_err"

# Verify fail-closed floor=0 on DSM/DSA attach failure if SIFT_TESTING is enabled
if [[ ${has_test:-0} -ge 1 ]]; then
	ok_floor=$(sql td "SELECT lease_floor('facts', 100000)")
	fail_floor=$(psql_sess <<-SQL
		SET sift.test_dsm_fail = 'tid_dyn_area';
		SELECT lease_floor('facts', 100000);
	SQL
	)
	check "sift_tid_dyn_scan_floor fails closed to 0 on tid_dyn_area attach failure (normal=$ok_floor fail=$fail_floor)" \
		test "${ok_floor:-0}" -gt 0 -a "${fail_floor:-1}" -eq 0
else
	check "sift_tid_dyn_scan_floor fail-closed check (non-testing build)" true
fi

# Release all 38 writers cleanly
cat >&3 <<'SQL'
SELECT pg_advisory_unlock(91001);
\q
SQL
exec 3>&-
wait "$hold_pid" 2>/dev/null || true

w_errs=0
for w in $(seq 1 "$WRITERS"); do
	if ! wait "${wpids[$((w - 1))]}" || ! grep -qx W_OK "$D/w.$w.out"; then
		w_errs=$((w_errs + 1))
		diag "writer $w failed: $(cat "$D/w.$w.err")"
	fi
done
check "all $WRITERS overflow writers committed cleanly with 0 errors (errs=$w_errs)" \
	test "$w_errs" -eq 0

sql td "VACUUM facts" >/dev/null || bail "post-commit VACUUM failed"

stats=$(psql_sess <<-SQL
	SELECT count(*) || '|' ||
	       count(DISTINCT ctid) || '|' ||
	       sum(metric) || '|' ||
	       (SELECT count(*) FROM sift.check('facts'))
	FROM facts;
SQL
)
IFS='|' read -r row_cnt dist_ctid metric_sum chk_errs <<<"$stats"
diag "post-commit facts: count=$row_cnt distinct_ctid=$dist_ctid sum_metric=$metric_sum check_errs=$chk_errs"

check "zero duplicate ctids and exact row count & sum(metric) (cnt=$row_cnt ctid=$dist_ctid sum=$metric_sum)" \
	test "${row_cnt:-0}" -eq 1760 -a "${dist_ctid:-0}" -eq 1760 -a "${metric_sum:-0}" -eq 205680

parity=$(psql_sess <<-SQL
	CREATE TEMP TABLE _on AS SELECT entity_id, count(*) AS c, sum(metric) AS s FROM facts GROUP BY 1;
	SET sift.enable_agg = off;
	SET sift.enable_col_scan = off;
	CREATE TEMP TABLE _off AS SELECT entity_id, count(*) AS c, sum(metric) AS s FROM facts GROUP BY 1;
	SELECT count(*) FROM ((TABLE _on EXCEPT ALL TABLE _off) UNION ALL (TABLE _off EXCEPT ALL TABLE _on)) d;
SQL
)
check "0-row EXCEPT ALL parity vs PG SeqScan (diff=$parity)" \
	test "${parity:-1}" -eq 0

# Verify zero floor=0 stall after commit: subsequent DELETE + VACUUM + INSERT progresses cleanly
sql td \
	"DELETE FROM facts WHERE id > 1000 AND id <= 1500" \
	"VACUUM facts" \
	"INSERT INTO facts SELECT 50000 + i, 1 + (i % 10), i, 'post' FROM generate_series(1, 200) i" \
	"VACUUM facts" >/dev/null || bail "post-commit churn failed"

post_floor=1
if [[ ${has_test:-0} -ge 1 ]]; then
	post_floor=$(sql td "SELECT lease_floor('facts', 100000)")
fi
post_stats=$(psql_sess <<-SQL
	SELECT (count(*) = count(DISTINCT ctid))::text || '|' ||
	       count(*) || '|' ||
	       (SELECT count(*) FROM sift.check('facts'))
	FROM facts;
SQL
)
IFS='|' read -r post_uniq post_cnt post_chk <<<"$post_stats"
diag "post-churn facts: uniq=$post_uniq cnt=$post_cnt chk=$post_chk floor=$post_floor"

check "zero floor=0 stall after commit and clean post-churn DELETE+VACUUM+INSERT (floor=$post_floor uniq=$post_uniq cnt=$post_cnt)" \
	test "${post_floor:-0}" -gt 0 -a "$post_uniq" = "true" -a "${post_cnt:-0}" -eq 1460
check "sift.check('facts') returns 0 errors ($chk_errs, post=$post_chk)" \
	test "${chk_errs:-1}" -eq 0 -a "${post_chk:-1}" -eq 0

traps=$(grep -cE 'TRAP:|PANIC:|terminated by signal' <(node_log td) || true)
check "server log has 0 TRAP/PANIC/signal crashes ($traps)" test "$traps" -eq 0

finish
