/*
 * core/f2/fsm/reclaim.c - the reclaim of the allocator of format major 2 (core/f2/fsm/fsm.h): the matured extents of the quarantine join the free lists, and the lists are written anew.
 */
#include "core/host.h"
#include "core/bounds.h"

#include "miscadmin.h"

#include "core/damage.h"
#include "core/limits.h"

#include "col/f2/meta.h"
#include "col/f2/scope/bridge.h"
#include "core/f2/fsm/fsm.h"
#include "core/maint/pace.h"
#include "core/f2/fsm/int.h"
#include "core/f2/fsm/merge.h"
#include "core/f2/walk.h"
#include "core/memtrack.h"
#include "core/horizon.h"
#include "core/maint/maint.h"
#include "core/page_io.h"
#include "core/shm/struct_epoch.h"
#include "core/wal_conflict.h"

/* lag: the standby-safe horizon an extent's id must precede too; invalid while no physical standby streams, and when the quarantine holds over a tenth of the index, which is then released at the raw horizon */
static FullTransactionId quarantine_lag(const FsmCtx *c, uint64 held)
{
	return sift_fsm_quarantine_lag(c->rel, held, c->standby_lag);
}

/*
 * The horizon and whether a VACUUM reads lock-free, looked at before block 0 is locked (they read the catalog and the lock table): an extent released after the look has a safexid
 * no older than the next xid then, which the horizon does not pass, so it is not matured by a look that came before it. A queue that is empty asks for neither
 */
void
sift_fsm_ctx_horizon(FsmCtx *c)
{
	Buffer		rootbuf;
	bool		queued;
	FullTransactionId self_fence = InvalidFullTransactionId;
	sift_struct_epoch_attach();
	rootbuf = sift_fsm_share_root(c->rel);
	queued = FSMM(BufferGetPage(rootbuf))->quarantine_head != InvalidBlockNumber;
	UnlockReleaseBuffer(rootbuf);
	c->horizon = queued ? sift_horizon(c->rel) : InvalidFullTransactionId;
	/* A reader of a pruned bridge already holds its vacuum page pin. */
	if (queued)
		sift_f2s_bridge_attach();
	c->vacuum_reading = queued && sift_horizon_vacuum_reading_other(c->rel, &self_fence);
	if (queued && !c->vacuum_reading && FullTransactionIdIsValid(self_fence) && FullTransactionIdPrecedes(self_fence, c->horizon))
		c->horizon = self_fence;
	c->standby_lag = queued && sift_maint_standby_streams() ? sift_standby_safe_horizon(c->rel, false) : InvalidFullTransactionId;
}

static bool xid_matured(const FsmCtx *c, FullTransactionId safexid, FullTransactionId lag)
{
	if (!FullTransactionIdIsValid(safexid))
		return true;
	if (c->exclusive)
		return !FullTransactionIdIsValid(c->standby_horizon) || FullTransactionIdPrecedes(safexid, c->standby_horizon);
	if (c->vacuum_reading || (FullTransactionIdIsValid(lag) && !FullTransactionIdPrecedes(safexid, lag)))
		return false;
	return FullTransactionIdPrecedes(safexid, c->horizon);
}

static bool matured(const FsmCtx *c, const SiftFsmExtent *q, FullTransactionId lag)
{
	return xid_matured(c, q->safexid, lag) && (!FullTransactionIdIsValid(q->safexid) ||
											!sift_f2s_bridge_fence(c->rel, q->start, q->nblocks, q->safexid));
}

static uint32 blocks_below(const SiftFsmExtent *q, BlockNumber end)
{
	return q->start >= end ? 0 : Min(q->nblocks, end - q->start);
}

static uint32
pages_within(const SiftFsmSlab *s, const ExtVec *pages)
{
	uint32		n = 0;
	for (Size i = 0; i < pages->n; i++)
		n += pages->v[i].start >= s->start && pages->v[i].start < s->start + s->nblocks;
	return n;
}

/* A tail slab occupied only by list pages can move into the first run with room for its reserve. */
static const SiftFsmSlab *
plan_slab_move(Page root, BlockNumber end, const FsmMerge *merge, const ExtVec *queue_pages, const ExtVec listed_pages[], SiftFsmExtent *home)
{
	sift_phase_visit(sift_resource_id(core_fsm_reclaim, plan_slab_move_visits, count));
	const SiftFsmSlabTable *t = SLABS(root);
	const SiftFsmSlab *old = sift_fsm_slab_ending_at(t, end);
	uint32		held, need;
	if (old == NULL || t->nslabs >= sift_limit(fsm_root_slabs, SIFT_FSM_ROOT_SLABS))
		return NULL;
	held = pages_within(old, queue_pages);
	for (int k = 0; k < SIFT_FSM_NCLASSES; k++)
		held += pages_within(old, &listed_pages[k]);
	if (held == 0 || held != sift_fsm_slab_used(old))
		return NULL;
	need = Min(old->nblocks, pg_nextpower2_32(held + sift_fsm_meta_reserve(t->nslabs)));
	if (need <= merge->largest && merge->first[need] < old->start)
	{
		*home = (SiftFsmExtent) {.start = merge->first[need], .nblocks = need};
		return old;
	}
	return NULL;
}

/* The blocks of the slabs a pass takes or gives back, apart by where their slab is: the root's change in the record that switches the lists, the chain's in records of their own */
typedef struct SlabBlocks
{
	BlockNumber *root;
	BlockNumber *chain;
	int			nroot;
	int			nchain;
} SlabBlocks;

static SlabBlocks slab_blocks(int max)
{
	return (SlabBlocks) {.root = palloc(Max(max, 1) * sizeof(BlockNumber)),.chain = palloc(Max(max, 1) * sizeof(BlockNumber))};
}

static void slab_blocks_add(SlabBlocks *b, const SiftFsmSlabDir *d, BlockNumber blk)
{
	int			k = sift_fsm_dir_find(d, blk);
	if (k >= 0 && d->on[k] > 0)
		b->chain[b->nchain++] = blk;
	else
		b->root[b->nroot++] = blk;
}

typedef enum RepackMode
{
	REPACK_RECLAIM,
	REPACK_RELIST,
	REPACK_PREVIEW
} RepackMode;

/* Write replacement pages before switching the root. If space is short, return
 * matured metadata to the bitmaps first, then retry the full merge. */
static uint64
repack_lists(FsmCtx *c, BlockNumber *new_hw, RepackMode mode)
{
	sift_phase_visit(sift_resource_id(core_fsm_reclaim, repack_lists_visits, count));
	MemoryContext scratch = sift_mem_allocset_create(CurrentMemoryContext, "sift fsm repack");
	MemoryContext old = MemoryContextSwitchTo(scratch);
	Relation	rel = c->rel;
	bool		claimed = false,
				claim_from_data = false,
				meta_only = false,
				slab_moved = false;
	uint64		freed_before = 0;
	const bool replayed = sift_fsm_payload_replayed(rel, BufferGetPage(c->buf0), InvalidXLogRecPtr);
	const BlockNumber file_end = mode == REPACK_PREVIEW ? RelationGetNumberOfBlocks(rel) : InvalidBlockNumber;

	for (;;)
	{
		CHECK_FOR_INTERRUPTS();
		MemoryContextReset(scratch);
		BlockNumber hw = new_hw != NULL ? sift_fsm_high_water(c) : 0,
					cut = InvalidBlockNumber;
		SiftFsmExtent home = {0};
		const SiftFsmSlab *vacated = NULL;
		bool		preview = mode == REPACK_PREVIEW;
		ExtVec		pages = {0}, idle = {0}, listed_pages[SIFT_FSM_NCLASSES] = {{0}};
		FsmOutput	byclass[SIFT_FSM_NCLASSES] = {{0}};
		FsmPending	pending = {0};
		SiftSpoolPool pool = {.budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 4)};
		FsmMerge	merge = {0};
		BlockNumber *taken = NULL;
		bool		keep[SIFT_FSM_NCLASSES] = {false};
		uint32		holdoff = InterruptHoldoffCount;
		Buffer		rootbuf = sift_fsm_lock_root(rel);
		int			newpages = 0,
					action = 0;
		uint64		freed = freed_before;
		FullTransactionId max_matured = InvalidFullTransactionId;
		SlabBlocks	take = {0};
		SiftSpool  *put_root = NULL, *put_chain = NULL;
		uint64		metafree = 0;

		PG_TRY();
		{
			Page		root = BufferGetPage(rootbuf);
			SiftFsmSlabDir dir;
			SiftFsmMetaPageData *m = FSMM(root);
			bool		lists_changed = false;
			uint32		meta_free = m->meta_free_count;
			FullTransactionId lag = quarantine_lag(c, m->quarantine_blocks);

			if (new_hw == NULL && mode != REPACK_RELIST &&
				(!replayed || m->quarantine_head == InvalidBlockNumber ||
				 (sift_fsm_root_v2(root) && !xid_matured(c, FSMV2(root)->quarantine_min_safexid, lag))))
			{
				action = 1;
				goto unlock_root;
			}
			dir = sift_fsm_dir_read(rel, root, NULL);
			merge.added = fsm_sort_begin(false);
			if (!preview)
			{
				pending.stream = sift_spool_pool(&pool);
				put_root = sift_spool_pool(&pool);
				put_chain = sift_spool_pool(&pool);
			}
			SiftWalk walk;

			walk = SIFT_WALK_INIT(rel, "the allocator quarantine");
			for (BlockNumber blk = m->quarantine_head; sift_walk_on(&walk, blk);)
			{
				Buffer		buf = sift_fsm_share_list_page(rel, blk, SIFT_FSM_CLASS_QUEUE);
				PGAlignedBlock copy;
				const SiftFsmPageData *page = FSMP(copy.data);

				memcpy(copy.data, BufferGetPage(buf), BLCKSZ);
				UnlockReleaseBuffer(buf);
				sift_fsm_extvec_add(&pages, blk, 1, InvalidFullTransactionId);
				blk = page->next_blk;
				for (uint32 i = 0; i < page->nentries; i++)
				{
					const SiftFsmExtent *q = &page->ext[i];
					int			slab = sift_fsm_dir_find(&dir, q->start);
					bool		meta = slab >= 0;

					if (!replayed || !matured(c, q, lag) || (meta_only && !meta))
					{
						if (!preview)
						{
							sift_spool_write(pending.stream, q, sizeof(*q));
							pending.n++;
							pending.blocks += q->nblocks;
							sift_fsm_quarantine_note(&pending.summary, q->safexid);
						}
						continue;
					}
					if (FullTransactionIdFollows(q->safexid, max_matured))
						max_matured = q->safexid;
					if (!meta)
					{
						fsm_sort_put(merge.added, q->start, q->nblocks);
						freed += blocks_below(q, file_end);
					}
					else
					{
						if (!preview)
						{
							SiftSpool  *put = dir.on[slab] ? put_chain : put_root;

							sift_spool_write(put, &(SiftExtent) {q->start, q->nblocks}, sizeof(SiftExtent));
						}
						metafree += blocks_below(q, file_end);
					}
				}
			}
			if (new_hw == NULL && mode != REPACK_RELIST && (meta_only ? metafree == 0 : m->quarantine_extents == pending.n))
				action = 1;
			else
			{
				merge.listed = fsm_sort_begin(!preview);
				for (int k = 0; k < SIFT_FSM_NCLASSES && !meta_only; k++)
				{
					SiftWalk	list = SIFT_WALK_INIT(rel, "an allocator class");

					for (BlockNumber blk = m->class_head[k]; sift_walk_on(&list, blk);)
					{
						Buffer		buf = sift_fsm_share_list_page(rel, blk, k);
						PGAlignedBlock copy;
						const SiftFsmPageData *page = FSMP(copy.data);

						memcpy(copy.data, BufferGetPage(buf), BLCKSZ);
						UnlockReleaseBuffer(buf);
						sift_fsm_extvec_add(&listed_pages[k], blk, 1, InvalidFullTransactionId);
						for (uint32 i = 0; i < page->nentries; i++)
							fsm_sort_put(merge.listed, page->ext[i].start, page->ext[i].nblocks);
						blk = page->next_blk;
					}
				}
				if (new_hw != NULL && !meta_only && !claimed)
				{
					sift_fsm_slabs_idle(rel, SLABS(root), meta_free, hw, c->trim_inner_slabs, &idle);
					for (Size i = 0; i < idle.n; i++)
					{
						fsm_sort_put(merge.added, idle.v[i].start, idle.v[i].nblocks);
						meta_free -= idle.v[i].nblocks;
					}
				}
				if (!preview)
					merge.runs = sift_spool_pool(&pool);
				merge_runs(rel, &merge);
				merge.added = NULL;
				if (claim_from_data && SLABS(root)->nslabs < sift_limit(fsm_root_slabs, SIFT_FSM_ROOT_SLABS))
				{
					uint32		need = sift_fsm_next_slab_blocks(SLABS(root));

					if (need <= merge.largest)
						home = (SiftFsmExtent) {.start = merge.first[need], .nblocks = need};
				}
				if (new_hw != NULL && !meta_only)
				{
					BlockNumber start = tail_start(&merge, hw, home);

					if (start < hw)
						cut = start;
					if (!claimed && !slab_moved && home.nblocks == 0)
						vacated = plan_slab_move(root, start, &merge, &pages, listed_pages, &home);
					if (preview)
					{
						*new_hw = vacated ? tail_start(&merge, vacated->start, home) : start;
						freed_before = freed + metafree;
						action = 1;
						goto unlock_root;
					}
				}
				for (int k = 0; k < SIFT_FSM_NCLASSES; k++)
					byclass[k].stream = sift_spool_pool(&pool);
				split_runs(&merge, home, cut, byclass);
				for (int k = 0; k < SIFT_FSM_NCLASSES && !meta_only; k++)
				{
					keep[k] = byclass[k].matched == byclass[k].n && byclass[k].n == m->class_free_extents[k] &&
						(vacated == NULL || pages_within(vacated, &listed_pages[k]) == 0);
					if (!keep[k])
					{
						lists_changed = true;
						newpages += sift_fsm_pages_for(byclass[k].n);
						for (Size i = 0; i < listed_pages[k].n; i++)
							sift_fsm_extvec_add(&pages, listed_pages[k].v[i].start, 1, InvalidFullTransactionId);
					}
				}
				if (!lists_changed && m->quarantine_extents == pending.n && idle.n == 0 && home.nblocks == 0 && cut == InvalidBlockNumber)
				{
					if (new_hw != NULL)
						*new_hw = hw;
					action = 1;
				}
				else if ((newpages += sift_fsm_queue_pages_for(pending.n)) > (int) (meta_free + home.nblocks))
					action = 2;
				else
				{
					PGAlignedBlock copy;
					taken = palloc(Max(newpages, 1) * sizeof(BlockNumber));
					(void) sift_wal_snapshot_conflict(rel, InvalidBlockNumber, max_matured);
					memcpy(copy.data, root, BLCKSZ);
					sift_fsm_slabs_drop(copy.data, &idle);
					if (home.nblocks > 0)
						sift_fsm_slab_add(copy.data, home.start, home.nblocks);
					sift_fsm_dir_free(&dir);
					dir = sift_fsm_dir_read(rel, copy.data, NULL);
					take = slab_blocks(newpages);
					for (int i = 0; i < newpages; i++)
						slab_blocks_add(&take, &dir, (taken[i] = sift_fsm_dir_take(&dir)));
					for (Size i = 0; i < pages.n; i++)
					{
						BlockNumber blk = pages.v[i].start;
						int			k = sift_fsm_dir_find(&dir, blk);
						SiftSpool  *put = k >= 0 && dir.on[k] ? put_chain : put_root;

						sift_spool_write(put, &(SiftExtent) {blk, 1}, sizeof(SiftExtent));
					}
				}
			}
		unlock_root:
			UnlockReleaseBuffer(rootbuf);
		}
		PG_CATCH();
		{
			sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, rootbuf);
			PG_RE_THROW();
		}
		PG_END_TRY();
		if (merge.listed)
			tuplesort_end(merge.listed);
		if (merge.added)
			tuplesort_end(merge.added);
		if (merge.runs)
			sift_spool_close(merge.runs);
		if (action == 0)
		{
			SiftXlog	x = {0};
			SiftNewPageLog lists = SIFT_NEWLOG_BEGIN(rel);
			BlockNumber heads[SIFT_FSM_NCLASSES], batch[SIFT_FSM_PAGE_CAP];
			int			n = 0;
			BlockNumber qhead = InvalidBlockNumber, qtail = InvalidBlockNumber;

			sift_fsm_slab_mark(rel, take.chain, take.nchain, false);
			sift_fsm_repack_lists_newlog_try(rel, &lists, byclass, keep, meta_only, &pending, taken,
											 heads, &qhead, &qtail, InterruptHoldoffCount);
			sift_fsm_repack_write_try(c, &x, &idle, home, take.root, take.nroot, put_root,
									  heads, byclass, keep, meta_only, qhead, qtail, &pending, new_hw, cut, InterruptHoldoffCount);
			sift_spool_rewind(put_chain);
			for (uint64 off = 0; off < sift_spool_len(put_chain); off += sizeof(SiftExtent))
			{
				SiftExtent	e;

				sift_spool_read(put_chain, &e, sizeof(e));
				for (uint32 b = 0; b < e.nblocks; b++)
				{
					batch[n++] = e.start + b;
					if (n == lengthof(batch))
					{
						sift_fsm_slab_mark(rel, batch, n, true);
						n = 0;
					}
				}
			}
			sift_fsm_slab_mark(rel, batch, n, true);
		}
		for (int k = 0; k < SIFT_FSM_NCLASSES; k++)
			if (byclass[k].stream)
				sift_spool_close(byclass[k].stream);
		if (pending.stream)
		{
			sift_spool_close(pending.stream);
			sift_spool_close(put_root);
			sift_spool_close(put_chain);
		}
		if (action == 1)
			break;
		if (action == 2)
		{
			if (!meta_only && metafree > 0)
				meta_only = true;
			else if (!claim_from_data)
				claim_from_data = true;
			else
			{
				sift_fsm_claim_slab(c);
				claimed = true;
				claim_from_data = false;
			}
			continue;
		}

		freed += metafree;
		claim_from_data = false;
		if (vacated != NULL)
		{
			slab_moved = true;
			freed_before = freed;
			continue;
		}
		if (meta_only)
		{
			freed_before = freed;
			meta_only = false;
			continue;
		}
		if (new_hw != NULL && metafree > 0)
		{
			sift_fsm_recycle_tail_slabs(c);
			freed_before = freed;
			continue;
		}
		if (new_hw != NULL)
			*new_hw = cut != InvalidBlockNumber ? cut : hw;
		freed_before = freed;
		break;
	}
	Size freed = MemoryContextMemAllocated(scratch, true);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(scratch);
	sift_mem_release_os(freed);
	return freed_before;
}

#define RECLAIM_REPACK_EXTENTS	32
#define RECLAIM_BATCH_EXTENTS	512

static uint64
list_extents(const SiftFsmMetaPageData *m)
{
	uint64		n = m->quarantine_extents;
	for (int k = 0; k < SIFT_FSM_NCLASSES; k++)
		n += m->class_free_extents[k];
	return n;
}

/* Repacking coalesces both sides of a release when the complete lists fit in one bounded pass. */
static bool fits_repack(Page root)
{
	const SiftFsmMetaPageData *m = FSMM(root);

	return list_extents(m) <= RECLAIM_REPACK_EXTENTS && m->quarantine_blocks <= RECLAIM_REPACK_EXTENTS * SIFT_FSM_MAX_EXTENT;
}

bool
sift_fsm_coalesce_lists(FsmCtx *c, int target)
{
	Buffer		rootbuf;
	Page		root;
	const SiftFsmMetaPageData *m;
	bool		small, changed;

	if (c->in_reclaim || c->coalesced)
		return false;
	c->coalesced = true;
	sift_fsm_ctx_exclusive(c);
	rootbuf = sift_fsm_share_root(c->rel);
	root = BufferGetPage(rootbuf);
	m = FSMM(root);
	small = list_extents(m) <= SIFT_FSM_PAGE_CAP &&
		(m->quarantine_head == InvalidBlockNumber ||
		 (sift_fsm_root_v2(root) && xid_matured(c, FSMV2(root)->quarantine_min_safexid, quarantine_lag(c, m->quarantine_blocks))));
	UnlockReleaseBuffer(rootbuf);
	c->in_reclaim = true;
	if (small)
	{
		(void) repack_lists(c, NULL, REPACK_RELIST);
		changed = true;
	}
	else
		changed = sift_fsm_coalesce_window(c, target);
	c->in_reclaim = false;
	return changed;
}

/* Preview the locked cut and the replayed blocks below EOF that only the cut lock would mature. */
void
sift_fsm_preview_cut(FsmCtx *c, void *arg)
{
	ReclaimArg *a = arg;

	a->freed = repack_lists(c, a->new_hw, REPACK_PREVIEW);
}

/* Rotate an unfinished page to the tail so an old snapshot cannot hide mature entries on later pages. */
static int release_class(Relation rel, Page root, SiftXlog *x, const SiftFsmExtent *e)
{
	return sift_fsm_slab_contains_in(rel, root, x, e->start) ? SIFT_FSM_NCLASSES : sift_fsm_class_floor(e->nblocks);
}

static int
promote_entries(FsmCtx *c, SiftXlog *x, Page root, SiftFsmPageData *q, const bool *eligible, int first, int limit)
{
	SiftFsmExtent pieces[SIFT_FSM_PAGE_CAP];
	int slots[SIFT_FSM_PAGE_CAP];
	int cls = release_class(c->rel, root, x, &q->ext[first]);
	int n = 0;

	for (int i = first; i < q->nentries && n < limit; i++)
	{
		SiftFsmExtent piece = q->ext[i];

		if (piece.nblocks == 0 || !eligible[i] || release_class(c->rel, root, x, &piece) != cls)
			continue;
		piece.safexid = InvalidFullTransactionId;
		if (cls == SIFT_FSM_NCLASSES)
		{
			uint32 k = 0;

			for (; k < piece.nblocks && sift_fsm_slab_can_put(c->rel, root, x, piece.start + k); k++)
				sift_fsm_slab_put(c->rel, x, root, piece.start + k);
			if (k == 0)
				break;
			piece.nblocks = k;
		}
		else
			piece.nblocks = SIFT_FSM_CLASS_BLOCKS(cls);
		slots[n] = i;
		pieces[n++] = piece;
	}
	if (cls != SIFT_FSM_NCLASSES)
		n = sift_fsm_push_class_in(c, x, root, cls, pieces, n);
	for (int i = 0; i < n; i++)
	{
		SiftFsmExtent *e = &q->ext[slots[i]];

		e->start += pieces[i].nblocks;
		e->nblocks -= pieces[i].nblocks;
		FSMM(root)->quarantine_blocks -= pieces[i].nblocks;
		if (e->nblocks == 0)
		{
			FSMM(root)->quarantine_extents--;
			if (FullTransactionIdEquals(FSMV2(root)->quarantine_min_safexid, e->safexid))
				FSMV2(root)->quarantine_min_count--;
		}
	}
	return n;
}

static bool
compact_queue(SiftFsmPageData *q, bool *eligible)
{
	int			n = 0;
	bool		more = false;
	SiftQueueDirectory dir = *FSMQ(q);

	for (int i = 0; i < q->nentries; i++)
		if (q->ext[i].nblocks > 0)
		{
			q->ext[n] = q->ext[i];
			Assert(n < SIFT_FSM_PAGE_CAP);
			more |= eligible[i];
			eligible[n++] = eligible[i];
		}
	memset(q->ext + n, 0, (q->nentries - n) * sizeof(SiftFsmExtent));
	q->nentries = n;
	*FSMQ(q) = dir;
	return more || !n;
}

static pg_noinline int
reclaim_step_try(FsmCtx *c, SiftXlog *x, BlockNumber head, bool *eligible, int *promoted,
				 FullTransactionId conflict, int before, uint32 holdoff)
{
	int			res = 0;

	PG_TRY();
	{
		Relation	rel = c->rel;
		Page		root,
					page;
		SiftFsmPageData *queue;
		int			first = 0,
					n;

		*x = sift_xlog_start(rel);
		root = sift_xlog_register(x, sift_fsm_lock_root(rel), 0);
		page = sift_xlog_register(x, sift_fsm_lock_list_page(rel, head, SIFT_FSM_CLASS_QUEUE), 0);
		queue = FSMP(page);
		while (first < queue->nentries && !eligible[first])
			first++;
		if (first == queue->nentries || *promoted == RECLAIM_BATCH_EXTENTS)
		{
			if (queue->nentries == 0)
			{
				FSMM(root)->quarantine_head = queue->next_blk;
				if (FSMM(root)->quarantine_tail == head)
					FSMM(root)->quarantine_tail = InvalidBlockNumber;
				sift_fsm_slab_put(rel, x, root, head);
				sift_fsm_root_seal(root);
				sift_fsm_xlog_done(c, x);
			}
			else
				sift_fsm_xlog_abort_own(c, x);
			res = 1;
		}
		else
		{
			n = promote_entries(c, x, root, queue, eligible, first, RECLAIM_BATCH_EXTENTS - *promoted);
			if (n == 0)
			{
				sift_fsm_xlog_abort_own(c, x);
				res = 2;
			}
			else
			{
				if (*promoted == before)
					(void) sift_wal_snapshot_conflict(rel, InvalidBlockNumber, conflict);
				*promoted += n;
				if (!compact_queue(queue, eligible))
					res = 1;
				sift_fsm_list_seal(page);
				if (FSMV2(root)->quarantine_min_count == 0)
					sift_fsm_quarantine_refresh(rel, root, queue);
				sift_fsm_root_seal(root);
				sift_fsm_xlog_done(c, x);
			}
		}
	}
	PG_CATCH();
	{
		sift_fsm_xlog_catch(c, x, holdoff);
		PG_RE_THROW();
	}
	PG_END_TRY();
	return res;
}

static pg_noinline bool
select_queue(Relation rel, Buffer rootbuf, uint32 holdoff)
{
	bool		indexed;

	PG_TRY();
	{
		Page		root = BufferGetPage(rootbuf);

		indexed = sift_fsm_queue_select(rel, FSMM(root)->quarantine_head, FSMV2(root)->quarantine_min_safexid);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, rootbuf);
		PG_RE_THROW();
	}
	PG_END_TRY();
	UnlockReleaseBuffer(rootbuf);
	return indexed;
}

static bool
reclaim_head(FsmCtx *c, BlockNumber head, FullTransactionId lag, int *promoted)
{
	sift_phase_visit(sift_resource_id(core_fsm_directory, reclaim_head_visits, count));
	FullTransactionId conflict = InvalidFullTransactionId;
	bool		eligible[SIFT_FSM_QUEUE_CAP];
	int			before = *promoted;
	Buffer		buf = sift_fsm_lock_list_page(c->rel, head, SIFT_FSM_CLASS_QUEUE);
	const SiftFsmPageData *q = FSMP(BufferGetPage(buf));

	for (int i = 0; i < q->nentries; i++)
	{
		eligible[i] = matured(c, &q->ext[i], lag);
		if (eligible[i] && FullTransactionIdFollows(q->ext[i].safexid, conflict))
			conflict = q->ext[i].safexid;
	}
	UnlockReleaseBuffer(buf);
	for (;;)
	{
		SiftXlog	x = {0};
		int			res;

		CHECK_FOR_INTERRUPTS();
		res = reclaim_step_try(c, &x, head, eligible, promoted, conflict, before, InterruptHoldoffCount);
		if (res == 1)
			return *promoted > before;
		if (res == 2)
			sift_fsm_claim_slab(c);
	}
}

void
sift_fsm_reclaim_batch(FsmCtx *c)
{
	sift_phase_visit(sift_resource_id(core_fsm_directory, fsm_reclaim_batch_visits, count));
	Relation	rel = c->rel;
	int			promoted = 0;

	if (c->in_reclaim || c->reclaimed_batch)
		return;
	c->in_reclaim = true;
	sift_fsm_ctx_exclusive(c);
	c->reclaimed_batch = true;
	while (promoted < RECLAIM_BATCH_EXTENTS)
	{
		uint32		holdoff = InterruptHoldoffCount;
		Buffer		rootbuf = sift_fsm_lock_root(rel);
		Page		root = BufferGetPage(rootbuf);
		BlockNumber head = FSMM(root)->quarantine_head;
		FullTransactionId lag = quarantine_lag(c, FSMM(root)->quarantine_blocks);

		if (!BlockNumberIsValid(head) || !xid_matured(c, FSMV2(root)->quarantine_min_safexid, lag))
		{
			UnlockReleaseBuffer(rootbuf);
			break;
		}
		{
			Buffer		headbuf = sift_fsm_share_list_page(rel, head, SIFT_FSM_CLASS_QUEUE);
			XLogRecPtr	head_lsn = PageGetLSN(BufferGetPage(headbuf));

			UnlockReleaseBuffer(headbuf);
			if (!sift_fsm_payload_replayed(rel, BufferGetPage(c->buf0), head_lsn))
			{
				UnlockReleaseBuffer(rootbuf);
				break;
			}
		}
		if (!promoted && fits_repack(root))
			UnlockReleaseBuffer(rootbuf);
		else if (select_queue(rel, rootbuf, holdoff))
		{
			if (!reclaim_head(c, head, lag, &promoted))
				break;
			continue;
		}
		(void) repack_lists(c, NULL, REPACK_RECLAIM);
		break;
	}
	if (!c->keep_empty)
		(void) sift_fsm_recycle_empty_slabs(c, RECLAIM_BATCH_EXTENTS);
	c->in_reclaim = false;
}

static void
maintenance_batch(FsmCtx *c, void *arg)
{
	sift_fsm_reclaim_struct_batch(c, SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES);
	sift_fsm_reclaim_batch(c);
	if (!c->keep_empty)
		(void) sift_fsm_reclaim_online_slabs(c, RECLAIM_BATCH_EXTENTS);
}

void
sift_fsm_reclaim_maintenance(Relation rel)
{
	uint32		holdoff = InterruptHoldoffCount;
	FsmCtx		c = sift_fsm_ctx_open(rel);

	sift_fsm_ctx_try(&c, maintenance_batch, NULL, holdoff);
	sift_fsm_ctx_close(&c);
}

uint64
sift_fsm_reclaim_locked(FsmCtx *c, BlockNumber *new_hw)
{
	bool		outer = !c->in_reclaim;
	uint64		freed;

	sift_fsm_ctx_exclusive(c);
	c->in_reclaim = true;
	freed = outer ? sift_fsm_reclaim_struct_batch(c, PG_UINT32_MAX) : 0;
	if (new_hw != NULL)
		sift_fsm_recycle_tail_slabs(c);
	freed += repack_lists(c, new_hw, REPACK_RECLAIM);
	if (outer && new_hw == NULL && !c->keep_empty)
		(void) sift_fsm_recycle_and_trim_slabs(c, PG_UINT32_MAX);
	c->in_reclaim = !outer;
	return freed;
}

/* ---- the queue of released extents ---- */

/* Is there room for n entries in the head of the queue; the head page locked and checked when it is (or InvalidBuffer) */
static Buffer queue_head_with_room(Relation rel, Page root, int n)
{
	BlockNumber head = FSMM(root)->quarantine_head;
	Buffer		buf;

	if (head == InvalidBlockNumber)
	{
		if (FSMM(root)->quarantine_tail != InvalidBlockNumber)
			SIFT_CORRUPT(rel, "The quarantine has a tail without a head.");
		return InvalidBuffer;
	}
	buf = sift_fsm_lock_list_page(rel, head, SIFT_FSM_CLASS_QUEUE);
	if (FSMP(BufferGetPage(buf))->nentries + n <= SIFT_FSM_QUEUE_CAP &&
		((FSMP(BufferGetPage(buf))->flags & SIFT_FSM_PAGE_DIRECTORY) || FSMP(BufferGetPage(buf))->next_blk == InvalidBlockNumber))
		return buf;
	UnlockReleaseBuffer(buf);
	return InvalidBuffer;
}

/* A new head page of the queue taken from the slabs and linked in one record x; false, with nothing locked, when the slabs have no page */
static bool
queue_head_record(FsmCtx *c, SiftXlog *x)
{
	sift_phase_visit(sift_resource_id(core_fsm_directory, queue_head_record_visits, count));
	Page		root;
	SiftFsmMetaPageData *m;
	BlockNumber blk;
	Page		page;

	*x = sift_xlog_start(c->rel);
	root = sift_xlog_register(x, sift_fsm_lock_root(c->rel), 0);
	m = FSMM(root);
	blk = sift_fsm_slab_take(c->rel, x, root);

	if (blk == InvalidBlockNumber)
	{
		sift_xlog_abort_release(x);
		return false;
	}
	FsmQueueForest forest;

	sift_fsm_queue_load(c->rel, m->quarantine_head, &forest);
	page = sift_xlog_register(x, sift_blk_new(c->rel, blk), GENERIC_XLOG_FULL_IMAGE);
	sift_fsm_init_list_page(page, SIFT_FSM_CLASS_QUEUE, SIFT_FSM_PAGE_DEFERRED, m->quarantine_head);
	sift_fsm_queue_push(&forest, blk, FSMP(page));
	if (m->quarantine_head == InvalidBlockNumber)
		m->quarantine_tail = blk;
	m->quarantine_head = blk;
	sift_fsm_list_seal(page);
	sift_fsm_root_seal(root);
	sift_xlog_done(x);
	return true;
}

static pg_noinline bool queue_head_try(FsmCtx *c, SiftXlog *x, uint32 holdoff)
{
	bool		done = false;

	PG_TRY();
	{
		done = queue_head_record(c, x);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(x, holdoff, InvalidBuffer);
		PG_RE_THROW();
	}
	PG_END_TRY();
	return done;
}

/* The record lets its buffers go before an error goes on: the caller's cleanup may lock the root again */
void
sift_fsm_queue_new_head(FsmCtx *c)
{
	SiftXlog	x = {0};

	CHECK_FOR_INTERRUPTS();
	if (!queue_head_try(c, &x, InterruptHoldoffCount))
	{
		sift_fsm_grow_meta(c);
		if (!queue_head_try(c, &x, InterruptHoldoffCount))
			SIFT_CORRUPT(c->rel, "The allocator could not prepend a quarantine page after growing its reserve.");
	}
}

bool
sift_fsm_release_room(Relation rel, int n)
{
	uint32		holdoff = InterruptHoldoffCount;
	Buffer		rootbuf = sift_fsm_lock_root(rel);
	Buffer		head = InvalidBuffer;

	PG_TRY();
	{
		head = queue_head_with_room(rel, BufferGetPage(rootbuf), n);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, rootbuf);
		PG_RE_THROW();
	}
	PG_END_TRY();
	UnlockReleaseBuffer(rootbuf);
	if (head == InvalidBuffer)
		return false;
	UnlockReleaseBuffer(head);
	return true;
}

void
sift_fsm_release_mvcc_in(Relation rel, SiftXlog *x, Page root, const SiftExtent *ext, int n, FullTransactionId safexid)
{
	SiftFsmMetaPageData *m = FSMM(root);
	Buffer		head;
	Page		page;

	head = queue_head_with_room(rel, root, n);
	if (head == InvalidBuffer)
		SIFT_CORRUPT(rel, "The queue of released extents has no room for %d: no room was made for them.", n);
	page = sift_xlog_register(x, head, 0);
	SiftFsmPageData *p = FSMP(page);
	SiftQueueDirectory dir = (p->flags & SIFT_FSM_PAGE_DIRECTORY) ? *FSMQ(p) :
		(SiftQueueDirectory) {.after = InvalidBlockNumber, .right = InvalidBlockNumber};

	for (int i = 0; i < n; i++)
	{
		FSMP(page)->ext[FSMP(page)->nentries++] = (SiftFsmExtent) {.start = ext[i].start,.nblocks = ext[i].nblocks,.safexid = safexid};
		m->quarantine_blocks += ext[i].nblocks;
	}
	p->flags |= SIFT_FSM_PAGE_DIRECTORY;
	*FSMQ(p) = dir;
	m->quarantine_extents += n;
	if (sift_fsm_root_v2(root))
		for (int i = 0; i < n; i++)
			sift_fsm_quarantine_note(FSMV2(root), safexid);
	sift_fsm_list_seal(page);
	sift_fsm_root_seal(root);
}

static pg_noinline void
quarantine_backpressure_read_try(Relation rel, Buffer buf0, BlockNumber *hw, uint64 *mvcc_blocks, uint64 *not_live, uint32 holdoff)
{
	PG_TRY();
	{
		Buffer		rootbuf;
		const SiftFsmMetaPageData *m;

		*hw = SIFT_COL_META(BufferGetPage(buf0))->high_water;
		rootbuf = sift_fsm_share_root(rel);
		m = FSMM(BufferGetPage(rootbuf));
		*mvcc_blocks = m->quarantine_blocks;
		*not_live = *mvcc_blocks + sift_fsm_root_reusable(m) + sift_fsm_struct_pending(BufferGetPage(rootbuf));
		UnlockReleaseBuffer(rootbuf);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, buf0);
		PG_RE_THROW();
	}
	PG_END_TRY();
}

bool
sift_fsm_quarantine_backpressure(Relation rel)
{
	uint32		holdoff;
	Buffer		buf0;
	BlockNumber hw = 0;
	uint64		mvcc_blocks = 0;
	uint64		not_live = 0;
	uint64		live;
	FullTransactionId dummy = InvalidFullTransactionId;

	sift_fsm_reclaim_maintenance(rel);
	holdoff = InterruptHoldoffCount;
	buf0 = sift_col_meta_lock(rel, BUFFER_LOCK_SHARE);
	quarantine_backpressure_read_try(rel, buf0, &hw, &mvcc_blocks, &not_live, holdoff);
	UnlockReleaseBuffer(buf0);
	if (mvcc_blocks < SIFT_FSM_PIN_MIN_BLOCKS)
		return false;
	live = (uint64) hw > not_live ? (uint64) hw - not_live : 1;
	if (mvcc_blocks * 100 < live * SIFT_FSM_PIN_BACKPRESSURE_PCT)
		return false;
	/* Only treat quarantine as pinned when an older horizon, standby, or reader pin actually holds back reclamation */
	return FullTransactionIdPrecedes(sift_horizon(rel), ReadNextFullTransactionId()) ||
		sift_horizon_vacuum_reading_other(rel, &dummy) ||
		sift_maint_standby_streams();
}

void
sift_fsm_release_in(Relation rel, SiftXlog *x, const SiftExtent *ext, int n, FullTransactionId safexid)
{
	Page root = sift_fsm_xlog_root(rel, x);

	sift_fsm_release_guard(rel, root, ext, n);
	sift_fsm_release_mvcc_in(rel, x, root, ext, n, safexid);
}
