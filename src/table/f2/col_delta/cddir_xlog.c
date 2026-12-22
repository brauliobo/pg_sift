/*
 * table/f2/col_delta/cddir_xlog.c - WAL insert and redo for SIFT_XLOG_CDDIR_APPEND (0xA0) with GenericXLog fallback.
 */
#include "postgres.h"

#include "access/generic_xlog.h"
#include "access/xloginsert.h"
#include "access/xlogutils.h"
#include "miscadmin.h"
#include "storage/bufmgr.h"

#include "col/f2/cache.h"
#include "core/damage.h"
#include "core/f2/manifest/int.h"
#include "core/f2/manifest/tail.h"
#include "core/f2/vm_xlog.h"
#include "core/page_io.h"
#include "core/part_lock.h"
#include "core/xid_cache.h"
#include "core/xlog.h"
#include "table/f2/col_delta/cddir_xlog.h"
#include "table/f2/col_delta/col_delta.h"
#include "core/cmp.h"

static FullTransactionId
fxid_min(FullTransactionId a, FullTransactionId b)
{
	if (!FullTransactionIdIsValid(b))
		return a;
	if (!FullTransactionIdIsValid(a) || FullTransactionIdPrecedes(b, a))
		return b;
	return a;
}

static void
apply_tail_anchor(Page tail_page, BlockNumber dir_blk, uint32 new_total, const SiftXlCddirAppend *rec)
{
	const SiftPartTailPageData *pt = (const SiftPartTailPageData *) SiftPageGetData(tail_page);
	SiftColDeltaAnchor a = pt->col_delta;
	SiftXlPartTailSet tset;

	SIFT_INVARIANT(sift_col_delta_anchor_sane(&a), "PartTail column delta anchor is invalid during CDDIR append");
	a.delta_head_blkno = dir_blk;
	a.npages = (uint16) new_total;
	a.flags |= SIFT_CDLA_INDEXED_DIR;
	if ((rec->flags & SIFT_XL_CDDIR_DIRTY_T0) != 0)
		a.flags |= SIFT_CDLA_DIRTY_TIME0;
	if ((rec->flags & SIFT_XL_CDDIR_DIRTY_T1) != 0)
		a.flags |= SIFT_CDLA_DIRTY_TIME1;
	if ((rec->flags & SIFT_XL_CDDIR_DIRTY_SC) != 0)
		a.flags |= SIFT_CDLA_DIRTY_SCOPE;
	if ((rec->flags & SIFT_XL_CDDIR_LEAVES) != 0)
		a.flags &= (uint16) ~SIFT_CDLA_TID_ONLY;
	a.min_xid = fxid_min(a.min_xid, rec->min_xid);
	a.max_xid = sift_fxid_max(a.max_xid, rec->max_xid);
	tset = (SiftXlPartTailSet) {
		.gen = SiftPageGetOpaque(tail_page)->gen,
		.tail_seq = pt->tail_seq + 1,
		.part_id = SiftPageGetOpaque(tail_page)->part_id,
		.is_new = 0,
		.l0_head = pt->l0_head,
		.l0_pages = pt->l0_pages,
		.l0_rows = pt->l0_rows,
		.pd_head = pt->pd_head,
		.pd_pages = pt->pd_pages,
		.pd_recs = pt->pd_recs,
		.col_delta = a,
		.l0_bounds = pt->version >= SIFT_PART_TAIL_VER ? pt->l0_bounds : (SiftL0Bounds) {{0}},
	};
	sift_part_tail_apply(tail_page, &tset);
}

static void
apply_dir_and_tail(Page dpage, BlockNumber dir_blk, Page tpage, const SiftXlCddirAppend *rec,
				   const SiftXlCddirNewHdr *newhdr, const SiftColDeltaDirEntry *ents,
				   const SiftCdCoverage *cov, uint32 ncov)
{
	bool		v2_cov = (rec->flags & SIFT_XL_CDDIR_V2_COV) != 0;

	if ((rec->flags & SIFT_XL_CDDIR_NEW_PAGE) != 0)
	{
		if (v2_cov)
			sift_cddir_cov_page_init(dpage, newhdr->gen, newhdr->part_id, newhdr->next_dir_blk, rec->prev_total_delta_pages);
		else
			sift_cddir_page_init(dpage, newhdr->gen, newhdr->part_id, newhdr->next_dir_blk, rec->prev_total_delta_pages);
	}
	if ((rec->flags & SIFT_XL_CDDIR_PREFIX) != 0)
		sift_cddir_set_prefix(dpage, (uint32) newhdr->prefix);
	if (v2_cov)
		sift_cddir_cov_page_append(dpage, ents, rec->nentries, cov, ncov, rec->prev_total_delta_pages, rec->min_xid, rec->max_xid);
	else
		sift_cddir_page_append_batch(dpage, ents, rec->nentries, rec->prev_total_delta_pages, rec->min_xid, rec->max_xid);
	if (tpage != NULL)
		apply_tail_anchor(tpage, dir_blk, rec->prev_total_delta_pages + rec->nentries, rec);
}

void
sift_cddir_xlog_append(Relation rel, Buffer dbuf, Buffer tbuf, const SiftXlCddirAppend *rec,
					   const SiftXlCddirNewHdr *newhdr, const SiftColDeltaDirEntry *ents,
					   const SiftCdCoverage *cov, uint32 ncov)
{
	bool		is_new = (rec->flags & SIFT_XL_CDDIR_NEW_PAGE) != 0;
	bool		has_tail = (rec->flags & SIFT_XL_CDDIR_HAS_TAIL) != 0;
	bool		v2_cov = (rec->flags & SIFT_XL_CDDIR_V2_COV) != 0;
	BlockNumber dblk = BufferGetBlockNumber(dbuf);
	pg_atomic_uint64 *cnt = NULL;
	pg_atomic_uint64 *cd_cnt = NULL;

	Assert(has_tail == BufferIsValid(tbuf));
	Assert(!is_new || newhdr != NULL);
	if (has_tail)
	{
		uint32		part_id = SiftPageGetOpaque(BufferGetPage(tbuf))->part_id;

		cnt = sift_part_append_counter(&rel->rd_locator, part_id);
		cd_cnt = sift_part_cd_append_counter(&rel->rd_locator, part_id);
	}

	if (RelationNeedsWAL(rel) && !sift_vm_rmgr_active())
	{
		SiftXlog	x = sift_xlog_start(rel);
		Page		dpage = sift_xlog_register(&x, dbuf, is_new ? GENERIC_XLOG_FULL_IMAGE : 0);
		Page		tpage = has_tail ? sift_xlog_register(&x, tbuf, 0) : NULL;

		apply_dir_and_tail(dpage, dblk, tpage, rec, newhdr, ents, cov, ncov);
		sift_xlog_finish(&x);
		if (cnt != NULL)
		{
			(void) pg_atomic_fetch_add_u64(cnt, 1);
			(void) pg_atomic_fetch_add_u64(cd_cnt, 1);
		}
		return;
	}

	START_CRIT_SECTION();
	apply_dir_and_tail(BufferGetPage(dbuf), dblk, has_tail ? BufferGetPage(tbuf) : NULL, rec, newhdr, ents, cov, ncov);
	MarkBufferDirty(dbuf);
	if (has_tail)
		MarkBufferDirty(tbuf);
	sift_xlog_pages_written += has_tail ? 2 : 1;
	if (RelationNeedsWAL(rel))
	{
		XLogRecPtr	lsn;

		XLogBeginInsert();
		XLogRegisterData((char *) rec, sizeof(*rec));
		if (is_new)
			XLogRegisterData((char *) newhdr, sizeof(*newhdr));
		XLogRegisterData((char *) ents, (Size) rec->nentries * sizeof(*ents));
		if (v2_cov)
		{
			XLogRegisterData((char *) &ncov, sizeof(ncov));
			if (ncov > 0)
				XLogRegisterData((char *) cov, (Size) ncov * sizeof(*cov));
		}
		XLogRegisterBuffer(0, dbuf, is_new ? REGBUF_WILL_INIT : REGBUF_STANDARD);
		if (has_tail)
			XLogRegisterBuffer(1, tbuf, REGBUF_STANDARD);
		lsn = XLogInsert(SIFT_RMGR_ID, SIFT_XLOG_CDDIR_APPEND);
		PageSetLSN(BufferGetPage(dbuf), lsn);
		if (has_tail)
			PageSetLSN(BufferGetPage(tbuf), lsn);
	}
	END_CRIT_SECTION();
	if (cnt != NULL)
	{
		(void) pg_atomic_fetch_add_u64(cnt, 1);
		(void) pg_atomic_fetch_add_u64(cd_cnt, 1);
	}
}

void
sift_cddir_xlog_append_redo(XLogReaderState *r)
{
	const SiftXlCddirAppend *rec;
	const SiftXlCddirNewHdr *newhdr = NULL;
	const SiftColDeltaDirEntry *ents;
	const SiftCdCoverage *cov = NULL;
	uint32		ncov = 0;
	const char *data;
	uint32		len = XLogRecGetDataLen(r);
	Size		need, hdr_size;
	bool		is_new,
				has_tail,
				v2_cov;
	Buffer		dbuf = InvalidBuffer,
				tbuf = InvalidBuffer;
	XLogRedoAction act;
	BlockNumber dblk;

	if (len < sizeof(SiftXlCddirAppend))
		SIFT_DAMAGE_OTHER_DATA(errmsg("sift cddir append record of %u bytes", len));
	data = XLogRecGetData(r);
	rec = (const SiftXlCddirAppend *) data;
	is_new = (rec->flags & SIFT_XL_CDDIR_NEW_PAGE) != 0;
	has_tail = (rec->flags & SIFT_XL_CDDIR_HAS_TAIL) != 0;
	v2_cov = (rec->flags & SIFT_XL_CDDIR_V2_COV) != 0;
	if ((!is_new && (rec->flags & SIFT_XL_CDDIR_PREFIX) != 0) || (rec->flags & ~SIFT_XL_CDDIR_KNOWN) != 0 || rec->nentries == 0 || rec->nentries > SIFT_CDDIR_MAX_ENTRIES)
		SIFT_DAMAGE_OTHER_DATA(errmsg("sift cddir append record has invalid flags 0x%04X or entries %u", rec->flags, rec->nentries));
	hdr_size = (rec->flags & SIFT_XL_CDDIR_PREFIX) != 0 ? sizeof(SiftXlCddirNewHdr) : offsetof(SiftXlCddirNewHdr, prefix);
	need = sizeof(SiftXlCddirAppend) + (is_new ? hdr_size : 0) + (Size) rec->nentries * sizeof(SiftColDeltaDirEntry);
	if (v2_cov)
	{
		if (len < need + sizeof(ncov))
			SIFT_DAMAGE_OTHER_DATA(errmsg("sift cddir v2 append record of %u bytes (expected at least %zu)", len, need + sizeof(ncov)));
		memcpy(&ncov, data + need, sizeof(ncov));
		need += sizeof(ncov) + (Size) ncov * sizeof(SiftCdCoverage);
	}
	if (len != need)
		SIFT_DAMAGE_OTHER_DATA(errmsg("sift cddir append record of %u bytes (expected %zu)", len, need));
	data += sizeof(SiftXlCddirAppend);
	if (is_new)
	{
		newhdr = (const SiftXlCddirNewHdr *) data;
		data += hdr_size;
	}
	ents = (const SiftColDeltaDirEntry *) data;
	if (v2_cov && ncov > 0)
		cov = (const SiftCdCoverage *) (data + (Size) rec->nentries * sizeof(SiftColDeltaDirEntry) + sizeof(ncov));

	act = is_new ? XLogReadBufferForRedoExtended(r, 0, RBM_ZERO_AND_LOCK, false, &dbuf)
		: XLogReadBufferForRedo(r, 0, &dbuf);
	XLogRecGetBlockTag(r, 0, NULL, NULL, &dblk);
	if (act == BLK_NEEDS_REDO)
	{
		Page		dpage = BufferGetPage(dbuf);

		apply_dir_and_tail(dpage, dblk, NULL, rec, newhdr, ents, cov, ncov);
		PageSetLSN(dpage, r->EndRecPtr);
		MarkBufferDirty(dbuf);
	}
	if (has_tail && XLogRecHasBlockRef(r, 1) && XLogReadBufferForRedo(r, 1, &tbuf) == BLK_NEEDS_REDO)
	{
		Page		tpage = BufferGetPage(tbuf);

		apply_tail_anchor(tpage, dblk, rec->prev_total_delta_pages + rec->nentries, rec);
		PageSetLSN(tpage, r->EndRecPtr);
		MarkBufferDirty(tbuf);
	}
	if (BufferIsValid(tbuf))
		UnlockReleaseBuffer(tbuf);
	if (BufferIsValid(dbuf))
		UnlockReleaseBuffer(dbuf);
}

void
sift_cddir_xlog_append_desc(StringInfo buf, XLogReaderState *r)
{
	const SiftXlCddirAppend *rec = (const SiftXlCddirAppend *) XLogRecGetData(r);

	if (XLogRecGetDataLen(r) < sizeof(SiftXlCddirAppend))
		appendStringInfo(buf, "short record of %u bytes", XLogRecGetDataLen(r));
	else
		appendStringInfo(buf, "prev %u nentries %u flags 0x%04X", rec->prev_total_delta_pages, rec->nentries, rec->flags);
}

const char *
sift_col_delta_safe_cddir_entries(Relation rel, uint64 part_id, uint64 snap_manifest_ver, const SiftColDeltaAnchor *anchor,
								  SiftColDeltaDirEntry **entries, BlockNumber **dir_blks, int *ndir)
{
	SiftColDeltaDiskReader d = {.rel = rel,.part_id = (uint32) part_id,.snap_manifest_ver = snap_manifest_ver};
	SiftColDeltaPageReader reader = sift_col_delta_disk_reader(&d);
	SiftStructRead read;
	const char *volatile why = NULL;

	if (sift_part_lock_mode_held(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock) || sift_part_lock_mode_held(rel, part_id, SIFT_PART_CHANGE, ShareLock))
		return sift_cddir_chain_entries(anchor, &reader, entries, dir_blks, ndir);
	sift_struct_read_begin(rel, &read);
	PG_TRY();
	{
		why = sift_cddir_chain_entries(anchor, &reader, entries, dir_blks, ndir);
	}
	PG_FINALLY();
	{
		sift_struct_read_end(&read);
	}
	PG_END_TRY();
	return why;
}

const char *
sift_col_delta_safe_cddir_open(Relation rel, const SiftPartitionEntry *entry,
							   SiftColDeltaAnchor *anchor_out, SiftColDeltaDirEntry **entries,
							   BlockNumber **dir_blks, int *ndir, bool *has_out)
{
	SiftStructRead read;
	SiftPartTailView tv;
	const char *volatile why = NULL;

	*entries = NULL;
	*dir_blks = NULL;
	*ndir = 0;
	*has_out = false;
	*anchor_out = sift_col_delta_anchor_none();
	sift_struct_read_begin(rel, &read);
	PG_TRY();
	{
		if (sift_part_tail_read_current(&read, entry, &tv) && tv.has_col_delta)
		{
			*has_out = true;
			*anchor_out = tv.col_delta;
			if ((tv.col_delta.flags & SIFT_CDLA_INDEXED_DIR) != 0)
				why = sift_col_delta_safe_cddir_entries(rel, entry->part_id, 0, anchor_out, entries, dir_blks, ndir);
		}
	}
	PG_FINALLY();
	{
		sift_struct_read_end(&read);
	}
	PG_END_TRY();
	return why;
}

bool
sift_col_delta_watch_read_safe(Relation rel, const SiftPartitionEntry *entry, const SiftColDeltaAnchor *a, const SiftColDeltaWatch *w,
								 const SiftColDeltaPrune *prune, SiftColDeltaPageVisit visit, void *arg, SiftColDeltaWatchRead *r)
{
	SiftStructRead read;
	bool volatile ok = false;

	if ((a->flags & SIFT_CDLA_INDEXED_DIR) == 0 ||
		sift_part_lock_mode_held(rel, entry->part_id, SIFT_PART_CHANGE, ExclusiveLock) ||
		sift_part_lock_mode_held(rel, entry->part_id, SIFT_PART_CHANGE, ShareLock))
		return sift_col_delta_watch_read(rel, entry, a, NULL, 0, w, prune, visit, arg, r);
	sift_struct_read_begin(rel, &read);
	PG_TRY();
	{
		SiftPartTailView tv;

		if (!sift_part_tail_read_chain(rel, entry, 0, prune != NULL ? prune->part_gen : 0, &tv) || !tv.has_col_delta ||
			tv.col_delta.delta_head_blkno != a->delta_head_blkno || tv.col_delta.npages < a->npages)
			ok = false;
		else
			ok = sift_col_delta_watch_read(rel, entry, a, NULL, 0, w, prune, visit, arg, r);
	}
	PG_FINALLY();
	{
		sift_struct_read_end(&read);
	}
	PG_END_TRY();
	return ok;
}

const SiftPartTailView *
sift_col_delta_view_tail(const SiftPlanSnapshot *view, const SiftPartitionEntry *entry)
{
	int			idx;

	if (view == NULL || view->tails == NULL || view->npartitions <= 0)
		return NULL;
	idx = sift_mf_leaf_search(view->partitions, view->npartitions, entry->key_lo);
	if (idx >= 0 && idx < view->npartitions && view->partitions[idx].part_id == entry->part_id)
		return &view->tails[idx];
	for (int i = 0; i < view->npartitions; i++)
		if (view->partitions[i].part_id == entry->part_id)
			return &view->tails[i];
	return NULL;
}

bool
sift_col_delta_load_chain_view(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv,
							   const SiftColDeltaPageReader *reader, const SiftColDeltaPrune *prune, uint64 snap_manifest_ver,
							   SiftColDeltaChain *chain, const char **why_out, bool *recycled_out)
{
	const char *volatile why = NULL;

	*why_out = NULL;
	*recycled_out = false;
	if (!tv->has_col_delta)
		return false;
	if ((tv->col_delta.flags & SIFT_CDLA_INDEXED_DIR) != 0 && tv->cd_entries != NULL)
		why = tv->cd_cov_complete
			? sift_cddir_read_entries_cov(tv->cd_entries, tv->ncd_entries, tv->cd_cov, tv->ncd_cov, reader, prune, chain)
			: sift_cddir_read_entries(tv->cd_entries, tv->ncd_entries, reader, prune, chain);
	else if ((tv->col_delta.flags & SIFT_CDLA_INDEXED_DIR) != 0 &&
			 !sift_part_lock_mode_held(rel, entry->part_id, SIFT_PART_CHANGE, ExclusiveLock) &&
			 !sift_part_lock_mode_held(rel, entry->part_id, SIFT_PART_CHANGE, ShareLock))
	{
		SiftStructRead read;

		sift_struct_read_begin(rel, &read);
		PG_TRY();
		{
			why = sift_col_delta_chain_read_pruned(&tv->col_delta, reader, prune, chain);
		}
		PG_FINALLY();
		{
			sift_struct_read_end(&read);
		}
		PG_END_TRY();
	}
	else
		why = sift_col_delta_chain_read_pruned(&tv->col_delta, reader, prune, chain);
	if (why != NULL)
	{
		*why_out = why;
		*recycled_out = sift_standby_recycled(rel, tv->col_delta.delta_head_blkno, sift_col_delta_anchor_stamp(&tv->col_delta), snap_manifest_ver);
	}
	return true;
}

uint64 *
sift_col_delta_sorted_gens(const SiftPartDesc *parts, int nparts)
{
	uint64	   *gens = palloc(sizeof(uint64) * Max(nparts, 1));

	for (int i = 0; i < nparts; i++)
		gens[i] = parts[i].part_gen;
	qsort(gens, nparts, sizeof(uint64), sift_cmp_u64);
	return gens;
}

SiftHorizonStatus
sift_col_delta_horizon_status(void *ctx, TransactionId xid, FullTransactionId *fxid)
{
	SiftXidHorizonCache *hc = ctx;
	bool		began_after = !TransactionIdPrecedesOrEquals(xid, XidFromFullTransactionId(hc->next));

	*fxid = sift_xid_fxid_at(began_after ? ReadNextFullTransactionId() : hc->next, xid);
	return sift_xid_horizon_status(hc, xid);
}

void
sift_col_delta_check(Relation rel, const SiftPartitionEntry *entry)
{
	SiftColDeltaChain chain;
	bool		flagged = (entry->flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0;

	if (sift_partentry_is_tail_backed(entry))
	{
		SiftPartTailView tv;

		sift_part_tail_read(rel, entry, &tv);
		if (flagged != tv.has_col_delta)
			SIFT_CORRUPT(rel, "Partition %llu and its tail block disagree on SIFT_PARTENTRY_HAS_COL_DELTA.",
						 (unsigned long long) entry->part_id);
		if (tv.has_col_delta && sift_col_delta_load_chain(rel, entry, 0, &chain))
			sift_col_delta_chain_free(&chain);
		return;
	}
	{
		SiftColDeltaAnchor a = sift_manifest_read_col_delta(rel, entry);

		if (flagged != sift_col_delta_anchor_has_chain(&a))
			SIFT_CORRUPT(rel, "Partition %llu says %s a column delta chain and its anchor says %s.", (unsigned long long) entry->part_id, flagged ? "it has" : "it has no",
						 flagged ? "it has none" : "it has one");
		if (sift_col_delta_load_chain(rel, entry, 0, &chain))
			sift_col_delta_chain_free(&chain);
	}
}
