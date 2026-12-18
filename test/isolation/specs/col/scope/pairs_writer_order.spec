# Pairs kept from a view (sift.scope_follow_pairs): two sessions edit
# different source tables of the view concurrently. sift.scope_refresh_pairs
# serializes on an advisory lock of the pair table for the transaction so the
# second refresh waits for the first to commit and reads its changes.
# requires: col

setup
{
	CREATE TABLE group_members (
		group_id int NOT NULL,
		dim_a_id int NOT NULL,
		PRIMARY KEY (group_id, dim_a_id)
	);
	CREATE TABLE links_a (
		id serial PRIMARY KEY,
		tenant_id int NOT NULL,
		group_id int NOT NULL
	);
	CREATE VIEW visible_dim_a AS
		SELECT m.dim_a_id, a.tenant_id
		FROM links_a a
		JOIN group_members m USING (group_id);
	CREATE TABLE scope_pairs (
		dim_a_id int NOT NULL,
		tenant_id int NOT NULL,
		PRIMARY KEY (tenant_id, dim_a_id)
	);
	SELECT sift.scope_follow_pairs('scope_pairs', 'visible_dim_a', 'links_a', 'key', 'tenant_id');
	SELECT sift.scope_follow_pairs('scope_pairs', 'visible_dim_a', 'group_members', 'member', 'dim_a_id');
}

teardown
{
	DROP VIEW visible_dim_a;
	DROP TABLE scope_pairs, links_a, group_members;
}

session a
setup		{ SET application_name = 'pairs_a'; }
step a_link	{ BEGIN; INSERT INTO links_a (tenant_id, group_id) VALUES (1, 1); }
step a_move	{ BEGIN; UPDATE links_a SET tenant_id = 2 WHERE tenant_id = 1; }
step a_commit	{ COMMIT; }

session b
setup		{ SET application_name = 'pairs_b'; }
step b_add10	{ INSERT INTO group_members VALUES (1, 10); }
step b_del11	{ DELETE FROM group_members WHERE dim_a_id = 11; }

session obs
step o_wait
{
	SELECT count(*) AS blocked_on_a_advisory
	FROM pg_locks lb
	JOIN pg_stat_activity ab ON ab.pid = lb.pid
	JOIN pg_locks la
	  ON la.locktype = 'advisory'
	 AND la.granted
	 AND la.classid = lb.classid
	 AND la.objid = lb.objid
	 AND la.objsubid = lb.objsubid
	JOIN pg_stat_activity aa ON aa.pid = la.pid
	WHERE lb.locktype = 'advisory'
	  AND NOT lb.granted
	  AND ab.datname = current_database()
	  AND ab.application_name = 'pairs_b'
	  AND aa.application_name = 'pairs_a'
	  AND aa.pid = ANY(pg_blocking_pids(ab.pid));
}
step o_check_insert
{
	SELECT (SELECT count(*) FROM scope_pairs WHERE dim_a_id = 10 AND tenant_id = 1) AS pair_10_1,
	       (SELECT count(*) FROM (
	            (SELECT * FROM visible_dim_a EXCEPT SELECT * FROM scope_pairs)
	            UNION ALL
	            (SELECT * FROM scope_pairs EXCEPT SELECT * FROM visible_dim_a)
	        ) d) AS drift;
}
step o_seed	{ INSERT INTO group_members VALUES (1, 11), (1, 12); }
step o_check_move
{
	SELECT (SELECT count(*) FROM (
	            (SELECT * FROM visible_dim_a EXCEPT SELECT * FROM scope_pairs)
	            UNION ALL
	            (SELECT * FROM scope_pairs EXCEPT SELECT * FROM visible_dim_a)
	        ) d) AS drift,
	       (SELECT count(*) FROM scope_pairs) AS total_pairs,
	       (SELECT string_agg(dim_a_id::text, ',' ORDER BY dim_a_id)
	          FROM scope_pairs WHERE tenant_id = 2) AS tenant2_ids;
}

permutation a_link b_add10 o_wait a_commit o_check_insert o_seed a_move b_del11 o_wait a_commit o_check_move
