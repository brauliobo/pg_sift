# Derived projections of a sift_col index against the maintenance and the commit.
# requires: tam

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
	SET sift.test_create_format1 = off;
	CREATE TABLE iso_pl (id bigint, tenant int, amount bigint);
	CREATE INDEX iso_pl_idx ON iso_pl USING sift_col (id, tenant, amount) WITH (key_order = 'id');
	INSERT INTO iso_pl SELECT g, g % 4, g % 100 FROM generate_series(1, 4000) g;
	CREATE TABLE iso_pl_k (k int PRIMARY KEY, v int);
	INSERT INTO iso_pl_k VALUES (1, 0), (2, 0);
}
setup		{ VACUUM iso_pl; }

teardown
{
	DROP TABLE iso_pl, iso_pl_k;
}

session c
step cb		{ BEGIN; }
step ccreate	{ CREATE INDEX p1 ON iso_pl USING sift_proj (tenant, amount, id) WITH (base = 'iso_pl_idx'); }
step cdrop	{ DROP INDEX p1; }
step crecreate	{ CREATE INDEX p1 ON iso_pl USING sift_proj (tenant, amount, id) WITH (base = 'iso_pl_idx'); }
step cend	{ COMMIT; }
step cstate	{ SELECT relation::text AS name, state FROM sift.status() WHERE relation = 'p1'::regclass ORDER BY 1; }

session v
step vac	{ VACUUM iso_pl; }

session d
step db		{ BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT v FROM iso_pl_k WHERE k = 1; }
step dw		{ UPDATE iso_pl_k SET v = v + 1 WHERE k = 2; }
step ddrop	{ DROP INDEX p1; }
step dend	{ COMMIT; }

session s
step sb		{ BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT v FROM iso_pl_k WHERE k = 2; }
step sw		{ UPDATE iso_pl_k SET v = v + 1 WHERE k = 1; }
step send	{ COMMIT; }

permutation cb ccreate vac cend cstate
permutation ccreate db sb dw sw ddrop send dend cstate
permutation ccreate cb cdrop crecreate cend cstate
