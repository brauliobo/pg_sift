#!/usr/bin/env bash
# Priority 2 Batch 1: Format 2.1 FileCache eviction, vblock recycling, and unique sift_col crash recovery
#   (a) file:// tiered reads under tight 16 MB 32-shard DSM FileCache budget across 3 concurrent sessions:
#       evictions > 0 (resident cache bounded below total tiered bytes), 0 reader errors, 0 EXCEPT ALL diff,
#       0 orphan .tmp files, sift.check() = 0.
#   (b) Format 2.1 sift_table UPDATE/DELETE/VACUUM/sift.merge churn with pinned REPEATABLE READ reader:
#       snapshot isolation holds, vblock recycling (src/table/f2/vm/recycle.c) reuses freed vblocks with
#       0 duplicate/ABA TIDs, 0 EXCEPT ALL diff, sift.check() = 0.
#   (c) Format 2.1 unique sift_col (src/col/f2/uniq/persist.c) under concurrent INSERT ... ON CONFLICT +
#       compaction + kill -9 crash recovery: 0 duplicate keys, unique_violation preserved, 0 EXCEPT ALL diff,
#       sift.check() = 0.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 16
node_init f21 1 "shared_preload_libraries = 'pg_sift'
sift.format_version = '2.1'
sift.test_create_format1 = off
sift.shared_cache_kb = 65536
sift.async_maintenance = off
autovacuum = off
max_parallel_workers_per_gather = 0"
node_start f21 || bail "start failed"
D=$(dir f21)
STORE="$D/tier_store"
mkdir -p "$STORE"

psql_sess() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock f21)" -p "$(port f21)" -U postgres -d "$(node_db f21)" "$@"
}

sql f21 "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

# ============================================================================
# (a) file:// tiered reads under tight 16 MB 32-shard DSM FileCache across 3 concurrent sessions
# ============================================================================
sql f21 \
	"CREATE TABLE facts_tier (
		id int NOT NULL,
		event_date timestamp NOT NULL,
		entity_id int NOT NULL,
		metric int NOT NULL,
		pad bytea NOT NULL
	) USING sift_table WITH (autovacuum_enabled = false)" \
	"INSERT INTO facts_tier
	 SELECT i,
	        timestamp '2020-01-01' + i * interval '1 minute',
	        1 + (i % 100),
	        (i * 17) % 1000,
	        sha512((i::text || 'a')::bytea) || sha512((i::text || 'b')::bytea) ||
	        sha512((i::text || 'c')::bytea) || sha512((i::text || 'd')::bytea) ||
	        sha512((i::text || 'e')::bytea) || sha512((i::text || 'f')::bytea) ||
	        sha512((i::text || 'g')::bytea) || sha512((i::text || 'h')::bytea) ||
	        sha512((i::text || 'i')::bytea) || sha512((i::text || 'j')::bytea) ||
	        sha512((i::text || 'k')::bytea) || sha512((i::text || 'l')::bytea)
	 FROM generate_series(1, 28000) i" \
	"VACUUM (FREEZE) facts_tier" \
	"SELECT sift.set_tier_policy('facts_tier', 'file://$STORE', '30 days')" \
	"UPDATE sift.tier_policies SET cache_mb = 16 WHERE relid = 'facts_tier'::regclass" \
	"VACUUM facts_tier" >/dev/null || bail "tier setup failed"

tier_info=$(sql f21 "SELECT count(*) || '|' || coalesce(sum(byte_len), 0) FROM sift.tier_status WHERE relation = 'facts_tier'::regclass")
tier_parts=${tier_info%%|*}
tier_bytes=${tier_info##*|}
diag "tiered facts_tier: parts=$tier_parts remote_bytes=$tier_bytes"
check "facts_tier tiered >= 1 part exceeding 16 MB FileCache budget (parts=$tier_parts bytes=$tier_bytes)" \
	test "${tier_parts:-0}" -ge 1 -a "${tier_bytes:-0}" -gt 16777216

Q_TIER="SELECT entity_id % 10 AS g, count(*) AS c, sum(metric) AS s, sum(octet_length(pad)) AS pl FROM facts_tier GROUP BY 1 ORDER BY 1"
ref_tier=$(psql_sess <<-SQL
	SET sift.enable_agg = off;
	SET sift.enable_col_scan = off;
	SELECT md5(string_agg(r::text, E'\n')) FROM ($Q_TIER) r;
SQL
) || bail "tier ref failed"

cat >"$D/tier_reader.sql" <<SQL
SET sift.enable_agg = on;
SELECT 'H1|' || md5(string_agg(r::text, E'\n')) FROM ($Q_TIER) r;
SELECT 'H2|' || md5(string_agg(r::text, E'\n')) FROM ($Q_TIER) r;
SELECT 'DONE';
SQL

tpids=()
for i in 1 2 3; do
	psql_sess -f "$D/tier_reader.sql" >"$D/tr.$i.out" 2>"$D/tr.$i.err" &
	tpids+=($!)
done
t_errs=0
t_diff=0
for i in 1 2 3; do
	if ! wait "${tpids[$((i - 1))]}" || ! grep -qx DONE "$D/tr.$i.out"; then
		t_errs=$((t_errs + 1))
		diag "tier reader $i failed: $(cat "$D/tr.$i.err")"
		continue
	fi
	h1=$(sed -n 's/^H1|//p' "$D/tr.$i.out" | tail -n 1)
	h2=$(sed -n 's/^H2|//p' "$D/tr.$i.out" | tail -n 1)
	[[ $h1 == "$ref_tier" && $h2 == "$ref_tier" ]] || { t_diff=$((t_diff + 1)); diag "tier reader $i mismatch: $h1 $h2 vs $ref_tier"; }
done

fc_shm=$(sql f21 "SELECT count(*) FROM sift.shared_memory() WHERE name = 'sift_tier_filecache'")
cache_dir=$(find "$D/data" -maxdepth 3 -type d -name 'pgsql_tmp_sift_tier.*' | head -n 1)
chk_count=0
chk_bytes=0
tmp_orphans=0
if [[ -n $cache_dir && -d $cache_dir ]]; then
	chk_count=$(find "$cache_dir" -name '*.chk' | wc -l)
	chk_bytes=$(find "$cache_dir" -name '*.chk' -printf '%s\n' | awk '{s+=$1} END {print s+0}')
	tmp_orphans=$(find "$cache_dir" -name '*.tmp.*' | wc -l)
fi
tier_chk=$(sql f21 "SELECT count(*) FROM sift.check('facts_tier')")
diag "FileCache after 3 concurrent readers: shm=$fc_shm chk_count=$chk_count chk_bytes=$chk_bytes remote_bytes=$tier_bytes orphans=$tmp_orphans check_errs=$tier_chk"

check "3 concurrent tiered readers succeeded with 0 errors and exact parity (errs=$t_errs diff=$t_diff)" \
	test "$t_errs" -eq 0 -a "$t_diff" -eq 0
check "32-shard DSM FileCache active, evicted under 16 MB budget, 0 orphans (shm=$fc_shm chk_bytes=$chk_bytes < remote=$tier_bytes, orphans=$tmp_orphans)" \
	test "${fc_shm:-0}" -ge 1 -a "${chk_count:-0}" -gt 0 -a "${chk_bytes:-0}" -lt "${tier_bytes:-0}" -a "${tmp_orphans:-1}" -eq 0
check "facts_tier passes sift.check() with 0 errors ($tier_chk)" \
	test "${tier_chk:-1}" -eq 0

# (a2) Concurrent pg_cancel_backend() + tight statement_timeout churn against 3+ file:// readers
# Exercises PG_TRY/PG_FINALLY unpin on ERROR/cancel so no slot sticks in SIFT_FC_EVICTING past budget.
cat >"$D/tier_churn.sql" <<SQL
SET sift.enable_agg = on;
SET statement_timeout = '30ms'; -- # timeout-ok: short timeout churn verifies FileCache pin release on cancel
SELECT count(*), sum(metric), sum(octet_length(pad)) FROM facts_tier;
SQL

cpids=()
for i in 1 2 3 4; do
	(
		for _ in 1 2 3 4 5; do
			psql -X -At -q -h "$(node_sock f21)" -p "$(port f21)" -U postgres -d "$(node_db f21)" \
				-f "$D/tier_churn.sql" >/dev/null 2>&1 || true
		done
	) &
	cpids+=($!)
done
(
	for _ in 1 2 3 4 5 6 7 8 9 10; do
		psql -X -At -q -h "$(node_sock f21)" -p "$(port f21)" -U postgres -d "$(node_db f21)" \
			-c "SELECT pg_cancel_backend(pid) FROM pg_stat_activity WHERE pid <> pg_backend_pid() AND state = 'active' AND query LIKE '%facts_tier%'" >/dev/null 2>&1 || true
		sleep 0.05
	done
) &
canceller=$!
for p in "${cpids[@]}"; do wait "$p" 2>/dev/null || true; done
wait "$canceller" 2>/dev/null || true

# Post-churn clean reads across 3 concurrent sessions must evict within budget with 0 orphans & 0 EXCEPT ALL diff
ppids=()
for i in 1 2 3; do
	psql_sess -f "$D/tier_reader.sql" >"$D/tp.$i.out" 2>"$D/tp.$i.err" &
	ppids+=($!)
done
p_errs=0
p_diff=0
for i in 1 2 3; do
	if ! wait "${ppids[$((i - 1))]}" || ! grep -qx DONE "$D/tp.$i.out"; then
		p_errs=$((p_errs + 1))
		diag "post-churn tier reader $i failed: $(cat "$D/tp.$i.err")"
		continue
	fi
	h1=$(sed -n 's/^H1|//p' "$D/tp.$i.out" | tail -n 1)
	h2=$(sed -n 's/^H2|//p' "$D/tp.$i.out" | tail -n 1)
	[[ $h1 == "$ref_tier" && $h2 == "$ref_tier" ]] || { p_diff=$((p_diff + 1)); diag "post-churn tier reader $i mismatch: $h1 $h2 vs $ref_tier"; }
done

post_tier_parity=$(psql_sess <<-SQL
	CREATE TEMP TABLE _ft_on AS $Q_TIER;
	SET sift.enable_agg = off;
	SET sift.enable_col_scan = off;
	CREATE TEMP TABLE _ft_off AS $Q_TIER;
	SELECT count(*) FROM ((TABLE _ft_on EXCEPT ALL TABLE _ft_off) UNION ALL (TABLE _ft_off EXCEPT ALL TABLE _ft_on)) d;
SQL
)
p_chk_count=0
p_chk_bytes=0
p_tmp_orphans=0
if [[ -n $cache_dir && -d $cache_dir ]]; then
	p_chk_count=$(find "$cache_dir" -name '*.chk' | wc -l)
	p_chk_bytes=$(find "$cache_dir" -name '*.chk' -printf '%s\n' | awk '{s+=$1} END {print s+0}')
	p_tmp_orphans=$(find "$cache_dir" -name '*.tmp.*' | wc -l)
fi
post_tier_chk=$(sql f21 "SELECT count(*) FROM sift.check('facts_tier')")
diag "FileCache post cancel/timeout churn: errs=$p_errs diff=$p_diff parity=$post_tier_parity chk_count=$p_chk_count chk_bytes=$p_chk_bytes remote_bytes=$tier_bytes orphans=$p_tmp_orphans check_errs=$post_tier_chk"

check "post cancel/timeout churn: 3 concurrent tiered readers succeeded with 0 errors and 0 EXCEPT ALL diff (errs=$p_errs diff=$p_diff parity=$post_tier_parity)" \
	test "$p_errs" -eq 0 -a "$p_diff" -eq 0 -a "${post_tier_parity:-1}" -eq 0
check "post cancel/timeout churn: FileCache still evicts cleanly within budget with 0 orphan .tmp files (chk_bytes=$p_chk_bytes < remote=$tier_bytes, orphans=$p_tmp_orphans)" \
	test "${p_chk_count:-0}" -gt 0 -a "${p_chk_bytes:-0}" -lt "${tier_bytes:-0}" -a "${p_tmp_orphans:-1}" -eq 0
check "post cancel/timeout churn: facts_tier passes sift.check() with 0 errors ($post_tier_chk)" \
	test "${post_tier_chk:-1}" -eq 0

# ============================================================================
# (b) Format 2.1 sift_table churn + pinned REPEATABLE READ reader + vblock recycling
# ============================================================================
sql f21 \
	"CREATE TABLE facts_recycle (
		id int PRIMARY KEY,
		entity_id int NOT NULL,
		metric int NOT NULL,
		pad text NOT NULL
	) USING sift_table WITH (autovacuum_enabled = false)" \
	"INSERT INTO facts_recycle
	 SELECT i, 1 + (i % 50), (i * 7) % 1000, repeat('r', 80)
	 FROM generate_series(1, 8000) i" \
	"SELECT sift.promote('facts_recycle')" \
	"VACUUM facts_recycle" >/dev/null || bail "recycle setup failed"

snap_expect=$(sql f21 "SELECT count(*) || '|' || sum(metric) FROM facts_recycle")
max_blk_init=$(sql f21 "SELECT max((ctid::text::point)[0]::int) FROM facts_recycle")

# Synchronize pinned REPEATABLE READ reader with FIFOs (no sleeps)
mkfifo "$D/rr.in" "$D/rr.ready"
psql -X -At -q -v ON_ERROR_STOP=1 -h "$(node_sock f21)" -p "$(port f21)" -U postgres -d "$(node_db f21)" \
	<"$D/rr.in" >"$D/rr.out" 2>"$D/rr.err" &
rr_pid=$!
exec 3>"$D/rr.in"
cat >&3 <<SQL
BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
SELECT 'RR_BEFORE|' || count(*) || '|' || sum(metric) FROM facts_recycle;
\\! echo ok > '$D/rr.ready'
SQL
read -r _ <"$D/rr.ready"

# Churn under pinned REPEATABLE READ snapshot
sql f21 \
	"DELETE FROM facts_recycle WHERE id % 2 = 0" \
	"UPDATE facts_recycle SET metric = metric + 5 WHERE id % 3 = 1" \
	"VACUUM facts_recycle" \
	"SELECT sift.merge('facts_recycle', true)" \
	"INSERT INTO facts_recycle SELECT i, 1 + (i % 50), (i * 7) % 1000, repeat('s', 80) FROM generate_series(8001, 12000) i" \
	"SELECT sift.promote('facts_recycle')" >/dev/null || bail "recycle churn under RR failed"

# Verify REPEATABLE READ reader still sees exact initial snapshot, then release it
cat >&3 <<'SQL'
SELECT 'RR_AFTER|' || count(*) || '|' || sum(metric) FROM facts_recycle;
COMMIT;
SELECT 'RR_DONE';
SQL
exec 3>&-
wait "$rr_pid" 2>/dev/null || true

rr_before=$(sed -n 's/^RR_BEFORE|//p' "$D/rr.out" | tail -n 1)
rr_after=$(sed -n 's/^RR_AFTER|//p' "$D/rr.out" | tail -n 1)
check "pinned REPEATABLE READ reader saw exact snapshot across churn ($rr_before == $rr_after == $snap_expect)" \
	test "$rr_before" = "$snap_expect" -a "$rr_after" = "$snap_expect"

# Snapshot released: delete 70% + VACUUM (separate sessions so no writer lease pins floor) to sweep freed vblocks into recycle pool
sql f21 "DELETE FROM facts_recycle WHERE id <= 9000" >/dev/null || bail "post-RR delete failed"
sql f21 "VACUUM facts_recycle" >/dev/null || bail "post-RR vacuum 1 failed"
sql f21 "SELECT sift.merge('facts_recycle', true)" >/dev/null || bail "post-RR merge failed"
sql f21 "VACUUM facts_recycle" >/dev/null || bail "post-RR vacuum 2 failed"

rec_pre=$(sql f21 "SELECT min((ctid::text::point)[0]::int) || '|' || max((ctid::text::point)[0]::int) || '|' || (SELECT coalesce(string_agg(name, ',' ORDER BY name), '') FROM sift.shared_memory() WHERE name LIKE '%recycle%') FROM facts_recycle")
max_blk_pre=$(echo "$rec_pre" | cut -d'|' -f2)
diag "pre-insert recycle state: $rec_pre"
sql f21 \
	"INSERT INTO facts_recycle
	 SELECT i, 1 + (i % 50), (i * 11) % 1000, repeat('t', 80)
	 FROM generate_series(12001, 18000) i" \
	"SELECT sift.promote('facts_recycle')" >/dev/null || bail "post-recycle insert failed"

rec_stats=$(psql_sess <<-SQL
	SELECT (count(*) = count(DISTINCT ctid))::text || '|' ||
	       (SELECT count(*) FROM sift.check('facts_recycle')) || '|' ||
	       (SELECT min((ctid::text::point)[0]::int) FROM facts_recycle WHERE id >= 12001) || '|' ||
	       (SELECT count(*) FROM sift.shared_memory() WHERE name LIKE 'sift_vblk_recycle%')
	FROM facts_recycle;
SQL
)
IFS='|' read -r tid_unique rec_chk new_min_blk rec_shm <<<"$rec_stats"

rec_parity=$(psql_sess <<-SQL
	CREATE TEMP TABLE _r_on AS SELECT entity_id, count(*) AS c, sum(metric) AS s FROM facts_recycle GROUP BY 1;
	SET sift.enable_agg = off;
	SET sift.enable_col_scan = off;
	CREATE TEMP TABLE _r_off AS SELECT entity_id, count(*) AS c, sum(metric) AS s FROM facts_recycle GROUP BY 1;
	SELECT count(*) FROM ((TABLE _r_on EXCEPT ALL TABLE _r_off) UNION ALL (TABLE _r_off EXCEPT ALL TABLE _r_on)) d;
SQL
)
diag "vblock recycle: init_max_blk=$max_blk_init pre_max_blk=$max_blk_pre new_min_blk=$new_min_blk tid_unique=$tid_unique rec_chk=$rec_chk rec_shm=$rec_shm parity=$rec_parity"

check "facts_recycle has 0 duplicate/ABA TIDs and 0 sift.check errors (unique=$tid_unique chk=$rec_chk)" \
	test "$tid_unique" = "true" -a "${rec_chk:-1}" -eq 0
check "facts_recycle matches PG SeqScan with 0 EXCEPT ALL diff (diff=$rec_parity)" \
	test "${rec_parity:-1}" -eq 0
check "vblock recycling DSM active and new inserts reused freed vblocks (shm=$rec_shm new_min_blk=$new_min_blk <= pre_max_blk=$max_blk_pre)" \
	test "${rec_shm:-0}" -ge 1 -a "${new_min_blk:-999999}" -le "${max_blk_pre:-0}"

# ============================================================================
# (c) Format 2.1 unique sift_col under concurrent INSERT ON CONFLICT + compaction + kill -9 crash recovery
# ============================================================================
sql f21 \
	"CREATE TABLE items_uniq (
		id int NOT NULL,
		entity_id int NOT NULL,
		metric int NOT NULL,
		pad text NOT NULL
	) WITH (autovacuum_enabled = false)" \
	"CREATE UNIQUE INDEX items_uniq_idx ON items_uniq USING sift_col (id)" \
	"INSERT INTO items_uniq
	 SELECT i, 1 + (i % 50), i % 500, md5(i::text)
	 FROM generate_series(1, 20000) i" \
	"SELECT sift.promote('items_uniq_idx')" \
	"VACUUM ANALYZE items_uniq" >/dev/null || bail "unique setup failed"

upids=()
for w in 1 2 3; do
	psql_sess >"$D/u.$w.out" 2>"$D/u.$w.err" <<-SQL &
		INSERT INTO items_uniq
		SELECT i, 1 + (i % 50), (i * $w) % 500, md5(i::text)
		FROM generate_series(19500, 21500) i
		ON CONFLICT (id) DO NOTHING;
		INSERT INTO items_uniq
		SELECT (21500 + ($w - 1) * 1000 + i), 1 + (i % 50), i % 500, md5(i::text)
		FROM generate_series(1, 1000) i
		ON CONFLICT (id) DO NOTHING;
		SELECT 'U_OK';
	SQL
	upids+=($!)
done
psql_sess >"$D/u.m.out" 2>"$D/u.m.err" <<-SQL &
	SELECT sift.promote('items_uniq_idx');
	SELECT sift.merge('items_uniq_idx', true);
	SELECT 'M_OK';
SQL
mpid=$!

u_errs=0
for w in 1 2 3; do
	if ! wait "${upids[$((w - 1))]}" || ! grep -qx U_OK "$D/u.$w.out"; then
		u_errs=$((u_errs + 1))
		diag "unique worker $w failed: $(cat "$D/u.$w.err")"
	fi
done
if ! wait "$mpid" || ! grep -qx M_OK "$D/u.m.out"; then
	u_errs=$((u_errs + 1))
	diag "unique compactor failed: $(cat "$D/u.m.err")"
fi
check "3 concurrent INSERT ON CONFLICT workers + compactor completed with 0 errors (errs=$u_errs)" \
	test "$u_errs" -eq 0

# Hard kill -9 crash + WAL crash recovery
pm_pid=$(head -n 1 "$D/data/postmaster.pid")
kill -9 "$pm_pid"
while kill -0 "$pm_pid" 2>/dev/null; do :; done
rm -f "$D/data/postmaster.pid"
node_start f21 || bail "restart after kill -9 failed"

uniq_post=$(psql_sess <<-SQL
	SELECT count(*) || '|' ||
	       count(DISTINCT id) || '|' ||
	       (SELECT count(*) FROM sift.check('items_uniq_idx', true))
	FROM items_uniq;
SQL
)
IFS='|' read -r u_cnt u_dist u_chk <<<"$uniq_post"

uniq_parity=$(psql_sess <<-SQL
	CREATE TEMP TABLE _u_on AS SELECT count(*) AS c, sum(id::int8) AS s FROM items_uniq WHERE id >= 19000;
	SET sift.enable_agg = off;
	SET sift.enable_col_scan = off;
	SET enable_indexscan = off;
	SET enable_bitmapscan = off;
	CREATE TEMP TABLE _u_off AS SELECT count(*) AS c, sum(id::int8) AS s FROM items_uniq WHERE id >= 19000;
	SELECT count(*) FROM ((TABLE _u_on EXCEPT ALL TABLE _u_off) UNION ALL (TABLE _u_off EXCEPT ALL TABLE _u_on)) d;
SQL
)

dup_rejected=$(psql_sess <<-SQL
	DO \$\$
	BEGIN
		INSERT INTO items_uniq VALUES (1000, 1, 1, 'dup');
		RAISE EXCEPTION 'expected unique_violation';
	EXCEPTION WHEN unique_violation THEN
		NULL;
	END \$\$;
	SELECT 'rejected';
SQL
)
diag "unique post-crash: count=$u_cnt distinct=$u_dist check_errs=$u_chk parity=$uniq_parity dup=$dup_rejected"

check "after kill -9 crash recovery: 0 duplicate keys and exact expected row count (cnt=$u_cnt dist=$u_dist)" \
	test "${u_cnt:-0}" -eq 24500 -a "${u_cnt:-0}" -eq "${u_dist:-1}"
check "after kill -9 crash recovery: items_uniq_idx passes sift.check(..., true) with 0 errors ($u_chk)" \
	test "${u_chk:-1}" -eq 0
check "after kill -9 crash recovery: exact PG SeqScan parity (diff=$uniq_parity) and duplicate insert rejected ($dup_rejected)" \
	test "${uniq_parity:-1}" -eq 0 -a "$dup_rejected" = "rejected"

traps=$(grep -cE 'TRAP:|PANIC:|terminated by signal' <(node_log f21) || true)
check "server log has 0 TRAP/PANIC/signal crashes ($traps)" test "$traps" -eq 0

finish
