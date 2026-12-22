#include "core/host.h"
#include "core/bounds.h"

#include "miscadmin.h"

#include "col/f2/meta.h"
#include "core/f2/fsm/int.h"
#include "core/f2/walk.h"
#include "core/horizon.h"
#include "core/maint/maint.h"
#include "core/maint/pace.h"
#include "core/ops.h"
#include "core/shm/struct_epoch.h"

void
sift_fsm_root_v2_init(Page root, SiftFsmRootV2 summary)
{
	*FSMV2(root) = summary;
	FSMM(root)->window_first = FSMM(root)->window_target = 0;
	for (int k = 0; k < SIFT_FSM_WINDOW_CLASSES; k++)
		FSMV2(root)->window_prev[k] = InvalidBlockNumber;
}

static void
note_min(SiftFsmRootV2 *v2, FullTransactionId xid, uint32 count)
{
	if (count == 0)
		return;
	if (v2->quarantine_min_count == 0 || FullTransactionIdPrecedes(xid, v2->quarantine_min_safexid))
	{
		v2->quarantine_min_safexid = xid;
		v2->quarantine_min_count = count;
	}
	else if (FullTransactionIdEquals(xid, v2->quarantine_min_safexid))
		v2->quarantine_min_count += count;
}

void
sift_fsm_quarantine_note(SiftFsmRootV2 *v2, FullTransactionId xid)
{
	note_min(v2, xid, 1);
}

/* The former zero padding stores the minimum's first slot and multiplicity. */
void
sift_fsm_queue_summarize(SiftFsmPageData *p)
{
	sift_phase_visit(sift_resource_id(core_fsm_reclaim, fsm_queue_summarize_visits, count));
	uint32		slot = 0, count = 0;

	for (uint32 i = 0; i < p->nentries; i++)
	{
		if (FullTransactionIdPrecedes(p->ext[i].safexid, p->ext[slot].safexid))
		{
			slot = i;
			count = 0;
		}
		if (FullTransactionIdEquals(p->ext[i].safexid, p->ext[slot].safexid))
			count++;
	}
	p->pad = (count << 16) | slot;
	if (p->flags & SIFT_FSM_PAGE_DIRECTORY)
		FSMQ(p)->min_safexid = count ? p->ext[slot].safexid : InvalidFullTransactionId;
}

static void
note_page(SiftFsmRootV2 *summary, const SiftFsmPageData *p, bool valid_only)
{
	sift_phase_visit(sift_resource_id(core_fsm_reclaim, note_page_visits, count));
	uint32		slot = p->pad & 0xffff;
	uint32		count = p->pad >> 16;

	if (count && slot < p->nentries && (!valid_only || FullTransactionIdIsValid(p->ext[slot].safexid)))
		note_min(summary, p->ext[slot].safexid, count);
	else
		for (uint32 i = 0; i < p->nentries; i++)
			if (!valid_only || FullTransactionIdIsValid(p->ext[i].safexid))
				sift_fsm_quarantine_note(summary, p->ext[i].safexid);
}

static void
merge_min(SiftFsmRootV2 *summary, const FsmQueueTree *tree)
{
	note_min(summary, tree->summary.quarantine_min_safexid, tree->summary.quarantine_min_count);
}

static FsmQueueTree
queue_tree(BlockNumber blk, const SiftFsmPageData *p)
{
	FsmQueueTree tree = {.blk = blk, .next = p->next_blk};

	if (!(p->flags & SIFT_FSM_PAGE_DIRECTORY))
	{
		tree.dir.rank = PG_UINT32_MAX;
		return tree;
	}
	tree.dir = *FSMQ(p);
	tree.local_count = p->pad >> 16;
	note_min(&tree.summary, tree.dir.min_safexid, tree.local_count);
	note_min(&tree.summary, tree.dir.children_min, tree.dir.children_count);
	return tree;
}

static FsmQueueTree
read_tree(Relation rel, BlockNumber blk)
{
	sift_phase_visit(sift_resource_id(core_fsm_directory, read_tree_visits, count));
	Buffer		buf = sift_fsm_share_list_page(rel, blk, SIFT_FSM_CLASS_QUEUE);
	FsmQueueTree tree = queue_tree(blk, FSMP(BufferGetPage(buf)));

	UnlockReleaseBuffer(buf);
	return tree;
}

static void
join_children(SiftQueueDirectory *dir, const FsmQueueTree *left, const FsmQueueTree *right)
{
	SiftFsmRootV2 summary = {0};

	merge_min(&summary, left);
	merge_min(&summary, right);
	dir->children_min = summary.quarantine_min_safexid;
	dir->children_count = summary.quarantine_min_count;
	dir->rank = left->dir.rank + 1;
	dir->right = right->blk;
	dir->after = right->dir.after;
}

void
sift_fsm_queue_push(FsmQueueForest *forest, BlockNumber blk, SiftFsmPageData *p)
{
	SiftQueueDirectory dir = {.after = p->next_blk, .right = InvalidBlockNumber};
	int			n = forest->n;

	Assert(p->nentries <= SIFT_FSM_QUEUE_CAP);
	if (n >= 2 && forest->trees[n - 1].dir.rank == forest->trees[n - 2].dir.rank)
	{
		join_children(&dir, &forest->trees[n - 1], &forest->trees[n - 2]);
		n -= 2;
	}
	SIFT_INVARIANT(n < lengthof(forest->trees), "skew binary queue fits the block address space");
	p->flags |= SIFT_FSM_PAGE_DIRECTORY;
	*FSMQ(p) = dir;
	sift_fsm_queue_summarize(p);
	forest->trees[n] = queue_tree(blk, p);
	forest->n = n + 1;
}

/* Block 0 and the allocator root serialize directory updates. Swapping payloads
 * leaves the root total unchanged. The same WAL record names the path whose
 * child minima must be repaired before another tree can be linked or selected. */
static pg_noinline void
write_tree(Relation rel, BlockNumber blk, const SiftQueueDirectory *dir, BlockNumber target,
		   SiftXlog *x, uint32 holdoff)
{
	sift_phase_visit(sift_resource_id(core_fsm_directory, write_tree_visits, count));
	PG_TRY();
	{
		Page		page;
		SiftFsmPageData *p;

		*x = sift_xlog_start(rel);
		page = sift_xlog_register(x, sift_fsm_lock_list_page(rel, blk, SIFT_FSM_CLASS_QUEUE), 0);
		p = FSMP(page);
		if (BlockNumberIsValid(target))
		{
			Page		other = sift_xlog_register(x, sift_fsm_lock_list_page(rel, target, SIFT_FSM_CLASS_QUEUE), 0);
			SiftFsmPageData *q = FSMP(other);
			SiftQueueDirectory saved = *FSMQ(q);
			uint32		n = p->nentries;

			for (uint32 i = 0; i < Max(n, q->nentries); i++)
			{
				SiftFsmExtent e = i < n ? p->ext[i] : (SiftFsmExtent) {0};

				p->ext[i] = i < q->nentries ? q->ext[i] : (SiftFsmExtent) {0};
				q->ext[i] = e;
			}
			p->nentries = q->nentries;
			q->nentries = n;
			*FSMQ(q) = saved;
			sift_fsm_list_seal(other);
		}
		*FSMQ(p) = *dir;
		sift_fsm_list_seal(page);
		sift_xlog_done(x);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(x, holdoff, InvalidBuffer);
		PG_RE_THROW();
	}
	PG_END_TRY();
}

static void
repair_path(Relation rel, FsmQueueTree head)
{
	sift_phase_visit(sift_resource_id(core_fsm_directory, repair_path_visits, count));
	uint32		path = head.dir.repair_path;
	BlockNumber blk = head.dir.repair_tree;
	FsmQueueTree parents[32];
	int			n = 0;

	while (path > 1)
	{
		FsmQueueTree tree = read_tree(rel, blk);

		if (!tree.dir.rank || tree.dir.rank >= 32 || n >= lengthof(parents))
			SIFT_CORRUPT(rel, "Invalid quarantine directory path at block %u.", blk);
		parents[n++] = tree;
		blk = path & 1 ? tree.dir.right : tree.next;
		path >>= 1;
	}
	while (n)
	{
		FsmQueueTree tree = parents[--n];
		FsmQueueTree left = read_tree(rel, tree.next);
		FsmQueueTree right = read_tree(rel, tree.dir.right);

		join_children(&tree.dir, &left, &right);
		if (tree.blk != head.blk)
			write_tree(rel, tree.blk, &tree.dir, InvalidBlockNumber, &(SiftXlog) {0}, InterruptHoldoffCount);
		else
			head.dir = tree.dir;
	}
	head.dir.repair_path = head.dir.repair_tree = 0;
	write_tree(rel, head.blk, &head.dir, InvalidBlockNumber, &(SiftXlog) {0}, InterruptHoldoffCount);
}

void
sift_fsm_queue_load(Relation rel, BlockNumber head, FsmQueueForest *forest)
{
	sift_phase_visit(sift_resource_id(core_fsm_directory, fsm_queue_load_visits, count));
	FsmQueueTree tree;

	forest->n = 0;
	if (!BlockNumberIsValid(head))
		return;
	tree = read_tree(rel, head);
	if (tree.dir.repair_path)
	{
		repair_path(rel, tree);
		tree = read_tree(rel, head);
	}
	for (;;)
	{
		if (forest->n == lengthof(forest->trees))
			SIFT_CORRUPT(rel, "Too many quarantine directory roots.");
		forest->trees[forest->n++] = tree;
		if (tree.dir.rank == PG_UINT32_MAX || !BlockNumberIsValid(tree.dir.after))
			break;
		tree = read_tree(rel, tree.dir.after);
	}
	for (int i = 0; i < forest->n / 2; i++)
	{
		FsmQueueTree t = forest->trees[i];

		forest->trees[i] = forest->trees[forest->n - 1 - i];
		forest->trees[forest->n - 1 - i] = t;
	}
}

static bool
has_minimum(const FsmQueueTree *tree, FullTransactionId minimum)
{
	return tree->summary.quarantine_min_count && FullTransactionIdEquals(tree->summary.quarantine_min_safexid, minimum);
}

bool
sift_fsm_queue_select(Relation rel, BlockNumber head, FullTransactionId minimum)
{
	sift_phase_visit(sift_resource_id(core_fsm_directory, fsm_queue_select_visits, count));
	FsmQueueForest forest = {0};
	FsmQueueTree first;

	sift_fsm_queue_load(rel, head, &forest);
	if (forest.trees[0].dir.rank == PG_UINT32_MAX)
		return false;
	first = forest.trees[forest.n - 1];
	for (int i = forest.n - 1; i >= 0; i--)
	{
		FsmQueueTree tree = forest.trees[i];
		uint32		path = 0, bit = 1;

		if (!has_minimum(&tree, minimum))
			continue;
		first.dir.repair_tree = tree.blk;
		while (!FullTransactionIdEquals(tree.dir.min_safexid, minimum) || !tree.local_count)
		{
			FsmQueueTree left;

			if (!tree.dir.rank || tree.dir.rank >= 32 || bit == (UINT32_C(1) << 31))
				SIFT_CORRUPT(rel, "Invalid quarantine minimum at block %u.", tree.blk);
			left = read_tree(rel, tree.next);
			if (has_minimum(&left, minimum))
				tree = left;
			else
			{
				path |= bit;
				tree = read_tree(rel, tree.dir.right);
			}
			bit <<= 1;
		}
		if (tree.blk != head)
		{
			first.dir.repair_path = bit == 1 ? 0 : path | bit;
			write_tree(rel, head, &first.dir, tree.blk, &(SiftXlog) {0}, InterruptHoldoffCount);
			if (first.dir.repair_path)
				repair_path(rel, first);
		}
		return true;
	}
	SIFT_CORRUPT(rel, "The quarantine directory disagrees with its root.");
	pg_unreachable();
}

static SiftFsmRootV2
queue_summary(Relation rel, BlockNumber head, bool valid_only)
{
	sift_phase_visit(sift_resource_id(core_fsm_reclaim, queue_summary_visits, count));
	SiftFsmRootV2 summary = {0};
	SiftWalk	w = SIFT_WALK_INIT(rel, "the allocator quarantine");

	for (BlockNumber blk = head; sift_walk_on(&w, blk);)
	{
		Buffer		buf = sift_fsm_share_list_page(rel, blk, SIFT_FSM_CLASS_QUEUE);
		const SiftFsmPageData *p = FSMP(BufferGetPage(buf));

		if (!valid_only && (p->flags & SIFT_FSM_PAGE_DIRECTORY))
		{
			FsmQueueTree tree = queue_tree(blk, p);

			merge_min(&summary, &tree);
			blk = tree.dir.after;
		}
		else
		{
			note_page(&summary, p, valid_only);
			blk = p->next_blk;
		}
		UnlockReleaseBuffer(buf);
	}
	return summary;
}

void
sift_fsm_quarantine_refresh(Relation rel, Page root, const SiftFsmPageData *queue)
{
	sift_phase_visit(sift_resource_id(core_fsm_reclaim, fsm_quarantine_refresh_visits, count));
	const SiftQueueDirectory *dir = FSMQ(queue);
	SiftFsmRootV2 summary = queue_summary(rel, dir->after, false);

	note_min(&summary, dir->children_min, dir->children_count);
	note_page(&summary, queue, false);
	FSMV2(root)->quarantine_min_safexid = summary.quarantine_min_safexid;
	FSMV2(root)->quarantine_min_count = summary.quarantine_min_count;
}

FullTransactionId
sift_fsm_quarantine_lag(Relation rel, uint64 held, FullTransactionId standby_lag)
{
	BlockNumber nblocks = RelationGetNumberOfBlocks(rel);

	if (held > Max(nblocks / SIFT_FSM_LAG_PRESSURE_DIV, SIFT_FSM_LAG_MIN_BLOCKS) ||
		(nblocks > 0 && held * 100 >= (uint64) nblocks * SIFT_FSM_PIN_BACKPRESSURE_PCT))
		return InvalidFullTransactionId;
	return standby_lag;
}

SiftFsmQuarantinePeek
sift_fsm_quarantine_peek(Relation rel)
{
	SiftFsmQuarantinePeek p = {0};
	uint32		holdoff = InterruptHoldoffCount;
	Buffer		rootbuf = sift_fsm_share_root(rel);
	BlockNumber struct_head = InvalidBlockNumber;
	XLogRecPtr	root_lsn = InvalidXLogRecPtr;
	bool		has_fence = false;
	SiftFsmStructFence fence = {0};

	PG_TRY();
	{
		Page		root = BufferGetPage(rootbuf);

		p.blocks = FSMM(root)->quarantine_blocks;
		if (sift_fsm_root_v2(root))
			p.min_safexid = FSMV2(root)->quarantine_min_safexid;
		if (p.blocks > 0 && !FullTransactionIdIsValid(p.min_safexid))
			p.min_safexid = queue_summary(rel, FSMM(root)->quarantine_head, true).quarantine_min_safexid;
		if (sift_fsm_root_has_struct(root))
		{
			p.struct_pending_blocks = FSMSTRUCT(root)->blocks;
			struct_head = FSMSTRUCT(root)->head;
			root_lsn = PageGetLSN(root);
			has_fence = sift_fsm_root_has_replay_fence(root);
			if (has_fence)
				fence = *FSMFENCE(root);
		}
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, rootbuf);
		PG_RE_THROW();
	}
	PG_END_TRY();
	UnlockReleaseBuffer(rootbuf);
	if (p.struct_pending_blocks > 0 && struct_head != InvalidBlockNumber)
	{
		uint64		floor;
		uint64		first_epoch = 0;
		XLogRecPtr	page_lsn = InvalidXLogRecPtr;
		uint16		pflags = 0;
		Buffer		sbuf;

		(void) sift_struct_epoch_attach();
		floor = sift_struct_epoch_floor(rel);
		sbuf = ReadBuffer(rel, struct_head);

		LockBuffer(sbuf, BUFFER_LOCK_SHARE);
		{
			Page		spage = BufferGetPage(sbuf);
			const SiftFsmPageData *sp = FSMP(spage);

			uint32		head = sift_fsm_struct_head(sp);

			if (sp->nentries > 0 && head < SIFT_FSM_PAGE_CAP)
			{
				first_epoch = sp->ext[head].retire_epoch;
				page_lsn = PageGetLSN(spage);
				pflags = sp->flags;
			}
		}
		UnlockReleaseBuffer(sbuf);
		if (floor == 0 || (first_epoch > 0 && first_epoch >= floor))
			p.struct_reader_blocked = true;
		else if (first_epoch > 0 && RelationNeedsWAL(rel) &&
				 rel->rd_createSubid == InvalidSubTransactionId &&
				 rel->rd_newRelfilelocatorSubid == InvalidSubTransactionId)
		{
			XLogRecPtr	replayed = sift_standby_replay_floor();

			if (replayed != PG_UINT64_MAX)
			{
				XLogRecPtr	need = has_fence && first_epoch <= fence.epoch ? fence.lsn :
					((pflags & SIFT_FSM_PAGE_STRUCT_BATCH) == 0 && root_lsn > replayed ? page_lsn : root_lsn);

				if (need > replayed)
					p.struct_replay_blocked = true;
			}
		}
	}
	if (p.blocks == 0)
		return p;
	p.horizon = sift_horizon(rel);
	p.vacuum_reading = sift_horizon_vacuum_reading(rel);
	p.feedback_horizon = sift_standby_feedback_horizon();
	p.standby_horizon = sift_maint_standby_streams() ? sift_standby_safe_horizon(rel, false) : InvalidFullTransactionId;
	return p;
}

/* Structured reclamation blocker: distinguishes feedback_xmin, safety_window, snapshot, structural_reader, and replay_floor. */
const char *
sift_fsm_reclaim_blocker(Relation rel, const SiftFsmQuarantinePeek *p)
{
	bool		held = p->blocks > 0 && FullTransactionIdIsValid(p->min_safexid);
	FullTransactionId lag;

	if ((p->blocks > 0 && p->vacuum_reading) || p->struct_reader_blocked)
		return "structural_reader";
	if (held && !FullTransactionIdPrecedes(p->min_safexid, p->horizon))
	{
		if (FullTransactionIdIsValid(p->feedback_horizon) &&
			!FullTransactionIdPrecedes(p->min_safexid, p->feedback_horizon))
			return "feedback_xmin";
		return "snapshot";
	}
	lag = sift_fsm_quarantine_lag(rel, p->blocks, p->standby_horizon);
	if (held && FullTransactionIdIsValid(lag) &&
		!FullTransactionIdPrecedes(p->min_safexid, lag))
		return "safety_window";
	if (p->struct_replay_blocked)
		return "replay_floor";
	return "none";
}

/*
 * Live non-quarantine tail-shrink blocker: when reusable free space meets the
 * shrink threshold but the contiguous free tail at EOF does not, report what
 * pins the tail (a metadata slab at high_water or a live data extent).
 */
SiftShrinkBlock
sift_fsm_tail_blocker(Relation rel)
{
	BlockNumber nblocks = RelationGetNumberOfBlocks(rel);
	BlockNumber hw;
	BlockNumber eff_hw;
	SiftFsmStats st;
	uint64		reusable = 0;
	uint64		tail;
	bool		end_slab = false;

	if (nblocks <= 2)
		return SIFT_SHRINK_OPEN;
	hw = sift_col_meta_read(rel).high_water;
	eff_hw = sift_fsm_effective_high_water(rel, hw, nblocks);
	st = sift_fsm_stats_fast(rel);
	for (int k = 0; k < SIFT_FSM_NCLASSES; k++)
		reusable += st.class_blocks[k];
	if (reusable == 0 || !sift_fsm_tail_enough(reusable, eff_hw, false))
		return SIFT_SHRINK_OPEN;
	tail = sift_fsm_tail_blocks_and_slab(rel, hw, nblocks, &end_slab);
	if (sift_fsm_tail_enough(tail, nblocks, false))
		return SIFT_SHRINK_OPEN;
	if (end_slab)
		return SIFT_SHRINK_META_SLAB_PINNED;
	if (tail == 0 || reusable > tail)
		return SIFT_SHRINK_TAIL_PINNED;
	return SIFT_SHRINK_BELOW_THRESHOLD;
}

/* Live shrink blocker from quarantine and tail-pin state, falling back to the last shrink attempt outcome in meta.shrink_blocked. */
SiftShrinkBlock
sift_fsm_shrink_block(Relation rel, uint16 shrink_blocked)
{
	SiftFsmQuarantinePeek p = sift_fsm_quarantine_peek(rel);
	const char *blocker = sift_fsm_reclaim_blocker(rel, &p);

	if ((p.blocks > 0 && p.vacuum_reading) || strcmp(blocker, "structural_reader") == 0)
		return SIFT_SHRINK_LOCK;
	if (strcmp(blocker, "feedback_xmin") == 0 || strcmp(blocker, "safety_window") == 0 ||
		strcmp(blocker, "replay_floor") == 0)
		return SIFT_SHRINK_STANDBY;
	if (strcmp(blocker, "snapshot") == 0)
		return SIFT_SHRINK_SNAPSHOT;
	if (sift_maint_standby_blocks_tail() || shrink_blocked == SIFT_SHRINK_STANDBY)
		return SIFT_SHRINK_STANDBY;
	if (shrink_blocked == SIFT_SHRINK_LOCK)
		return SIFT_SHRINK_LOCK;
	return sift_fsm_tail_blocker(rel);
}
