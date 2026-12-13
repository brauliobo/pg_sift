/*
 * core/f2/manifest/release.c - who may still read the blocks a commit of the manifest releases.
 */
#include "core/host.h"
#include "core/bounds.h"
#include "core/limits.h"

#include "access/xact.h"
#include "executor/instrument.h"
#include "storage/proc.h"

#include "core/f2/fsm/fsm.h"
#include "core/f2/fsm/retire.h"
#include "core/f2/manifest/int.h"
#include "core/f2/manifest/batch.h"
#include "core/spool.h"
#include "core/f2/manifest/owners.h"

/*
 * Whether the blocks a commit releases wait for the xid of its own transaction. A VACUUM's xid is not in the snapshots of other backends (PROC_IN_VACUUM), and a worker of a parallel
 * query or a maintenance pass has none worth taking (the xid is burned for it): those wait for the next xid as of the moment block 0 is locked, which every snapshot that read the
 * old manifest precedes. An index or table no one else can read has no reader of its own releases: one the transaction created, or an index the build of a concurrent CREATE INDEX has not made ready.
 */
bool
sift_manifest_unshared(Relation rel)
{
	return rel->rd_createSubid != InvalidSubTransactionId || (rel->rd_index != NULL && !rel->rd_index->indisready);
}

bool
sift_manifest_waits_own_xid(Relation rel, int nrel)
{
	return nrel > 0 && !sift_manifest_unshared(rel) && (MyProc->statusFlags & PROC_IN_VACUUM) == 0 && !IsInParallelMode() &&
		FullTransactionIdIsValid(GetTopFullTransactionIdIfAny());
}

BlockNumber
sift_mf_stage_block(Relation rel, BlkVec *created, bool preferred)
{
	BlockNumber blk;
	uint64		pages = pgBufferUsage.shared_blks_hit + pgBufferUsage.shared_blks_read;
	uint64		wal = pgWalUsage.wal_bytes;

	if (!created->staged)
		created->staged = sift_spool_budget(256);
	if (!preferred || !sift_part_take_preferred_page(rel, &blk))
		blk = sift_fsm_alloc_meta_page(rel);
	sift_owner_stats.alloc_pages += pgBufferUsage.shared_blks_hit + pgBufferUsage.shared_blks_read - pages;
	sift_owner_stats.alloc_wal += pgWalUsage.wal_bytes - wal;
	created->pending = blk;
	sift_spool_write(created->staged, &blk, sizeof(blk));
	created->pending = 0;
	return blk;
}

void
sift_mf_commit_staged(BlkVec *created)
{
	SiftSpool  *sp = created->staged;

	created->staged = NULL;
	if (sp)
		sift_spool_close(sp);
}

static void
discard_staged(Relation rel, BlkVec *created)
{
	sift_phase_visit(sift_resource_id(core_manifest_retire, discard_staged_visits, count));
	SiftSpool  *sp = created->staged;
	BlockNumber blocks[64];

	if (!sp || created->pending == InvalidBlockNumber)
		return;
	if (created->pending)
		sift_fsm_release_unpublished_blocks_quiet(rel, &created->pending, &(int) {1});
	sift_spool_rewind(sp);
	for (uint64 left = sift_spool_len(sp); left; )
	{
		Size		bytes = Min(left, sizeof(blocks));
		int			n = bytes / sizeof(BlockNumber);

		sift_spool_read(sp, blocks, bytes);
		sift_fsm_release_unpublished_blocks_quiet(rel, blocks, &n);
		left -= bytes;
	}
	sift_mf_commit_staged(created);
}

void
sift_mf_free_created(Relation rel, BlkVec *created)
{
	sift_fsm_release_unpublished_blocks(rel, created->v, &created->n);
	discard_staged(rel, created);
}

void
sift_mf_free_created_quiet(Relation rel, BlkVec *created)
{
	sift_fsm_release_unpublished_blocks_quiet(rel, created->v, &created->n);
	discard_staged(rel, created);
}

/* If another release took the prepared space, grow the queues without dropping Block 0. */
Buffer
sift_mf_lock_release_room(Relation rel, int n, int nstruct)
{
	Buffer		buf0;

	if (n > 0)
		sift_fsm_prepare_release(rel, n);
	buf0 = sift_col_meta_lock(rel, BUFFER_LOCK_EXCLUSIVE);
	if ((n == 0 || sift_fsm_release_room(rel, n)) && (nstruct == 0 || sift_fsm_struct_release_room(rel, nstruct)))
		return buf0;
	UnlockReleaseBuffer(buf0);
	return sift_fsm_reserve_release(rel, n, nstruct);
}

void
sift_mf_retire_init(Change *ch)
{
	sift_phase_visit(sift_resource_id(core_manifest_retire, mf_retire_init_visits, count));
	ch->retire = palloc0(sizeof(SiftRetire));
	ch->retire->structural.ext = ch->retire->ext;
	ch->retire->payload.ext = ch->retire->ext + SIFT_FSM_PAGE_CAP;
	ch->retire->structural.cls = SIFT_FSM_CLASS_STRUCT_Q;
	ch->retire->payload.cls = SIFT_FSM_CLASS_QUEUE;
	ch->retire->structural.head = ch->retire->payload.head = InvalidBlockNumber;
}

static void
stage_batch(Relation rel, SiftReleaseBatch *b, BlkVec *created)
{
	BlockNumber blk = sift_mf_stage_block(rel, created, false);

	uint64		pages = pgBufferUsage.shared_blks_hit + pgBufferUsage.shared_blks_read;
	uint64		wal = pgWalUsage.wal_bytes;

	sift_fsm_stage_batch(rel, b, blk);
	sift_owner_stats.queue_pages += pgBufferUsage.shared_blks_hit + pgBufferUsage.shared_blks_read - pages;
	sift_owner_stats.queue_wal += pgWalUsage.wal_bytes - wal;
	sift_owner_stats.staged++;
}

static int
release_capacity(const SiftReleaseBatch *batch)
{
	int			cap = sift_limit(fsm_release_batch, SIFT_FSM_PAGE_CAP);

	return batch->cls == SIFT_FSM_CLASS_QUEUE ? Min(cap, SIFT_FSM_QUEUE_CAP) : cap;
}

void
sift_mf_retire(Relation rel, Change *ch, BlkVec *created, SiftExtent extent, bool structural)
{
	SiftReleaseBatch *b = structural && sift_struct_epoch_attach() ? &ch->retire->structural : &ch->retire->payload;

	if (b->used == release_capacity(b))
		stage_batch(rel, b, created);
	b->ext[b->used++] = extent;
	b->count++;
	b->blocks += extent.nblocks;
}

void
sift_mf_prepare_retire(Relation rel, Change *ch, BlkVec *created)
{
	sift_phase_visit(sift_resource_id(core_manifest_retire, mf_prepare_retire_visits, count));
	SiftReleaseBatch *s = &ch->retire->structural, *p = &ch->retire->payload;

	for (int i = 0; i < ch->struct_release.n; i++)
		sift_mf_retire(rel, ch, created, (SiftExtent) {ch->struct_release.v[i], 1}, true);
	for (int i = 0; i < ch->old.n; i++)
		sift_mf_retire(rel, ch, created, (SiftExtent) {ch->old.v[i], 1}, false);
	for (int i = 0; i < ch->nrelease; i++)
		sift_mf_retire(rel, ch, created, ch->release[i], false);
	if (ch->batch != NULL)
	{
		uint64		left = sift_manifest_batch_rewind(ch->batch);
		int			cap = release_capacity(p);

		while (left)
		{
			int			n;

			if (p->used == cap)
				stage_batch(rel, p, created);
			n = sift_manifest_batch_next(ch->batch, p->ext + p->used, cap - p->used);
			SIFT_INVARIANT(n > 0 && n <= left, "manifest batch retirement stream length mismatch");
			for (int i = 0; i < n; i++)
				p->blocks += p->ext[p->used++].nblocks;
			p->count += n;
			left -= n;
		}
	}
	if (s->count)
	{
		bool		enabled = sift_fsm_prepare_struct_release(rel, s->count);

		SIFT_INVARIANT(enabled, "structural retirement lost its epoch registry");
	}
	if (s->head != InvalidBlockNumber)
		stage_batch(rel, s, created);
	if (p->head != InvalidBlockNumber)
		stage_batch(rel, p, created);
	else if (p->used)
		p->ext = memmove(ch->retire->ext + s->used, p->ext, p->used * sizeof(SiftExtent));
}
