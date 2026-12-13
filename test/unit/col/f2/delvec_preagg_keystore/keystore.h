/* ---- H9: keystore bounded runs (< 1 GiB) ---- */

static void
ks_reset(void)
{
	ks_view = (KeyStoreView) {.cx = CurrentMemoryContext};
	memset(ks_runs, 0, sizeof(ks_runs));
	ks_nsegs = ks_version = ks_merge_updates = ks_append_updates = 0;
	ks_next_gen = KS_FIRST_GEN;
	ks_aborted = ks_replace_input = false;
}

static void
test_h9_keystore_bounded_run(void)
{
	SiftKeyStore *ks;
	SiftCDict  *batch;
	uint32		map[4];
	SiftCcPolicy pol = {.mode = SIFT_CCM_NONE};

	dv_store_reset();
	ks_reset();

	/* Seed 13 existing runs > VRUN_MERGE_ABOVE (12), each 300 MiB so any 4-run merge is 1.2 GiB > 1 GiB */
	for (int i = 0; i < 13; i++)
		ks_add_run((uint64) i + 1, (uint64) i, UINT64CONST(300) << 20, psprintf("seed_key_%02d", i));

	ks = sift_keystore_open(1, AccessShareLock);
	batch = sift_cdict_create(CurrentMemoryContext);
	(void) sift_cdict_intern(batch, "fresh_key_0", 11);

	SIFT_CHECK(sift_keystore_intern(ks, batch, &pol, map) == 1);
	SIFT_CHECK(map[0] == 13);
	SIFT_CHECKF(ks_merge_updates == 0, "H9: oversized runs must not be merged past run ceiling");

	for (int i = 0; i < 4; i++)
		ks_add_run((uint64) (50 + i), (uint64) (14 + i), 1024, psprintf("small_key_%02d", i));
	batch = sift_cdict_create(CurrentMemoryContext);
	(void) sift_cdict_intern(batch, "fresh_key_1", 11);
	SIFT_CHECK(sift_keystore_intern(ks, batch, &pol, map) == 1);
	SIFT_CHECKF(ks_merge_updates == 1, "H9: small adjacent runs should still merge (got %d)", ks_merge_updates);

	sift_keystore_close(ks);
	pgshim_reset();
}

static void
test_keystore_merge_race(void)
{
	SiftKeyStore *ks;
	SiftCDict  *batch;
	uint32		map[1];
	SiftCcPolicy pol = {.mode = SIFT_CCM_NONE};

	dv_store_reset();
	ks_reset();
	for (int i = 0; i < 12; i++)
		ks_add_run(i + 1, i, 16, psprintf("value_%02d", i));
	ks = sift_keystore_open(1, AccessShareLock);
	batch = sift_cdict_create(CurrentMemoryContext);
	(void) sift_cdict_intern(batch, "next", 4);
	ks_replace_input = true;
	SIFT_CHECK(sift_keystore_intern(ks, batch, &pol, map) == 1);
	SIFT_CHECK(ks_aborted && ks_merge_updates == 0 && !ks_locked);
	SIFT_CHECK(ks_nsegs == 13 && ks_segs[0].gen == 90);
	SIFT_CHECK(sift_keystore_find_code(ks, "next", 4) == 12);
	sift_keystore_close(ks);
	pgshim_reset();
}

static void
ks_refresh(void *ks)
{
	sift_keystore_refresh(ks);
}

/* A key another session interned while this one waited for the extension lock is mapped to its code, and no empty run is written */
static void
test_keystore_intern_race(void)
{
	SiftKeyStore *ks;
	SiftCDict  *batch;
	uint32		map[1];
	SiftCcPolicy pol = {.mode = SIFT_CCM_NONE};
	int			appends;

	ks_reset();
	for (int i = 0; i < 13; i++)
		ks_add_run((uint64) i + 1, (uint64) i, 1024, psprintf("seed_key_%02d", i));
	ks = sift_keystore_open(1, AccessShareLock);
	batch = sift_cdict_create(CurrentMemoryContext);
	(void) sift_cdict_intern(batch, "raced_key", 9);
	ks_racer_key = "raced_key";
	appends = ks_append_updates;
	SIFT_CHECK(sift_keystore_intern(ks, batch, &pol, map) == 0);
	SIFT_CHECK(map[0] == 13);
	SIFT_CHECKF(ks_append_updates == appends, "the race appended %d runs", ks_append_updates - appends);
	for (int i = 0; i < ks_nsegs; i++)
		SIFT_CHECKF(ks_segs[i].ndocs > 0, "run %d is empty", i);
	ks_segs[ks_nsegs++] = (SiftSegEntry) {.gen = 97, .kind = SIFT_SEG_VALRUN, .sum_dl = 14, .ndocs = 0, .bytes = 16};
	ks_version++;
	sift_keystore_refresh(ks);
	ks_segs[ks_nsegs++] = (SiftSegEntry) {.gen = 98, .kind = SIFT_SEG_VALRUN, .sum_dl = 14, .ndocs = 2, .bytes = 16};
	ks_segs[ks_nsegs++] = (SiftSegEntry) {.gen = 99, .kind = SIFT_SEG_VALRUN, .sum_dl = 15, .ndocs = 1, .bytes = 16};
	ks_version++;
	SIFT_CHECK(!pgshim_try(ks_refresh, ks));
	SIFT_CHECKF(strstr(pgshim_errmsg, "not contiguous") != NULL, "%s", pgshim_errmsg);
	sift_keystore_close(ks);
	pgshim_reset();
}
