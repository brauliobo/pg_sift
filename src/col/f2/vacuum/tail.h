#ifndef SIFT_F2_VACUUM_TAIL_H
#define SIFT_F2_VACUUM_TAIL_H

static uint64
tail_reclaimable_blocks(Relation rel, BlockNumber hw, BlockNumber nblocks)
{
	uint64		room = sift_fsm_reusable_blocks(rel);
	uint64		upper = room + sift_fsm_stats_fast(rel).quarantine_blocks + (nblocks > hw ? nblocks - hw : 0);

	if (upper < SIFT_TAIL_SHRINK_MIN_BLOCKS || upper * 20 < nblocks)
		return 0;
	uint64		matured;
	uint64		suffix = sift_fsm_suffix_blocks(rel, nblocks, &matured);

	room += matured;
	if ((suffix >= SIFT_TAIL_SHRINK_MIN_BLOCKS && suffix * 20 >= nblocks) || room < SIFT_TAIL_SHRINK_MIN_BLOCKS)
		return suffix;
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift tail preview");
	MemoryContext old = MemoryContextSwitchTo(cx);

	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		SiftColMetaPageData meta = sift_col_meta_read(rel);
		uint8		key[SIFT_BOUND_BYTES] = {0};
		Tail		t = sift_tail_collect(rel, &meta, sift_tail_slab_run_start(rel, hw), key, NULL);
		SiftTailPick pick;
		BlockNumber cut;

		if (sift_tail_pick_cut(t.span, t.part, t.n, hw, t.slab_lo == hw || t.slab_pins, Min(room, SIFT_TAIL_MOVE_BLOCKS),
							   SIFT_TAIL_SHRINK_MIN_BLOCKS, hw - Min(room, hw), &cut))
			suffix = hw - cut;
		else if (sift_tail_pick(t.span, t.n, hw, room, SIFT_TAIL_SHRINK_MIN_BLOCKS, &pick))
			suffix = Min(room, hw - pick.below_cut);
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(rel);
		MemoryContextSwitchTo(old);
		MemoryContextDelete(cx);
	}
	PG_END_TRY();
	return suffix;
}

static int
tail_tier(Relation rel)
{
	if (sift_maint_standby_blocks_tail())
		return -1;
	BlockNumber nblocks = RelationGetNumberOfBlocks(rel);
	BlockNumber hw = sift_col_meta_read(rel).high_water;
	uint64		suffix = tail_reclaimable_blocks(rel, hw, nblocks);

	if (suffix < SIFT_TAIL_SHRINK_MIN_BLOCKS || suffix * 20 < nblocks)
		return -1;
	return !sift_maint_standby_streams() && suffix * 4 >= hw ? SIFT_TIER_P1 : SIFT_TIER_P3;
}

#endif
