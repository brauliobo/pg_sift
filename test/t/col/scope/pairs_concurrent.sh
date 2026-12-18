#!/usr/bin/env bash
# tap: pooled
# Pairs kept from a view (sift.scope_follow_pairs): two sessions that change different source tables of the view at once. A pair that depends on both changes (a tenant is assigned
# a group in one session, an id joins that group in the other) is computed by neither refresh from the state it needs unless the later refresh waits for the commit of the earlier
# and reads what it wrote: sift.scope_refresh_pairs takes a lock of the pair table for the transaction. Without it the pair is missing until the member or the key is refreshed again.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 5
node_init sp 48
node_start sp || bail "start failed"
D=$(dir sp)
sql sp "CREATE EXTENSION pg_sift" \
	"CREATE TABLE group_members (group_id int NOT NULL, dim_a_id int NOT NULL, PRIMARY KEY (group_id, dim_a_id))" \
	"CREATE TABLE links_a (id serial PRIMARY KEY, tenant_id int NOT NULL, group_id int NOT NULL)" \
	"CREATE VIEW visible_dim_a AS SELECT m.dim_a_id, a.tenant_id FROM links_a a JOIN group_members m USING (group_id)" \
	"CREATE TABLE scope_pairs (dim_a_id int NOT NULL, tenant_id int NOT NULL, PRIMARY KEY (tenant_id, dim_a_id))" \
	"SELECT sift.scope_follow_pairs('scope_pairs', 'visible_dim_a', 'links_a', 'key', 'tenant_id')" \
	"SELECT sift.scope_follow_pairs('scope_pairs', 'visible_dim_a', 'group_members', 'member', 'dim_a_id')" >/dev/null || bail "setup failed"

drift() { sql sp "SELECT count(*) FROM ((SELECT * FROM visible_dim_a EXCEPT SELECT * FROM scope_pairs) UNION ALL (SELECT * FROM scope_pairs EXCEPT SELECT * FROM visible_dim_a)) d"; }
waiting_on_holder() {
	sql sp "SELECT count(*) FROM pg_locks lb JOIN pg_stat_activity ab ON ab.pid = lb.pid JOIN pg_locks la ON la.locktype = 'advisory' AND la.granted AND la.classid = lb.classid AND la.objid = lb.objid AND la.objsubid = lb.objsubid JOIN pg_stat_activity aa ON aa.pid = la.pid WHERE lb.locktype = 'advisory' AND NOT lb.granted AND ab.datname = current_database() AND ab.application_name = 'pairs_writer' AND aa.application_name = 'pairs_holder' AND aa.pid = ANY(pg_blocking_pids(ab.pid))"
}

# the holder assigns group 1 to tenant 1 and keeps its transaction open; the other session adds an id to group 1 meanwhile
sess_open sp holder
sess_say holder "SET application_name = 'pairs_holder'; BEGIN; INSERT INTO links_a (tenant_id, group_id) VALUES (1, 1); \\echo held1"
wait_for "grep -qx held1 '$D/holder.out'" 30 || bail "holder did not insert link"
sql sp "SET application_name = 'pairs_writer'" "INSERT INTO group_members VALUES (1, 10)" >/dev/null & WRITER=$!
check "the second refresh waits for the first one's commit" wait_for '[[ $(waiting_on_holder) == 1 ]]' 20
sess_say holder "COMMIT; \\echo done1"
wait_for "grep -qx done1 '$D/holder.out'" 30 || bail "holder commit 1 failed"
wait "$WRITER"
check "the pair that depends on both changes is there" test "$(sql sp "SELECT count(*) FROM scope_pairs WHERE dim_a_id = 10 AND tenant_id = 1")" == 1
check "the pairs equal the view" test "$(drift)" == 0

# the other way round: the id leaves while the assignment is moved to another tenant
sql sp "INSERT INTO group_members VALUES (1, 11), (1, 12)" >/dev/null
sess_say holder "BEGIN; UPDATE links_a SET tenant_id = 2 WHERE tenant_id = 1; \\echo held2"
wait_for "grep -qx held2 '$D/holder.out'" 30 || bail "holder did not move tenant"
sql sp "SET application_name = 'pairs_writer'" "DELETE FROM group_members WHERE dim_a_id = 11" >/dev/null & WRITER=$!
wait_for '[[ $(waiting_on_holder) == 1 ]]' 20 || bail "delete did not wait for tenant move"
sess_say holder "COMMIT; \\echo done2"
wait_for "grep -qx done2 '$D/holder.out'" 30 || bail "holder commit 2 failed"
sess_close holder
wait "$WRITER"
check "after the move and the delete the pairs equal the view" test "$(drift)" == 0 -a "$(sql sp "SELECT count(*) FROM scope_pairs")" == 2
check "the move and the delete left tenant 2 with the two ids that stay" test "$(sql sp "SELECT string_agg(dim_a_id::text, ',' ORDER BY dim_a_id) FROM scope_pairs WHERE tenant_id = 2")" == "10,12"
finish
