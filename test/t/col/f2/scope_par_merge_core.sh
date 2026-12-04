#!/usr/bin/env bash
# tap: pooled
# Targeted parity, skew, and cancel-safety test for the shared parallel key-range
# merge engine (merge_par.{h,c} + build_par.c Phase 2 barrier, Format 2.0):
#   1. Skewed 300-key dataset (group_id = 1 mega-key owning all entities + 299 smaller
#      keys crossing the 256-key SIFT_SCOPE_KEY_BLOCK boundary) with DUAL_EXCL,
#      ENTITY_MONTH, multiple TopK rings, dict-coded text dim, and integer dim.
#   2. Exact digest + newest-ring + aggregate parity between serial (workers=0) and
#      parallel (workers=4) builds via sift._test_f2_scope_rebuild (build_par.c Phase 2)
#      and CREATE INDEX CONCURRENTLY.
#   3. Mid-build statement_timeout cancellation leaves 0 leaked pg_ls_tmpdir() files,
#      0 hung workers, and a clean subsequent parallel rebuild.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 14
node_init spm 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_worker_processes = 12
max_parallel_workers = 8
max_parallel_maintenance_workers = 4
max_parallel_workers_per_gather = 0"
node_start spm || bail "start failed"

psql_fresh() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock spm)" -p "$(port spm)" -U postgres -d "$(node_db spm)" "$@"
}

sql spm "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

# The on-CPU time of each backend of the test (Linux): unlike the wall clock, a loaded runner does not inflate it
CPU_SQL=
[[ -r /proc/self/schedstat ]] && CPU_SQL="SELECT 'CPU|' || split_part(pg_read_file('/proc/self/schedstat'), ' ', 1);"

# Build skewed 300-key dataset across multiple parts with DUAL_EXCL, ENTITY_MONTH, multi-ring, and dims.
setup_out=$(psql_fresh <<-SQL
	SET TimeZone = 'UTC';
	SET jit = off;
	SET sift.test_create_format1 = off;
	SET sift.async_maintenance = off;
	SET max_parallel_maintenance_workers = 0;
	SET maintenance_work_mem = '2MB';
	SET sift.test_limits = 'f2_granule_rows=256';

	CREATE TABLE entity_groups (
		entity_id int NOT NULL,
		group_id int NOT NULL,
		PRIMARY KEY (entity_id, group_id)
	) WITH (autovacuum_enabled = false);
	-- group_id = 1 is a skewed mega-key owning all 800 entities; group_id 2..300 cross the 256-key block boundary.
	INSERT INTO entity_groups
	SELECT e, 1 FROM generate_series(1, 800) e
	UNION ALL
	SELECT e, 2 + ((e * 17 + j * 31) % 299)
	FROM generate_series(1, 800) e, generate_series(0, 2) j
	ON CONFLICT DO NOTHING;

	CREATE TABLE facts (
		id int PRIMARY KEY,
		entity_id int NOT NULL,
		event_date timestamptz NOT NULL,
		rank_ts timestamptz NOT NULL,
		excl_col timestamptz,
		dim_code int2 NOT NULL,
		cat_label text NOT NULL,
		metric_val float8 NOT NULL,
		pad text NOT NULL
	) WITH (autovacuum_enabled = false);
	INSERT INTO facts
	SELECT
		i,
		1 + ((i * 257) % 800),
		timestamptz '2024-01-01 00:00:00+00' + ((i % 360) * interval '1 day') + ((i % 86400) * interval '1 second'),
		timestamptz '2024-06-01 00:00:00+00' + (((i * 13) % 360) * interval '1 day') + ((i % 43200) * interval '1 second'),
		CASE WHEN i % 19 = 0 THEN timestamptz '2025-12-31 00:00:00+00' ELSE NULL END,
		(i % 5)::int2,
		'cat_' || (i % 6)::text,
		((i % 40) + 1) * 0.25,
		repeat(md5(i::text), 6)
	FROM generate_series(1, 165000) i;
	VACUUM (FREEZE, ANALYZE) entity_groups, facts;

	CREATE INDEX facts_idx ON facts USING sift_col (
		id, entity_id, event_date, rank_ts, excl_col, dim_code, cat_label, metric_val, pad
	) WITH (
		key_order = 'entity_id, event_date',
		scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)',
		track_changes = 'ctid'
	);

	-- Serial baseline rebuild (workers=0).
	SET maintenance_work_mem = '64MB';
	SELECT 'T0|' || extract(epoch from clock_timestamp());
	SELECT 'SER_W|' || sift._test_f2_scope_rebuild('facts_idx');
	SELECT 'T1|' || extract(epoch from clock_timestamp());
	SELECT 'SER_DIG|' || sift._test_f2_scope_digest('facts_idx', 0);
	SELECT 'SER_INFO|' || sift._test_f2_scope_info('facts_idx', 0);
	SELECT 'SER_RING|' || md5(string_agg(k || ':' || sift._test_f2_scope_latest('facts_idx', 0, k, 32)::text, ',' ORDER BY k))
	FROM unnest(ARRAY[1, 2, 17, 128, 255, 256, 257, 300]) k;
	SELECT 'SER_CHK|' || count(*) FROM sift.check('facts_idx', true);
	$CPU_SQL
SQL
) || bail "serial setup failed"

parse_val() { sed -n "s/^$1|//p" <<<"$2" | tail -n 1; }
parse_kv() { sed -n "s/.*$1=\([0-9a-f]*\).*/\1/p" <<<"$2" | tail -n 1; }

ser_dig=$(parse_val SER_DIG "$setup_out")
ser_info=$(parse_val SER_INFO "$setup_out")
ser_ring=$(parse_val SER_RING "$setup_out")
ser_chk=$(parse_val SER_CHK "$setup_out")
ser_t0=$(parse_val T0 "$setup_out")
ser_t1=$(parse_val T1 "$setup_out")
ser_parts=$(parse_kv parts "$ser_info")
ser_keys=$(parse_kv keys "$ser_info")
ser_rings=$(parse_kv rings "$ser_info")

diag "serial: parts=$ser_parts keys=$ser_keys rings=$ser_rings dig=$ser_dig info=($ser_info)"
check "serial dataset spans >= 4 parts, 300 keys, >= 2 rings (parts=$ser_parts keys=$ser_keys rings=$ser_rings)" \
	test "${ser_parts:-0}" -ge 4 -a "${ser_keys:-0}" -eq 300 -a "${ser_rings:-0}" -ge 2
check "serial sift.check = 0 ($ser_chk)" test "${ser_chk:-9}" -eq 0

# Parallel rebuild via build_par.c Phase 1 + Phase 2 parallel key-range merge (workers=4).
par_out=$(psql_fresh <<-SQL
	SET TimeZone = 'UTC';
	SET jit = off;
	SET sift.test_create_format1 = off;
	SET sift.async_maintenance = off;
	SET max_parallel_maintenance_workers = 4;
	SET maintenance_work_mem = '128MB';

	SELECT 'T0|' || extract(epoch from clock_timestamp());
	SELECT 'PAR_W|' || sift._test_f2_scope_rebuild('facts_idx');
	SELECT 'T1|' || extract(epoch from clock_timestamp());
	SELECT 'PAR_DIG|' || sift._test_f2_scope_digest('facts_idx', 0);
	SELECT 'PAR_INFO|' || sift._test_f2_scope_info('facts_idx', 0);
	SELECT 'PAR_RING|' || md5(string_agg(k || ':' || sift._test_f2_scope_latest('facts_idx', 0, k, 32)::text, ',' ORDER BY k))
	FROM unnest(ARRAY[1, 2, 17, 128, 255, 256, 257, 300]) k;
	SELECT 'PAR_CHK|' || count(*) FROM sift.check('facts_idx', true);
	SELECT 'PAR_TMP|' || count(*) FROM pg_ls_tmpdir();

	-- Exact query parity vs SeqScan across mega-key, small keys across block 256, DUAL_EXCL, dims, and rings.
	SET sift.agg_force = on;
	CREATE TEMP TABLE _q_agg AS
	SELECT g.group_id, f.dim_code, f.cat_label, count(*) AS c, sum(f.metric_val) AS s
	FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id
	WHERE g.group_id IN (1, 2, 256, 257, 300) AND f.excl_col IS NULL
	GROUP BY 1, 2, 3 ORDER BY 1, 2, 3;

	CREATE TEMP TABLE _q_all AS
	SELECT g.group_id, date_trunc('month', f.event_date) AS mo, count(*) AS c, sum(f.metric_val) AS s
	FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id
	WHERE g.group_id IN (1, 257)
	GROUP BY 1, 2 ORDER BY 1, 2;

	CREATE TEMP TABLE _q_top AS
	SELECT f.id, f.rank_ts
	FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id
	WHERE g.group_id = 1 AND f.excl_col IS NULL
	ORDER BY f.rank_ts DESC, f.id DESC LIMIT 25;

	RESET sift.agg_force;
	SET sift.enable_agg = off;
	SET sift.enable_col_scan = off;
	SET enable_indexscan = off;
	SET enable_bitmapscan = off;
	SET enable_indexonlyscan = off;

	CREATE TEMP TABLE _b_agg AS
	SELECT g.group_id, f.dim_code, f.cat_label, count(*) AS c, sum(f.metric_val) AS s
	FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id
	WHERE g.group_id IN (1, 2, 256, 257, 300) AND f.excl_col IS NULL
	GROUP BY 1, 2, 3 ORDER BY 1, 2, 3;

	CREATE TEMP TABLE _b_all AS
	SELECT g.group_id, date_trunc('month', f.event_date) AS mo, count(*) AS c, sum(f.metric_val) AS s
	FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id
	WHERE g.group_id IN (1, 257)
	GROUP BY 1, 2 ORDER BY 1, 2;

	CREATE TEMP TABLE _b_top AS
	SELECT f.id, f.rank_ts
	FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id
	WHERE g.group_id = 1 AND f.excl_col IS NULL
	ORDER BY f.rank_ts DESC, f.id DESC LIMIT 25;

	SELECT 'PAR_DIFF|' ||
		((SELECT count(*) FROM (SELECT * FROM _q_agg EXCEPT ALL SELECT * FROM _b_agg) a) +
		 (SELECT count(*) FROM (SELECT * FROM _b_agg EXCEPT ALL SELECT * FROM _q_agg) b) +
		 (SELECT count(*) FROM (SELECT * FROM _q_all EXCEPT ALL SELECT * FROM _b_all) c) +
		 (SELECT count(*) FROM (SELECT * FROM _b_all EXCEPT ALL SELECT * FROM _q_all) d) +
		 (SELECT count(*) FROM (SELECT * FROM _q_top EXCEPT ALL SELECT * FROM _b_top) e) +
		 (SELECT count(*) FROM (SELECT * FROM _b_top EXCEPT ALL SELECT * FROM _q_top) f));
	$CPU_SQL
SQL
) || bail "parallel rebuild failed"

par_w=$(parse_val PAR_W "$par_out")
par_dig=$(parse_val PAR_DIG "$par_out")
par_info=$(parse_val PAR_INFO "$par_out")
par_ring=$(parse_val PAR_RING "$par_out")
par_chk=$(parse_val PAR_CHK "$par_out")
par_tmp=$(parse_val PAR_TMP "$par_out")
par_diff=$(parse_val PAR_DIFF "$par_out")
par_t0=$(parse_val T0 "$par_out")
par_t1=$(parse_val T1 "$par_out")

ser_ms=$(awk -v a="$ser_t0" -v b="$ser_t1" 'BEGIN { printf "%.1f", (b - a) * 1000 }')
par_ms=$(awk -v a="$par_t0" -v b="$par_t1" 'BEGIN { printf "%.1f", (b - a) * 1000 }')
diag "parallel: workers=$par_w dig=$par_dig ser=${ser_ms}ms par=${par_ms}ms info=($par_info)"

check "parallel rebuild launched 4 workers ($par_w == 4)" test "${par_w:-0}" -eq 4
check "parallel digest matches serial digest ($par_dig == $ser_dig)" test "$par_dig" = "$ser_dig"
check "parallel rings md5 matches serial ($par_ring == $ser_ring)" test "$par_ring" = "$ser_ring"
check "parallel sift.check = 0 ($par_chk)" test "${par_chk:-9}" -eq 0
check "parallel pg_ls_tmpdir() = 0 ($par_tmp)" test "${par_tmp:-9}" -eq 0
check "parallel 0 EXCEPT ALL diff vs SeqScan ($par_diff)" test "${par_diff:-9}" -eq 0

# CREATE INDEX CONCURRENTLY with parallel workers=4 exercises concurrent lock/build_par path.
cic_out=$(psql_fresh <<-SQL
	SET TimeZone = 'UTC';
	SET jit = off;
	SET sift.test_create_format1 = off;
	SET sift.async_maintenance = off;
	SET max_parallel_maintenance_workers = 4;
	SET maintenance_work_mem = '2MB';
	SET sift.test_limits = 'f2_granule_rows=256';
	CREATE INDEX CONCURRENTLY facts_cic_idx ON facts USING sift_col (
		id, entity_id, event_date, rank_ts, excl_col, dim_code, cat_label, metric_val, pad
	) WITH (
		key_order = 'entity_id, event_date',
		scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)',
		track_changes = 'ctid'
	);
	SELECT 'CIC_KEYS|' || md5(string_agg(scope_key || ':' || rows || ':' || sums::text, ',' ORDER BY scope_key))
	FROM sift._test_f2_scope_keys('facts_cic_idx', 0);
	SELECT 'CIC_RING|' || md5(string_agg(k || ':' || sift._test_f2_scope_latest('facts_cic_idx', 0, k, 32)::text, ',' ORDER BY k))
	FROM unnest(ARRAY[1, 2, 17, 128, 255, 256, 257, 300]) k;
	SELECT 'CIC_CHK|' || count(*) FROM sift.check('facts_cic_idx', true);
	SELECT 'CIC_TMP|' || count(*) FROM pg_ls_tmpdir();
	SELECT 'SER_KEYS|' || md5(string_agg(scope_key || ':' || rows || ':' || sums::text, ',' ORDER BY scope_key))
	FROM sift._test_f2_scope_keys('facts_idx', 0);
	DROP INDEX facts_cic_idx;
	$CPU_SQL
SQL
) || bail "concurrent parallel build failed"

cic_keys=$(parse_val CIC_KEYS "$cic_out")
ser_keys_md5=$(parse_val SER_KEYS "$cic_out")
cic_ring=$(parse_val CIC_RING "$cic_out")
cic_chk=$(parse_val CIC_CHK "$cic_out")
cic_tmp=$(parse_val CIC_TMP "$cic_out")
check "CREATE INDEX CONCURRENTLY keys & rings match serial ($cic_keys == $ser_keys_md5, $cic_ring == $ser_ring)" \
	test "$cic_keys" = "$ser_keys_md5" -a "$cic_ring" = "$ser_ring"
check "CREATE INDEX CONCURRENTLY sift.check = 0 ($cic_chk) and tmpdir = 0 ($cic_tmp)" \
	test "${cic_chk:-9}" -eq 0 -a "${cic_tmp:-9}" -eq 0

# Cancel safety: abort mid-parallel-rebuild via short statement_timeout across multiple timings
# (hitting both Phase 1 build and Phase 2 barrier/merge); verify 0 leaked temp files, 0 hung workers, clean recovery.
cancel_hits=0
for ms in 5 25 80; do
	if ! psql_fresh -c "SET max_parallel_maintenance_workers = 4; SET maintenance_work_mem = '128MB'; SET statement_timeout = '${ms}ms'; SELECT sift._test_f2_scope_rebuild('facts_idx');" >/dev/null 2>&1; then  # timeout-ok: statement_timeout tests mid-parallel-merge cancellation
		cancel_hits=$((cancel_hits + 1))
	fi
done

rec_out=$(psql_fresh <<-SQL
	SET max_parallel_maintenance_workers = 4;
	SET maintenance_work_mem = '128MB';
	SELECT 'CANCEL_TMP|' || count(*) FROM pg_ls_tmpdir();
	SELECT 'CANCEL_BGW|' || count(*) FROM pg_stat_activity WHERE backend_type = 'parallel worker';
	SELECT 'REC_W|' || sift._test_f2_scope_rebuild('facts_idx');
	SELECT 'REC_DIG|' || sift._test_f2_scope_digest('facts_idx', 0);
	SELECT 'REC_CHK|' || count(*) FROM sift.check('facts_idx', true);
	SELECT 'REC_TMP|' || count(*) FROM pg_ls_tmpdir();
	$CPU_SQL
SQL
) || bail "post-cancel recovery failed"

cancel_tmp=$(parse_val CANCEL_TMP "$rec_out")
cancel_bgw=$(parse_val CANCEL_BGW "$rec_out")
rec_w=$(parse_val REC_W "$rec_out")
rec_dig=$(parse_val REC_DIG "$rec_out")
rec_chk=$(parse_val REC_CHK "$rec_out")
rec_tmp=$(parse_val REC_TMP "$rec_out")
diag "cancel: hits=$cancel_hits tmp=$cancel_tmp bgw=$cancel_bgw recovery_w=$rec_w dig=$rec_dig"

check "after statement_timeout cancel (hits=$cancel_hits): pg_ls_tmpdir() = 0 ($cancel_tmp) and parallel workers = 0 ($cancel_bgw)" \
	test "${cancel_hits:-0}" -ge 1 -a "${cancel_tmp:-9}" -eq 0 -a "${cancel_bgw:-9}" -eq 0
check "post-cancel parallel rebuild succeeded (workers=$rec_w dig=$rec_dig chk=$rec_chk tmp=$rec_tmp)" \
	test "${rec_w:-0}" -gt 0 -a "$rec_dig" = "$ser_dig" -a "${rec_chk:-9}" -eq 0 -a "${rec_tmp:-9}" -eq 0

sql spm "DROP TABLE facts, entity_groups" >/dev/null || bail "cleanup failed"
traps=$(grep -cE 'TRAP:|PANIC:|terminated by signal' <(node_log spm) || true)
check "server log has 0 TRAP/PANIC/signal crashes ($traps)" test "$traps" -eq 0
cpu_ms=$(sed -n 's/^CPU|//p' <<<"$setup_out"$'\n'"$par_out"$'\n'"$cic_out"$'\n'"$rec_out" | awk '{ s += $1 } END { printf "%d", s / 1e6 }')
if [[ -n ${SIFT_PRELOAD:-} ]]; then
	skip 1 "the sanitizer's instrumentation, not the merge, sets the runtime (SANITIZE=1)"
elif [[ -z $CPU_SQL ]]; then
	skip 1 "the on-CPU time of a backend needs /proc/self/schedstat"
else
	check "the backends of the builds, merges and checks spent under 20s on CPU (cpu=${cpu_ms}ms)" test "$cpu_ms" -lt 20000
fi

finish
