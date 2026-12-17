#!/usr/bin/env bash
# Fast regression gate covering:
#   1. In-transaction schema evolution (INSERT -> ADD COLUMN DEFAULT -> INSERT -> DROP COLUMN -> INSERT -> COMMIT)
#      on both sift_table and sift_col: stage flushes under the old spec and recreates cleanly, with exact
#      EXCEPT ALL parity vs PG SeqScan and clean sift.check.
#   2. BM25 flush_stage savepoint rollback across tail split: after WAL-logging the tail-page prefix,
#      an error during sift_lane_link rolls back to the savepoint without double-flushing already-logged docs;
#      remaining docs commit cleanly with exact BM25 parity, 0 duplicate postings, and clean sift.check.
#   3. Burst-write L0 compaction drain under an unsettled delete: while an open snapshot pins a young L0
#      part's delete above horizon, bursting > SIFT_COMPACT_L0_FANOUT clean L0 flushes drains L0 without
#      starvation while preserving the unsettled DV (either at L0 via settled selection or losslessly
#      remapped onto L1+), with exact MVCC parity for pinned and current snapshots and after commit.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 15
node_init b2 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.maintenance_naptime = 200
max_worker_processes = 8
shared_buffers = 64MB"
node_start b2 || bail "start failed"
LOG=$(dir b2)/postgres.log

sql b2 "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

# ============================================================================
# Part 1: In-transaction schema evolution (sift_table + sift_col)
# ============================================================================
sql b2 <<'SQL' >/dev/null || bail "part 1 setup/txn failed"
CREATE TABLE facts_tbl (
	id int,
	entity_id int,
	event_date date,
	val int
) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('facts_tbl', 'key_order', 'entity_id, event_date');

CREATE TABLE facts_tbl_ref (
	id int,
	entity_id int,
	event_date date,
	val int
) WITH (autovacuum_enabled = false);

CREATE TABLE facts_col (
	id int,
	entity_id int,
	event_date date,
	val int
) WITH (autovacuum_enabled = false);
CREATE INDEX facts_col_idx ON facts_col USING sift_col (id, entity_id, event_date)
	WITH (key_order = 'entity_id, event_date');

BEGIN;
INSERT INTO facts_tbl
	SELECT g, 1 + (g % 10), date '2025-01-01' + (g % 30), g * 10
	FROM generate_series(1, 200) g;
INSERT INTO facts_tbl_ref
	SELECT g, 1 + (g % 10), date '2025-01-01' + (g % 30), g * 10
	FROM generate_series(1, 200) g;
INSERT INTO facts_col
	SELECT g, 1 + (g % 10), date '2025-01-01' + (g % 30), g * 10
	FROM generate_series(1, 200) g;

ALTER TABLE facts_tbl ADD COLUMN extra int DEFAULT 7;
ALTER TABLE facts_tbl_ref ADD COLUMN extra int DEFAULT 7;
ALTER TABLE facts_col ADD COLUMN extra int DEFAULT 7;

INSERT INTO facts_tbl
	SELECT g, 1 + (g % 10), date '2025-01-01' + (g % 30), g * 10, g + 100
	FROM generate_series(201, 400) g;
INSERT INTO facts_tbl_ref
	SELECT g, 1 + (g % 10), date '2025-01-01' + (g % 30), g * 10, g + 100
	FROM generate_series(201, 400) g;
INSERT INTO facts_col
	SELECT g, 1 + (g % 10), date '2025-01-01' + (g % 30), g * 10, g + 100
	FROM generate_series(201, 400) g;

ALTER TABLE facts_tbl DROP COLUMN val;
ALTER TABLE facts_tbl_ref DROP COLUMN val;
ALTER TABLE facts_col DROP COLUMN val;

INSERT INTO facts_tbl
	SELECT g, 1 + (g % 10), date '2025-01-01' + (g % 30), g + 200
	FROM generate_series(401, 600) g;
INSERT INTO facts_tbl_ref
	SELECT g, 1 + (g % 10), date '2025-01-01' + (g % 30), g + 200
	FROM generate_series(401, 600) g;
INSERT INTO facts_col
	SELECT g, 1 + (g % 10), date '2025-01-01' + (g % 30), g + 200
	FROM generate_series(401, 600) g;
COMMIT;
SQL

tbl_diff=$(sql b2 "
	SELECT count(*) FROM (
		(SELECT id, entity_id, event_date, extra FROM facts_tbl
		 EXCEPT ALL
		 SELECT id, entity_id, event_date, extra FROM facts_tbl_ref)
		UNION ALL
		(SELECT id, entity_id, event_date, extra FROM facts_tbl_ref
		 EXCEPT ALL
		 SELECT id, entity_id, event_date, extra FROM facts_tbl)
	) d")
check "in-txn schema evolution: sift_table EXCEPT ALL parity vs heap reference ($tbl_diff diffs)" test "$tbl_diff" -eq 0

col_diff=$(sql b2 "
	CREATE TEMP TABLE _col_on AS
		SELECT id, entity_id, event_date FROM facts_col WHERE entity_id >= 1;
	SET LOCAL sift.enable_col_scan = off;
	CREATE TEMP TABLE _col_off AS
		SELECT id, entity_id, event_date FROM facts_col WHERE entity_id >= 1;
	SELECT count(*) FROM (
		(SELECT * FROM _col_on EXCEPT ALL SELECT * FROM _col_off)
		UNION ALL
		(SELECT * FROM _col_off EXCEPT ALL SELECT * FROM _col_on)
	) d" | tail -n 1)
check "in-txn schema evolution: sift_col EXCEPT ALL parity vs SeqScan ($col_diff diffs)" test "$col_diff" -eq 0

schema_check=$(sql b2 "
	SELECT (SELECT count(*) FROM sift.check('facts_tbl'::regclass, true))
	     + (SELECT count(*) FROM sift.check('facts_col_idx'::regclass, true))")
check "in-txn schema evolution: sift.check clean on both sift_table and sift_col" test "$schema_check" -eq 0

# ============================================================================
# Part 2: BM25 flush_stage savepoint rollback across tail split
# ============================================================================
wbuf_out=$(sql b2 <<'SQL' || bail "part 2 bm25 savepoint test failed"
CREATE TABLE docs (
	id int PRIMARY KEY,
	body text NOT NULL
) WITH (autovacuum_enabled = false);
CREATE INDEX docs_idx ON docs USING sift (body);

CREATE TABLE docs_fail_log (hit int);

CREATE FUNCTION docs_before_row() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
	blks text;
	dummy text;
BEGIN
	IF NEW.id = 95 THEN
		blks := current_setting('sift_test.blks');
		BEGIN
			-- Simple expression sets GUC without running ExecutorRun / flush_all().
			dummy := set_config('sift.test_disk_blocks', blks, true);
			-- Query enters stage_run -> flush_all() -> flush_stage() while rows 81..94 sit in STAGE_PAGE(s):
			-- tail-page prefix is WAL-logged and trimmed; sift_lane_link hits disk_full.
			PERFORM count(*) FROM docs_fail_log;
		EXCEPTION WHEN disk_full THEN
			-- Subxact abort reverted sift.test_disk_blocks back to 0; remaining docs flush cleanly.
			INSERT INTO docs_fail_log VALUES (1);
		END;
	END IF;
	RETURN NEW;
END;
$$;
CREATE TRIGGER docs_trig BEFORE INSERT ON docs
	FOR EACH ROW EXECUTE FUNCTION docs_before_row();

-- Seed 9 docs (~3.9 KB) so this backend's lane tail page is roughly half full (~3.1 KB free).
INSERT INTO docs
	SELECT g, 'seeddoc ' || (SELECT string_agg('seed' || lpad(g::text, 3, '0') || 'w' || lpad(k::text, 2, '0'), ' ') FROM generate_series(1, 25) k)
	FROM generate_series(1, 9) g;

SELECT set_config('sift_test.blks', (pg_relation_size('docs_idx') / 8192)::text, false);

-- Stage rows 81..94 (~6.0 KB, fits STAGE_PAGE but overflows remaining tail room -> splits across tail + new page),
-- then row 95 triggers the BEFORE INSERT subtransaction flush + disk_full rollback across the tail split.
INSERT INTO docs
	SELECT g, 'wbufprobe ' || (SELECT string_agg('tok' || lpad(g::text, 3, '0') || 'w' || lpad(k::text, 2, '0'), ' ') FROM generate_series(1, 25) k)
	FROM generate_series(81, 95) g;

SELECT (SELECT count(*) FROM docs_fail_log)
	|| '|' || ((pg_relation_size('docs_idx') / 8192) > current_setting('sift_test.blks')::int)::text;
SQL
)
wbuf_line=$(tail -n 1 <<<"$wbuf_out")
check "BM25 savepoint rollback: tail-split link fault caught and page linked cleanly ($wbuf_line)" test "$wbuf_line" = "1|true"

bm25_parity=$(sql b2 "
	SET enable_seqscan = off;
	CREATE TEMP TABLE _bm25_ids AS
		SELECT id FROM docs WHERE body @@> 'wbufprobe' ORDER BY sift.score(ctid) DESC LIMIT 100;
	SET enable_seqscan = on;
	CREATE TEMP TABLE _seq_ids AS
		SELECT id FROM docs WHERE body LIKE '%wbufprobe%';
	SELECT (SELECT count(*) FROM _bm25_ids)
		|| '|' || (SELECT count(DISTINCT id) FROM _bm25_ids)
		|| '|' || (SELECT count(*) FROM (
			(SELECT id FROM _bm25_ids EXCEPT ALL SELECT id FROM _seq_ids)
			UNION ALL
			(SELECT id FROM _seq_ids EXCEPT ALL SELECT id FROM _bm25_ids)
		) d)" | tail -n 1)
check "BM25 savepoint rollback: exact hit count, 0 duplicates, EXCEPT ALL parity vs SeqScan ($bm25_parity)" test "$bm25_parity" = "15|15|0"

bm25_unique_hits=$(sql b2 "
	SET enable_seqscan = off;
	SELECT count(*) FROM generate_series(81, 95) g
	WHERE (SELECT count(*) FROM docs WHERE body @@> ('tok' || lpad(g::text, 3, '0') || 'w01')) = 1" | tail -n 1)
check "BM25 savepoint rollback: every staged doc 81..95 indexed exactly once ($bm25_unique_hits/15)" test "$bm25_unique_hits" -eq 15

bm25_check=$(sql b2 "
	SELECT (SELECT count(*) FROM sift.check('docs_idx'::regclass, true))
	     + (SELECT CASE WHEN sift.merge('docs_idx'::regclass, true) >= 0 THEN 0 ELSE 1 END)
	     + (SELECT count(*) FROM sift.check('docs_idx'::regclass, true))")
check "BM25 savepoint rollback: sift.check clean before and after merge" test "$bm25_check" -eq 0

bm25_post_merge=$(sql b2 "
	SET enable_seqscan = off;
	SELECT count(*) FROM docs WHERE body @@> 'wbufprobe'" | tail -n 1)
check "BM25 savepoint rollback: exact doc count after merge ($bm25_post_merge)" test "$bm25_post_merge" -eq 15

# ============================================================================
# Part 3: Burst-write L0 compaction drain under unsettled delete
# ============================================================================
sql b2 <<'SQL' >/dev/null || bail "part 3 setup failed"
CREATE TABLE facts_drain (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	val int NOT NULL
) WITH (autovacuum_enabled = false);
CREATE INDEX facts_drain_idx ON facts_drain USING sift_col (id, entity_id, event_date, val)
	WITH (key_order = 'entity_id, event_date');

INSERT INTO facts_drain
	SELECT g, 1 + (g % 20), date '2025-01-01' + (g % 10), g
	FROM generate_series(1, 300) g;
SELECT sift._test_f2_slab_flush('facts_drain_idx'::regclass, 1::int8, NULL::int8);
SQL

# Hold an open REPEATABLE READ snapshot so deletes on the young L0 part stay unsettled above horizon.
sess_open b2 holder
sess_say holder "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM facts_drain; SELECT 'held';"
wait_for "grep -q held $(dir b2)/holder.out" 20 || bail "holder did not start"

sql b2 "DELETE FROM facts_drain WHERE id <= 100" >/dev/null || bail "unsettled delete failed"
wait_for "[[ \$(sql b2 \"SELECT count(*) FROM sift._test_f2_parts('facts_drain_idx'::regclass, 1::int8, NULL::int8) WHERE level = 0 AND has_dv\") == 1 ]]" 20 \
	|| bail "young L0 part did not receive DV"

# Burst 10 (> SIFT_COMPACT_L0_FANOUT = 6) clean L0 flushes while holder keeps the delete unsettled.
for batch in $(seq 1 10); do
	lo=$((batch * 1000 + 1))
	hi=$((batch * 1000 + 200))
	sql b2 "INSERT INTO facts_drain SELECT g, 1 + (g % 20), date '2025-02-01' + (g % 10), g FROM generate_series($lo, $hi) g" \
		"SELECT sift._test_f2_slab_flush('facts_drain_idx'::regclass, 1::int8, NULL::int8)" >/dev/null || bail "burst batch $batch failed"
done

wait_for "[[ \$(sql b2 \"SELECT l0_parts <= 6 AND nparts > l0_parts FROM sift._test_f2_partitions('facts_drain_idx'::regclass)\") == t ]]" 20 \
	|| bail "clean L0 parts starved and did not drain"

drain_state=$(sql b2 "
	SELECT (SELECT l0_parts FROM sift._test_f2_partitions('facts_drain_idx'::regclass))
		|| '|' || (SELECT count(*) FROM sift._test_f2_parts('facts_drain_idx'::regclass, 1::int8, NULL::int8) WHERE has_dv)
		|| '|' || (SELECT coalesce(sum(ndead), 0) FROM sift._test_f2_parts('facts_drain_idx'::regclass, 1::int8, NULL::int8) WHERE has_dv)
		|| '|' || (SELECT count(*) FROM sift._test_f2_parts('facts_drain_idx'::regclass, 1::int8, NULL::int8) WHERE level > 0)
		|| '|' || (SELECT maint_failures FROM sift.status('facts_drain_idx'))")
diag "L0 drain under unsettled delete: l0|dv_parts|dv_dead|l1_plus|fails = $drain_state"
IFS='|' read -r l0_cnt dv_parts dv_dead l1_cnt drain_fails <<<"$drain_state"
check "L0 burst drain: bounded L0 count ($l0_cnt <= 6) and L1+ parts created ($l1_cnt >= 1)" test "$l0_cnt" -le 6 -a "$l1_cnt" -ge 1
check "L0 burst drain: unsettled DV preserved ($dv_parts == 1, $dv_dead == 100 dead) with 0 maint failures ($drain_fails)" test "$dv_parts" -eq 1 -a "$dv_dead" -eq 100 -a "$drain_fails" -eq 0

# Pinned REPEATABLE READ snapshot must still see all 300 initial rows (deleted rows not dropped or settled early).
sess_say holder "SET LOCAL enable_seqscan = off; SELECT 'holder_col=' || count(*) FROM facts_drain WHERE entity_id >= 1; SET LOCAL enable_seqscan = on; SET LOCAL sift.enable_col_scan = off; SELECT 'holder_seq=' || count(*) FROM facts_drain WHERE entity_id >= 1; SELECT 'holder_checked';"
wait_for "grep -q holder_checked $(dir b2)/holder.out" 20 || bail "holder parity query did not finish"
holder_col=$(grep -m1 '^holder_col=' "$(dir b2)/holder.out" | cut -d= -f2)
holder_seq=$(grep -m1 '^holder_seq=' "$(dir b2)/holder.out" | cut -d= -f2)
check "L0 burst drain: pinned snapshot sees all 300 rows on sift_col ($holder_col) and SeqScan ($holder_seq)" test "$holder_col" = "300" -a "$holder_seq" = "300"

# Current snapshot while holder is pinned must exclude the 100 deleted rows with exact EXCEPT ALL parity.
pinned_cur=$(sql b2 "
	SET enable_seqscan = off;
	CREATE TEMP TABLE _p_on AS
		SELECT id, entity_id, event_date, val FROM facts_drain WHERE entity_id >= 1;
	SET enable_seqscan = on;
	SET sift.enable_col_scan = off;
	CREATE TEMP TABLE _p_off AS
		SELECT id, entity_id, event_date, val FROM facts_drain WHERE entity_id >= 1;
	SELECT (SELECT count(*) FROM _p_on)
		|| '|' || (SELECT count(*) FROM (
			(SELECT * FROM _p_on EXCEPT ALL SELECT * FROM _p_off)
			UNION ALL
			(SELECT * FROM _p_off EXCEPT ALL SELECT * FROM _p_on)
		) d)" | tail -n 1)
check "L0 burst drain: current snapshot parity while pinned ($pinned_cur == 2200|0)" test "$pinned_cur" = "2200|0"

sess_say holder "COMMIT; SELECT 'released';"
wait_for "grep -q released $(dir b2)/holder.out" 20 || bail "holder did not release"
sess_close holder

sql b2 "VACUUM facts_drain" >/dev/null || bail "post-drain vacuum failed"
drain_diff=$(sql b2 "
	SET enable_seqscan = off;
	CREATE TEMP TABLE _d_on AS
		SELECT id, entity_id, event_date, val FROM facts_drain WHERE entity_id >= 1;
	SET enable_seqscan = on;
	SET sift.enable_col_scan = off;
	CREATE TEMP TABLE _d_off AS
		SELECT id, entity_id, event_date, val FROM facts_drain WHERE entity_id >= 1;
	SELECT count(*) FROM (
		(SELECT * FROM _d_on EXCEPT ALL SELECT * FROM _d_off)
		UNION ALL
		(SELECT * FROM _d_off EXCEPT ALL SELECT * FROM _d_on)
	) d" | tail -n 1)
check "L0 burst drain: exact EXCEPT ALL parity vs PG SeqScan after commit ($drain_diff diffs)" test "$drain_diff" -eq 0

drain_check=$(sql b2 "SELECT count(*) FROM sift.check('facts_drain_idx'::regclass, true)")
check "L0 burst drain: sift.check clean ($drain_check errors)" test "$drain_check" -eq 0

log_errs=$(grep -ac -E 'INVARIANT|terminated by signal|is damaged|is corrupted' "$LOG" || true)
check "no invariant failure, crash, or corruption in server log ($log_errs)" test "$log_errs" -eq 0
finish
