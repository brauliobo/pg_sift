# A UNIQUE sift_col index refuses the key of a committed row that a flush has sealed but not yet published. The backend that checks the key last saw the
# rows in a plain slab; since then the slab became a directory, and the flush put a new one before it.
# requires: col gates

setup
{
	CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
	SET sift.async_maintenance = off;
	SET sift.test_create_format1 = off;
	CREATE TABLE items (k int, v text) WITH (autovacuum_enabled = off);
	CREATE UNIQUE INDEX items_k_idx ON items USING sift_col (k);
	INSERT INTO items SELECT g, 'old' FROM generate_series(1, 300) g;
}

teardown
{
	DROP TABLE items;
}

session writer
setup		{ SET sift.async_maintenance = off; }
step first	{ INSERT INTO items VALUES (1000, 'first'); }
step again	{ INSERT INTO items VALUES (15, 'again'); }
step fresh	{ INSERT INTO items VALUES (1001, 'fresh'); }
step rows	{ SELECT count(*), count(DISTINCT k) FROM items; }

session flusher
setup		{ SET sift.async_maintenance = off; }
step promote	{ SELECT sift._test_f2_l0_hot_promote('items_k_idx', true); }
step gated	{ SET sift.test_phase_gate = 7000; }
step flush	{ SELECT sift._test_f2_slab_flush('items_k_idx', 1, NULL); }

session gate
step lock	{ SELECT pg_advisory_lock(7000 + sift._test_phase('SIFT_F2_GATE_HOT_FLUSH')); }
step unlock	{ SELECT pg_advisory_unlock(7000 + sift._test_phase('SIFT_F2_GATE_HOT_FLUSH')); }

permutation first promote lock gated flush again fresh rows unlock again rows
