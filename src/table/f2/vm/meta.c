/*
 * table/f2/vm/meta.c - visibility map metapage counts, planner fractions, and column-delta xid probe.
 */
#include "postgres.h"

#include "access/transam.h"
#include "storage/bufmgr.h"
#include "utils/memutils.h"
#include "utils/rel.h"

#include "col/f2/meta.h"
#include "core/compat.h"
#include "core/f2/manifest/int.h"
#include "core/f2/vm_xlog.h"
#include "core/shm/manifest.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/col_delta/dir.h"
#include "table/f2/vm/int.h"

bool
sift_vm_col_delta_newest(Relation rel, const SiftPartitionEntry *e, FullTransactionId *newest)
{
	SiftColDeltaAnchor a;
	SiftColDeltaDiskReader d = {.rel = rel,.part_id = (uint32) e->part_id};
	SiftColDeltaPageReader r = sift_col_delta_disk_reader(&d);
	FullTransactionId hi;
	char	   *page;
	BlockNumber blk;
	bool volatile ok = true;

	*newest = InvalidFullTransactionId;
	if ((e->flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0)
		return true;
	a = sift_manifest_read_col_delta(rel, e);
	if (!sift_col_delta_anchor_sane(&a))
		return false;
	if (!sift_col_delta_anchor_has_chain(&a))
		return true;
	hi = a.max_xid;
	page = palloc(BLCKSZ);
	blk = a.delta_head_blkno;
	if ((a.flags & SIFT_CDLA_INDEXED_DIR) != 0)
	{
		SiftStructRead read;

		sift_struct_read_begin(rel, &read);
		PG_TRY();
		{
			SiftPartTailView tv;

			if (sift_partentry_is_tail_backed(e) &&
				(!sift_part_tail_read_chain(rel, e, 0, 0, &tv) || !tv.has_col_delta ||
				 tv.col_delta.delta_head_blkno != a.delta_head_blkno))
				ok = false;
			for (uint32 seen = 0; ok && blk != InvalidBlockNumber; seen++)
			{
				const SiftColDeltaDirHdr *dh;

				if (seen >= a.npages || r.read_dir(r.ctx, blk, page) != NULL || sift_cddir_page_check(page) != NULL)
				{
					ok = false;
					break;
				}
				dh = sift_cddir_page_hdr(page);
				hi = sift_fxid_max(hi, dh->max_xid);
				blk = dh->next_dir_blk;
			}
		}
		PG_FINALLY();
		{
			sift_struct_read_end(&read);
		}
		PG_END_TRY();
	}
	else
	{
		for (int i = 0; i < a.npages; i++)
		{
			const SiftColDeltaPageData *ph;

			if (blk == InvalidBlockNumber || r.read(r.ctx, blk, page) != NULL || sift_col_delta_page_check(page) != NULL)
			{
				ok = false;
				break;
			}
			ph = sift_col_delta_page_hdr(page);
			hi = sift_fxid_max(hi, ph->max_xid);
			blk = ph->prev_blk;
		}
	}
	pfree(page);
	if (ok)
		*newest = hi;
	return ok;
}

static bool
counts_stored(const SiftColMetaPageData *m, bool enable_vm, bool counts, BlockNumber all_visible, BlockNumber all_frozen, uint64 total, uint32 set_flags, uint32 clear_flags)
{
	return (!enable_vm || (m->common.ro_compat_flags & SIFT_ROCOMPAT_TABLE_VM) != 0) &&
		(m->state_flags & set_flags) == set_flags && (m->state_flags & clear_flags) == 0 &&
		(!counts || (m->vm_all_visible_vblocks == all_visible && m->vm_all_frozen_vblocks == all_frozen && m->vm_total_vblocks == total));
}

/* Sets the bit that says a map may exist (before the first bit is set), or stores the counts of the map fork; the registry gets the metapage as it is. A metapage that already says so is not logged again */
static void
vm_store(Relation rel, bool enable_vm, bool counts, BlockNumber all_visible, BlockNumber all_frozen, uint64 total, uint32 set_flags, uint32 clear_flags)
{
	Buffer		buf = sift_col_meta_lock(rel, BUFFER_LOCK_EXCLUSIVE);
	SiftShmIndexMeta peek;

	if (counts_stored(SIFT_COL_META(BufferGetPage(buf)), enable_vm, counts, all_visible, all_frozen, total, set_flags, clear_flags))
		UnlockReleaseBuffer(buf);
	else
	{
		SiftXlog	x = sift_xlog_start(rel);
		Page		p0 = sift_xlog_register(&x, buf, 0);
		SiftColMetaPageData *m = SIFT_COL_META(p0);

		if (enable_vm)
			m->common.ro_compat_flags |= SIFT_ROCOMPAT_TABLE_VM;
		m->state_flags = (m->state_flags | set_flags) & ~clear_flags;
		if (counts)
		{
			m->vm_all_visible_vblocks = all_visible;
			m->vm_all_frozen_vblocks = all_frozen;
			m->vm_total_vblocks = total;
		}
		sift_meta_seal(p0, m->common.struct_size);
		sift_xlog_done(&x);
	}
	if (sift_shm_manifest_peek(&rel->rd_locator, &peek))
	{
		SiftColMetaPageData now = sift_col_meta_read(rel);
		SiftShmIndexMeta shm = sift_col_meta_shm(rel, &now);

		(void) sift_shm_manifest_publish(&shm, NULL);
	}
}

void
sift_vm_store_counts(Relation rel, bool counts, BlockNumber all_visible, BlockNumber all_frozen, uint64 total, uint32 set_flags, uint32 clear_flags)
{
	vm_store(rel, true, counts, all_visible, all_frozen, total, set_flags, clear_flags);
}

void
sift_vm_mark_orphans(Relation rel)
{
	vm_store(rel, false, false, 0, 0, 0, SIFT_META_FLAG_VM_ORPHANS, 0);
}

void
sift_tbl_vm_note_orphans(Relation rel)
{
	sift_tbl_vm_orphan_note(RelationGetRelid(rel));
	sift_vm_mark_orphans(rel);
}
