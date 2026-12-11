/*
 * core/f2/fsm/reclaim.c - the reclaim of the allocator of format major 2 (core/f2/fsm/fsm.h): the matured extents of the quarantine join the free lists, and the lists are written anew.
 */
#include "core/host.h"

#include "miscadmin.h"

#include "core/damage.h"
#include "core/limits.h"

#include "col/f2/meta.h"
#include "col/f2/scope/bridge.h"
#include "core/f2/fsm/fsm.h"
#include "core/maint/pace.h"
#include "core/f2/fsm/int.h"
#include "core/memtrack.h"
#include "core/horizon.h"
#include "core/maint/maint.h"
#include "core/page_io.h"
#include "core/shm/struct_epoch.h"
#include "core/wal_conflict.h"

/* lag: the standby-safe horizon an extent's id must precede too; invalid while no physical standby streams, and when the quarantine holds over a tenth of the index, which is then released at the raw horizon */
static FullTransactionId
quarantine_lag(const FsmCtx *c, uint64 held)
{
	if (held > Max(RelationGetNumberOfBlocks(c->rel) / SIFT_FSM_LAG_PRESSURE_DIV, SIFT_FSM_LAG_MIN_BLOCKS))
		return InvalidFullTransactionId;
	return c->standby_lag;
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

static bool
xid_matured(const FsmCtx *c, FullTransactionId safexid, FullTransactionId lag)
{
	if (!FullTransactionIdIsValid(safexid))
		return true;
	if (c->exclusive)
		return !FullTransactionIdIsValid(c->standby_horizon) || FullTransactionIdPrecedes(safexid, c->standby_horizon);
	if (c->vacuum_reading || (FullTransactionIdIsValid(lag) && !FullTransactionIdPrecedes(safexid, lag)))
		return false;
	return FullTransactionIdPrecedes(safexid, c->horizon);
}

static bool
matured(const FsmCtx *c, const SiftFsmExtent *q, FullTransactionId lag)
{
	return xid_matured(c, q->safexid, lag) && (!FullTransactionIdIsValid(q->safexid) ||
											!sift_f2s_bridge_fence(c->rel, q->start, q->nblocks, q->safexid));
}

/* The extents [start, start + n) cut into the largest classes that fit, each as the entry of its class */
static void
cut_into_classes(ExtVec *byclass, BlockNumber start, uint64 n)
{
	while (n > 0)
	{
		int			c = sift_fsm_class_floor(n);
		sift_fsm_extvec_add(&byclass[c], start, SIFT_FSM_CLASS_BLOCKS(c), InvalidFullTransactionId);
		start += SIFT_FSM_CLASS_BLOCKS(c);
		n -= SIFT_FSM_CLASS_BLOCKS(c);
	}
}

/* Sorts the extents and joins the adjacent ones; an extent that is used up is dropped */
static void
coalesce(Relation rel, ExtVec *v)
{
	Size		n = 0;
	for (Size i = 0; i < v->n; i++)
		if (v->v[i].nblocks > 0)
			v->v[n++] = v->v[i];
	v->n = n;
	sift_fsm_ext_sort(v);
	n = 0;
	for (Size i = 0; i < v->n;)
	{
		SiftFsmExtent run = v->v[i];
		uint64		end = (uint64) run.start + run.nblocks;
		for (i++; i < v->n && v->v[i].start <= end; i++)
		{
			if (v->v[i].start < end)
				SIFT_CORRUPT(rel, "Free extents overlap at block %u.", v->v[i].start);
			end += v->v[i].nblocks;
		}
		run.nblocks = (uint32) (end - run.start);
		v->v[n++] = run;
	}
	v->n = n;
}

void
sift_fsm_coalesce_classes(Relation rel, ExtVec *data, ExtVec *byclass)
{
	coalesce(rel, data);
	for (Size i = 0; i < data->n; i++)
		cut_into_classes(byclass, data->v[i].start, data->v[i].nblocks);
}

/* Whether the free list of a class holds what the pass would write for it: the same extents, whatever the order of its pages. Such a list keeps its pages, and the record does not name its class */
static bool
same_extents(ExtVec *listed, const ExtVec *written)
{
	if (listed->n != written->n)
		return false;
	sift_fsm_ext_sort(listed);
	for (Size i = 0; i < listed->n; i++)
		if (listed->v[i].start != written->v[i].start || listed->v[i].nblocks != written->v[i].nblocks)
			return false;
	return true;
}

/* The run of free blocks that ends at the high-water mark and is cut off the file, or -1 */
static int64
tail_run(const ExtVec *data, BlockNumber hw)
{
	for (Size i = 0; i < data->n; i++)
		if (data->v[i].nblocks > 0 && (uint64) data->v[i].start + data->v[i].nblocks == hw)
			return (int64) i;
	return -1;
}

static uint32
pages_within(const SiftFsmSlab *s, const ExtVec *pages)
{
	uint32		n = 0;
	for (Size i = 0; i < pages->n; i++)
		n += pages->v[i].start >= s->start && pages->v[i].start < s->start + s->nblocks;
	return n;
}

/*
 * The slab that ends the file once the cut is made, when only pages of the lists are in use in it: it was claimed at the end of the file while the blocks below were in the quarantine, and with
 * the reserve the others must keep free it stays, pinning the high-water mark above the free space under it. Its place is the lowest free run below it that holds its pages in use and the reserve, taken out of data and
 * returned in home; the lists with a page in the old slab are written again, so that the next pass finds the old slab idle and cuts it off with the free run behind it.
 */
static const SiftFsmSlab *
plan_slab_move(Page root, BlockNumber end, ExtVec *data, const ExtVec *queue_pages, const ExtVec listed_pages[], SiftFsmExtent *home)
{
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
	for (Size i = 0; i < data->n && data->v[i].start < old->start; i++)
		if (data->v[i].nblocks >= need)
		{
			*home = (SiftFsmExtent) {.start = data->v[i].start,.nblocks = need};
			data->v[i].start += need;
			data->v[i].nblocks -= need;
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

static SlabBlocks
slab_blocks(int max)
{
	return (SlabBlocks) {.root = palloc(Max(max, 1) * sizeof(BlockNumber)),.chain = palloc(Max(max, 1) * sizeof(BlockNumber))};
}

static void
slab_blocks_add(SlabBlocks *b, const SiftFsmSlabDir *d, BlockNumber blk)
{
	int			k = sift_fsm_dir_find(d, blk);
	if (k >= 0 && d->on[k] > 0)
		b->chain[b->nchain++] = blk;
	else
		b->root[b->nroot++] = blk;
}

/*
 * Rebuilds the lists: the matured extents of the queue join the free ones, adjacent runs are coalesced and cut into classes again, the rest of the queue is kept. The new pages
 * come from blocks the bitmaps hold free now and are written before the one record that switches the lists over (the old pages go back to the bitmaps in it), so a crash at any
 * point leaves the old lists; the blocks of the slabs of the chain are taken in records before it and given back in records after it, which a crash between leaves to the orphan sweep. When the free metadata blocks do not hold the pages of all the lists, only the queue is rewritten first: its matured metadata pages go back to the bitmaps, which
 * gives the full pass that follows the room, and no slab is claimed for lists that the pages just given back would hold.
 */
static uint64
repack_lists(FsmCtx *c, BlockNumber *new_hw, bool relist)
{
	MemoryContext scratch = sift_mem_allocset_create(CurrentMemoryContext, "sift fsm repack");
	MemoryContext old = MemoryContextSwitchTo(scratch);
	Relation	rel = c->rel;
	bool		claimed = false,
				claim_from_data = false,
				meta_only = false,
				slab_moved = false;
	uint64		freed_before = 0;
	for (;;)
	{
		CHECK_FOR_INTERRUPTS();
		MemoryContextReset(scratch);
		BlockNumber hw = new_hw != NULL ? sift_fsm_high_water(c) : 0,
					cut = InvalidBlockNumber;
		SiftFsmExtent home = {0};
		const SiftFsmSlab *vacated = NULL;
		int64		tail = -1;
		ExtVec		ready = {0}, queue = {0}, pages = {0}, data = {0}, pending = {0}, metafree = {0}, idle = {0};
		ExtVec		byclass[SIFT_FSM_NCLASSES] = {{0}}, listed[SIFT_FSM_NCLASSES] = {{0}}, listed_pages[SIFT_FSM_NCLASSES] = {{0}};
		BlockNumber old_head[SIFT_FSM_NCLASSES],
				   *taken = NULL;
		bool		keep[SIFT_FSM_NCLASSES] = {false};
		uint32		holdoff = InterruptHoldoffCount;
		Buffer		rootbuf = sift_fsm_lock_root(rel);
		int			newpages = 0,
					action = 0;
		uint64		freed = freed_before;
		FullTransactionId max_matured = InvalidFullTransactionId;
		SlabBlocks	take = {0}, put = {0};

		PG_TRY();
		{
			Page		root = BufferGetPage(rootbuf);
			SiftFsmSlabDir dir;
			SiftFsmMetaPageData *m = FSMM(root);
			bool		lists_changed = false;
			uint32		meta_free = m->meta_free_count;
			FullTransactionId lag = quarantine_lag(c, m->quarantine_blocks);

			if (new_hw == NULL && !relist &&
				(m->quarantine_head == InvalidBlockNumber ||
				 (sift_fsm_root_v2(root) && !xid_matured(c, FSMV2(root)->quarantine_min_safexid, lag))))
			{
				action = 1;
				goto unlock_root;
			}
			dir = sift_fsm_dir_read(rel, root, NULL);
			sift_fsm_walk_list(rel, m->quarantine_head, SIFT_FSM_CLASS_QUEUE, &queue, &pages);
			for (Size i = 0; i < queue.n; i++)
			{
				const SiftFsmExtent *q = &queue.v[i];
				bool		meta = sift_fsm_dir_find(&dir, q->start) >= 0;
				CHECK_FOR_INTERRUPTS();
				if (!matured(c, q, lag) || (meta_only && !meta))
					sift_fsm_extvec_add(&pending, q->start, q->nblocks, q->safexid);
				else
				{
					if (FullTransactionIdIsValid(q->safexid) && (!FullTransactionIdIsValid(max_matured) || FullTransactionIdFollows(q->safexid, max_matured)))
						max_matured = q->safexid;
					if (meta)
						sift_fsm_extvec_add(&metafree, q->start, q->nblocks, InvalidFullTransactionId);
					else { sift_fsm_extvec_add(&data, q->start, q->nblocks, InvalidFullTransactionId); freed += q->nblocks; }
				}
			}
			if (new_hw == NULL && !relist && (meta_only ? metafree.n == 0 : queue.n == pending.n))
				action = 1;
			else
			{
				for (int k = 0; k < SIFT_FSM_NCLASSES; k++)
				{
					CHECK_FOR_INTERRUPTS();
					old_head[k] = m->class_head[k];
					if (!meta_only)
						sift_fsm_walk_list(rel, old_head[k], k, &listed[k], &listed_pages[k]);
					for (Size i = 0; i < listed[k].n; i++)
						sift_fsm_extvec_add(&ready, listed[k].v[i].start, listed[k].v[i].nblocks, InvalidFullTransactionId);
				}
				for (Size i = 0; i < ready.n; i++)
					sift_fsm_extvec_add(&data, ready.v[i].start, ready.v[i].nblocks, InvalidFullTransactionId);
				coalesce(rel, &data);
				if (new_hw != NULL && !meta_only && !claimed)
				{
					sift_fsm_slabs_idle(rel, SLABS(root), meta_free, hw, c->trim_inner_slabs, &idle);
					for (Size i = 0; i < idle.n; i++)
					{
						sift_fsm_extvec_add(&data, idle.v[i].start, idle.v[i].nblocks, InvalidFullTransactionId);
						meta_free -= idle.v[i].nblocks;
					}
					coalesce(rel, &data);
				}
				if (claim_from_data && SLABS(root)->nslabs < sift_limit(fsm_root_slabs, SIFT_FSM_ROOT_SLABS))
				{
					uint32		need = SIFT_FSM_SLAB_BLOCKS(SLABS(root)->nslabs);
					for (Size i = 0; i < data.n; i++)
						if (data.v[i].nblocks >= need)
						{
							home = (SiftFsmExtent) {.start = data.v[i].start,.nblocks = need};
							data.v[i].start += need;
							data.v[i].nblocks -= need;
							break;
						}
				}
				tail = new_hw != NULL && !meta_only ? tail_run(&data, hw) : -1;
				if (tail >= 0)
					cut = data.v[tail].start;
				if (new_hw != NULL && !meta_only && !claimed && !slab_moved && home.nblocks == 0)
					vacated = plan_slab_move(root, tail >= 0 ? cut : hw, &data, &pages, listed_pages, &home);
				for (Size i = 0; i < data.n; i++)
					if ((int64) i != tail)
						cut_into_classes(byclass, data.v[i].start, data.v[i].nblocks);
				for (int k = 0; k < SIFT_FSM_NCLASSES && !meta_only; k++)
				{
					keep[k] = same_extents(&listed[k], &byclass[k]) && (vacated == NULL || pages_within(vacated, &listed_pages[k]) == 0);
					if (!keep[k])
					{
						lists_changed = true;
						newpages += sift_fsm_pages_for(byclass[k].n);
						for (Size i = 0; i < listed_pages[k].n; i++)
							sift_fsm_extvec_add(&pages, listed_pages[k].v[i].start, 1, InvalidFullTransactionId);
					}
				}
				if (!lists_changed && queue.n == pending.n && idle.n == 0 && home.nblocks == 0 && tail < 0)
				{
					if (new_hw != NULL)
						*new_hw = hw;
					action = 1;
				}
				else if ((newpages += sift_fsm_pages_for(pending.n)) > (int) (meta_free + home.nblocks))
					action = 2;
				else
				{
					PGAlignedBlock copy;
					Size		nput = pages.n;
					taken = palloc(Max(newpages, 1) * sizeof(BlockNumber));
					(void) sift_wal_snapshot_conflict(rel, InvalidBlockNumber, max_matured);
					memcpy(copy.data, root, BLCKSZ);
					sift_fsm_slabs_drop(copy.data, &idle);
					if (home.nblocks > 0)
						sift_fsm_slab_add(copy.data, home.start, home.nblocks);
					sift_fsm_dir_free(&dir);
					dir = sift_fsm_dir_read(rel, copy.data, NULL);
					for (Size i = 0; i < metafree.n; i++)
						nput += metafree.v[i].nblocks;
					take = slab_blocks(newpages);
					put = slab_blocks((int) nput);
					for (int i = 0; i < newpages; i++)
						slab_blocks_add(&take, &dir, (taken[i] = sift_fsm_dir_take(&dir)));
					for (Size i = 0; i < pages.n; i++)
						slab_blocks_add(&put, &dir, pages.v[i].start);
					for (Size i = 0; i < metafree.n; i++)
						for (uint32 b = 0; b < metafree.v[i].nblocks; b++)
							slab_blocks_add(&put, &dir, metafree.v[i].start + b);
				}
			}
			sift_fsm_dir_free(&dir);
		unlock_root:
			UnlockReleaseBuffer(rootbuf);
		}
		PG_CATCH();
		{
			sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, rootbuf);
			PG_RE_THROW();
		}
		PG_END_TRY();
		if (action == 1)
			break;
		if (action == 2)
		{
			if (!meta_only && metafree.n > 0)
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

		{
			SiftXlog	x = {0};
			/* STOR[STOR-WAL-03]: batch GenericXLog writes (up to 4 pages/record; -15% meta WAL) */
			SiftNewPageLog lists = SIFT_NEWLOG_BEGIN(rel);
			BlockNumber heads[SIFT_FSM_NCLASSES];
			BlockNumber qhead = InvalidBlockNumber, qtail = InvalidBlockNumber;
			sift_fsm_slab_mark(rel, take.chain, take.nchain, false);
			sift_fsm_repack_lists_newlog_try(rel, &lists, byclass, keep, meta_only, &pending, taken,
											 heads, &qhead, &qtail, InterruptHoldoffCount);
			sift_fsm_repack_write_try(c, &x, &idle, home, take.root, take.nroot, put.root, put.nroot,
									  heads, byclass, keep, meta_only, qhead, qtail, &pending, new_hw, cut, InterruptHoldoffCount);
			sift_fsm_slab_mark(rel, put.chain, put.nchain, true);
		}
		for (Size i = 0; i < metafree.n; i++)
			freed += metafree.v[i].nblocks;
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
static bool
fits_repack(Page root)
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
		(void) repack_lists(c, NULL, true);
		changed = true;
	}
	else
		changed = sift_fsm_coalesce_window(c, target);
	c->in_reclaim = false;
	return changed;
}

/*
 * The blocks of the quarantine a cut under AccessExclusiveLock reclaims: those whose safexid precedes the standby horizon. All of them when it is invalid, or when it is the next xid and the
 * cut may run: nothing holds it back, and a safexid passes it only once an xid is taken, which on an idle primary only the WAL-logged lock of the cut does, so that the pass after it reclaims
 * them. With standby conflicts on, a streaming standby skips the cut, so no xid advances and an idle VACUUM must not count that work
 */
uint64
sift_fsm_quarantine_cuttable(Relation rel, const SiftFsmMetaPageData *m, FullTransactionId standby)
{
	ExtVec		queue = {0},
				pages = {0};
	uint64		n = 0;

	if (!FullTransactionIdIsValid(standby) || (!sift_standby_conflicts && FullTransactionIdEquals(standby, ReadNextFullTransactionId())) || m->quarantine_head == InvalidBlockNumber)
		return m->quarantine_blocks;
	sift_fsm_walk_list(rel, m->quarantine_head, SIFT_FSM_CLASS_QUEUE, &queue, &pages);
	for (Size i = 0; i < queue.n; i++)
		if (!FullTransactionIdIsValid(queue.v[i].safexid) || FullTransactionIdPrecedes(queue.v[i].safexid, standby))
			n += queue.v[i].nblocks;
	if (queue.v != NULL)
		pfree(queue.v);
	pfree(pages.v);
	return n;
}

/* Rotate an unfinished page to the tail so an old snapshot cannot hide mature entries on later pages. */
static void
advance_queue(FsmCtx *c, SiftXlog *x, Page root, Page page, BlockNumber head)
{
	SiftFsmMetaPageData *m = FSMM(root);
	SiftFsmPageData *q = FSMP(page);

	if (q->nentries == 0)
	{
		m->quarantine_head = q->next_blk;
		if (m->quarantine_tail == head)
			m->quarantine_tail = InvalidBlockNumber;
		sift_fsm_slab_put(c->rel, x, root, head);
	}
	else if (m->quarantine_tail != head)
	{
		Buffer		buf = sift_fsm_lock_list_page(c->rel, m->quarantine_tail, SIFT_FSM_CLASS_QUEUE);
		Page		tail = sift_xlog_register(x, buf, 0);

		m->quarantine_head = q->next_blk;
		m->quarantine_tail = head;
		FSMP(tail)->next_blk = head;
		q->next_blk = InvalidBlockNumber;
		sift_fsm_list_seal(tail);
	}
}

static int
release_class(Relation rel, Page root, SiftXlog *x, const SiftFsmExtent *e)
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

static void
compact_queue(SiftFsmPageData *q, bool *eligible)
{
	int n = 0;

	for (int i = 0; i < q->nentries; i++)
		if (q->ext[i].nblocks > 0)
		{
			q->ext[n] = q->ext[i];
			Assert(n < SIFT_FSM_PAGE_CAP);
			eligible[n++] = eligible[i];
		}
	memset(q->ext + n, 0, (q->nentries - n) * sizeof(SiftFsmExtent));
	q->nentries = n;
}

static pg_noinline int
reclaim_step_try(FsmCtx *c, SiftXlog *x, BlockNumber *head, BlockNumber *first_head, uint32 rotated,
				 bool *eligible, int *promoted, FullTransactionId conflict, SiftFsmQuarantineTail *tail, bool *rotate_next, uint32 holdoff)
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
		page = sift_xlog_register(x, sift_fsm_lock_list_page(rel, *head, SIFT_FSM_CLASS_QUEUE), 0);
		queue = FSMP(page);
		while (first < queue->nentries && !eligible[first])
			first++;
		if (first == queue->nentries || *promoted == RECLAIM_BATCH_EXTENTS)
		{
			bool		was_empty = queue->nentries == 0;
			BlockNumber prev_head = *head;

			*rotate_next = *promoted < RECLAIM_BATCH_EXTENTS && FSMM(root)->quarantine_tail != *head &&
				(was_empty || (first == queue->nentries && *promoted == 0 && rotated < 16));
			if (was_empty || FSMM(root)->quarantine_tail != *head)
			{
				advance_queue(c, x, root, page, *head);
				*head = FSMM(root)->quarantine_head;
				if (was_empty && prev_head == *first_head)
					*first_head = *head;
				sift_fsm_list_seal(page);
				sift_fsm_root_seal(root);
				sift_fsm_xlog_done(c, x);
			}
			else
			{
				sift_fsm_xlog_abort_own(c, x);
				*rotate_next = false;
			}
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
				if (*promoted == 0)
					(void) sift_wal_snapshot_conflict(rel, InvalidBlockNumber, conflict);
				*promoted += n;
				compact_queue(queue, eligible);
				if (FSMV2(root)->quarantine_min_count == 0)
					sift_fsm_quarantine_refresh(rel, FSMV2(root), queue, tail);
				sift_fsm_list_seal(page);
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

void
sift_fsm_reclaim_batch(FsmCtx *c)
{
	Relation	rel = c->rel;
	FullTransactionId lag, conflict = InvalidFullTransactionId;
	bool		eligible[SIFT_FSM_PAGE_CAP];
	int			promoted = 0;
	Buffer		rootbuf;
	BlockNumber head;
	Buffer		buf;
	const SiftFsmPageData *q;
	Page		root;

	if (c->in_reclaim || c->reclaimed_batch)
		return;
	c->in_reclaim = true;
	sift_fsm_ctx_exclusive(c);
	rootbuf = sift_fsm_share_root(rel);
	root = BufferGetPage(rootbuf);
	if (!sift_fsm_root_v2(root))
	{
		UnlockReleaseBuffer(rootbuf);
		sift_fsm_quarantine_upgrade(c);
		rootbuf = sift_fsm_share_root(rel);
		root = BufferGetPage(rootbuf);
	}
	c->reclaimed_batch = true;
	lag = quarantine_lag(c, FSMM(root)->quarantine_blocks);
	head = FSMM(root)->quarantine_head;
	if (head == InvalidBlockNumber ||
		!xid_matured(c, FSMV2(root)->quarantine_min_safexid, lag))
	{
		UnlockReleaseBuffer(rootbuf);
		c->in_reclaim = false;
		return;
	}
	if (fits_repack(root))
	{
		UnlockReleaseBuffer(rootbuf);
		(void) repack_lists(c, NULL, false);
		if (!c->keep_empty)
			(void) sift_fsm_recycle_empty_slabs(c, RECLAIM_BATCH_EXTENTS);
		c->in_reclaim = false;
		return;
	}
	UnlockReleaseBuffer(rootbuf);
	{
		BlockNumber first_head = head;

		for (uint32 rotated = 0;;)
		{
			SiftFsmQuarantineTail tail = {0};

			CHECK_FOR_INTERRUPTS();
			conflict = InvalidFullTransactionId;
			buf = sift_fsm_lock_list_page(rel, head, SIFT_FSM_CLASS_QUEUE);
			q = FSMP(BufferGetPage(buf));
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
				bool		rotate_next = false;
				int			res;

				CHECK_FOR_INTERRUPTS();
				res = reclaim_step_try(c, &x, &head, &first_head, rotated, eligible, &promoted, conflict, &tail, &rotate_next, InterruptHoldoffCount);

				if (res == 2)
				{
					sift_fsm_claim_slab(c);
					continue;
				}
				if (res == 1)
				{
					if (rotate_next && head != InvalidBlockNumber && (head != first_head || promoted > 0))
					{
						rotated++;
						break;
					}
					c->in_reclaim = false;
					return;
				}
			}
		}
	}
	c->in_reclaim = false;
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
	freed += repack_lists(c, new_hw, false);
	if (outer && new_hw == NULL && !c->keep_empty)
		(void) sift_fsm_recycle_empty_slabs(c, PG_UINT32_MAX);
	c->in_reclaim = !outer;
	return freed;
}

/* ---- the queue of released extents ---- */

/* Is there room for n entries in the tail of the queue; the tail page locked and checked when it is (or InvalidBuffer) */
static Buffer
queue_tail_with_room(Relation rel, Page root, int n)
{
	BlockNumber tail = FSMM(root)->quarantine_tail;
	Buffer		buf;

	if (tail == InvalidBlockNumber)
		return InvalidBuffer;
	buf = sift_fsm_lock_list_page(rel, tail, SIFT_FSM_CLASS_QUEUE);
	if (SIFT_FSM_PAGE_CAP - FSMP(BufferGetPage(buf))->nentries >= (uint32) n)
		return buf;
	UnlockReleaseBuffer(buf);
	return InvalidBuffer;
}

/* A new tail page of the queue taken from the slabs and linked in one record x; false, with nothing locked, when the slabs have no page */
static bool
queue_tail_record(FsmCtx *c, SiftXlog *x)
{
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
	if (m->quarantine_tail != InvalidBlockNumber)
	{
		Page		old = sift_xlog_register(x, sift_fsm_lock_list_page(c->rel, m->quarantine_tail, SIFT_FSM_CLASS_QUEUE), 0);

		FSMP(old)->next_blk = blk;
		sift_fsm_list_seal(old);
	}
	else
		m->quarantine_head = blk;
	m->quarantine_tail = blk;
	page = sift_xlog_register(x, sift_blk_new(c->rel, blk), GENERIC_XLOG_FULL_IMAGE);
	sift_fsm_init_list_page(page, SIFT_FSM_CLASS_QUEUE, SIFT_FSM_PAGE_DEFERRED, InvalidBlockNumber);
	sift_fsm_list_seal(page);
	sift_fsm_root_seal(root);
	sift_xlog_done(x);
	return true;
}

static pg_noinline bool
queue_tail_try(FsmCtx *c, SiftXlog *x, uint32 holdoff)
{
	bool		done = false;

	PG_TRY();
	{
		done = queue_tail_record(c, x);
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
sift_fsm_queue_new_tail(FsmCtx *c)
{
	SiftXlog	x = {0};

	CHECK_FOR_INTERRUPTS();
	if (!queue_tail_try(c, &x, InterruptHoldoffCount))
	{
		sift_fsm_grow_meta(c);
		if (!queue_tail_try(c, &x, InterruptHoldoffCount))
			SIFT_CORRUPT(c->rel, "The allocator could not append a quarantine page after growing its reserve.");
	}
}

bool
sift_fsm_release_room(Relation rel, int n)
{
	uint32		holdoff = InterruptHoldoffCount;
	Buffer		rootbuf = sift_fsm_lock_root(rel);
	Buffer		tail = InvalidBuffer;

	PG_TRY();
	{
		tail = queue_tail_with_room(rel, BufferGetPage(rootbuf), n);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, rootbuf);
		PG_RE_THROW();
	}
	PG_END_TRY();
	UnlockReleaseBuffer(rootbuf);
	if (tail == InvalidBuffer)
		return false;
	UnlockReleaseBuffer(tail);
	return true;
}

void
sift_fsm_release_mvcc_in(Relation rel, SiftXlog *x, Page root, const SiftExtent *ext, int n, FullTransactionId safexid)
{
	SiftFsmMetaPageData *m = FSMM(root);
	Buffer		tail;
	Page		page;

	tail = queue_tail_with_room(rel, root, n);
	if (tail == InvalidBuffer)
		SIFT_CORRUPT(rel, "The queue of released extents has no room for %d: no room was made for them.", n);
	page = sift_xlog_register(x, tail, 0);
	for (int i = 0; i < n; i++)
	{
		FSMP(page)->ext[FSMP(page)->nentries++] = (SiftFsmExtent) {.start = ext[i].start,.nblocks = ext[i].nblocks,.safexid = safexid};
		m->quarantine_blocks += ext[i].nblocks;
	}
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

	(void) sift_fsm_reclaim(rel);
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
