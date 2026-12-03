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

#include "col/dsmreg.h"
#include "core/catname.h"
#include "core/f2/extent.h"
#include "core/f2/manifest/int.h"
#include "core/hash.h"
#include "core/manifest_combiner.h"
#include "core/memtrack.h"
#include "core/shm/dhash.h"
#include "core/shm/manifest.h"

#define MC_NAME			"sift_shm_mc_2"

StaticAssertDecl(sizeof(SiftPartitionEntry) == SIFT_MC_ENTRY_BYTES, "the entry of a partition is what the combiner carries");

typedef struct McTable
{
	int			tranche;
	SiftCombPool dyn_pool pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	SiftShmDHashCtrl qdir;		/* dynamic sharded DSA map: RelFileLocator -> SiftCombQueue (no 512 ceiling) */
	SiftMcSlot	dyn_slots[SIFT_MC_SLOTS];
	SiftManifestCommitCombiner mc;	/* fallback when DSA cannot attach (e.g. parallel mode) */
} McTable;

static McTable *mc_table;
static bool mc_tried;
static SiftShmDHashLocal mc_qdir_loc;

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
	sift_comb_pool_init(&t->dyn_pool);
	sift_shm_dhash_ctrl_init(&t->qdir, t->tranche, sizeof(RelFileLocator), sizeof(SiftCombQueue) + PG_CACHE_LINE_SIZE);
	sift_mc_init(&t->mc, t->tranche);
}

/* NULL where the system has no room for the table: the commits are then published one by one */
static McTable *
mc_get(void)
{
	if (mc_table == NULL && !mc_tried)
	{
		/* MEM[MEM-SHM-11]: DSM manifest commit combiner sift_shm_mc_2 (dynamic DSA per-rel queues + slot pool) */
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

static inline uint64
mc_rel_hash64(const RelFileLocator *loc)
{
	uint64		k = ((uint64) loc->dbOid << 32) | loc->spcOid;

	return sift_fmix64(sift_fold64(k, loc->relNumber));
}

static inline SiftCombQueue *
mc_queue_ptr(void *val)
{
	return (SiftCombQueue *) TYPEALIGN(PG_CACHE_LINE_SIZE, val);
}

static void
mc_queue_init_cb(void *val, void *arg)
{
	sift_comb_queue_init(mc_queue_ptr(val), *(const int *) arg);
}

static bool
mc_queue_pin(McTable *t, const RelFileLocator *loc, SiftShmDHashPin *pin)
{
	uint64		h = mc_rel_hash64(loc);

	if (!sift_shm_dhash_attach(&mc_qdir_loc, &t->qdir, true, "sift cache mc queues"))
		return false;
	return sift_shm_dhash_pin_or_insert(&mc_qdir_loc, loc, h, mc_queue_init_cb, &t->tranche, pin, NULL);
}

static bool
mc_match_db(const void *key, const void *val pg_attribute_unused(), void *arg)
{
	return ((const RelFileLocator *) key)->dbOid == *(const Oid *) arg;
}

static void
mc_invalidate_rel(const RelFileLocator *loc)
{
	McTable    *t = mc_table;

	if (t == NULL)
	{
		void	   *raw = sift_dsm_find(MC_NAME, NULL);

		if (raw == NULL)
			return;
		t = mc_base(raw);
		sift_tranche_register(t->tranche, MC_NAME);
		mc_table = t;
		mc_tried = true;
	}
	if (!sift_shm_dhash_attach(&mc_qdir_loc, &t->qdir, false, "sift cache mc queues"))
		return;
	(void) sift_shm_dhash_delete(&mc_qdir_loc, loc, mc_rel_hash64(loc));
}

static void
mc_invalidate_db(Oid db)
{
	McTable    *t = mc_table;

	if (t == NULL)
	{
		void	   *raw = sift_dsm_find(MC_NAME, NULL);

		if (raw == NULL)
			return;
		t = mc_base(raw);
		sift_tranche_register(t->tranche, MC_NAME);
		mc_table = t;
		mc_tried = true;
	}
	if (!sift_shm_dhash_attach(&mc_qdir_loc, &t->qdir, false, "sift cache mc queues"))
		return;
	(void) sift_shm_dhash_delete_if(&mc_qdir_loc, mc_match_db, &db);
}

void
sift_mf_combine_init(void)
{
	sift_shm_manifest_register_invalidator(mc_invalidate_rel, mc_invalidate_db);
}

typedef struct McDynCtx
{
	SiftMcPublishFn publish;
	void	   *ctx;
} McDynCtx;

static bool
mc_dyn_same_rel(const SiftCombHdr *lead, const SiftCombHdr *other)
{
	const SiftMcSlotHdr *a = (const SiftMcSlotHdr *) lead;
	const SiftMcSlotHdr *b = (const SiftMcSlotHdr *) other;

	return RelFileLocatorEquals(a->locator, b->locator);
}

static void
mc_dyn_apply(void *arg, SiftCombHdr *const *batch, uint32 n)
{
	McDynCtx   *c = arg;
	const SiftManifestEntryDelta *deltas[SIFT_MC_MAX_BATCH];
	uint64		version;

	for (uint32 i = 0; i < n; i++)
		deltas[i] = &((const SiftMcSlot *) batch[i])->delta;
	version = c->publish(c->ctx, deltas, n);
	for (uint32 i = 0; i < n; i++)
		batch[i]->out = version;
}

static const SiftCombOps mc_dyn_ops = {
	.same_group = mc_dyn_same_rel,
	.apply = mc_dyn_apply,
	.max_batch = SIFT_MC_MAX_BATCH,
	.gather_spins = 0
};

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

static void
free_created_quiet(Relation rel, BlkVec *created, MemoryContext old)
{
	PG_TRY();
	{
		sift_mf_free_created(rel, created);
	}
	PG_CATCH();
	{
		MemoryContextSwitchTo(old);
		FlushErrorState();
	}
	PG_END_TRY();
}

/* Under the queue lock, once for the batch: the directory read, the entries put in their leaves, the record made; the version it made */
static uint64
publish_batch(void *ctx, const SiftManifestEntryDelta *const *deltas, uint32 n)
{
	Relation	rel = ctx;
	Size		nrelease = 0;
	int			leaves[SIFT_MC_MAX_BATCH];
	uint8		keys[SIFT_MC_MAX_BATCH][SIFT_BOUND_BYTES];
	MemoryContext volatile old = CurrentMemoryContext;
	MemoryContext volatile scratch = sift_mem_allocset_create(old, "sift manifest batch");
	BlkVec		created = {0};
	BlkVec	   *volatile created_p = &created;
	uint64		version = 0;

	for (uint32 i = 0; i < n; i++)
	{
		memcpy(keys[i], deltas[i]->entry + offsetof(SiftPartitionEntry, key_lo), SIFT_BOUND_BYTES);
		nrelease += deltas[i]->nrelease;
	}
	MemoryContextSwitchTo(scratch);

	PG_TRY();
	{
		for (;;)
		{
			SiftColMetaPageData meta = sift_col_meta_read(rel);
			Tree	   *t = sift_mf_read_tree_paths(rel, &meta, keys[0], n);
			Change		ch = {0};
			SiftExtent *freed = palloc(Max(nrelease, 1) * sizeof(SiftExtent));
			int			nleaves = dirty_leaves(t, deltas, n, leaves);

			*created_p = (BlkVec) {0};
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
			if (sift_mf_publish(rel, t, &ch, created_p, &version))
				break;
			sift_mf_free_created(rel, created_p);
			*created_p = (BlkVec) {0};
			MemoryContextReset(scratch);
		}
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		MemoryContextSwitchTo(old);
		edata = CopyErrorData();
		FlushErrorState();
		if (created_p->n > 0)
			free_created_quiet(rel, created_p, old);
		MemoryContextDelete(scratch);
		ReThrowError(edata);
	}
	PG_END_TRY();
	MemoryContextSwitchTo(old);
	MemoryContextDelete(scratch);
	return version;
}

bool
sift_mf_commit_combined(Relation rel, Change *ch, uint64 part_id, const uint8 *key_lo, uint64 *version)
{
	McTable    *t = entry_only(ch) ? mc_get() : NULL;
	SiftManifestEntryDelta d = {.part_id = part_id,.min_xid = U64FromFullTransactionId(ch->new_min_xid),.key_sig = ch->key_sig,.key_least_gen = ch->key_lists > 0 ? ch->key_least_gen : 0};

	if (t == NULL)
		return false;
	memcpy(d.entry, &ch->ents[sift_mf_find_entry_idx(ch, part_id, key_lo)], sizeof(SiftPartitionEntry));
	d.nrelease = ch->old.n + ch->nrelease;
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

		for (int i = 0; i < ch->old.n; i++)
			ext[i] = (SiftExtent) {ch->old.v[i], 1};
		if (ch->nrelease > 0)
			memcpy(ext + ch->old.n, ch->release, ch->nrelease * sizeof(SiftExtent));
		d.release_blk = sift_extlist_write(rel, 0, (uint32) part_id, ext, d.nrelease);
		pfree(ext);
	}
	{
		SiftShmDHashPin qpin;

		if (mc_queue_pin(t, &rel->rd_locator, &qpin))
		{
			SiftCombArena arena = {.pool = &t->dyn_pool,.slots = (char *) t->dyn_slots,.stride = sizeof(SiftMcSlot)};
			McDynCtx	cctx = {.publish = publish_batch,.ctx = rel};
			SiftMcSlot	req;

			memset(&req, 0, sizeof(req));
			req.h.locator = rel->rd_locator;
			req.delta = d;
			PG_TRY();
			{
				sift_comb_submit(&arena, mc_queue_ptr(qpin.val), &mc_dyn_ops, &cctx, &req.h.hdr, sizeof(req));
				*version = req.h.hdr.out;
			}
			PG_FINALLY();
			{
				sift_shm_dhash_unpin(&mc_qdir_loc, &qpin);
			}
			PG_END_TRY();
		}
		else
			*version = sift_mc_commit(&t->mc, &rel->rd_locator, &d, publish_batch, rel);
	}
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
