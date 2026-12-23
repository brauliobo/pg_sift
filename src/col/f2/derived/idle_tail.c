#include "postgres.h"
#include "core/bounds.h"
#include "core/crash_point.h"
#include "core/derived.h"
#include "core/u64set.h"

#include "access/relation.h"
#include "storage/lmgr.h"

#include "col/f2/derived/derived.h"
#include "col/f2/derived/ledger_dir.h"
#include "col/f2/part/format.h"
#include "col/f2/tail_int.h"
#include "core/f2/extent.h"
#include "core/f2/inspect.h"
#include "core/horizon.h"
#include "core/maint/maint.h"
#include "core/maint/pace.h"
#include "core/maint/pacer.h"
#include "core/maint/vacuum.h"
#include "core/page_io.h"
#include "core/restrict.h"
#include "core/spool.h"
#include "core/visibility/visibility.h"
#include "core/worker.h"

static const SiftPart *
live_tail_part(Relation index, const SiftDerivedLedger *previous, BlockNumber hw, uint64 skip_gen_from, bool *tail_dir)
{
	sift_phase_visit(sift_resource_id(col_derived_refresh, live_tail_part_visits, count));
	*tail_dir = false;
	Buffer buf = sift_blk_read(index, hw - 1, BUFFER_LOCK_SHARE);
	Page page = BufferGetPage(buf);
	uint16 ptype = sift_page_layout_ok(page) ? SiftPageGetOpaque(page)->type : 0;
	uint64 gen = ptype ? SiftPageGetOpaque(page)->gen : 0;

	UnlockReleaseBuffer(buf);
	if (skip_gen_from != 0 && (ptype == SIFT_PT_DERIVED_LINK || gen >= skip_gen_from))
		return NULL;
	if (ptype == SIFT_PT_DERIVED_LINK)
	{
		for (int i = 0; i < previous->nblocks; i++)
			if (previous->blocks[i] == hw - 1)
			{
				*tail_dir = true;
				return NULL;
			}
	}
	if ((ptype == SIFT_PT_DATA || ptype == SIFT_PT_PARTHDR || ptype == SIFT_PT_EXTLIST) && gen != 0)
	{
		SiftDerivedRecord item;

		for (int i = 0; i < previous->n; i++)
			if (sift_derived_get(previous, i, &item)->link.derived_gen == gen)
			{
				const SiftPart *part = sift_part_open_desc(index, &item.part, sift_derived_part_id(index));
				SiftTailPart tail = {.stream = part->extents,.nstream = part->hdr.total_extents};

				if (part->is_packed || part->remote)
					return NULL;
				if (ptype == SIFT_PT_DATA)
				{
					if (sift_tail_stream_hi(&tail) == hw)
						return part;
					break;
				}
				if (ptype == SIFT_PT_PARTHDR)
				{
					if (part->header_blk == hw - 1)
						return part;
					break;
				}
				for (int k = 0; k < part->nextlist_pages; k++)
					if (part->extlist_pages[k] == hw - 1)
						return part;
				break;
			}
	}
	/* A free/reserve slot at the end of a tail metadata slab still pins the file behind live blocks in [cut, hw). */
	if (ptype != SIFT_PT_PACKED_PART && ptype != SIFT_PT_FSM_SLABS && sift_fsm_is_meta_block(index, hw - 1))
		*tail_dir = true;
	return NULL;
}

bool
sift_derived_part_touches_tail(const SiftPart *p, BlockNumber cut, uint64 *pwant)
{
	uint64 want = sift_tail_blocks_from(p->extents, p->hdr.total_extents, cut);
	bool touch = p->header_blk >= cut || want > 0;

	for (int k = 0; !touch && k < p->nextlist_pages; k++)
		touch = p->extlist_pages[k] >= cut;
	if (pwant != NULL)
		*pwant = want;
	return touch;
}

SiftExtent *
sift_derived_tail_take_extents(const SiftExtent *to, int nto, int *to_at, uint32 *to_used, uint64 pwant, int *pnto)
{
	SiftExtent *pto = NULL;
	int			n = 0;

	if (pwant > 0)
	{
		uint64		rem = pwant;

		pto = palloc_array(SiftExtent, nto + 1);
		while (rem > 0)
		{
			uint32		take = (uint32) Min(rem, (uint64) to[*to_at].nblocks - *to_used);

			pto[n++] = (SiftExtent) {to[*to_at].start + *to_used, take};
			rem -= take;
			*to_used += take;
			if (*to_used == to[*to_at].nblocks)
			{
				(*to_at)++;
				*to_used = 0;
			}
		}
	}
	*pnto = n;
	return pto;
}

static void
relocate_tail_batch(Relation index, const SiftDerivedLedger *previous, SiftDerivedLedger *next,
					const SiftPart **parts, int nparts, BlockNumber cut,
					const SiftExtent *to, int nto, SiftUncommittedGuard *guard)
{
	SiftPartMove *moves = nparts > 0 ? palloc0_array(SiftPartMove, nparts) : NULL;
	int to_at = 0;
	uint32 to_used = 0;

	for (int i = 0; i < nparts; i++)
	{
		const SiftPart *p = parts[i];
		const uint64 pwant = sift_tail_blocks_from(p->extents, p->hdr.total_extents, cut);
		int pnto = 0;
		SiftExtent *pto = sift_derived_tail_take_extents(to, nto, &to_at, &to_used, pwant, &pnto);

		moves[i] = sift_part_move_tail_guarded(index, p, cut, pto, pnto, guard);
		for (int j = 0; j < next->n; j++)
			if (next->records[j].link.derived_gen == p->hdr.part_gen)
				next->records[j].part.header_blk = moves[i].header_blk;
	}
	sift_derived_ledger_write_below(index, next, previous, guard, cut);
	SIFT_CRASH_POINT(f2_derived_tail_move_post_p2);
	{
		FullTransactionId horizon = ReadNextFullTransactionId();

		for (int i = 0; i < nparts; i++)
			sift_fsm_release(index, moves[i].freed, moves[i].nfreed, horizon);
	}
}

static uint32
batch_meta_need(const SiftPart **parts, int nparts, uint32 dir_meta, int nto)
{
	uint32 want_meta = dir_meta;

	for (int i = 0; i < nparts; i++)
	{
		const SiftPart *p = parts[i];
		const uint32 extents = 2 * p->hdr.total_extents + (uint32) nto;
		const uint32 inline_extents = (SIFT_PAGE_PAYLOAD - p->hdr.extents_off - p->hdr.inline_meta_len) / sizeof(SiftExtent);
		const uint32 extra = extents > inline_extents ? extents - inline_extents : 0;

		want_meta += 1 + (extra + SIFT_EXTLIST_CAP - 1) / SIFT_EXTLIST_CAP;
	}
	return want_meta;
}

static int
filter_tail_parts(const SiftPart **parts, int nparts, BlockNumber cut, uint32 dir_meta,
				  uint64 *want_data_out, uint32 *want_meta_out)
{
	int kept = 0;
	uint64 want_data = 0;
	uint32 want_meta = dir_meta;

	for (int i = 0; i < nparts; i++)
	{
		const SiftPart *p = parts[i];
		uint64 pwant = 0;

		if (!sift_derived_part_touches_tail(p, cut, &pwant))
			continue;
		parts[kept++] = p;
		want_data += pwant;
		want_meta += 1 + (uint32) p->nextlist_pages;
	}
	*want_data_out = want_data;
	*want_meta_out = want_meta;
	return kept;
}

BlockNumber
sift_derived_part_hi_block(const SiftPart *p)
{
	SiftTailPart tail = {.stream = p->extents,.nstream = p->hdr.total_extents};
	uint64 hi = Max((uint64) p->header_blk + 1, (uint64) sift_tail_stream_hi(&tail));

	for (int k = 0; k < p->nextlist_pages; k++)
		hi = Max(hi, (uint64) p->extlist_pages[k] + 1);
	return (BlockNumber) Min(hi, (uint64) MaxBlockNumber);
}

static BlockNumber
derived_tail_rehome_start(Relation index, BlockNumber hw, uint64 reusable)
{
	BlockNumber top = sift_fsm_slab_rehome_start(index, hw);

	if (top == InvalidBlockNumber && reusable > 0 && reusable < hw)
		top = sift_fsm_slab_rehome_start(index, hw - (BlockNumber) reusable);
	return top;
}

bool
sift_derived_tail_cut(Relation index, const SiftDerivedLedger *previous, BlockNumber hw, BlockNumber *cut_out)
{
	SiftColMetaPageData meta = sift_col_meta_read(index);
	const BlockNumber nblocks = RelationGetNumberOfBlocks(index);
	const BlockNumber eff_hw = sift_fsm_effective_high_water(index, hw, nblocks);
	const SiftF2Free space = sift_f2_inspect_free(index);
	uint64		available;
	uint64		reusable = space.reusable_blocks;
	BlockNumber top = derived_tail_rehome_start(index, hw, reusable);
	uint64		span;

	meta.high_water = hw;
	available = sift_f2_reclaimable_blocks(index, &meta, top);
	if (available < SIFT_TAIL_SHRINK_MIN_BLOCKS ||
		available * 100 < (uint64) eff_hw * (top != InvalidBlockNumber ? SIFT_TAIL_SHRINK_FREE_PCT : SIFT_TAIL_PIECES_PCT) ||
		eff_hw == 0 || eff_hw > nblocks ||
		sift_maint_standby_blocks_tail() || sift_xid_unassignable())
		return false;
	if (space.quarantine_blocks || space.struct_pending_blocks)
	{
		if (!sift_maint_standby_streams() && !sift_fsm_scanned_here(index) &&
			ConditionalLockRelation(index, AccessExclusiveLock))
		{
			if (!sift_horizon_vacuum_reading(index) && !sift_maint_standby_streams())
				(void) sift_fsm_reclaim_exclusive(index, true);
			UnlockRelation(index, AccessExclusiveLock);
		}
		else
			sift_fsm_reclaim_maintenance(index);
		reusable = sift_fsm_reusable_blocks(index);
		top = derived_tail_rehome_start(index, hw, reusable);
	}
	if (reusable < SIFT_TAIL_SHRINK_MIN_BLOCKS || reusable * 100 < (uint64) eff_hw * SIFT_TAIL_PIECES_PCT)
	{
		uint64 avail2 = sift_f2_reclaimable_blocks(index, &meta, top);

		if (top == InvalidBlockNumber || eff_hw <= top ||
			avail2 < SIFT_TAIL_SHRINK_MIN_BLOCKS ||
			avail2 * 100 < (uint64) eff_hw * SIFT_TAIL_SHRINK_FREE_PCT)
			return false;
		*cut_out = sift_fsm_rehome_cut(index, top, eff_hw);
		return *cut_out < eff_hw;
	}
	span = Min(reusable, SIFT_TAIL_MOVE_BLOCKS);
	if (span < SIFT_TAIL_SHRINK_MIN_BLOCKS)
		return false;
	*cut_out = eff_hw > span ? eff_hw - (BlockNumber) span : 0;
	if (top != InvalidBlockNumber && top < *cut_out)
		*cut_out = Min(*cut_out, sift_fsm_rehome_cut(index, top, eff_hw));
	return true;
}

bool
sift_derived_move_idle_tail(Relation index, const SiftDerivedLedger *previous, SiftUncommittedGuard *guard, uint64 skip_gen_from)
{
	sift_phase_visit(sift_resource_id(col_derived_refresh, move_idle_tail_visits, count));
	const BlockNumber raw_hw = sift_col_meta_read(index).high_water;
	const BlockNumber nblocks = RelationGetNumberOfBlocks(index);
	const BlockNumber hw = sift_fsm_effective_high_water(index, raw_hw, nblocks);
	uint32 dir_meta = 1;
	BlockNumber cut, immovable_hi = 0, max_dir = 0;
	SiftDerivedLedger next = *previous;
	const SiftPart *part;
	const SiftPart **parts = NULL;
	int nparts = 0;
	SiftExtent *to = NULL;
	uint64 reusable;
	uint64 want_data = 0;
	uint32 want_meta;
	int nto = 0;
	bool tail_dir = false;

	if (hw == 0 || hw > nblocks ||
		sift_maint_standby_blocks_tail() || sift_xid_unassignable())
		return false;
	part = live_tail_part(index, previous, hw, skip_gen_from, &tail_dir);
	if (!part && !tail_dir)
		return false;
	if (!sift_derived_tail_cut(index, previous, raw_hw, &cut))
		return false;
	reusable = sift_fsm_reusable_blocks(index);
	const BlockNumber span_cut = reusable >= SIFT_TAIL_SHRINK_MIN_BLOCKS
		? hw - (BlockNumber) Min(Min(reusable, (uint64) SIFT_TAIL_MOVE_BLOCKS), (uint64) hw)
		: hw;
	next.records = previous->n > 0 ? palloc_array(SiftDerivedRecord, previous->n) : NULL;
	next.input = NULL;
	for (int i = 0; i < next.n; i++)
		(void) sift_derived_get(previous, i, &next.records[i]);
	{
		SiftU64Set seen;
		BlockNumber other_hi = 0;

		sift_u64set_init(&seen, 32);
		for (int i = 0; i < next.n; i++)
		{
			const SiftDerivedRecord *r = &next.records[i];

			if (r->link.derived_gen == 0 || !sift_u64set_add(&seen, r->link.derived_gen))
				continue;
			const SiftPart *p = part != NULL && r->link.derived_gen == part->hdr.part_gen ?
				part : sift_part_open_desc(index, &r->part, sift_derived_part_id(index));

			if (!sift_derived_part_touches_tail(p, cut, NULL))
				continue;
			if (p->is_packed || p->remote || (skip_gen_from != 0 && p->hdr.part_gen >= skip_gen_from))
			{
				immovable_hi = Max(immovable_hi, sift_derived_part_hi_block(p));
				continue;
			}
			if (part == NULL || p != part)
				other_hi = Max(other_hi, sift_derived_part_hi_block(p));
			if (parts == NULL)
				parts = palloc_array(const SiftPart *, next.n);
			parts[nparts++] = p;
		}
		sift_u64set_free(&seen);
		if (immovable_hi > cut)
		{
			if (immovable_hi >= hw || hw - immovable_hi < SIFT_TAIL_SHRINK_MIN_BLOCKS)
				return false;
			cut = immovable_hi;
		}
		/* When moving the single live tail data part alone frees enough tail blocks, skip rewriting unrelated parts below it. */
		if (part != NULL && part->hdr.total_extents > 0 &&
			sift_tail_blocks_from(part->extents, part->hdr.total_extents, cut) > 0 &&
			other_hi < hw && hw - other_hi >= SIFT_TAIL_SHRINK_MIN_BLOCKS)
		{
			parts[0] = part;
			nparts = 1;
		}
	}
	for (int i = 0; i < previous->nblocks; i++)
		max_dir = Max(max_dir, previous->blocks[i] + 1);
	/* Shrink the window until the collected batch fits the meta-slab and data budget below cut. */
	Relation prev_meta = sift_fsm_meta_move_set(index);
	bool volatile moved = false;

	PG_TRY();
	{
		for (int attempt = 0; attempt < 16; attempt++)
		{
			SiftU64Set moved_gens;

			nparts = filter_tail_parts(parts, nparts, cut, 0, &want_data, &want_meta);
			if (nparts == 0 && max_dir <= cut)
				break;
			sift_u64set_init(&moved_gens, (uint64) Max(nparts, 1));
			for (int i = 0; i < nparts; i++)
				(void) sift_u64set_add(&moved_gens, parts[i]->hdr.part_gen);
			dir_meta = sift_derived_dir_touched_pages(previous, next.records, &moved_gens, cut);
			sift_u64set_free(&moved_gens);
			want_meta += dir_meta;
			if (want_meta <= SIFT_FSM_META_SLAB &&
				hw - cut >= SIFT_TAIL_SHRINK_MIN_BLOCKS &&
				want_data <= reusable &&
				want_data <= hw - cut)
			{
				if (!sift_maint_step_can_write_est(sift_f2_step_budget(),
						sift_maint_page_write_cost(index, want_data + (uint64) nparts + 5 + 6 * dir_meta), false))
					break;
				nto = 0;
				to = NULL;
				if (want_data > 0)
				{
					const int max = (int) Min(want_data, (uint64) SIFT_TAIL_MAX_PIECES);

					to = palloc_array(SiftExtent, max);
					nto = sift_fsm_alloc_below(index, want_data, cut, false, to, max);
					if (nto > 0)
						sift_uncommitted_guard_track_extents(guard, to, nto);
				}
				if (want_data == 0 || nto > 0)
				{
					want_meta = batch_meta_need(parts, nparts, dir_meta, nto);
					if (want_meta <= SIFT_FSM_META_SLAB && sift_fsm_move_meta_below(index, cut, want_meta))
					{
						relocate_tail_batch(index, previous, &next, parts, nparts, cut, to, nto, guard);
						moved = true;
						break;
					}
					if (nto > 0)
					{
						sift_uncommitted_guard_abort_quiet(guard);
						sift_uncommitted_guard_init(guard, index);
					}
				}
			}
			if (cut < span_cut && hw - span_cut >= SIFT_TAIL_SHRINK_MIN_BLOCKS)
				cut = span_cut;
			else
			{
				if (hw - cut <= SIFT_TAIL_SHRINK_MIN_BLOCKS)
					break;
				cut = hw - Max((hw - cut) / 2, SIFT_TAIL_SHRINK_MIN_BLOCKS);
			}
		}
	}
	PG_CATCH();
	{
		sift_fsm_meta_move_set(prev_meta);
		PG_RE_THROW();
	}
	PG_END_TRY();
	sift_fsm_meta_move_set(prev_meta);
	return moved;
}

static bool
derived_reclaim_at_pct(Relation index, uint64 pct)
{
	SiftColMetaPageData meta = sift_col_meta_read(index);
	const BlockNumber nblocks = RelationGetNumberOfBlocks(index);
	const SiftTailCoarse coarse = sift_fsm_tail_coarse(index, meta.high_water, nblocks);

	if (coarse.total < SIFT_TAIL_SHRINK_MIN_BLOCKS ||
		coarse.total * 100 < (uint64) nblocks * pct)
		return false;
	const BlockNumber top = derived_tail_rehome_start(index, meta.high_water, coarse.reusable);
	const uint64 blocks = sift_f2_reclaimable_blocks(index, &meta, top);

	return blocks >= SIFT_TAIL_SHRINK_MIN_BLOCKS &&
		blocks * 100 >= (uint64) nblocks * pct;
}

bool
sift_derived_reclaim_due(Relation index)
{
	return derived_reclaim_at_pct(index, SIFT_TAIL_SHRINK_FREE_PCT);
}

SiftDerivedPreReclaim
sift_derived_reclaim_pre(Relation index, BlockNumber blocks, bool is_preagg)
{
	const SiftTailCoarse c = sift_fsm_tail_coarse(index, blocks, blocks);

	return (SiftDerivedPreReclaim) {
		.clean = c.reusable == 0 && c.quarantine == 0 && c.struct_pending == 0,
		.bloated = is_preagg && c.total >= SIFT_TAIL_SHRINK_MIN_BLOCKS &&
			c.total * 100 >= (uint64) blocks * SIFT_DERIVED_PRE_BLOAT_PCT &&
			derived_reclaim_at_pct(index, SIFT_DERIVED_PRE_BLOAT_PCT),
		.quarantined_bloat = c.quarantine >= SIFT_TAIL_SHRINK_MIN_BLOCKS &&
			c.quarantine * 100 >= (uint64) blocks * SIFT_TAIL_SHRINK_FREE_PCT,
	};
}

bool
sift_derived_fresh_tail(Relation index, BlockNumber blocks_before, SiftColMetaPageData *meta_out)
{
	const BlockNumber nblocks = RelationGetNumberOfBlocks(index);

	if (nblocks <= blocks_before)
		return false;
	*meta_out = sift_col_meta_read(index);
	if (meta_out->high_water < nblocks)
		return false;
	{
		const SiftTailCoarse post = sift_fsm_tail_coarse(index, meta_out->high_water, nblocks);
		const uint64 post_free = post.reusable + post.quarantine + post.struct_pending + post.beyond_hw;

		return post_free < SIFT_TAIL_SHRINK_MIN_BLOCKS ||
			post_free * 100 < (uint64) nblocks * 15;
	}
}

static bool
move_ready_tail(Relation index, const SiftDerivedOps *ops, uint64 skip_gen_from)
{
	SiftColMetaPageData meta = sift_col_meta_read(index);
	SiftDerivedLedger previous;
	SiftUncommittedGuard guard;
	bool volatile moved = false;

	sift_derived_previous(index, &meta, &previous);
	if (previous.header.derived_state == SIFT_DERIVED_READY)
	{
		sift_uncommitted_guard_init(&guard, index);
		PG_TRY();
		{
			moved = ops->relocate_tail(index, &previous, &guard, skip_gen_from);
		}
		PG_CATCH();
		{
			sift_uncommitted_guard_rethrow(&guard, !guard.armed);
		}
		PG_END_TRY();
		if (!moved)
			sift_uncommitted_guard_abort_quiet(&guard);
	}
	if (previous.input != NULL)
		sift_spool_close(previous.input);
	return moved;
}

static bool
derived_tail_pinned(Relation index, const SiftColMetaPageData *meta, BlockNumber cut)
{
	SiftDerivedLedger previous;
	bool		pinned = false;

	sift_derived_previous(index, meta, &previous);
	if (previous.header.derived_state != SIFT_DERIVED_READY)
		pinned = true;
	for (int i = 0; !pinned && i < previous.nblocks; i++)
		if (previous.blocks[i] >= cut)
			pinned = true;
	if (!pinned && previous.n > 0)
	{
		SiftU64Set	seen;

		sift_u64set_init(&seen, 32);
		for (int i = 0; !pinned && i < previous.n; i++)
		{
			SiftDerivedRecord r;

			(void) sift_derived_get(&previous, i, &r);
			if (r.link.derived_gen == 0 || !sift_u64set_add(&seen, r.link.derived_gen))
				continue;
			if (r.part.header_blk >= cut)
				pinned = true;
			else
			{
				const SiftPart *p = sift_part_open_desc(index, &r.part, sift_derived_part_id(index));

				if (sift_derived_part_touches_tail(p, cut, NULL))
					pinned = true;
			}
		}
		sift_u64set_free(&seen);
	}
	if (previous.input != NULL)
		sift_spool_close(previous.input);
	return pinned;
}

static bool
rehome_tail_meta_slabs(Relation index)
{
	const SiftColMetaPageData meta = sift_col_meta_read(index);
	const BlockNumber raw_hw = meta.high_water;
	const BlockNumber nblocks = RelationGetNumberOfBlocks(index);
	const BlockNumber hw = sift_fsm_effective_high_water(index, raw_hw, nblocks);
	const BlockNumber top = sift_fsm_slab_rehome_start(index, raw_hw);
	BlockNumber cut;
	uint32		shortage;
	uint32		used;
	bool		adopted = false;
	uint32 volatile moved = 0;

	if (top == InvalidBlockNumber || hw == 0 || hw > nblocks ||
		sift_maint_standby_blocks_tail() || sift_xid_unassignable())
		return false;
	cut = sift_fsm_rehome_cut(index, top, hw);
	if (cut >= hw)
		return false;
	used = sift_fsm_meta_used_from(index, cut);
	shortage = sift_fsm_meta_short_below(index, cut, true);
	if ((!shortage && !used) || derived_tail_pinned(index, &meta, cut))
		return false;
	while (shortage > 0)
	{
		uint32		left;

		(void) sift_fsm_slab_room_below(index, cut);
		left = sift_fsm_meta_short_below(index, cut, true);
		if (left >= shortage)
		{
			if (sift_fsm_meta_short_below(index, cut, false) > 0)
				return adopted;
			break;
		}
		adopted = true;
		shortage = left;
	}
	if (used > 0)
	{
		Relation	prev_meta = sift_fsm_meta_move_set(index);

		PG_TRY();
		{
			moved = sift_fsm_rehome_lists(index, cut);
		}
		PG_FINALLY();
		{
			sift_fsm_meta_move_set(prev_meta);
		}
		PG_END_TRY();
	}
	return adopted || moved > 0;
}

/* A reclamation turn, apart from refresh: the free end of the file given back, then the live tail of a ready derived index moved below a cut that gives back more than the move writes */
SiftMaintStep
sift_derived_reclaim_after(Relation index, const SiftMaintClaim *claim, uint64 skip_gen_from)
{
	const SiftDerivedOps *ops = sift_derived_ops(index);
	SiftTailShrinkResult shrink;
	uint64		truncated = 0;
	bool		moved;

	if (claim != NULL && sift_worker_paced() && sift_pacer_defer(claim->tier, RelationGetRelid(index)))
	{
		sift_maint_skip(SIFT_SKIP_PACER_OLTP);
		return SIFT_MSTEP_DEFERRED;
	}
	if (!sift_derived_reclaim_due(index))
		return SIFT_MSTEP_DONE;
	shrink = sift_fsm_tail_shrink(index, false);
	if (shrink.standby_skipped)
		sift_fsm_reclaim_maintenance(index);
	if (shrink.lock_skipped || shrink.standby_skipped || ops->relocate_tail == NULL ||
		sift_maint_step_spent(sift_f2_step_budget()))
		return SIFT_MSTEP_DONE;
	moved = move_ready_tail(index, ops, skip_gen_from);
	if (moved)
		truncated += sift_fsm_tail_shrink(index, true).blocks_truncated;
	if (rehome_tail_meta_slabs(index))
		truncated += sift_fsm_tail_shrink(index, true).blocks_truncated;
	if (!moved && truncated == 0)
		return SIFT_MSTEP_DONE;
	return !sift_maint_step_spent(sift_f2_step_budget()) && sift_derived_reclaim_due(index) ?
		SIFT_MSTEP_MORE : SIFT_MSTEP_DONE;
}

SiftMaintStep
sift_derived_reclaim(Relation index, const SiftMaintClaim *claim)
{
	return sift_derived_reclaim_after(index, claim, 0);
}
