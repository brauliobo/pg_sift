/*
 * core/f2/manifest/combine.c - the commits of the partitions of one relation that wait for Block 0 at the same time are one change of the directory (core/manifest_combiner.h).
 *
 * A writer holds the lock of its partition, has written the pages of the list of the partition and built the new entry of the partition; where nothing else of the manifest changes with it
 * (no scope, projection, tier or column delta directory, no split) it hands the entry and the extents it frees to the combiner of the relation. The one that finds the queue free applies the
 * entries of all that wait: the directory is read once, the leaves that hold the entries are written once, Block 0 is locked once, and a single record and a single publication to the registry
 * make them the manifest. The entries are the writers' to give: each partition is locked by its writer until the commit returns, so no other change of the partition and no split or merge
 * that moves its bounds can come between; a change of the directory that does not go through the combiner moves the version, and the leader reads the directory again, as a commit does.
 */
#include "core/host.h"

#include "access/transam.h"
#ifdef SIFT_TESTING
#include "access/relation.h"
#include "fmgr.h"
#endif

#include "core/shm/dsmreg.h"
#include "core/catname.h"
#include "core/f2/extent.h"
#include "core/f2/fsm/release_guard.h"
#include "core/f2/manifest/int.h"
#include "core/manifest_combiner.h"
#include "core/memtrack.h"
#include "core/sift.h"
#include "core/waits.h"

#define MC_NAME			"sift_shm_mc"
#define MC_PUBLISH_RETRIES	10000

StaticAssertDecl(sizeof(SiftPartitionEntry) == SIFT_MC_ENTRY_BYTES, "the entry of a partition is what the combiner carries");

typedef struct McTable
{
	int			tranche;
	SiftManifestCommitCombiner mc;
} McTable;

static McTable *mc_table;
static bool mc_tried;

static McTable *
mc_base(void *raw)
{
	return (McTable *) TYPEALIGN(PG_CACHE_LINE_SIZE, raw);
}

static void
mc_init(SIFT_DSM_INIT_ARGS)
{
	McTable    *t = mc_base(ptr);

	memset(t, 0, sizeof(*t));
	t->tranche = sift_tranche_new(MC_NAME);
	sift_mc_init(&t->mc, t->tranche);
}

/* NULL where the system has no room for the table: the commits are then published one by one */
static McTable *
mc_get(void)
{
	if (mc_table == NULL && !mc_tried)
	{
		/* MEM[MEM-SHM-11]: DSM manifest commit combiner sift_shm_mc (fixed; 64 queue lines and 256 slots of 448 B) */
		void	   *raw = sift_dsm_try(MC_NAME, sizeof(McTable) + PG_CACHE_LINE_SIZE, mc_init);

		mc_tried = true;
		if (raw != NULL)
		{
			mc_table = mc_base(raw);
			sift_tranche_register(mc_table->tranche, MC_NAME);
		}
	}
	return mc_table;
}

/* A change of one entry and the blocks it frees: nothing else of the manifest moves with it */
static bool
entry_only(const Change *ch)
{
	return !ch->set_scopes && !ch->set_projs && !ch->set_tier && !ch->set_cd_dir && ch->nproj_release == 0 && ch->d_partitions == 0;
}

static int
leaf_cmp(const void *a, const void *b)
{
	return *(const int *) a - *(const int *) b;
}

static int
dirty_leaves(const Tree *t, const SiftManifestEntryDelta *const *deltas, uint32 n, int *leaves)
{
	int			distinct = 1;

	for (uint32 i = 0; i < n; i++)
	{
		SiftPartitionEntry entry;

		memcpy(&entry, deltas[i]->entry, sizeof(entry));
		leaves[i] = sift_mf_find_leaf(t, entry.key_lo);
	}
	qsort(leaves, n, sizeof(int), leaf_cmp);
	for (uint32 i = 1; i < n; i++)
		if (leaves[i] != leaves[distinct - 1])
			leaves[distinct++] = leaves[i];
	return distinct;
}

static void
read_dirty_leaves(Relation rel, Tree *t, const int *leaves, int n, Change *ch)
{
	ch->span = n;
	ch->leaves = leaves;
	ch->offsets = palloc((n + 1) * sizeof(int));
	ch->ents = palloc(n * SIFT_PARTDIR_LEAF_CAP * sizeof(SiftPartitionEntry));
	for (int i = 0; i < n; i++)
	{
		ch->offsets[i] = ch->nents;
		sift_mf_read_leaf(rel, t, leaves[i], ch);
	}
	ch->offsets[n] = ch->nents;
}

static void
collect_release(Relation rel, const SiftManifestEntryDelta *d, Change *ch, SiftExtent *freed)
{
	if (d->nrelease <= SIFT_MC_MAX_RELEASE)
	{
		for (uint32 j = 0; j < d->nrelease; j++)
			freed[ch->nrelease++] = (SiftExtent) {d->release[j].start, d->release[j].nblocks};
	}
	else
	{
		BlockNumber *pages;
		int			npages;
		SiftExtent *ext = sift_extlist_read(rel, d->release_blk, 0, (uint32) d->part_id, d->nrelease, &pages, &npages);

		memcpy(freed + ch->nrelease, ext, d->nrelease * sizeof(SiftExtent));
		ch->nrelease += d->nrelease;
		for (int j = 0; j < npages; j++)
			sift_mf_blk_add(&ch->old, pages[j]);
		pfree(ext);
		pfree(pages);
	}
}

typedef struct CombineCtx
{
	Relation	rel;
	volatile bool *committed;
	BlkVec	   *caller_created;
	volatile bool *combined_committed;
} CombineCtx;

/* Under the queue lock, once for the batch: the directory read, the entries put in their leaves, the record made; the version it made */
static uint64
publish_batch(void *ctx, const SiftManifestEntryDelta *const *deltas, uint32 n)
{
	CombineCtx *c = ctx;
	Relation	rel = c->rel;
	Size		nrelease = 0;
	int			leaves[SIFT_MC_MAX_BATCH];
	uint8		keys[SIFT_MC_MAX_BATCH][SIFT_BOUND_BYTES];
	MemoryContext old = CurrentMemoryContext;
	MemoryContext scratch = sift_mem_allocset_create(old, "sift manifest batch");
	BlkVec	   *created = palloc0(sizeof(BlkVec));
	volatile uint64 version = 0;
	volatile bool batch_committed = false;

	for (uint32 i = 0; i < n; i++)
	{
		memcpy(keys[i], deltas[i]->entry + offsetof(SiftPartitionEntry, key_lo), SIFT_BOUND_BYTES);
		nrelease += deltas[i]->nrelease;
	}
	PG_TRY();
	{
		MemoryContextSwitchTo(scratch);
		for (int tries = 0;; tries++)
		{
			SiftColMetaPageData meta;
			Tree	   *t;
			Change		ch = {.committed = &batch_committed};
			SiftExtent *freed;
			int			nleaves;

			CHECK_FOR_INTERRUPTS();
			meta = sift_col_meta_read(rel);
			t = sift_mf_read_tree_paths(rel, &meta, keys[0], n);
			freed = palloc(Max(nrelease, 1) * sizeof(SiftExtent));
			nleaves = dirty_leaves(t, deltas, n, leaves);

			*created = (BlkVec) {0};
			read_dirty_leaves(rel, t, leaves, nleaves, &ch);
			for (uint32 i = 0; i < n; i++)
			{
				SiftPartitionEntry after,
						   *at;
				SiftPartitionEntry before;
				FullTransactionId min_xid = FullTransactionIdFromU64(deltas[i]->min_xid);

				memcpy(&after, deltas[i]->entry, sizeof(after));
				at = &ch.ents[sift_mf_find_entry_idx(&ch, after.part_id, after.key_lo)];
				before = *at;
				*at = after;
				sift_mf_account(&ch, &before, at);
				ch.new_min_xid = sift_mf_older_active(ch.new_min_xid, min_xid);
				sift_mf_note_key_sig(&ch, deltas[i]->key_sig);
				sift_mf_note_list(&ch, deltas[i]->key_least_gen);
				collect_release(rel, deltas[i], &ch, freed);
			}
			ch.release = freed;
			if (sift_mf_publish(rel, t, &ch, created, &version))
				break;
			sift_mf_free_created(rel, created);
			*created = (BlkVec) {0};
			MemoryContextReset(scratch);
			if (tries + 1 >= MC_PUBLISH_RETRIES)
				ereport(ERROR, (errcode(ERRCODE_T_R_SERIALIZATION_FAILURE),
								errmsg("sift index \"%s\": combined manifest commit failed after %d concurrent retries",
									   RelationGetRelationName(rel), tries + 1),
								errhint("Retry the statement.")));
			if (tries >= 8)
				sift_wait(SIFT_WAIT_NAP, Min(tries - 7, 10));
		}
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		MemoryContextSwitchTo(old);
		if (batch_committed)
		{
			if (c->committed != NULL)
				*c->committed = true;
			if (c->caller_created != NULL)
				c->caller_created->n = 0;
			if (c->combined_committed != NULL)
				*c->combined_committed = true;
			if (n > 1)
			{
				FlushErrorState();
				sift_fsm_note_orphans(&rel->rd_locator);
				MemoryContextDelete(scratch);
				pfree(created);
				return version;
			}
		}
		edata = CopyErrorData();
		FlushErrorState();
		HOLD_INTERRUPTS();
		sift_mf_free_created_quiet(rel, created);
		RESUME_INTERRUPTS();
		if (!batch_committed)
			sift_fsm_note_orphans(&rel->rd_locator);
		MemoryContextDelete(scratch);
		pfree(created);
		ReThrowError(edata);
	}
	PG_END_TRY();
	if (c->committed != NULL)
		*c->committed = true;
	if (c->caller_created != NULL)
		c->caller_created->n = 0;
	if (c->combined_committed != NULL)
		*c->combined_committed = true;
	MemoryContextSwitchTo(old);
	MemoryContextDelete(scratch);
	pfree(created);
	return version;
}

bool
sift_mf_commit_combined(Relation rel, Change *ch, BlkVec *created, volatile bool *combined_committed, uint64 part_id, const uint8 *key_lo, uint64 *version)
{
	McTable    *t = entry_only(ch) ? mc_get() : NULL;
	SiftManifestEntryDelta d = {.part_id = part_id,.min_xid = U64FromFullTransactionId(ch->new_min_xid),.key_sig = ch->key_sig,.key_least_gen = ch->key_lists > 0 ? ch->key_least_gen : 0};
	volatile bool local_committed = false;
	volatile bool *committed = combined_committed != NULL ? combined_committed : &local_committed;
	CombineCtx	ctx = {.rel = rel,.committed = ch->committed,.caller_created = created,.combined_committed = committed};
	SiftUncommittedGuard guard;
	MemoryContext old_cx = CurrentMemoryContext;

	if (t == NULL)
		return false;
	memcpy(d.entry, &ch->ents[sift_mf_find_entry_idx(ch, part_id, key_lo)], sizeof(SiftPartitionEntry));
	d.nrelease = ch->old.n + ch->nrelease;
	sift_uncommitted_guard_init(&guard, rel);
	if (d.nrelease <= SIFT_MC_MAX_RELEASE)
	{
		for (int i = 0; i < ch->old.n; i++)
			d.release[i] = (SiftManifestExtent) {ch->old.v[i], 1};
		for (int i = 0; i < ch->nrelease; i++)
			d.release[ch->old.n + i] = (SiftManifestExtent) {ch->release[i].start, ch->release[i].nblocks};
	}
	else
	{
		SiftExtent *ext = palloc(d.nrelease * sizeof(SiftExtent));
		BlockNumber *pages;
		int			npages;
		SiftExtent *read_ext;

		for (int i = 0; i < ch->old.n; i++)
			ext[i] = (SiftExtent) {ch->old.v[i], 1};
		if (ch->nrelease > 0)
			memcpy(ext + ch->old.n, ch->release, ch->nrelease * sizeof(SiftExtent));
		d.release_blk = sift_extlist_write(rel, 0, (uint32) part_id, ext, d.nrelease);
		pfree(ext);
		read_ext = sift_extlist_read(rel, d.release_blk, 0, (uint32) part_id, d.nrelease, &pages, &npages);
		sift_uncommitted_guard_track_blocks(&guard, pages, npages);
		pfree(read_ext);
		pfree(pages);
	}
	PG_TRY();
	{
		*version = sift_mc_commit(&t->mc, &rel->rd_locator, &d, publish_batch, &ctx);
		*committed = true;
		sift_uncommitted_guard_disarm(&guard);
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		MemoryContextSwitchTo(old_cx);
		edata = CopyErrorData();
		FlushErrorState();
		HOLD_INTERRUPTS();
		if (*committed)
			sift_uncommitted_guard_disarm(&guard);
		else
			sift_uncommitted_guard_abort_quiet(&guard);
		RESUME_INTERRUPTS();
		ReThrowError(edata);
	}
	PG_END_TRY();
	if (ch->committed != NULL)
		*ch->committed = true;
	if (created != NULL)
		created->n = 0;
	return true;
}


#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_f2_middle_leaf);

Datum
sift_test_f2_middle_leaf(PG_FUNCTION_ARGS)
{
	Relation	rel = relation_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	Tree	   *tree = sift_mf_read_tree(rel, &meta);
	BlockNumber blk = tree->leaves[tree->nleaves / 2].child_blk;

	relation_close(rel, AccessShareLock);
	PG_RETURN_INT64(blk);
}
#endif
