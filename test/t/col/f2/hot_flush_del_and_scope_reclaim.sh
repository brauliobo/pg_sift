#!/usr/bin/env bash
# Production-readiness TAP regression test (Format 2.0, <15s):
#   Part 1 - Hot sharded L0 flush + concurrent DELETE/UPDATE + sift.promote + kill -9 crash recovery:
#     Neutral facts(id, entity_id, metric, label) with sift_col and companion items USING sift_table,
#     configured with low l0_slab_flush_rows via sift.test_limits to force hot sharded L0 href/batch
#     slabs. Concurrent writers insert single rows and batches while another session executes
#     DELETE/UPDATE + sift.promote and live reads, then immediate SIGKILL of the postmaster and
#     children via crash() and WAL recovery. Verifies sift.check(..., true) = 0 and exact
#     differential parity (0 EXCEPT ALL diff vs PG SeqScan) immediately post-crash and after
#     post-crash promote + VACUUM (zero resurrected deletes, zero lost waiting pend_del chains).
#   Part 2 - Concurrent scoped readers (sift_f2_scope_layout / bridge) vs VACUUM
#     (compact + scope_refresh + relocate_tail + tail_shrink):
#     Neutral facts + entity_groups scoped sift_col index (track_changes = 'ctid'). Concurrent
#     REPEATABLE READ scoped aggregation readers run continuously while a writer loops
#     UPDATE/DELETE/INSERT + pair-journal edits + VACUUM facts. Verifies 0 XX002 / SIFT_PT_PARTHDR /
#     damage / quarantine errors in postgres.log and readers, 0 quarantined indexes,
#     sift.col_scope_verify() = 0 problems, exact differential parity vs PG SeqScan (0 EXCEPT ALL),
#     and bounded maintenance WAL across VACUUM / relocate_tail.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi

plan 14
node_init hfsc 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_parallel_workers_per_gather = 0
max_connections = 48"
node_start hfsc || bail "start failed"
D=$(dir hfsc)

psql_hfsc() {
	PGOPTIONS="-c client_min_messages=warning" psql -X -At -q -v ON_ERROR_STOP=1 \
		-h "$(node_sock hfsc)" -p "$(port hfsc)" -U postgres -d "$(node_db hfsc)" "$@"
}

# ============================================================================
# Shared setup & testing capability detection
# ============================================================================
psql_hfsc -c "CREATE EXTENSION pg_sift;" >/dev/null || bail "CREATE EXTENSION pg_sift failed"
TESTING=$(psql_hfsc -c "SELECT count(*) FROM pg_settings WHERE name = 'sift.test_limits';")
HAS_TEST_EXT=$(psql_hfsc -c "SELECT count(*) FROM pg_available_extensions WHERE name = 'pg_sift_test';")
if [[ $TESTING == 1 ]]; then
	psql_hfsc \
		-c "ALTER DATABASE postgres SET sift.test_limits = 'l0_slab_flush_rows=128';" \
		-c "CREATE FUNCTION l0_hot_dirs(regclass) RETURNS int4 LANGUAGE C STRICT AS 'pg_sift', 'sift_test_f2_l0_hot_dirs';" \
		>/dev/null || bail "test helper setup failed"
	if [[ $HAS_TEST_EXT == 1 ]]; then
		psql_hfsc -c "CREATE EXTENSION pg_sift_test;" >/dev/null || bail "pg_sift_test setup failed"
	fi
fi

psql_hfsc <<'SQL' >/dev/null || bail "Part 1 schema setup failed"
SET sift.test_create_format1 = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

CREATE FUNCTION _except_diff(a text[], b text[]) RETURNS bigint LANGUAGE sql AS $$
	SELECT (SELECT count(*) FROM (SELECT unnest(a) EXCEPT ALL SELECT unnest(b)) x)
	     + (SELECT count(*) FROM (SELECT unnest(b) EXCEPT ALL SELECT unnest(a)) y);
$$;

CREATE TABLE facts (
	id bigserial PRIMARY KEY,
	entity_id int NOT NULL,
	metric int NOT NULL,
	label text NOT NULL
) WITH (autovacuum_enabled = false);
CREATE INDEX facts_idx ON facts USING sift_col (id, entity_id, metric, label);

CREATE TABLE items (
	id bigserial PRIMARY KEY,
	entity_id int NOT NULL,
	metric int NOT NULL,
	label text NOT NULL
) USING sift_table WITH (autovacuum_enabled = false);

INSERT INTO facts (entity_id, metric, label)
SELECT 1 + (g % 32), (g * 13) % 500, 'seed_' || (g % 8)
FROM generate_series(1, 600) g;

INSERT INTO items (entity_id, metric, label)
SELECT 1 + (g % 32), (g * 13) % 500, 'seed_' || (g % 8)
FROM generate_series(1, 600) g;

SELECT sift.promote('facts_idx'), sift.promote('items');
SQL

# ============================================================================
# Part 1: Hot sharded L0 flush + concurrent DELETE/UPDATE + kill -9 crash
# ============================================================================
cat >"$D/p1_ins_single.sql" <<'SQL'
INSERT INTO facts (entity_id, metric, label) VALUES (1 + (:client_id % 32), 10 + (:client_id % 50), 's_' || (:client_id % 8));
INSERT INTO items (entity_id, metric, label) VALUES (1 + (:client_id % 32), 10 + (:client_id % 50), 's_' || (:client_id % 8));
SQL

cat >"$D/p1_ins_batch.sql" <<'SQL'
INSERT INTO facts (entity_id, metric, label)
SELECT 1 + ((g + :client_id) % 32), (g * 7) % 200, 'b_' || (g % 8)
FROM generate_series(1, 8) g;
INSERT INTO items (entity_id, metric, label)
SELECT 1 + ((g + :client_id) % 32), (g * 7) % 200, 'b_' || (g % 8)
FROM generate_series(1, 8) g;
SQL

pgbench_bg hfsc 8 30 -f "$D/p1_ins_single.sql@8" -f "$D/p1_ins_batch.sql@2"
writer_bench_pid=$PGBENCH_PID

HOT_COL=0
HOT_TBL=0
if [[ $TESTING == 1 ]]; then
	hot_reached() {
		local res hc ht
		res=$(psql_hfsc -c "SELECT l0_hot_dirs('facts_idx') || '|' || l0_hot_dirs('items');" 2>/dev/null) || return 1
		hc=${res%%|*}
		ht=${res#*|}
		(( ${hc:-0} > HOT_COL )) && HOT_COL=$hc
		(( ${ht:-0} > HOT_TBL )) && HOT_TBL=$ht
		(( HOT_COL >= 1 && HOT_TBL >= 1 ))
	}
	wait_for hot_reached 15 || true
	check "Part 1: concurrent writers promoted both facts_idx and items to hot sharded L0 dirs (col=$HOT_COL tbl=$HOT_TBL)" \
		test "$HOT_COL" -ge 1 -a "$HOT_TBL" -ge 1
else
	skip 1 "Part 1: l0_hot_dirs requires SIFT_TESTING build"
fi

# Concurrent deleter/updater/flusher + live reader while 10 hot writers stay active
: >"$D/p1_del.rounds"
(
	r=0
	while (( r < 40 )); do
		r=$((r + 1))
		psql_hfsc <<SQL >/dev/null 2>>"$D/p1_del.err" || exit 0
SET sift.test_create_format1 = off;
DELETE FROM facts
WHERE id > coalesce((SELECT max(id) - 600 FROM facts), 0)
  AND id % 5 = $((r % 5));
UPDATE facts SET metric = metric + 7, label = 'u_' || ($r % 8)
WHERE id > coalesce((SELECT max(id) - 600 FROM facts), 0)
  AND id % 7 = $((r % 7));
DELETE FROM items
WHERE id > coalesce((SELECT max(id) - 600 FROM items), 0)
  AND id % 5 = $((r % 5));
UPDATE items SET metric = metric + 7, label = 'u_' || ($r % 8)
WHERE id > coalesce((SELECT max(id) - 600 FROM items), 0)
  AND id % 7 = $((r % 7));
SELECT sift.promote('facts_idx'), sift.promote('items');
SELECT count(*), coalesce(sum(metric), 0) FROM facts;
SELECT count(*), coalesce(sum(metric), 0) FROM items;
SQL
		echo "$r" >>"$D/p1_del.rounds"
		if [[ $TESTING == 1 ]]; then
			res=$(psql_hfsc -c "SELECT l0_hot_dirs('facts_idx') || '|' || l0_hot_dirs('items');" 2>/dev/null || true)
			[[ -n $res ]] && echo "$res" >>"$D/p1_hot.obs"
		fi
	done
) &
p1_del_pid=$!

wait_for "[[ \$(wc -l < '$D/p1_del.rounds') -ge 2 ]]" 15 || true
p1_rounds=$(wc -l <"$D/p1_del.rounds" | tr -d ' ')
diag "Part 1 pre-crash (${SECONDS}s): del_flush_rounds=$p1_rounds hot_col=$HOT_COL hot_tbl=$HOT_TBL"
check "Part 1: concurrent DELETE/UPDATE + sift.promote rounds ran under hot writers (rounds=$p1_rounds)" \
	test "${p1_rounds:-0}" -ge 2

# Immediate SIGKILL crash of ONLY this node's postmaster (from postmaster.pid) + children
crash hfsc
kill "$writer_bench_pid" "$p1_del_pid" 2>/dev/null || true
wait "$writer_bench_pid" 2>/dev/null || true
wait "$p1_del_pid" 2>/dev/null || true

node_start hfsc || bail "Part 1: WAL recovery restart after SIGKILL failed"

p1_parity_check() {
	psql_hfsc <<'SQL'
SET max_parallel_workers_per_gather = 0;
SET jit = off;
BEGIN ISOLATION LEVEL REPEATABLE READ;
DO $$
DECLARE
	a_f_agg text[]; b_f_agg text[];
	a_f_col text[]; b_f_rows text[];
	a_i_agg text[]; b_i_agg text[];
	d_f_agg bigint; d_f_col bigint; d_i_agg bigint;
	n_facts bigint; n_items bigint;
BEGIN
	SET LOCAL sift.enable_agg = on;
	SET LOCAL sift.enable_col_scan = on;
	EXECUTE 'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (SELECT entity_id, label, count(*), sum(metric), min(id), max(id) FROM facts GROUP BY 1, 2) r' INTO a_f_agg;
	EXECUTE 'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (SELECT entity_id, label, count(*), sum(metric), min(id), max(id) FROM items GROUP BY 1, 2) r' INTO a_i_agg;

	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_col_scan = on;
	SET LOCAL enable_seqscan = off;
	SET LOCAL enable_bitmapscan = off;
	EXECUTE 'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (SELECT id, entity_id, metric, label FROM facts WHERE id > 0) r' INTO a_f_col;

	SET LOCAL enable_seqscan = on;
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_col_scan = off;
	SET LOCAL enable_indexscan = off;
	SET LOCAL enable_bitmapscan = off;
	SET LOCAL enable_indexonlyscan = off;
	EXECUTE 'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (SELECT entity_id, label, count(*), sum(metric), min(id), max(id) FROM facts GROUP BY 1, 2) r' INTO b_f_agg;
	EXECUTE 'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (SELECT id, entity_id, metric, label FROM facts WHERE id > 0) r' INTO b_f_rows;
	EXECUTE 'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (SELECT entity_id, label, count(*), sum(metric), min(id), max(id) FROM items GROUP BY 1, 2) r' INTO b_i_agg;

	d_f_agg := _except_diff(a_f_agg, b_f_agg);
	d_f_col := _except_diff(a_f_col, b_f_rows);
	d_i_agg := _except_diff(a_i_agg, b_i_agg);
	SELECT count(*) INTO n_facts FROM facts;
	SELECT count(*) INTO n_items FROM items;

	CREATE TEMP TABLE _p1_par ON COMMIT DROP AS
	SELECT d_f_agg, d_f_col, d_i_agg, n_facts, n_items;
END $$;
SELECT d_f_agg || '|' || d_f_col || '|' || d_i_agg || '|' || n_facts || '|' || n_items FROM _p1_par;
COMMIT;
SQL
}

p1_chk_f=$(psql_hfsc -c "SELECT count(*) FROM sift.check('facts_idx', true);")
p1_chk_i=$(psql_hfsc -c "SELECT count(*) FROM sift.check('items', true);")
p1_par=$(p1_parity_check | tail -n 1)
IFS='|' read -r df_agg df_col di_agg nf ni <<<"$p1_par"
diag "Part 1 post-crash: check=(facts:$p1_chk_f items:$p1_chk_i) diff=(f_agg:$df_agg f_col:$df_col i_agg:$di_agg) rows=(facts:$nf items:$ni)"

check "Part 1 post-crash: sift.check('facts_idx', true) = 0 and sift.check('items', true) = 0" \
	test "$p1_chk_f" = "0" -a "$p1_chk_i" = "0"
check "Part 1 post-crash: 0 EXCEPT ALL diff vs PG SeqScan on facts and items ($p1_par)" \
	test "${df_agg:-9}" = "0" -a "${df_col:-9}" = "0" -a "${di_agg:-9}" = "0" -a "${nf:-0}" -gt 0 -a "${ni:-0}" -gt 0

# Post-crash promote + VACUUM must drain any surviving waiting pend_del chains without resurrecting deletes
psql_hfsc \
	-c "SELECT sift.promote('facts_idx'), sift.promote('items');" \
	-c "VACUUM facts;" \
	-c "VACUUM items;" >/dev/null || bail "Part 1 post-crash promote/VACUUM failed"

p1_chk_f2=$(psql_hfsc -c "SELECT count(*) FROM sift.check('facts_idx', true);")
p1_chk_i2=$(psql_hfsc -c "SELECT count(*) FROM sift.check('items', true);")
p1_par2=$(p1_parity_check | tail -n 1)
IFS='|' read -r df_agg2 df_col2 di_agg2 nf2 ni2 <<<"$p1_par2"
diag "Part 1 post-VACUUM: check=(facts:$p1_chk_f2 items:$p1_chk_i2) diff=(f_agg:$df_agg2 f_col:$df_col2 i_agg:$di_agg2) rows=(facts:$nf2 items:$ni2)"

check "Part 1 post-VACUUM: sift.check = 0 and 0 EXCEPT ALL diff on facts and items ($p1_par2)" \
	test "$p1_chk_f2" = "0" -a "$p1_chk_i2" = "0" \
	  -a "${df_agg2:-9}" = "0" -a "${df_col2:-9}" = "0" -a "${di_agg2:-9}" = "0"

# ============================================================================
# Part 2: Concurrent scoped readers vs VACUUM (compact + scope_refresh +
#         relocate_tail + tail_shrink)
# ============================================================================
if [[ $TESTING == 1 ]]; then
	psql_hfsc -c "ALTER DATABASE postgres RESET sift.test_limits;" >/dev/null || bail "reset test_limits failed"
fi

psql_hfsc <<'SQL' >/dev/null || bail "Part 2 schema setup failed"
SET sift.test_create_format1 = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;

DROP TABLE facts, items;

CREATE TABLE entity_groups (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);

INSERT INTO entity_groups
SELECT e, 1 + ((e - 1) % 12) FROM generate_series(1, 240) e
UNION
SELECT e, 1 + (e % 12) FROM generate_series(1, 240) e WHERE e % 4 = 0;

CREATE INDEX entity_groups_journal ON entity_groups USING sift_col (entity_id, group_id)
	WITH (track_changes = 'ctid');

CREATE TABLE facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date timestamptz NOT NULL,
	metric int NOT NULL,
	label text NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT i,
       1 + ((i - 1) % 240),
       timestamptz '2026-01-01 00:00:00+00' + (i % 90) * interval '1 day',
       (i * 13) % 500 + 1,
       md5(i::text) || md5((i * 7)::text)
FROM generate_series(1, 12000) i;

CREATE INDEX facts_scoped_idx ON facts USING sift_col (id, entity_id, event_date, metric, label)
	WITH (key_order = 'entity_id, event_date',
	      scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)',
	      track_changes = 'ctid');

VACUUM (FREEZE, ANALYZE) facts, entity_groups;

CREATE TABLE _p2_reader_stats (
	rid int PRIMARY KEY,
	iters int NOT NULL,
	scope_hits int NOT NULL,
	parity_errs int NOT NULL,
	verify_errs int NOT NULL
);

CREATE PROCEDURE p2_scoped_reader(rid int) LANGUAGE plpgsql AS $$
DECLARE
	iter int := 0;
	t_end timestamptz := clock_timestamp() + interval '20 seconds';
	scope_hits int := 0;
	parity_errs int := 0;
	verify_errs int := 0;
	gid int;
	q_one text;
	q_multi text;
	j jsonb;
	a1 text[]; b1 text[];
	a2 text[]; b2 text[];
	vbad bigint;
BEGIN
	WHILE iter < 6 OR (clock_timestamp() < t_end AND to_regclass('public._stop_p2') IS NULL) LOOP
		COMMIT;
		SET TRANSACTION ISOLATION LEVEL REPEATABLE READ;
		SET LOCAL max_parallel_workers_per_gather = 0;
		SET LOCAL jit = off;
		SET LOCAL sift.enable_agg = on;
		SET LOCAL sift.enable_col_scan = on;

		gid := 1 + ((iter + rid) % 12);
		q_one := format(
			'SELECT count(*) AS n, coalesce(sum(f.metric), 0) AS s FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = %s',
			gid);
		q_multi := format(
			'SELECT g.group_id, count(*) AS n, coalesce(sum(f.metric), 0) AS s FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id IN (%s, %s, %s) GROUP BY 1',
			gid, 1 + (gid % 12), 1 + ((gid + 1) % 12));

		EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q_one INTO j;
		IF jsonb_path_exists(j, '$.**."Custom Plan Provider" ? (@ == "Sift Scope Summary" || @ == "Sift Scope Scan")') THEN
			scope_hits := scope_hits + 1;
		END IF;

		EXECUTE 'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (' || q_one || ') r' INTO a1;
		EXECUTE 'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (' || q_multi || ') r' INTO a2;

		SET LOCAL sift.enable_agg = off;
		SET LOCAL sift.enable_col_scan = off;
		SET LOCAL enable_indexscan = off;
		SET LOCAL enable_bitmapscan = off;
		SET LOCAL enable_indexonlyscan = off;

		EXECUTE 'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (' || q_one || ') r' INTO b1;
		EXECUTE 'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (' || q_multi || ') r' INTO b2;

		IF _except_diff(a1, b1) <> 0 OR _except_diff(a2, b2) <> 0 THEN
			parity_errs := parity_errs + 1;
		END IF;

		IF iter % 3 = 0 THEN
			SET LOCAL sift.enable_agg = on;
			SET LOCAL enable_indexscan = on;
			SET LOCAL enable_bitmapscan = on;
			SET LOCAL enable_indexonlyscan = on;
			SELECT count(*) INTO vbad
			FROM sift.col_scope_verify('facts_scoped_idx', 3)
			WHERE problem = 'differs';
			IF vbad > 0 THEN
				verify_errs := verify_errs + vbad::int;
			END IF;
		END IF;

		iter := iter + 1;
	END LOOP;
	COMMIT;
	INSERT INTO _p2_reader_stats VALUES (rid, iter, scope_hits, parity_errs, verify_errs);
	COMMIT;
END $$;
SQL

p2_base_plan=$(psql_hfsc <<'SQL'
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.enable_agg = on;
BEGIN;
DO $$
DECLARE
	j jsonb;
	prov text;
	src text;
	fb text;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' ||
	        'SELECT count(*), coalesce(sum(f.metric), 0) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 1'
	INTO j;
	prov := coalesce(jsonb_path_query_first(j, '$.**."Custom Plan Provider"') #>> '{}', 'none');
	src := coalesce(jsonb_path_query_first(j, '$.**."Scope Source"') #>> '{}', 'none');
	fb := coalesce(jsonb_path_query_first(j, '$.**."Scope Fallback"') #>> '{}', 'none');
	CREATE TEMP TABLE _bp ON COMMIT DROP AS SELECT prov || '|' || src || '|' || fb AS line;
END $$;
SELECT line FROM _bp;
COMMIT;
SQL
)
p2_base_plan=$(tail -n 1 <<<"$p2_base_plan")
diag "Part 2 baseline plan (${SECONDS}s): $p2_base_plan"
check "Part 2: baseline Sift Scope Summary fires without fallback ($p2_base_plan)" \
	test "$p2_base_plan" = "Sift Scope Summary|Stored summary|none"

p2_size_before=$(psql_hfsc -c "SELECT pg_relation_size('facts_scoped_idx');")

# Launch 2 concurrent REPEATABLE READ scoped readers
p2_rpids=()
for rid in 1 2; do
	psql_hfsc -c "CALL p2_scoped_reader($rid);" >"$D/p2_r${rid}.out" 2>"$D/p2_r${rid}.err" &
	p2_rpids+=($!)
done

# Concurrent writer looping UPDATE/DELETE/INSERT + pair edits + VACUUM facts (compact + scope_refresh + relocate_tail + tail_shrink)
{
	cat <<'SQL'
\set ON_ERROR_STOP on
CREATE TABLE _p2_wal (round int PRIMARY KEY, maint_wal_bytes bigint NOT NULL, rel_bytes bigint NOT NULL);
SQL
	for r in 1 2 3 4; do
		upd_lo=$(( (r - 1) * 1000 + 1 ))
		upd_hi=$(( (r - 1) * 1000 + 600 ))
		del_lo=$(( 5000 + (r - 1) * 1600 + 1 ))
		del_hi=$(( 5000 + (r - 1) * 1600 + 1450 ))
		ins_base=$(( 30000 + r * 1000 ))
		cat <<SQL
BEGIN;
UPDATE facts
SET metric = metric + 17,
    label = md5((id + $((r * 31)))::text) || md5((id * 5 + $r)::text)
WHERE id BETWEEN $upd_lo AND $upd_hi;
DELETE FROM facts WHERE id BETWEEN $del_lo AND $del_hi;
INSERT INTO facts
SELECT $ins_base + g,
       1 + ((g * 11 + $r) % 240),
       timestamptz '2026-04-01 00:00:00+00' + (($((r * 10)) + g) % 60) * interval '1 day',
       100 + ((g * 19 + $r) % 400),
       md5(($ins_base + g)::text) || md5((g * 3)::text)
FROM generate_series(1, 200) g;
SQL
		if (( r % 2 == 1 )); then
			echo "INSERT INTO entity_groups VALUES ($((240 + r)), $((1 + (r % 12)))) ON CONFLICT DO NOTHING;"
		else
			echo "DELETE FROM entity_groups WHERE entity_id = $((240 + r - 1));"
		fi
		cat <<SQL
COMMIT;
SELECT pg_current_wal_insert_lsn() AS lsn0 \gset
VACUUM facts;
INSERT INTO _p2_wal
VALUES ($r, pg_wal_lsn_diff(pg_current_wal_insert_lsn(), :'lsn0'::pg_lsn)::bigint, pg_relation_size('facts_scoped_idx'));
SQL
	done
	cat <<'SQL'
CREATE TABLE _stop_p2 (x int);
SELECT 'p2_writer_done';
SQL
} | psql_hfsc >"$D/p2_writer.out" 2>"$D/p2_writer.err" &
p2_wpid=$!

wait "$p2_wpid"; p2_wrc=$?
p2_rerrs=0
for i in 0 1; do
	wait "${p2_rpids[i]}" || p2_rerrs=$((p2_rerrs + 1))
done

[[ $p2_wrc -eq 0 ]] || diag "Part 2 writer err: $(cat "$D/p2_writer.err")"
for rid in 1 2; do
	[[ ! -s "$D/p2_r${rid}.err" ]] || diag "Part 2 reader $rid err: $(cat "$D/p2_r${rid}.err")"
done

# Final quiet VACUUM passes to let relocate_tail + tail_shrink reclaim retired extents with no reader AccessShareLock
p2_lsn_f0=$(psql_hfsc -c "SELECT pg_current_wal_insert_lsn();")
psql_hfsc -c "VACUUM facts;" -c "VACUUM facts;" >/dev/null || bail "Part 2 final VACUUM failed"
p2_lsn_f1=$(psql_hfsc -c "SELECT pg_current_wal_insert_lsn();")
p2_final_wal=$(psql_hfsc -c "SELECT pg_wal_lsn_diff('$p2_lsn_f1', '$p2_lsn_f0')::bigint;")
p2_size_after=$(psql_hfsc -c "SELECT pg_relation_size('facts_scoped_idx');")

p2_rsum=$(psql_hfsc -c "SELECT count(*) || '|' || coalesce(sum(iters),0) || '|' || coalesce(sum(scope_hits),0) || '|' || coalesce(sum(parity_errs),0) || '|' || coalesce(sum(verify_errs),0) FROM _p2_reader_stats;")
IFS='|' read -r r_done r_iters r_shits r_perrs r_verrs <<<"$p2_rsum"
p2_wal_sum=$(psql_hfsc -c "SELECT coalesce(sum(maint_wal_bytes), 0) || '|' || coalesce(max(maint_wal_bytes), 0) FROM _p2_wal;")
IFS='|' read -r maint_wal_total maint_wal_max <<<"$p2_wal_sum"
maint_wal_total=$((maint_wal_total + p2_final_wal))

diag "Part 2 readers: done=$r_done iters=$r_iters scope_hits=$r_shits parity_errs=$r_perrs verify_errs=$r_verrs writer_rc=$p2_wrc reader_errs=$p2_rerrs"
diag "Part 2 maint WAL: total=${maint_wal_total}B max_round=${maint_wal_max}B final_vac=${p2_final_wal}B rel_size=${p2_size_before}B->${p2_size_after}B"

check "Part 2: concurrent UPDATE/DELETE + VACUUM writer completed cleanly (rc=$p2_wrc)" \
	test "$p2_wrc" -eq 0 -a "$(tail -n 1 "$D/p2_writer.out")" = "p2_writer_done"
check "Part 2: concurrent scoped readers completed with 0 errors and 0 parity mismatches ($p2_rsum)" \
	test "$p2_rerrs" -eq 0 -a "${r_done:-0}" -eq 2 -a "${r_iters:-0}" -ge 12 \
	  -a "${r_perrs:-9}" -eq 0 -a "${r_verrs:-9}" -eq 0
check "Part 2: concurrent scoped readers actively hit Sift Scope Summary/Scan (hits=${r_shits:-0})" \
	test "${r_shits:-0}" -gt 0

# Log scan: 0 XX002 / SIFT_PT_PARTHDR / damage / quarantine / TRAP / PANIC
log_bad=$(grep -cE 'XX002|SIFT_PT_PARTHDR|is damaged|is corrupted|quarantin|TRAP:|PANIC:|terminated by signal' <(node_log hfsc) || true)
reader_bad=$(cat "$D/p2_r1.err" "$D/p2_r2.err" "$D/p2_writer.err" 2>/dev/null | grep -cE 'XX002|SIFT_PT_PARTHDR|ERROR:|FATAL:' || true)
if (( log_bad > 0 )); then
	diag "matching log lines: $(grep -E 'XX002|SIFT_PT_PARTHDR|is damaged|is corrupted|quarantin|TRAP:|PANIC:|terminated by signal' <(node_log hfsc) | head -n 10)"
fi
check "Part 2: 0 XX002 / SIFT_PT_PARTHDR / damage / quarantine / crash errors in log and readers (log=$log_bad readers=$reader_bad)" \
	test "$log_bad" -eq 0 -a "$reader_bad" -eq 0

p2_chk=$(psql_hfsc -c "SELECT count(*) FROM sift.check('facts_scoped_idx', true);")
check "Part 2: sift.check('facts_scoped_idx', true) = 0 (got $p2_chk)" \
	test "$p2_chk" = "0"

p2_verify=$(psql_hfsc -c "SELECT count(*) FROM sift.col_scope_verify('facts_scoped_idx', 12);")
check "Part 2: sift.col_scope_verify('facts_scoped_idx', 12) reports 0 problems (got $p2_verify)" \
	test "$p2_verify" = "0"

p2_final_par=$(psql_hfsc <<'SQL'
SET max_parallel_workers_per_gather = 0;
SET jit = off;
BEGIN ISOLATION LEVEL REPEATABLE READ;
DO $$
DECLARE
	a text[]; b text[];
	q text := 'SELECT g.group_id, count(*) AS n, coalesce(sum(f.metric), 0) AS s, min(f.id) AS lo, max(f.id) AS hi FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id GROUP BY 1';
BEGIN
	SET LOCAL sift.enable_agg = on;
	SET LOCAL sift.enable_col_scan = on;
	EXECUTE 'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_col_scan = off;
	SET LOCAL enable_indexscan = off;
	SET LOCAL enable_bitmapscan = off;
	SET LOCAL enable_indexonlyscan = off;
	EXECUTE 'SELECT coalesce(array_agg(r::text), ARRAY[]::text[]) FROM (' || q || ') r' INTO b;
	CREATE TEMP TABLE _p2_par ON COMMIT DROP AS SELECT _except_diff(a, b) AS diff, coalesce(array_length(b, 1), 0) AS ngroups;
END $$;
SELECT diff || '|' || ngroups FROM _p2_par;
COMMIT;
SQL
)
p2_final_par=$(tail -n 1 <<<"$p2_final_par")
IFS='|' read -r p2_diff p2_ngroups <<<"$p2_final_par"
check "Part 2: post-VACUUM exact differential parity vs PG SeqScan (diff=${p2_diff:-9} groups=${p2_ngroups:-0})" \
	test "${p2_diff:-9}" = "0" -a "${p2_ngroups:-0}" -ge 12

p2_f2_chk="ok"
p2_f2_ok=1
if [[ $TESTING == 1 && $HAS_TEST_EXT == 1 ]]; then
	p2_f2_chk=$(psql_hfsc -c "SELECT sift._test_f2_check('facts_scoped_idx');")
	diag "Part 2 _test_f2_check: $p2_f2_chk"
	[[ $p2_f2_chk == *"quarantined=0/0"* ]] || p2_f2_ok=0
fi
check "Part 2: VACUUM/relocate_tail WAL bounded (${maint_wal_total}B < 128MB) and index healthy" \
	test "$maint_wal_total" -gt 0 -a "$maint_wal_total" -lt $((128 * 1024 * 1024)) -a "$p2_f2_ok" -eq 1

diag "total elapsed: ${SECONDS}s"
finish
