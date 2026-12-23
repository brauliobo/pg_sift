#ifndef SIFT_F2_VACUUM_TAIL_H
#define SIFT_F2_VACUUM_TAIL_H

static uint64
tail_reclaimable_blocks(Relation rel, BlockNumber hw, BlockNumber nblocks, const SiftTailCoarse *coarse, uint64 *matured_out)
{
	uint64		matured;
	uint64		suffix = sift_fsm_suffix_blocks(rel, nblocks, &matured);
	uint64		room = coarse->reusable + matured;

	*matured_out = matured;

	if (suffix < nblocks && coarse->struct_pending + coarse->meta_free > 0 &&
		!sift_fsm_tail_enough(suffix, nblocks, false))
	{
		BlockNumber end = nblocks > suffix ? nblocks - (BlockNumber) suffix : 0;

		if (end > 0)
			suffix += sift_fsm_tail_pending_meta_blocks(rel, end);
	}
	if ((suffix > 0 && nblocks > hw) || sift_fsm_tail_enough(suffix, nblocks, false) ||
		room < SIFT_TAIL_SHRINK_MIN_BLOCKS)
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
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	BlockNumber nblocks;
	BlockNumber hw;
	SiftTailCoarse coarse;

	if (!(meta.common.compat_flags & SIFT_COMPAT_PACK_OWNERS))
		return -1;
	nblocks = RelationGetNumberOfBlocks(rel);
	hw = meta.high_water;
	coarse = sift_fsm_tail_coarse(rel, hw, nblocks);

	if (!sift_fsm_tail_coarse_eligible(&coarse, hw, false))
		return -1;
	if (sift_maint_standby_blocks_tail())
	{
		sift_maint_note_tail_deferred(MyDatabaseId);
		return -1;
	}
	uint64		matured = 0;
	uint64		suffix = tail_reclaimable_blocks(rel, hw, nblocks, &coarse, &matured);

	if ((suffix == 0 || (nblocks <= hw && !sift_fsm_tail_enough(suffix, nblocks, false))) &&
		!sift_fsm_tail_enough(matured, nblocks, false))
		return -1;
	return !sift_maint_standby_streams() && suffix * 4 >= hw ? SIFT_TIER_P1 : SIFT_TIER_P3;
}

#endif
