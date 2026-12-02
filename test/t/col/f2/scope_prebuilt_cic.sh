#!/usr/bin/env bash
# tap: pooled
# CREATE INDEX CONCURRENTLY of a scope index writes the summary in its first pass as a prebuilt one, which no read opens, and the validation pass patches it with what changed since: the
# pairs the first pass read against those of the validation (sift_spm_diff), and the parts the index got meanwhile. Edits of the pairs and of the facts while the build is held after its
# first pass (sift.test_build_gate 8) or after the validation pass read the index (20) leave a summary whose reads are the heap's; a build that nothing disturbs publishes the prebuilt
# summary as it is. The build is held by advisory locks the test holds, so no timing is involved.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 8
node_init pb 96 "autovacuum = off
sift.test_create_format1 = off"
node_start pb || bail "start failed"
D=$(dir pb)
SCOPE="scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)'"
COLS="(id, entity_id, event_date, metric)"
sql pb "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" \
	"CREATE TABLE entity_groups (entity_id int NOT NULL, group_id int NOT NULL, PRIMARY KEY (entity_id, group_id)) WITH (autovacuum_enabled = false)" \
	"INSERT INTO entity_groups SELECT e, 1 + (e * 31 + j * 13) % 16 FROM generate_series(1, 400) e, generate_series(0, 2) j WHERE j <= e % 3 ON CONFLICT DO NOTHING" \
	"CREATE INDEX entity_groups_journal ON entity_groups USING sift_col (entity_id, group_id) WITH (track_changes = 'ctid')" \
	"CREATE TABLE facts (id int PRIMARY KEY, entity_id int, event_date timestamptz NOT NULL, metric int NOT NULL) WITH (autovacuum_enabled = false)" \
	"INSERT INTO facts SELECT i, 1 + i % 420, timestamptz '2026-01-01' + i * interval '1 minute', i % 1000 FROM generate_series(1, 30000) i" \
	"CREATE INDEX facts_col ON facts USING sift_col $COLS WITH ($SCOPE)" \
	"VACUUM facts" >/dev/null || bail "setup failed"

ARM_SCOPE="SET sift.enable_agg = on; SET sift.agg_force = on"
ARM_PLAIN="SET sift.enable_agg = off; SET sift.enable_col_scan = off; SET enable_indexscan = off; SET enable_bitmapscan = off; SET enable_indexonlyscan = off"
reads() { # ARM: the answers for the groups, in one snapshot
	sql pb "BEGIN ISOLATION LEVEL REPEATABLE READ" "SELECT 1" "$1" \
		"SELECT g.group_id, count(*), sum(f.metric), min(f.id), max(f.id) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id GROUP BY 1 ORDER BY 1" \
		"SELECT count(*), sum(f.metric) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id IN (3, 9, 17)" "COMMIT"
}
same() { test "$(reads "$ARM_SCOPE")" == "$(reads "$ARM_PLAIN")" -a "$(reads "$ARM_PLAIN" | wc -l)" -gt 16; }
held() { [[ $(sql pb "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted") -ge 1 ]]; }
cic() { # NAME: the build, then how its validation took the prebuilt summary (flipped/patched/rebuilt)
	sql pb "SET sift.test_build_gate = on" "CREATE INDEX CONCURRENTLY $1 ON facts USING sift_col $COLS WITH ($SCOPE)" \
		"SELECT substring(sift._test_f2_scope_info('$1', 0) from 'prebuilt=[0-9/]+')"
}

# build NAME KEY EDIT: CREATE INDEX CONCURRENTLY NAME, held at gate KEY while EDIT runs; the old scope index is dropped so the reads take the new one
build() {
	rm -f "$D/locked" "$D/release"
	{
		echo "SELECT pg_advisory_lock(20983, $2);"
		echo "\\! touch '$D/locked'"
		echo "\\! while [ ! -e '$D/release' ]; do sleep 0.05; done"
	} | sql pb >/dev/null &
	hp=$!
	until [[ -e $D/locked ]]; do sleep 0.05; done
	cic "$1" >"$D/cic.out" 2>"$D/cic.err" &
	cp=$!
	wait_for held 20 || bail "the build did not reach its gate"
	sql pb "$3" >/dev/null
	touch "$D/release"
	wait "$hp"
	wait "$cp"
}

build facts_c1 8 "UPDATE entity_groups SET group_id = 20 + group_id WHERE entity_id BETWEEN 50 AND 90 AND group_id < 6;
	INSERT INTO entity_groups SELECT e, 40 FROM generate_series(1, 30) e;
	DELETE FROM entity_groups WHERE entity_id BETWEEN 300 AND 320;
	DELETE FROM facts WHERE id % 11 = 0; UPDATE facts SET metric = metric + 3 WHERE id > 29000"
check "pairs edited after the first pass: the prebuilt summary is patched" grep -q 'prebuilt=0/1/0' "$D/cic.out"
sql pb "DROP INDEX facts_col" >/dev/null
check "... and the reads of the scope index are the heap's" same

build facts_c2 20 "INSERT INTO facts SELECT i, 1 + i % 420, timestamptz '2026-03-01' + i * interval '1 minute', i % 1000 FROM generate_series(30001, 31000) i;
	UPDATE entity_groups SET group_id = 50 + group_id WHERE entity_id BETWEEN 200 AND 210;
	DELETE FROM facts WHERE id BETWEEN 1000 AND 1200"
check "parts added and pairs edited before the validation: the prebuilt summary is patched" grep -q 'prebuilt=0/1/0' "$D/cic.out"
sql pb "DROP INDEX facts_c1" >/dev/null
check "... and the reads of the scope index are the heap's" same
check "the index verifies against the heap" test -z "$(sql pb "SELECT * FROM sift.check('facts_c2', true, 50)" 2>&1)"

sql pb "DROP INDEX facts_c2" >/dev/null
cic facts_c3 >"$D/cic.out" 2>"$D/cic.err"
check "a build nothing disturbs publishes its prebuilt summary as it is" grep -q 'prebuilt=1/0/0' "$D/cic.out"
check "... and the reads of the scope index are the heap's" same
check "every part of the build keeps the _tid offset of each granule" grep -Eq '^parts=[0-9]+ granules=([0-9]+) exact=\1$' <(sql pb "SELECT sift._test_f2_tid_offsets('facts_c3')")
finish
