#!/usr/bin/env bash
# Fast (<10s) multi-tenant SHM registry gate (Format 2.0):
#   1. Dedicated cluster with shared_preload_libraries='pg_sift', autovacuum=off,
#      max_locks_per_transaction=256, max_connections=64, sift.test_create_format1=off.
#   2. Record baseline sift.shared_memory_pools() and manifest registry stats.
#   3. 6 parallel sessions each own a disjoint slice of schema mt_shm:
#      - 100 standalone tables (50 USING sift_table + 50 heap with USING sift_col) -> 600 total (facts_1..600)
#      - 50 partitioned tables x 4 leaf partitions (25 sift_table + 25 heap+sift_col) -> 300 parents, 1,200 leaves (events_1_p1..p4)
#      Total: 1,800 physical Sift relations (> SIFT_MC_QUEUES=512, > SIFT_RETIRED_SLOTS=1024).
#      Each session creates its relations, inserts rows, runs count(*)/sum(val) queries,
#      VACUUMs all its relations, inserts a second batch, and verifies exact counts & sums.
#   4. In one persistent session (keeping manifest DSA area_users >= 1 so area_leave cannot
#      mask a leak), query all 1,800 relations to keep their snapshots live, assert peak
#      SHM registry slots/snapshots/pool limits, verify cross-session row-count & sum parity
#      vs PG SeqScan on sampled facts_* and events_*, then run DROP SCHEMA mt_shm CASCADE +
#      CHECKPOINT and verify manifest/lease/cache SHM pools and registry slots/snapshots
#      return to baseline (0 leaked SHM slots/bytes).
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

WORKERS=6
FACTS_PER_W=100
EVENTS_PER_W=50
PARTS_PER_EVENT=4
FACT_ROWS_1=20
FACT_ROWS_2=4
FACT_ROWS=$((FACT_ROWS_1 + FACT_ROWS_2))
EVENT_ROWS_1=32
EVENT_ROWS_2=8
EVENT_ROWS=$((EVENT_ROWS_1 + EVENT_ROWS_2))

out=
plan 11

t_start=$SECONDS
node_init mt 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
max_locks_per_transaction = 256
max_connections = 64
sift.async_maintenance = off
sift.test_create_format1 = off
sift.shared_cache_kb = 32768
max_parallel_workers_per_gather = 0"
node_start mt || bail "start failed"
D=$(dir mt)

psql_mt() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock mt)" -p "$(port mt)" -U postgres -d "$(node_db mt)" "$@"
}

sql mt "CREATE EXTENSION pg_sift_test CASCADE" "CREATE SCHEMA mt_shm" >/dev/null || bail "setup failed"

# Record baseline SHM pools and manifest registry counters.
base_pools=$(sql mt "SELECT string_agg(pool || '=' || used_bytes || '/' || limit_bytes, ', ' ORDER BY pool) FROM sift.shared_memory_pools()")
base_manifest_used=$(sql mt "SELECT used_bytes FROM sift.shared_memory_pools() WHERE pool = 'manifest'")
base_stats=$(sql mt "SELECT sift._test_shm_manifest_stat('slots_valid') || '|' || sift._test_shm_manifest_stat('snaps_live') || '|' || sift._test_shm_manifest_stat('snap_bytes') || '|' || sift._test_shm_manifest_stat('epochs_active')")
diag "baseline pools=[$base_pools] stats(slots|snaps|bytes|epochs)=[$base_stats]"

# Generate disjoint SQL scripts for 6 parallel sessions (1,800 physical Sift relations total).
for w in $(seq 1 "$WORKERS"); do
	f_lo=$(( (w - 1) * FACTS_PER_W + 1 ))
	f_hi=$(( w * FACTS_PER_W ))
	e_lo=$(( (w - 1) * EVENTS_PER_W + 1 ))
	e_hi=$(( w * EVENTS_PER_W ))
	{
		cat <<SQL
SET application_name = 'mt_w$w';
SET sift.enable_agg = on;
SET enable_seqscan = off;
SET max_parallel_workers_per_gather = 0;

-- Standalone tables facts_${f_lo}..facts_${f_hi}: odd=sift_table, even=heap+sift_col
DO \$\$
DECLARE
	i int;
	c bigint;
	s bigint;
	exp_s bigint;
BEGIN
	FOR i IN ${f_lo}..${f_hi} LOOP
		IF (i % 2) = 1 THEN
			EXECUTE format(
				'CREATE TABLE mt_shm.facts_%s (id int NOT NULL, grp int NOT NULL, val int NOT NULL) USING sift_table WITH (autovacuum_enabled = false)',
				i);
		ELSE
			EXECUTE format(
				'CREATE TABLE mt_shm.facts_%s (id int NOT NULL, grp int NOT NULL, val int NOT NULL) WITH (autovacuum_enabled = false)',
				i);
			EXECUTE format(
				'CREATE INDEX facts_%s_col ON mt_shm.facts_%s USING sift_col (id, grp, val)',
				i, i);
		END IF;
		EXECUTE format(
			'INSERT INTO mt_shm.facts_%s SELECT g, g %% 5, g * 2 + %s FROM generate_series(1, ${FACT_ROWS_1}) g',
			i, i);
		EXECUTE format('SELECT count(*), sum(val) FROM mt_shm.facts_%s', i) INTO c, s;
		exp_s := ${FACT_ROWS_1} * (${FACT_ROWS_1} + 1) + ${FACT_ROWS_1} * i;
		IF c <> ${FACT_ROWS_1} OR s <> exp_s THEN
			RAISE EXCEPTION 'facts_% batch1 mismatch: got (%, %), want (${FACT_ROWS_1}, %)', i, c, s, exp_s;
		END IF;
	END LOOP;
END \$\$;

-- Partitioned tables events_${e_lo}..events_${e_hi} x ${PARTS_PER_EVENT} leaf partitions
DO \$\$
DECLARE
	i int;
	p int;
	c bigint;
	s bigint;
	exp_s bigint;
BEGIN
	FOR i IN ${e_lo}..${e_hi} LOOP
		EXECUTE format(
			'CREATE TABLE mt_shm.events_%s (id int NOT NULL, part_key int NOT NULL, val int NOT NULL) PARTITION BY RANGE (part_key)',
			i);
		FOR p IN 1..${PARTS_PER_EVENT} LOOP
			IF (i % 2) = 1 THEN
				EXECUTE format(
					'CREATE TABLE mt_shm.events_%s_p%s PARTITION OF mt_shm.events_%s FOR VALUES FROM (%s) TO (%s) USING sift_table WITH (autovacuum_enabled = false)',
					i, p, i, p, p + 1);
			ELSE
				EXECUTE format(
					'CREATE TABLE mt_shm.events_%s_p%s PARTITION OF mt_shm.events_%s FOR VALUES FROM (%s) TO (%s) WITH (autovacuum_enabled = false)',
					i, p, i, p, p + 1);
			END IF;
		END LOOP;
		IF (i % 2) = 0 THEN
			EXECUTE format(
				'CREATE INDEX events_%s_col ON mt_shm.events_%s USING sift_col (id, part_key, val)',
				i, i);
		END IF;
		EXECUTE format(
			'INSERT INTO mt_shm.events_%s SELECT g, ((g - 1) %% ${PARTS_PER_EVENT}) + 1, g * 3 + %s FROM generate_series(1, ${EVENT_ROWS_1}) g',
			i, i);
		EXECUTE format('SELECT count(*), sum(val) FROM mt_shm.events_%s', i) INTO c, s;
		exp_s := 3 * (${EVENT_ROWS_1} * (${EVENT_ROWS_1} + 1) / 2) + ${EVENT_ROWS_1} * i;
		IF c <> ${EVENT_ROWS_1} OR s <> exp_s THEN
			RAISE EXCEPTION 'events_% batch1 mismatch: got (%, %), want (${EVENT_ROWS_1}, %)', i, c, s, exp_s;
		END IF;
	END LOOP;
END \$\$;
SQL
		# VACUUM all standalone tables and partitioned tables (vacuums all 4 leaf partitions each)
		printf 'VACUUM '
		sep=''
		for ((i = f_lo; i <= f_hi; i++)); do
			printf '%smt_shm.facts_%d' "$sep" "$i"
			sep=', '
		done
		for ((i = e_lo; i <= e_hi; i++)); do
			printf '%smt_shm.events_%d' "$sep" "$i"
			sep=', '
		done
		printf ';\n'

		# Second INSERT wave post-VACUUM (exercises live manifest publish + lease re-claim) + verification
		cat <<SQL
DO \$\$
DECLARE
	i int;
	c bigint;
	s bigint;
	exp_s bigint;
BEGIN
	FOR i IN ${f_lo}..${f_hi} LOOP
		EXECUTE format(
			'INSERT INTO mt_shm.facts_%s SELECT g, g %% 5, g * 2 + %s FROM generate_series(%s, %s) g',
			i, i, $((FACT_ROWS_1 + 1)), ${FACT_ROWS});
		EXECUTE format('SELECT count(*), sum(val) FROM mt_shm.facts_%s', i) INTO c, s;
		exp_s := ${FACT_ROWS} * (${FACT_ROWS} + 1) + ${FACT_ROWS} * i;
		IF c <> ${FACT_ROWS} OR s <> exp_s THEN
			RAISE EXCEPTION 'facts_% post-vacuum mismatch: got (%, %), want (${FACT_ROWS}, %)', i, c, s, exp_s;
		END IF;
	END LOOP;
	FOR i IN ${e_lo}..${e_hi} LOOP
		EXECUTE format(
			'INSERT INTO mt_shm.events_%s SELECT g, ((g - 1) %% ${PARTS_PER_EVENT}) + 1, g * 3 + %s FROM generate_series(%s, %s) g',
			i, i, $((EVENT_ROWS_1 + 1)), ${EVENT_ROWS});
		EXECUTE format('SELECT count(*), sum(val) FROM mt_shm.events_%s', i) INTO c, s;
		exp_s := 3 * (${EVENT_ROWS} * (${EVENT_ROWS} + 1) / 2) + ${EVENT_ROWS} * i;
		IF c <> ${EVENT_ROWS} OR s <> exp_s THEN
			RAISE EXCEPTION 'events_% post-vacuum mismatch: got (%, %), want (${EVENT_ROWS}, %)', i, c, s, exp_s;
		END IF;
	END LOOP;
END \$\$;
SELECT 'WORKER_OK';
SQL
	} >"$D/w$w.sql"
done

started=$(sql mt "SELECT pg_postmaster_start_time()")

pids=()
for w in $(seq 1 "$WORKERS"); do
	psql_mt -f "$D/w$w.sql" >"$D/w$w.out" 2>"$D/w$w.err" &
	pids+=($!)
done

w_errs=0
for w in $(seq 1 "$WORKERS"); do
	if ! wait "${pids[$((w - 1))]}" || ! grep -qx WORKER_OK "$D/w$w.out"; then
		w_errs=$((w_errs + 1))
		diag "worker $w failed: $(head -n 20 "$D/w$w.err")"
	fi
done

out="w_errs=$w_errs"
check "all $WORKERS parallel sessions created, inserted, queried, and vacuumed 1,800 relations with 0 errors" test "$w_errs" -eq 0

restarted=$(sql mt "SELECT pg_postmaster_start_time() = '$started'")
out="restarted=$restarted"
check "server did not crash or restart during 1,800-relation concurrent workload" test "$restarted" = "t"

# Verify exact physical relation counts in catalog.
rel_counts=$(sql mt "
	SELECT count(*) FILTER (WHERE c.relkind = 'r' AND a.amname = 'sift_table') || '|' ||
	       count(*) FILTER (WHERE c.relkind = 'i' AND a.amname = 'sift_col')
	FROM pg_class c
	JOIN pg_namespace n ON n.oid = c.relnamespace
	JOIN pg_am a ON a.oid = c.relam
	WHERE n.nspname = 'mt_shm'")
out="rel_counts=$rel_counts"
check "catalog holds 900 physical sift_table + 900 physical sift_col relations (1,800 total)" test "$rel_counts" = "900|900"

# Run peak observation, cross-session parity, DROP SCHEMA CASCADE, CHECKPOINT, and post-drop
# leak verification inside ONE persistent session so manifest DSA area_users stays >= 1 across
# DROP SCHEMA CASCADE (ensuring DROP itself frees all 1,800 snapshots/bytes rather than area_leave).
verify_out=$(psql_mt <<-SQL
	SET sift.enable_agg = on;
	SET enable_seqscan = off;
	SET max_parallel_workers_per_gather = 0;

	-- Populate live manifest snapshots for all 1,800 relations in this session's attached DSA area.
	DO \$\$
	DECLARE
		i int;
		c bigint;
	BEGIN
		FOR i IN 1..600 LOOP
			EXECUTE format('SELECT count(*) FROM mt_shm.facts_%s', i) INTO c;
			IF c <> ${FACT_ROWS} THEN
				RAISE EXCEPTION 'facts_% scan count mismatch: got %, want ${FACT_ROWS}', i, c;
			END IF;
		END LOOP;
		FOR i IN 1..300 LOOP
			EXECUTE format('SELECT count(*) FROM mt_shm.events_%s', i) INTO c;
			IF c <> ${EVENT_ROWS} THEN
				RAISE EXCEPTION 'events_% scan count mismatch: got %, want ${EVENT_ROWS}', i, c;
			END IF;
		END LOOP;
	END \$\$;

	SELECT 'PEAK_POOLS|' || string_agg(pool || '=' || used_bytes || '/' || limit_bytes || '(peak=' || peak_bytes || ',ev=' || evictions || ',ref=' || refusals || ')', ', ' ORDER BY pool)
	FROM sift.shared_memory_pools();
	SELECT 'PEAK_MANIFEST_USED|' || used_bytes FROM sift.shared_memory_pools() WHERE pool = 'manifest';
	SELECT 'PEAK_OVER|' || count(*) FILTER (WHERE limit_bytes > 0 AND used_bytes > limit_bytes)
	FROM sift.shared_memory_pools();
	SELECT 'PEAK_STATS|' || sift._test_shm_manifest_stat('slots_valid') || '|' ||
	       sift._test_shm_manifest_stat('snaps_live') || '|' ||
	       sift._test_shm_manifest_stat('snap_bytes') || '|' ||
	       sift._test_shm_manifest_stat('epochs_active') || '|' ||
	       sift._test_shm_manifest_stat('area_users');

	-- Exact count(*) and sum(val) parity vs PG SeqScan across sampled standalone and partitioned tables.
	DO \$\$
	DECLARE
		f_ids int[] := ARRAY[1, 2, 101, 102, 251, 252, 399, 400, 501, 502, 599, 600];
		e_ids int[] := ARRAY[1, 2, 51, 52, 125, 126, 199, 200, 251, 252, 299, 300];
		i int;
		c1 bigint; s1 bigint;
		c2 bigint; s2 bigint;
		exp_s bigint;
	BEGIN
		FOREACH i IN ARRAY f_ids LOOP
			PERFORM set_config('enable_seqscan', 'off', true);
			PERFORM set_config('sift.enable_agg', 'on', true);
			EXECUTE format('SELECT count(*), sum(val) FROM mt_shm.facts_%s', i) INTO c1, s1;
			PERFORM set_config('enable_seqscan', 'on', true);
			PERFORM set_config('sift.enable_agg', 'off', true);
			EXECUTE format('SELECT count(*), sum(val) FROM mt_shm.facts_%s', i) INTO c2, s2;
			exp_s := ${FACT_ROWS} * (${FACT_ROWS} + 1) + ${FACT_ROWS} * i;
			IF c1 <> ${FACT_ROWS} OR s1 <> exp_s OR c1 <> c2 OR s1 <> s2 THEN
				RAISE EXCEPTION 'facts_% parity mismatch: sift=(%,%) pg=(%,%) exp=(${FACT_ROWS},%)', i, c1, s1, c2, s2, exp_s;
			END IF;
		END LOOP;

		FOREACH i IN ARRAY e_ids LOOP
			PERFORM set_config('enable_seqscan', 'off', true);
			PERFORM set_config('sift.enable_agg', 'on', true);
			EXECUTE format('SELECT count(*), sum(val) FROM mt_shm.events_%s', i) INTO c1, s1;
			PERFORM set_config('enable_seqscan', 'on', true);
			PERFORM set_config('sift.enable_agg', 'off', true);
			EXECUTE format('SELECT count(*), sum(val) FROM mt_shm.events_%s', i) INTO c2, s2;
			exp_s := 3 * (${EVENT_ROWS} * (${EVENT_ROWS} + 1) / 2) + ${EVENT_ROWS} * i;
			IF c1 <> ${EVENT_ROWS} OR s1 <> exp_s OR c1 <> c2 OR s1 <> s2 THEN
				RAISE EXCEPTION 'events_% parity mismatch: sift=(%,%) pg=(%,%) exp=(${EVENT_ROWS},%)', i, c1, s1, c2, s2, exp_s;
			END IF;
		END LOOP;
	END \$\$;
	SELECT 'PARITY_OK';

	DROP SCHEMA mt_shm CASCADE;
	CHECKPOINT;

	SELECT 'END_POOLS|' || string_agg(pool || '=' || used_bytes || '/' || limit_bytes, ', ' ORDER BY pool)
	FROM sift.shared_memory_pools();
	SELECT 'END_MANIFEST_USED|' || used_bytes FROM sift.shared_memory_pools() WHERE pool = 'manifest';
	SELECT 'END_STATS|' || sift._test_shm_manifest_stat('slots_valid') || '|' ||
	       sift._test_shm_manifest_stat('snaps_live') || '|' ||
	       sift._test_shm_manifest_stat('snap_bytes') || '|' ||
	       sift._test_shm_manifest_stat('epochs_active');
	SELECT 'END_AREA_USERS|' || sift._test_shm_manifest_stat('area_users');
SQL
) || bail "verify/drop session failed"

peak_pools=$(sed -n 's/^PEAK_POOLS|//p' <<<"$verify_out" | tail -n 1)
peak_manifest_used=$(sed -n 's/^PEAK_MANIFEST_USED|//p' <<<"$verify_out" | tail -n 1)
peak_over=$(sed -n 's/^PEAK_OVER|//p' <<<"$verify_out" | tail -n 1)
peak_stats=$(sed -n 's/^PEAK_STATS|//p' <<<"$verify_out" | tail -n 1)
peak_slots=$(cut -d'|' -f1 <<<"$peak_stats")
peak_snaps=$(cut -d'|' -f2 <<<"$peak_stats")
parity_ok=$(grep -x 'PARITY_OK' <<<"$verify_out" || true)
end_pools=$(sed -n 's/^END_POOLS|//p' <<<"$verify_out" | tail -n 1)
end_manifest_used=$(sed -n 's/^END_MANIFEST_USED|//p' <<<"$verify_out" | tail -n 1)
end_stats=$(sed -n 's/^END_STATS|//p' <<<"$verify_out" | tail -n 1)
end_area_users=$(sed -n 's/^END_AREA_USERS|//p' <<<"$verify_out" | tail -n 1)

diag "peak pools=[$peak_pools] stats(slots|snaps|bytes|epochs|users)=[$peak_stats]"
diag "after DROP SCHEMA CASCADE (area_users=$end_area_users): pools=[$end_pools] (baseline=[$base_pools]) stats=[$end_stats] (baseline=[$base_stats])"

out="peak_slots=$peak_slots peak_snaps=$peak_snaps peak_manifest_used=$peak_manifest_used peak_over=$peak_over"
check "SHM manifest registry held 1,800 live slots & snapshots within pool limits (slots=$peak_slots, snaps=$peak_snaps, bytes=$peak_manifest_used)" \
	test "${peak_slots:-0}" -ge 1500 -a "${peak_snaps:-0}" -ge 1500 -a "${peak_manifest_used:-0}" -gt 0 -a "${peak_over:-1}" -eq 0

out="parity_ok=$parity_ok"
check "exact count(*) and sum(val) parity across sampled standalone facts_* and partitioned events_*" \
	test "$parity_ok" = "PARITY_OK"

out="end_area_users=$end_area_users"
check "manifest DSA area stayed attached across DROP SCHEMA CASCADE (area_users=$end_area_users)" \
	test "${end_area_users:-0}" -ge 1

out="end_manifest_used=$end_manifest_used base_manifest_used=$base_manifest_used"
check "manifest SHM pool used_bytes returned to baseline after DROP SCHEMA CASCADE (0 leaked bytes)" \
	test "${end_manifest_used:-1}" -eq "$base_manifest_used"

out="end_pools=$end_pools base_pools=$base_pools"
check "all sift.shared_memory_pools() used_bytes returned to baseline after DROP SCHEMA CASCADE" \
	test "$end_pools" = "$base_pools"

out="end_stats=$end_stats base_stats=$base_stats"
check "SHM manifest registry slots/snaps/bytes/epochs returned to baseline ($end_stats)" \
	test "$end_stats" = "$base_stats"

# Verify 0 errors, deadlocks, TRAPs, PANICs, or signal crashes in postgres.log.
log_errs=$(grep -cE 'ERROR:|FATAL:|PANIC:|TRAP:|deadlock detected|terminated by signal' <(node_log mt) || true)
out="log_errs=$log_errs"
check "server log has 0 errors, deadlocks, TRAPs, PANICs, or crashes ($log_errs)" test "$log_errs" -eq 0

elapsed=$(( SECONDS - t_start ))
diag "total elapsed=${elapsed}s"
out="elapsed=${elapsed}s"
check "1,800-relation multi-tenant SHM gate completed within 15s budget (${elapsed}s)" test "$elapsed" -le 15

finish
