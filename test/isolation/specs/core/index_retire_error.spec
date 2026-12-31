# A commit that changed an index looks in pg_index for one that was just retired, to write the lock record that makes standbys cancel the queries that still use it.
# An error of that look ends the transaction: here another session holds pg_index and lock_timeout expires. The commit must not go on without the record.
# The other session keeps pg_index until the first transaction has ended: it waits for ire_gate, which that one holds.
# requires: col

setup
{
	CREATE TABLE ire_t (id int) WITH (fillfactor = 90);
	CREATE INDEX ire_t_col ON ire_t USING sift_col (id);
	CREATE TABLE ire_gate ();
}

teardown
{
	DROP TABLE ire_t, ire_gate;
}

session s1
step s1alter	{ BEGIN; LOCK TABLE ire_gate; ALTER TABLE ire_t SET (fillfactor = 80); SET LOCAL lock_timeout = '500ms'; }
step s1commit	{ COMMIT; }
step s1look		{ SELECT reloptions FROM pg_class WHERE relname = 'ire_t'; }

session s2
step s2lock		{ BEGIN; LOCK TABLE pg_catalog.pg_index IN ACCESS EXCLUSIVE MODE; }
step s2free		{ LOCK TABLE ire_gate; COMMIT; }

permutation s1alter s2lock s1commit(*) s2free(s1commit) s1look
permutation s1alter s1commit s1look
