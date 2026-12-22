# MVCC safety for post-delete tightened block upper bounds:
# An older REPEATABLE READ snapshot must still see high-scoring rows deleted by
# a concurrent transaction (even after VACUUM and queries in another session),
# and once the older snapshot commits and VACUUM marks those rows dead in live2,
# subsequent queries remain exact and prune low-scoring blocks.
# requires: build insert vacuum scan verify

setup
{
	CREATE TABLE iso_wb (
		id int PRIMARY KEY,
		body text NOT NULL
	) WITH (autovacuum_enabled = off);
	INSERT INTO iso_wb
	SELECT g,
	       CASE
	         WHEN g % 600 = 1 THEN 'alpha alpha alpha alpha alpha'
	         WHEN g <= 25000 THEN 'alpha ' || repeat('filler ', 30) || 'z' || g
	         ELSE 'alpha alpha ' || repeat('filler ', 10) || 'z' || g
	       END
	FROM generate_series(1, 30000) g;
	CREATE INDEX iso_wb_idx ON iso_wb USING sift (body);
}

teardown
{
	DROP TABLE iso_wb;
}

session s1
setup		{ SET enable_seqscan = off; }
step s1begin	{ BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) = 30000 AS saw_all FROM iso_wb; }
step s1top	{
	SELECT count(*) = 10 AND (current_setting('iso.mode', true) IS DISTINCT FROM 'sift' OR bool_and(id % 600 = 1)) AS old_snap_sees_deleted_top10
	FROM (
		SELECT id FROM iso_wb WHERE body @@> 'alpha'
		ORDER BY sift.score(ctid) DESC, id ASC LIMIT 10
	) t;
}
step s1parity	{ SELECT iso_agree('iso_wb', 'alpha') AS old_snap_agree; }
step s1commit	{ COMMIT; }

session s2
setup		{ SET enable_seqscan = off; }
step s2del	{ DELETE FROM iso_wb WHERE id % 600 = 1; }
step s2vac	{ VACUUM iso_wb; }
step s2top	{
	SELECT count(*) = 10 AND (current_setting('iso.mode', true) IS DISTINCT FROM 'sift' OR bool_and(id > 25000 AND id % 600 <> 1)) AS new_snap_top10_ok
	FROM (
		SELECT id FROM iso_wb WHERE body @@> 'alpha'
		ORDER BY sift.score(ctid) DESC, id ASC LIMIT 10
	) t;
}
step s2parity	{ SELECT iso_agree('iso_wb', 'alpha') AS new_snap_agree, iso_verify('iso_wb_idx') AS verified; }

permutation s1begin s2del s2vac s2top s2top s1top s1parity s1commit s2vac s2top s2top s2parity
