/*
 * core/f2/fsm/check.c - what the allocator of format major 2 says of its own metadata: whether a block is one of the metadata slabs and the check of every list against the counts of the root (core/f2/fsm/fsm.c).
 */
#include "core/host.h"
#include "core/bounds.h"

#include "col/f2/meta.h"
#include "core/f2/fsm/int.h"
#include "core/memtrack.h"
#include "core/popcount.h"

bool
sift_fsm_is_meta_block(Relation rel, BlockNumber blk)
{
	uint32		holdoff = InterruptHoldoffCount;
	Buffer		buf = sift_fsm_share_root(rel);
	bool		is = false;

	PG_TRY();
	{
		SiftFsmSlabDir d = sift_fsm_dir_read(rel, BufferGetPage(buf), NULL);

		is = sift_fsm_dir_find(&d, blk) >= 0;
		sift_fsm_dir_free(&d);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, buf);
		PG_RE_THROW();
	}
	PG_END_TRY();
	UnlockReleaseBuffer(buf);
	return is;
}

/* The slabs cut at block from: the pages in use of those that start at or above it, the free pages and the number of those below */
typedef struct SlabSplit
{
	uint32		used;
	uint32		room;
	uint32		below;
	uint32		nslabs;
	BlockNumber top;
	bool		boundary;
} SlabSplit;

static SlabSplit
split_slabs(Relation rel, BlockNumber from)
{
	uint32		holdoff = InterruptHoldoffCount;
	Buffer		buf = sift_fsm_share_root(rel);
	SlabSplit	s = {0};

	PG_TRY();
	{
		SiftFsmSlabDir d = sift_fsm_dir_read(rel, BufferGetPage(buf), NULL);

		s.nslabs = d.n;

		for (uint32 k = 0; k < d.n; k++)
		{
			s.top = Max(s.top, d.slab[k]->start);
			s.boundary |= d.slab[k]->start == from;
			if (d.slab[k]->start >= from)
			{
				uint32		used = sift_fsm_slab_used(d.slab[k]);
				uint32		host = d.on[k] > 0 && d.slab[k] == &SIFT_FSM_CHAINP(d.page[d.on[k]])->slabs.slab[0] ? 1 : 0;

				s.used += used > host ? used - host : 0;
			}
			else
			{
				const SiftFsmSlab *sl = d.slab[k];
				uint32		limit = sl->start + sl->nblocks <= from ? sl->nblocks : from - sl->start;

				if (limit == sl->nblocks)
					s.room += sl->nblocks - sift_fsm_slab_used(sl);
				else
					for (uint32 w = 0; w * 64 < limit; w++)
					{
						uint32		rem = limit - w * 64;
						uint64		mask = rem >= 64 ? ~UINT64CONST(0) : (UINT64CONST(1) << rem) - 1;

						s.room += pg_popcount64(sl->free[w] & mask);
					}
				s.below++;
			}
		}
		sift_fsm_dir_free(&d);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, buf);
		PG_RE_THROW();
	}
	PG_END_TRY();
	UnlockReleaseBuffer(buf);
	return s;
}

/* A sparse slab can pin the tail even when data lies above it. Rehome it if the lower slabs already have room. */
BlockNumber
sift_fsm_slab_rehome_start(Relation rel, BlockNumber end)
{
	uint32		holdoff = InterruptHoldoffCount;
	Buffer		buf = sift_fsm_share_root(rel);
	BlockNumber start = InvalidBlockNumber;

	PG_TRY();
	{
		Page		root = BufferGetPage(buf);
		SiftFsmSlabDir d = sift_fsm_dir_read(rel, root, NULL);
		uint32		top = 0;

		for (uint32 k = 1; k < d.n; k++)
			if (d.slab[k]->start > d.slab[top]->start)
				top = k;
		if (top > 0)
		{
			const SiftFsmSlab *slab = d.slab[top];
			uint32		used = sift_fsm_slab_used(slab);
			uint32		host = d.on[top] > 0 && slab == &SIFT_FSM_CHAINP(d.page[d.on[top]])->slabs.slab[0] ? 1 : 0;

			if (slab->start + slab->nblocks == end)
			{
				BlockNumber run_start = slab->start;
				uint32		run_used = used > host ? used - host : 0;

				for (uint32 step = 0; step < d.n; step++)
				{
					uint32		prev = d.n;
					uint32		prev_used;
					uint32		prev_host;
					uint64		room_below = 0;

					for (uint32 k = 0; k < d.n; k++)
						if (d.slab[k]->start + d.slab[k]->nblocks == run_start)
						{
							prev = k;
							break;
						}
					if (prev == d.n)
						break;
					prev_used = sift_fsm_slab_used(d.slab[prev]);
					prev_host = d.on[prev] > 0 && d.slab[prev] == &SIFT_FSM_CHAINP(d.page[d.on[prev]])->slabs.slab[0] ? 1 : 0;
					prev_used = prev_used > prev_host ? prev_used - prev_host : 0;
					uint32		below = 0;

					for (uint32 k = 0; k < d.n; k++)
						if (d.slab[k]->start < d.slab[prev]->start)
						{
							room_below += d.slab[k]->nblocks - sift_fsm_slab_used(d.slab[k]);
							below++;
						}
					if (run_used + prev_used + Max(SIFT_FSM_REHOME_SLACK, sift_fsm_meta_reserve(below)) > room_below)
						break;
					run_used += prev_used;
					run_start = d.slab[prev]->start;
				}
				start = run_start;
			}
			else if (used > host && slab->nblocks >= used + SIFT_TAIL_SHRINK_MIN_BLOCKS &&
					 FSMM(root)->meta_free_count >= slab->nblocks + sift_fsm_meta_reserve(d.n - 1))
				start = slab->start;
		}
		sift_fsm_dir_free(&d);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, buf);
		PG_RE_THROW();
	}
	PG_END_TRY();
	UnlockReleaseBuffer(buf);
	return start;
}

/* Group slabs above a reusable hole so that the same directory need not be surveyed for each slab. */
BlockNumber
sift_fsm_rehome_cut(Relation rel, BlockNumber top, BlockNumber end)
{
	sift_phase_visit(sift_resource_id(col_tail_rehome, fsm_rehome_cut_visits, count));
	uint32		holdoff = InterruptHoldoffCount;
	Buffer		buf = sift_fsm_share_root(rel);
	BlockNumber cut = top;

	PG_TRY();
	{
		Page		root = BufferGetPage(buf);
		SiftFsmSlabDir d = sift_fsm_dir_read(rel, root, NULL);
		uint64		room = Min(sift_fsm_root_reusable(FSMM(root)), SIFT_FSM_MAX_EXTENT);

		for (uint32 i = 1; i < d.n; i++)
			if (d.slab[i]->start < cut && end - d.slab[i]->start <= room)
				cut = d.slab[i]->start;
		sift_fsm_dir_free(&d);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, buf);
		PG_RE_THROW();
	}
	PG_END_TRY();
	UnlockReleaseBuffer(buf);
	return cut;
}

bool
sift_fsm_rehome_ready(Relation rel, BlockNumber top, BlockNumber cut)
{
	SlabSplit	s = split_slabs(rel, cut);

	return s.boundary && s.top >= top;
}

uint32
sift_fsm_meta_used_from(Relation rel, BlockNumber from)
{
	return split_slabs(rel, from).used;
}

uint32
sift_fsm_meta_short_below(Relation rel, BlockNumber from, bool for_move)
{
	SlabSplit	s = split_slabs(rel, from);
	uint32		want = s.used + (for_move ? Max(SIFT_FSM_REHOME_SLACK, sift_fsm_meta_reserve(s.below)) : 0);

	return want > s.room ? want - s.room : 0;
}

uint32
sift_fsm_meta_move_short_below(Relation rel, BlockNumber cut, uint32 pages, bool exclusive)
{
	SlabSplit	s = split_slabs(rel, cut);

	if (exclusive)
		return pages > s.room ? pages - s.room : 0;
	/* The allocator checks the reserve before taking the last page. */
	if (s.room >= pages - 1 + sift_fsm_meta_reserve(s.nslabs))
		return 0;
	return pages - 1 + sift_fsm_meta_reserve(s.nslabs + 1) - s.room;
}

SiftFsmStats
sift_fsm_check(Relation rel)
{
	SiftFsmStats st = {0};
	MemoryContext scratch = sift_mem_allocset_create(CurrentMemoryContext, "sift fsm check");
	MemoryContext old = MemoryContextSwitchTo(scratch);
	Buffer		buf0 = sift_col_meta_lock(rel, BUFFER_LOCK_SHARE);
	const SiftColMetaPageData *meta = SIFT_COL_META(BufferGetPage(buf0));
	Buffer		rootbuf = sift_fsm_share_root(rel);
	Page		root = BufferGetPage(rootbuf);
	SiftFsmMetaPageData *m = FSMM(root);
	ExtVec		all = {0}, pages = {0}, queue = {0};
	SiftFsmSlabDir dir;
	uint64		freebits = 0,
				tail_end;

	tail_end = meta->high_water;
	for (int k = 0; k < SIFT_FSM_NCLASSES; k++)
	{
		ExtVec		ready = {0};

		CHECK_FOR_INTERRUPTS();
		sift_fsm_walk_list(rel, m->class_head[k], k, &ready, &pages);
		if ((uint64) ready.n != m->class_free_extents[k])
			SIFT_CORRUPT(rel, "Class %d lists %zu extents, the root counts %u.", k, (size_t) ready.n, m->class_free_extents[k]);
		for (Size i = 0; i < ready.n; i++)
		{
			CHECK_FOR_INTERRUPTS();
			if (ready.v[i].nblocks != SIFT_FSM_CLASS_BLOCKS(k) || ready.v[i].start < meta->meta_slab_end)
				SIFT_CORRUPT(rel, "A free extent of class %d is %u blocks at block %u.", k, ready.v[i].nblocks, ready.v[i].start);
			st.class_blocks[k] += ready.v[i].nblocks;
			sift_fsm_extvec_add(&all, ready.v[i].start, ready.v[i].nblocks, InvalidFullTransactionId);
		}
		st.class_extents[k] = (uint32) ready.n;
	}
	sift_fsm_walk_list(rel, m->quarantine_head, SIFT_FSM_CLASS_QUEUE, &queue, &pages);
	if ((uint64) queue.n != m->quarantine_extents)
		SIFT_CORRUPT(rel, "The queue lists %zu extents, the root counts %u.", (size_t) queue.n, m->quarantine_extents);
	for (Size i = 0; i < queue.n; i++)
	{
		CHECK_FOR_INTERRUPTS();
		st.quarantine_blocks += queue.v[i].nblocks;
		sift_fsm_extvec_add(&all, queue.v[i].start, queue.v[i].nblocks, InvalidFullTransactionId);
	}
	if (st.quarantine_blocks != m->quarantine_blocks)
		SIFT_CORRUPT(rel, "The queue holds %llu blocks, the root counts %llu.", (unsigned long long) st.quarantine_blocks, (unsigned long long) m->quarantine_blocks);
	sift_fsm_walk_struct_queue(rel, root, &all, &pages);
	st.struct_pending_blocks = sift_fsm_struct_pending(root);
	if (((meta->common.compat_flags & SIFT_COMPAT_FSM_STRUCT_Q) != 0) != sift_fsm_root_has_struct(root))
		SIFT_CORRUPT(rel, "The structural queue format disagrees with the metapage.");
	if (((meta->common.ro_compat_flags & SIFT_ROCOMPAT_FSM_ROOT_V2) != 0) != sift_fsm_root_v2(root))
		SIFT_CORRUPT(rel, "The allocator root version disagrees with the metapage.");
	if (sift_fsm_root_v2(root))
	{
		SiftFsmRootV2 summary = {0};

		for (Size i = 0; i < queue.n; i++)
			sift_fsm_quarantine_note(&summary, queue.v[i].safexid);
		if (summary.quarantine_min_count != FSMV2(root)->quarantine_min_count ||
			!FullTransactionIdEquals(summary.quarantine_min_safexid, FSMV2(root)->quarantine_min_safexid))
			SIFT_CORRUPT(rel, "The allocator root disagrees with the quarantine horizons.");
	}
	dir = sift_fsm_dir_read(rel, root, NULL);
	if (((meta->common.ro_compat_flags & SIFT_ROCOMPAT_FSM_CHAIN) != 0) != (dir.npages > 1))
		SIFT_CORRUPT(rel, "The root names %d pages of metadata slabs, the metapage says %s.", dir.npages - 1, (meta->common.ro_compat_flags & SIFT_ROCOMPAT_FSM_CHAIN) ? "some" : "none");
	for (uint32 k = 0; k < dir.n; k++)
	{
		CHECK_FOR_INTERRUPTS();
		for (int w = 0; w < SIFT_FSM_META_SLAB / 64; w++)
			freebits += pg_popcount64(dir.slab[k]->free[w]);
		st.meta_total += dir.slab[k]->nblocks;
	}
	if (freebits != m->meta_free_count)
		SIFT_CORRUPT(rel, "The slabs have %llu free blocks, the root counts %u.", (unsigned long long) freebits, m->meta_free_count);
	sift_fsm_ext_sort(&all);
	for (Size i = 0; i < all.n; i++)
	{
		CHECK_FOR_INTERRUPTS();
		if ((uint64) all.v[i].start + all.v[i].nblocks > meta->high_water ||
			(i > 0 && (uint64) all.v[i - 1].start + all.v[i - 1].nblocks > all.v[i].start))
			SIFT_CORRUPT(rel, "Free or queued extents overlap or pass the high-water mark at block %u.", all.v[i].start);
	}
	for (Size i = all.n; i-- > 0 && (uint64) all.v[i].start + all.v[i].nblocks == tail_end;)
	{
		st.tail_blocks += all.v[i].nblocks;
		tail_end = all.v[i].start;
	}
	st.meta_free = freebits;
	{
		ExtVec		idle = {0};

		sift_fsm_slabs_idle(rel, SLABS(root), m->meta_free_count, meta->high_water, false, &idle);
		for (Size i = 0; i < idle.n; i++)
			st.meta_idle += idle.v[i].nblocks;
	}
	st.quarantine_extents = (uint32) queue.n;
	st.pages = (uint32) pages.n + dir.npages - 1;
	sift_fsm_dir_free(&dir);
	UnlockReleaseBuffer(rootbuf);
	UnlockReleaseBuffer(buf0);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(scratch);
	return st;
}

SiftFsmStats
sift_fsm_stats_fast(Relation rel)
{
	SiftFsmStats st = {0};
	Buffer		rootbuf = sift_fsm_share_root(rel);
	Page		root = BufferGetPage(rootbuf);
	const SiftFsmMetaPageData *m = FSMM(root);
	const SiftFsmSlabTable *t = SLABS(root);

	for (int k = 0; k < SIFT_FSM_NCLASSES; k++)
	{
		st.class_extents[k] = m->class_free_extents[k];
		st.class_blocks[k] = (uint64) m->class_free_extents[k] * SIFT_FSM_CLASS_BLOCKS(k);
	}
	st.quarantine_blocks = m->quarantine_blocks;
	st.struct_pending_blocks = sift_fsm_struct_pending(root);
	st.quarantine_extents = m->quarantine_extents;
	st.meta_free = m->meta_free_count;
	for (uint32 i = 0; i < t->nslabs; i++)
		st.meta_total += t->slab[i].nblocks;
	UnlockReleaseBuffer(rootbuf);
	return st;
}

uint64
sift_fsm_tail_blocks_and_slab(Relation rel, BlockNumber hw, BlockNumber nblocks, bool *has_end_slab)
{
	uint64		tail = nblocks > hw ? (uint64) (nblocks - hw) : 0;
	Buffer		rootbuf = sift_fsm_share_root(rel);
	Page		root = BufferGetPage(rootbuf);
	const SiftFsmSlabTable *t = SLABS(root);
	const SiftFsmSlab *end_slab = sift_fsm_slab_ending_at(t, hw);

	if (has_end_slab != NULL)
		*has_end_slab = end_slab != NULL;
	if (end_slab != NULL)
	{
		uint32		used = sift_fsm_slab_used(end_slab);

		if (used == 0 && t->nslabs > SIFT_FSM_KEEP_SLABS &&
			FSMM(root)->meta_free_count >= end_slab->nblocks + sift_fsm_meta_reserve(t->nslabs - 1))
			tail += end_slab->nblocks;
		else if (used > 0)
		{
			uint32		keep = Max(sift_fsm_slab_used_prefix(end_slab), (uint32) SIFT_FSM_SLAB_FIRST);

			if (end_slab->nblocks >= keep + SIFT_TAIL_SHRINK_MIN_BLOCKS &&
				FSMM(root)->meta_free_count >= (end_slab->nblocks - keep) + sift_fsm_meta_reserve(t->nslabs))
				tail += end_slab->nblocks - keep;
		}
	}
	UnlockReleaseBuffer(rootbuf);
	return tail;
}

uint64
sift_fsm_tail_blocks_fast(Relation rel, BlockNumber hw, BlockNumber nblocks)
{
	return sift_fsm_tail_blocks_and_slab(rel, hw, nblocks, NULL);
}

/* Exclude unextended free metadata slab blocks past physical EOF from reported high_water. */
BlockNumber
sift_fsm_effective_high_water(Relation rel, BlockNumber hw, BlockNumber nblocks)
{
	uint32		holdoff;
	Buffer		buf;
	uint64		unwritten_free = 0;

	if (hw <= nblocks)
		return hw;
	holdoff = InterruptHoldoffCount;
	buf = sift_fsm_share_root(rel);
	PG_TRY();
	{
		SiftFsmSlabDir d = sift_fsm_dir_read(rel, BufferGetPage(buf), NULL);

		for (uint32 k = 0; k < d.n; k++)
		{
			const SiftFsmSlab *s = d.slab[k];
			uint32		from;

			if ((uint64) s->start + s->nblocks <= nblocks)
				continue;
			from = nblocks > s->start ? nblocks - s->start : 0;
			for (uint32 b = from; b < s->nblocks; b++)
				if ((s->free[b / 64] & (UINT64CONST(1) << (b % 64))) != 0)
					unwritten_free++;
		}
		sift_fsm_dir_free(&d);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, buf);
		PG_RE_THROW();
	}
	PG_END_TRY();
	UnlockReleaseBuffer(buf);
	unwritten_free = Min(unwritten_free, (uint64) (hw - nblocks));
	return (BlockNumber) ((uint64) hw - unwritten_free);
}

uint64
sift_fsm_root_reusable(const SiftFsmMetaPageData *m)
{
	uint64		reusable = 0;

	for (int k = 0; k < SIFT_FSM_NCLASSES; k++)
		reusable += (uint64) m->class_free_extents[k] * SIFT_FSM_CLASS_BLOCKS(k);
	return reusable;
}

uint64
sift_fsm_reusable_blocks(Relation rel)
{
	Buffer		root = sift_fsm_share_root(rel);
	uint64		reusable;

	reusable = sift_fsm_root_reusable(FSMM(BufferGetPage(root)));
	UnlockReleaseBuffer(root);
	return reusable;
}
