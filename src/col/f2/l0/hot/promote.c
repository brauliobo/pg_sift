/*
 * col/f2/l0/hot/promote.c - the promotion of a partition whose lock the writers contend for into a hot directory (col/f2/l0/hot/int.h).
 */
#include "col/f2/l0/hot/int.h"

/* ---- promotion ---- */

/* The oldest transaction that can write to a directory made now: the horizon of the table reads it from the entry's anchor; the shared horizon, as the relation may be an index */
FullTransactionId
hot_xid_floor(void)
{
	return sift_xid_fxid_at(ReadNextFullTransactionId(), GetOldestNonRemovableTransactionId(NULL));
}

void
hot_commit_anchor(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv, const uint8 *key_lo, BlockNumber anchor, SiftL0Totals totals, const SiftL0Bounds *bounds, volatile bool *committed)
{
	SiftManifestEdit edit = {.part_id = entry->part_id,.key_lo = key_lo,.set_l0_slab = true,
		.new_l0_slab_blk = anchor,.new_l0_pages = totals.pages,.new_l0_rows = totals.rows,
		.set_l0_bounds = bounds != NULL,.committed = committed};

	if (committed != NULL)
		*committed = false;
	if (bounds != NULL)
		edit.new_l0_bounds = *bounds;
	sift_part_tail_commit_heads(rel, entry, tv, &edit);
}

void
hot_shm_load_sync(SiftL0Table *t, const SiftL0PageIO *io, SiftL0ShardShm *shm, Relation rel, uint64 part_id, BlockNumber dir_blk)
{
	if (pg_atomic_read_u32(&shm->dir_blk) == dir_blk)
		return;
	if (pg_atomic_read_u32(&shm->dir_blk) != NO_BLOCK)
	{
		uint32		held[SIFT_L0_SHARD_ABS_MAX],
					nheld;
		uint32		nshards;
		uint32		holdoff;

		pg_read_barrier();
		nshards = pg_atomic_read_u32(&shm->nshards);
		nheld = sift_l0_gc_lock_shards(&t->gc, &rel->rd_locator, part_id, nshards, held);
		holdoff = InterruptHoldoffCount;
		PG_TRY();
		{
			if (pg_atomic_read_u32(&shm->dir_blk) != dir_blk)
				sift_l0_shm_load(io, shm, dir_blk);
		}
		PG_FINALLY();
		{
			InterruptHoldoffCount = holdoff;
			sift_l0_gc_unlock_shards(&t->gc, held, nheld);
		}
		PG_END_TRY();
	}
	else
		sift_l0_shm_load(io, shm, dir_blk);
}

void
hot_shm_load_quiet(SiftL0Table *t, const SiftL0PageIO *io, SiftL0ShardShm *shm, Relation rel, uint64 part_id, BlockNumber dir_blk)
{
	SIFT_PG_TRY_QUIET();
	{
		hot_shm_load_sync(t, io, shm, rel, part_id, dir_blk);
	}
	SIFT_PG_CATCH_QUIET();
	{
		FlushErrorState();
	}
	SIFT_PG_END_TRY_QUIET();
}

static bool
tail_is_open_refs(const SiftL0PageIO *io, BlockNumber tail)
{
	const char *pg = io->read_lock(io->ctx, tail, SIFT_PT_L0_SLAB);
	bool		open = (SIFT_L0_SL(pg)->flags & (SIFT_L0_SLAB_HEAPREF | SIFT_L0_SLAB_SEALED | SIFT_L0_SLAB_SHARD_DIR)) == SIFT_L0_SLAB_HEAPREF;

	io->read_unlock(io->ctx, tail);
	return open;
}

/* The directory in place of the cold chain at anchor (a chain of references that takes appends becomes shard 0; any other is written out first), committed as the anchor; it takes no flush until it grows, so it settles once the partition goes idle */
static void
promote(Relation rel, SiftL0ShardShm *shm, const SiftPartitionEntry *entry, const SiftPartTailView *tv, uint64 part_id, const uint8 *key_lo, BlockNumber anchor, bool href)
{
	SiftHrefIo	h;
	BlockNumber dir;
	SiftL0ShardDirData d;
	uint16		flags = href ? SIFT_L0_DIR_HEAPREF : 0;
	FullTransactionId floor;
	SiftPartitionEntry cur = *entry;
	SiftPartTailView cur_tv = *tv;

	sift_href_io_init(&h, rel, (uint32) part_id);
	if (anchor != NO_BLOCK && !(href && tail_is_open_refs(&h.io, anchor)))
	{
		sift_l0_slab_flush_cold(rel, part_id, key_lo, &sift_f2_store_open(rel)->spec, anchor, NULL);
		anchor = NO_BLOCK;
		if (sift_manifest_find_entry(rel, part_id, key_lo, &cur))
			sift_part_tail_read(rel, &cur, &cur_tv);
	}
	floor = hot_xid_floor();
	dir = anchor == NO_BLOCK ? sift_l0_dir_create(&h.io, SIFT_L0_SHARD_ABS_MAX, NO_BLOCK, 1, flags, floor) :
		sift_l0_dir_promote(&h.io, anchor, SIFT_L0_SHARD_ABS_MAX, floor);
	d = sift_l0_dir_read(&h.io, dir);
	SiftL0Bounds empty_b = anchor == NO_BLOCK ? sift_l0_bounds_empty_known(&sift_f2_store_open(rel)->spec) : cur_tv.l0_bounds;

	hot_commit_anchor(rel, &cur, &cur_tv, key_lo, dir, sift_l0_dir_totals(&h.io, dir, d, false), anchor == NO_BLOCK ? &empty_b : NULL, NULL);
	pg_atomic_write_u32(&shm->flush_wanted, SIFT_L0_FLUSH_NONE);
	sift_l0_shm_load(&h.io, shm, dir);
	sift_f2_maint_request_settle(rel, part_id, key_lo);
}

SiftL0Route
sift_l0_settle(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPartitionEntry *e, bool href, bool busy)
{
	SiftL0Table *t = hot_table_try();
	SiftL0ShardShm *shm;
	SiftHrefIo	h;
	SiftPartTailView tv;
	bool		is_dir = false,
				other_kind = false;

	if (t == NULL)
		return SIFT_L0_COLD;
	sift_part_tail_read(rel, e, &tv);
	if (tv.l0_head != NO_BLOCK)
	{
		const char *pg;

		sift_href_io_init(&h, rel, (uint32) part_id);
		pg = h.io.read_lock(&h, tv.l0_head, SIFT_PT_L0_SLAB);
		is_dir = sift_l0_page_is_dir(pg);
		other_kind = is_dir && ((SIFT_L0_DIR(pg)->dir_flags & SIFT_L0_DIR_HEAPREF) != 0) != href;
		h.io.read_unlock(&h, tv.l0_head);
	}
	if (other_kind)
		return SIFT_L0_COLD;
	if (!is_dir && !hot_partition_is_hot(rel, part_id, busy))
		return SIFT_L0_COLD;
	if ((shm = hot_claim_held(t, rel, part_id)) == NULL)
		return is_dir ? SIFT_L0_REFUSED : SIFT_L0_COLD;
	PG_TRY();
	{
		if (!is_dir)
			promote(rel, shm, e, &tv, part_id, key_lo, tv.l0_head, href);
		else
			hot_shm_load_sync(t, &h.io, shm, rel, part_id, tv.l0_head);
	}
	PG_CATCH();
	{
		hot_unhold(shm);
		sift_fsm_note_orphans(&rel->rd_locator);
		PG_RE_THROW();
	}
	PG_END_TRY();
	hot_unhold(shm);
	return SIFT_L0_HOT;
}

/* ---- the flush of a directory ---- */
