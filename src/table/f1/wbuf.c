/*
 * table/f1/wbuf.c - the write buffers of a sift_table: row records in page chains, overflow rows, the lookup of a row by TID
 */
#include "postgres.h"

#include "access/generic_xlog.h"
#include "access/htup_details.h"
#include "storage/bufmgr.h"
#include "storage/lmgr.h"
#include "storage/procarray.h"
#include "utils/rel.h"

#include "core/f1/lane.h"
#include "table/f1/table.h"
#include "table/f1/seg_int.h"
#include "table/f1/store_int.h"

#define OVF_PAYLOAD		(SIFT_PAGE_PAYLOAD - TBL_PAGE_INIT)

static void
init_data_page(Page page, uint32 vblock, uint16 flags)
{
	sift_lane_init_page(page, TBL_PAGE_INIT);
	TBL_PAGE(page)->ovf_next = InvalidBlockNumber;
	TBL_PAGE(page)->vblock = vblock;
	TBL_PAGE(page)->flags = flags;
}

typedef struct SwapArg
{
	uint64		sealed;			/* gen of the open write buffer being replaced, 0 for none */
	SiftSegEntry fresh;
	uint64		next_vblock;
} SwapArg;

static void
swap_wbuf(SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra, void *arg)
{
	SwapArg    *a = arg;

	sift_lane_swap_active(dir, a->sealed, &a->fresh);
	SIFT_TBL_NEXT_VBLOCK(meta) = a->next_vblock;
}

static uint32
wbuf_vcap(const SiftTblRel *st)
{
	uint32		pages = Min((uint64) sift_tbl_opt_int(st, SIFT_TBLOPT_WRITE_BUFFER_LIMIT) * 1024 / BLCKSZ, SIFT_TBL_MAX_WBUF_PAGES);

	return Max(1, pages / SIFT_TBL_VBLOCKS_SB) * SIFT_TBL_VBLOCKS_SB;
}

/*
 * Replaces the open write buffer segment (if any, and if it is still the one the caller saw: seen) with a fresh one. The first page of
 * the fresh segment is returned for the caller's appends, flagged flags, its vblock in *vblock; InvalidBlockNumber when another
 * backend was first.
 */
static BlockNumber
create_wbuf(Relation rel, SiftTblRel *st, uint64 seen, uint16 flags, uint32 *vblock, uint64 *newgen)
{
	const SiftSegEntry *act;
	BlockNumber first = InvalidBlockNumber;
	SiftSegEntry old = {0};
	bool		waited = false;

again:
	LockPage(rel, SIFT_ACTIVE_LOCK_BLKNO, ExclusiveLock);
	sift_dir_reload(rel, &st->dir, st->cxt);
	act = find_seg(st->dir, is_wbuf, SIFT_SEG_WBUF_OPEN);
	if ((act ? act->gen : 0) == seen)
	{
		SwapArg		arg = {0};
		uint32		vcap = wbuf_vcap(st);
		uint64		gen,
					vbase = TYPEALIGN(SIFT_TBL_VBLOCKS_SB, Max(SIFT_TBL_NEXT_VBLOCK(&st->dir->meta), (uint64) sift_tbl_vblock_floor));
		Buffer		hbuf,
					dbuf;
		SiftXlog state;
		Page		hp,
					dp;

		/*
		 * the directory is full, or past sift.table_backpressure: whoever promotes and merges holds the maintenance lock, which is waited for
		 * (not under the active lock: that one is taken inside it) before this is an error
		 */
		if ((st->dir->nsegs >= sift_tbl_max_segments - 2 || dir_backpressure(st)) && !waited)
		{
			UnlockPage(rel, SIFT_ACTIVE_LOCK_BLKNO, ExclusiveLock);
			waited = true;
			(void) sift_tbl_settle(rel, st, GetOldestNonRemovableTransactionId(rel), true,
								   sift_tbl_opt_int(st, SIFT_TBLOPT_BACKPRESSURE) ? SIFT_TBL_ROOM_STEPS : SIFT_TBL_SETTLE_STEPS);
			goto again;
		}
		if (st->dir->nsegs >= sift_tbl_max_segments - 2)
			ereport(ERROR,
					(errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
					 errmsg("sift_table \"%s\" has %d segments", RelationGetRelationName(rel), st->dir->nsegs),
					 errdetail("Too many write buffers waiting for promotion: a write buffer that holds a deleted row VACUUM has not seen, or a speculative insertion, is promoted only after that is settled, and about %d MB of rows are in write buffers like that.",
							   (int) ((uint64) (sift_tbl_max_segments - 2) * sift_tbl_opt_int(st, SIFT_TBLOPT_WRITE_BUFFER_LIMIT) / 1024)),
					 errhint("Run VACUUM on the table, or end the transaction that wrote them.")));
		if (act)
			old = *act;
		if (vbase + vcap > (uint64) MaxBlockNumber)
			ereport(ERROR,
					(errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
					 errmsg("sift_table \"%s\" exhausted its TIDs", RelationGetRelationName(rel)),
					 errhint("Run VACUUM FULL on the table.")));
		gen = sift_store_new_gen(rel);
		hbuf = sift_alloc_page(rel, SIFT_PT_WBUFHEADER, gen);
		dbuf = sift_alloc_page(rel, SIFT_PT_WBUFDATA, gen);
		first = BufferGetBlockNumber(dbuf);
		state = sift_xlog_start(rel);
		hp = sift_xlog_register(&state, hbuf, 0);
		dp = sift_xlog_register(&state, dbuf, 0);
		sift_lane_init_header(hp, gen, first, 1);
		TBL_WBUF_HDR(hp)->magic = SIFT_TBL_WBUF_MAGIC;
		TBL_WBUF_HDR(hp)->vbase = vbase;
		TBL_WBUF_HDR(hp)->vcap = vcap;
#ifdef SIFT_TESTING
		const int limit_kb = sift_tbl_opt_int(st, SIFT_TBLOPT_WRITE_BUFFER_LIMIT);

		if (limit_kb < SIFT_TBL_WBUF_MIN_KB)
			TBL_WBUF_HDR(hp)->vcap = Min(vcap, Max(1, limit_kb * 1024 / BLCKSZ));
#endif
		TBL_WBUF_HDR(hp)->npages = 1;
		TBL_WBUF_HDR(hp)->page[0] = first;
		SiftPageSetUsed(hp, TBL_WBUF_HDR_USED);
		init_data_page(dp, vbase, flags);
		*vblock = vbase;
		*newgen = gen;
		sift_xlog_finish(&state);
		arg.sealed = act ? act->gen : 0;
		arg.next_vblock = vbase + vcap;
		arg.fresh = (SiftSegEntry) {.gen = gen,.kind = SIFT_SEG_WBUF_OPEN,.flags = SIFT_TBL_SEG_WBUF,
		.header_blk = BufferGetBlockNumber(hbuf),.sb_lo = vbase / SIFT_TBL_VBLOCKS_SB,
		.sb_hi = (vbase + vcap) / SIFT_TBL_VBLOCKS_SB - 1};
		UnlockReleaseBuffer(hbuf);
		UnlockReleaseBuffer(dbuf);
		sift_dir_update(rel, &(SiftDirChange) {.fn = swap_wbuf,.arg = &arg,.nadd = 1,.extra = InvalidBuffer});
	}
	UnlockPage(rel, SIFT_ACTIVE_LOCK_BLKNO, ExclusiveLock);
	if (old.gen)
	{
		sift_tbl_gate(sift_tbl_seal_gate);
		sift_lane_flag_sealed_pages(rel, &old);
	}
	sift_tbl_refresh(rel, st);
	if (old.gen && sift_tbl_opt_bool(st, SIFT_TBLOPT_INLINE_PROMOTE) && !sift_tbl_settle_async(rel, st))
		(void) sift_tbl_settle(rel, st, GetOldestNonRemovableTransactionId(rel), false, SIFT_TBL_SETTLE_STEPS);
	if (old.gen)
		sift_tbl_auto_defrag_tick(rel, st);
	return first;
}

void
sift_tbl_close_wbuf(Relation rel, SiftTblRel *st, uint32 minpages)
{
	const SiftSegEntry *act;
	uint32		vblock;
	uint64		gen;

	sift_tbl_refresh(rel, st);
	if (!st->initialized || (act = find_seg(st->dir, is_wbuf, SIFT_SEG_WBUF_OPEN)) == NULL)
		return;
	for (int i = 0; i < st->nwbuf; i++)
		if (st->wbuf[i].gen == act->gen)
		{
			sift_tbl_seg_load(rel, &st->wbuf[i]);
			if (st->wbuf[i].npages < minpages)
				return;
		}
	(void) create_wbuf(rel, st, act->gen, 0, &vblock, &gen);
}

/* The page of write buffer seg for vblock vbase + idx (the table is extended from the header when it is behind) */
BlockNumber
sift_tbl_wbuf_page(Relation rel, SiftTblSeg *seg, uint32 idx)
{
	if (idx >= seg->npages)
	{
		Buffer		buf = sift_lane_read_locked(rel, seg->hdr, BUFFER_LOCK_SHARE);
		const SiftTblWbufHdr *h;

		sift_store_check_page(rel, buf, SIFT_PT_WBUFHEADER, seg->gen);
		h = TBL_WBUF_HDR(BufferGetPage(buf));
		if (h->npages > SIFT_TBL_MAX_WBUF_PAGES)
			corrupt(rel, "The write buffer header lists %u pages, at most %d fit.", h->npages, SIFT_TBL_MAX_WBUF_PAGES);
		seg->npages = h->npages;
		memcpy(seg->page, h->page, h->npages * sizeof(BlockNumber));
		UnlockReleaseBuffer(buf);
	}
	return idx < seg->npages ? seg->page[idx] : InvalidBlockNumber;
}

/*
 * Is the write buffer act still open to new pages: its header is its own and, unless room is false (a tail page takes no vblock), the vblocks
 * reserved are not all in use; *tail: its last page
 */
static bool
wbuf_open(Relation rel, const SiftSegEntry *act, bool room, BlockNumber *tail)
{
	Buffer		hbuf = sift_lane_read_locked(rel, act->header_blk, BUFFER_LOCK_SHARE);
	Page		hp = BufferGetPage(hbuf);
	bool		open = !PageIsNew(hp) && SiftPageGetOpaque(hp)->type == SIFT_PT_WBUFHEADER && SiftPageGetOpaque(hp)->gen == act->gen &&
		(!room || TBL_WBUF_HDR(hp)->npages < TBL_WBUF_HDR(hp)->vcap);

	if (open)
		*tail = SiftLaneHdr(hp)->lanes[0].tail;
	UnlockReleaseBuffer(hbuf);
	return open;
}

typedef struct WbufLink
{
	uint16		flags;
	uint32		vblock;
} WbufLink;

/* sift_lane_grow's fill: the new page is the next vblock of the segment, and enters its page table */
static void
link_wbuf_page(Page cur, Page np, Page hp, void *arg)
{
	WbufLink  *l = arg;
	SiftTblWbufHdr *h = TBL_WBUF_HDR(hp);

	l->vblock = h->vbase + h->npages;
	init_data_page(np, l->vblock, l->flags);
	h->page[h->npages++] = SiftLaneHead(cur)->next;
}

/* sift_lane_grow's fill for a tail page: it stays out of the page table of the segment, so it takes no vblock */
static void
link_tail_page(Page cur, Page np, Page hp, void *arg)
{
	init_data_page(np, 0, SIFT_TBL_PAGE_OVFDATA | SIFT_TBL_PAGE_TAIL);
}

/*
 * Links a page after the tail of the write buffer act, initialized, flagged flags, unlocked, its vblock in *vblock (NULL: a tail page,
 * which is in the chain only). InvalidBlockNumber when the segment is sealed, full or gone. The segment is full when its vblocks are
 * used up (wbuf_open under the tail lock, which is what the growers of the chain hold); tail pages take none.
 */
static BlockNumber
extend_wbuf(Relation rel, const SiftSegEntry *act, uint16 flags, uint32 *vblock)
{
	WbufLink	link = {.flags = flags};
	BlockNumber tail;
	Buffer		cur;
	int			lane;
	bool		crossed;

	if (!wbuf_open(rel, act, vblock != NULL, &tail) || !BufferIsValid(cur = sift_lane_lock_tail(rel, act->gen, &tail, 1, &lane)))
		return InvalidBlockNumber;
	if (!wbuf_open(rel, act, vblock != NULL, &tail))
	{
		UnlockReleaseBuffer(cur);
		return InvalidBlockNumber;
	}
	cur = sift_lane_grow(rel, act->gen, act->header_blk, lane, cur, TBL_PAGE_INIT, PG_UINT32_MAX,
						 vblock ? link_wbuf_page : link_tail_page, vblock ? (void *) &link : NULL, &crossed);
	tail = BufferGetBlockNumber(cur);
	UnlockReleaseBuffer(cur);
	if (vblock)
		*vblock = link.vblock;
	return tail;
}

/*
 * Adds a page to the open write buffer segment (creating the segment when needed) and returns it, initialized and unlocked,
 * its vblock in *vblock and its segment's generation in *gen.
 */
static BlockNumber
claim_page(Relation rel, SiftTblRel *st, uint16 flags, uint32 *vblock, uint64 *gen)
{
	for (;;)
	{
		const SiftSegEntry *act;
		BlockNumber blk;

		sift_tbl_refresh(rel, st);
		act = find_seg(st->dir, is_wbuf, SIFT_SEG_WBUF_OPEN);
		if (act && BlockNumberIsValid(blk = extend_wbuf(rel, act, flags, vblock)))
		{
			*gen = act->gen;
			return blk;
		}
		if (BlockNumberIsValid(blk = create_wbuf(rel, st, act ? act->gen : 0, flags, vblock, gen)))
			return blk;
	}
}

/* A page of the write buffer gen, which must still be the active one and have room (a tail page: no vblock); InvalidBlockNumber otherwise */
static BlockNumber
claim_page_in(Relation rel, SiftTblRel *st, uint64 gen, uint16 flags, bool tail)
{
	const SiftSegEntry *act;
	uint32		vb;

	sift_tbl_refresh(rel, st);
	act = find_seg(st->dir, is_wbuf, SIFT_SEG_WBUF_OPEN);
	return act && act->gen == gen ? extend_wbuf(rel, act, flags, tail ? NULL : &vb) : InvalidBlockNumber;
}

static void
set_wide_format(SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra, void *arg)
{
	uint64		gen = *(uint64 *) arg;

	for (int i = 0; i < dir->nsegs; i++)
		if (dir->segs[i].gen == gen)
			dir->segs[i].format = SIFT_COL_FORMAT_WIDE_ROWS;
}

/*
 * Marks the open write buffer gen as one that holds tail pages (format 11) before the first is written, so that a build that does not know
 * the layout cannot write to the table; false when gen is no longer the open one.
 */
static bool
mark_wide(Relation rel, SiftTblRel *st, uint64 gen)
{
	const SiftSegEntry *act;
	bool		open;

	LockPage(rel, SIFT_ACTIVE_LOCK_BLKNO, ExclusiveLock);
	sift_dir_reload(rel, &st->dir, st->cxt);
	act = find_seg(st->dir, is_wbuf, SIFT_SEG_WBUF_OPEN);
	open = act && act->gen == gen;
	if (open && act->format != SIFT_COL_FORMAT_WIDE_ROWS)
		sift_dir_update(rel, &(SiftDirChange) {.fn = set_wide_format,.arg = &gen,.extra = InvalidBuffer});
	UnlockPage(rel, SIFT_ACTIVE_LOCK_BLKNO, ExclusiveLock);
	return open;
}

/* The record of TID offset off in a write buffer page (locked or a copy); NULL when there is none */
const SiftTblRec *
sift_tbl_page_rec(Page page, uint64 gen, uint32 off)
{
	const SiftTblPageHdr *ph = TBL_PAGE(page);
	const char *end;
	const SiftTblRec *rec;

	if (PageIsNew(page) || SiftPageGetOpaque(page)->type != SIFT_PT_WBUFDATA || SiftPageGetOpaque(page)->gen != gen ||
		(ph->flags & SIFT_TBL_PAGE_OVFDATA) || off < 1 || off > ph->nrows)
		return NULL;
	if (off > SIFT_TBL_MAX_OFF)
		SIFT_DAMAGE_OTHER_DATA(errmsg("sift_table write buffer page counts %u rows, at most %d fit", ph->nrows, SIFT_TBL_MAX_OFF));
	if (ph->slot[off - 1] == 0)
		return NULL;
	if (ph->slot[off - 1] % _Alignof(SiftTblRec))
		SIFT_DAMAGE_OTHER_DATA(errmsg("sift_table write buffer page holds a record at a misaligned offset"));
	rec = (const SiftTblRec *) (SiftPageGetData(page) + ph->slot[off - 1]);
	end = (const char *) PageGetSpecialPointer(page);
	if ((const char *) (rec + 1) > end || rec->inline_len > end - (const char *) (rec + 1))
		SIFT_DAMAGE_OTHER_DATA(errmsg("sift_table write buffer page holds a record that reaches past the page"));
	return rec;
}

/*
 * Writes the bytes of a row that does not fit a page into overflow pages of the write buffer gen (chained front to back); returns the
 * first block, InvalidBlockNumber when the segment cannot take them (sealed meanwhile, or full: the caller moves to the next segment).
 * They must share the segment of the row's record: the record's reader checks them against its generation, and reclaiming a segment
 * must take every byte of its rows.
 */
static BlockNumber
write_overflow(Relation rel, SiftTblRel *st, uint64 gen, MinimalTuple mtup)
{
	uint32		npg = (mtup->t_len + OVF_PAYLOAD - 1) / OVF_PAYLOAD;
	bool		wide = npg >= wbuf_vcap(st);	/* the page table of a buffer cannot list its pages: they are tail pages */
	BlockNumber *blks;
	BlockNumber first = InvalidBlockNumber;

	if (wide && !sift_tbl_opt_bool(st, SIFT_TBLOPT_WIDE_ROWS))
		ereport(ERROR,
				(errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
				 errmsg("row of sift_table \"%s\" is too large: %u bytes", RelationGetRelationName(rel), mtup->t_len),
				 errdetail("A row has to fit one write buffer of %d kB.", sift_tbl_opt_int(st, SIFT_TBLOPT_WRITE_BUFFER_LIMIT)),
				 errhint("Set sift.table_wide_rows = on to accept it (up to 1 GB), raise sift.table_write_buffer_limit (up to 8192 kB), or keep the document outside the row.")));
	blks = palloc(npg * sizeof(BlockNumber));
	if (wide && !mark_wide(rel, st, gen))
		goto done;
	for (uint32 i = 0; i < npg; i++)
		if (!BlockNumberIsValid(blks[i] = claim_page_in(rel, st, gen, SIFT_TBL_PAGE_OVFDATA, wide)))
			goto done;
	for (uint32 i = 0; i < npg; i++)
	{
		Buffer		buf = sift_lane_read_locked(rel, blks[i], BUFFER_LOCK_EXCLUSIVE);
		SiftXlog state = sift_xlog_start(rel);
		Page		p = sift_xlog_register(&state, buf, 0);
		uint32		n = Min(OVF_PAYLOAD, mtup->t_len - i * OVF_PAYLOAD);

		memcpy((char *) TBL_PAGE(p) + TBL_PAGE_INIT, (char *) mtup + i * OVF_PAYLOAD, n);
		TBL_PAGE(p)->ovf_next = i + 1 < npg ? blks[i + 1] : InvalidBlockNumber;
		SiftPageSetUsed(p, TBL_PAGE_INIT + n);
		sift_xlog_finish(&state);
		UnlockReleaseBuffer(buf);
	}
	first = blks[0];
done:
	pfree(blks);
	return first;
}

void
sift_tbl_append(Relation rel, SiftTblRel *st, MinimalTuple mtup, TransactionId xmin, CommandId cmin, uint32 token,
				ItemPointer tid, SiftTomb *update)
{
	SiftTblRec	rec = {.len = mtup->t_len,.xmin = xmin,.cmin = cmin,.token = token};
	Size		need;
	uint64		ovf_gen = 0;		/* the segment holding the overflow pages written so far */
	bool		wide = false;		/* the row has tail pages: the buffer is as big as it may get, it is closed behind it */

	if (token)
		rec.flags |= SIFT_TBL_REC_SPEC;
	if (mtup->t_len > SIFT_TBL_ROW_MAX_INLINE)
		rec.flags |= SIFT_TBL_REC_OVF;
	else
		rec.inline_len = mtup->t_len;
	need = TBL_REC_SIZE(rec.inline_len);
	for (;;)
	{
		Buffer		buf;
		Page		page;
		SiftTblPageHdr *ph;
		char	   *at;
		SiftTombAppend tomb;

		if (!BlockNumberIsValid(st->tgt_blk) || st->tgt_room < need)
		{
			uint32		vb;

			st->tgt_blk = claim_page(rel, st, 0, &vb, &st->tgt_gen);
			st->tgt_room = SIFT_PAGE_PAYLOAD - TBL_PAGE_INIT;
		}
		if ((rec.flags & SIFT_TBL_REC_OVF) && ovf_gen != st->tgt_gen)
		{
			/* STOR[STOR-TBL-16]: f1 wbuf OVFDATA 582B slot[291] overhead (ABI-locked) + orphan ovf page cleanup on retry */
			if (!BlockNumberIsValid(rec.aux = write_overflow(rel, st, st->tgt_gen, mtup)))
			{
				st->tgt_blk = InvalidBlockNumber;	/* the segment of the target is full or sealed: row and bytes go to the next */
				continue;
			}
			ovf_gen = st->tgt_gen;
			wide = (mtup->t_len + OVF_PAYLOAD - 1) / OVF_PAYLOAD >= wbuf_vcap(st);
		}
		if (update)
			tomb = sift_tomb_prepare_update(rel, &st->tomb, update);
		buf = sift_lane_read_locked(rel, st->tgt_blk, BUFFER_LOCK_EXCLUSIVE);
		page = BufferGetPage(buf);
		if (!PageIsNew(page) && SiftPageGetOpaque(page)->type == SIFT_PT_WBUFDATA &&
			!(TBL_PAGE(page)->flags & (SIFT_TBL_PAGE_SEALED | SIFT_TBL_PAGE_OVFDATA)) &&
			TBL_PAGE(page)->nrows < SIFT_TBL_MAX_OFF && SiftPageGetUsed(page) + need <= SIFT_PAGE_PAYLOAD &&
			SiftPageGetOpaque(page)->gen == st->tgt_gen)
		{
			uint32		off;
			SiftPageEdit ed[SIFT_EDIT_PAGES];

			ph = TBL_PAGE(page);
			sift_page_edit_begin(&ed[0], buf, SIFT_PAGE_DATA_OFFSET + offsetof(SiftTblPageHdr, slot));
			sift_page_edit_extra(&ed[0], SIFT_PAGE_DATA_OFFSET + offsetof(SiftTblPageHdr, slot) + ph->nrows * sizeof(ph->slot[0]), sizeof(ph->slot[0]));
			at = SiftPageGetData(page) + SiftPageGetUsed(page);
			memset(at, 0, need);
			memcpy(at, &rec, sizeof(SiftTblRec));
			if (rec.inline_len)
				memcpy(at + sizeof(SiftTblRec), mtup, rec.inline_len);
			ph->slot[ph->nrows] = at - SiftPageGetData(page);
			off = ++ph->nrows;
			SiftPageSetUsed(page, SiftPageGetUsed(page) + need);
			st->tgt_room = off == SIFT_TBL_MAX_OFF ? 0 : SiftLaneRoom(page);
			ItemPointerSet(tid, ph->vblock, off);
			if (update)
			{
				update->succ = sift_key_from_tid(tid);
				sift_tomb_edit(&tomb, update, &ed[1]);
			}
			sift_page_edit_end(rel, ed, update ? lengthof(ed) : 1);
			UnlockReleaseBuffer(buf);
			if (update)
			{
				st->tomb.written++;
				sift_tomb_release_update(rel, &tomb);
			}
			if (wide)
				sift_tbl_close_wbuf(rel, st, 0);
			return;
		}
		UnlockReleaseBuffer(buf);
		if (update)
			sift_tomb_release_update(rel, &tomb);
		st->tgt_blk = InvalidBlockNumber;
	}
}

uint32
sift_tbl_ovf_piece(Page page, uint64 gen)
{
	uint32		used;

	if (PageIsNew(page) || SiftPageGetOpaque(page)->type != SIFT_PT_WBUFDATA || SiftPageGetOpaque(page)->gen != gen ||
		!(TBL_PAGE(page)->flags & SIFT_TBL_PAGE_OVFDATA))
		SIFT_DAMAGE_OTHER_DATA(errmsg("sift_table write buffer page is not a continuation page of an overflow row"));
	used = SiftPageGetUsed(page);
	if (used <= TBL_PAGE_INIT || used > SIFT_PAGE_PAYLOAD)
		SIFT_DAMAGE_OTHER_DATA(errmsg("sift_table write buffer continuation page holds %u bytes", used));
	return used - TBL_PAGE_INIT;
}

/* Reads the row bytes of a record (an overflow row from its pages) into a HeapTuple */
HeapTuple
sift_tbl_rec_tuple(Relation rel, const SiftTblRec *rec, uint64 gen, uint64 key)
{
	MinimalTuple mt = palloc(rec->len);
	HeapTuple	tup;
	BlockNumber blk;
	uint32		got = 0;

	if (!(rec->flags & SIFT_TBL_REC_OVF))
		memcpy(mt, (const char *) (rec + 1), rec->len);
	else
		for (blk = rec->aux; BlockNumberIsValid(blk) && got < rec->len;)
		{
			Buffer		buf = sift_lane_read_locked(rel, blk, BUFFER_LOCK_SHARE);
			Page		p = BufferGetPage(buf);
			uint32		n;

			sift_store_check_page(rel, buf, SIFT_PT_WBUFDATA, gen);
			n = Min(sift_tbl_ovf_piece(p, gen), rec->len - got);
			memcpy((char *) mt + got, (char *) TBL_PAGE(p) + TBL_PAGE_INIT, n);
			got += n;
			blk = TBL_PAGE(p)->ovf_next;
			UnlockReleaseBuffer(buf);
		}
	if (!(rec->flags & SIFT_TBL_REC_OVF) || got == rec->len)
		tup = heap_tuple_from_minimal_tuple(mt);
	else
		corrupt(rel, "The overflow pages of row %llu hold %u of %u bytes.", (unsigned long long) key, got, rec->len);
	pfree(mt);
	return tup;
}

void
sift_tbl_rowver(SiftTblRowVer *rv, ItemPointer tid, const SiftTblRec *rec)
{
	*rv = (SiftTblRowVer) {.key = sift_key_from_tid(tid),.wbuf = true,.xmin = rec->xmin,.cmin = rec->cmin,.flags = rec->flags,
	.token = rec->token};
}

void
sift_tbl_rowver_tuple(Relation rel, SiftTblRowVer *rv, const SiftTblRec *rec, uint64 gen, ItemPointer tid)
{
	rv->tuple = sift_tbl_rec_tuple(rel, rec, gen, rv->key);
	rv->tuple->t_self = *tid;
	rv->tuple->t_tableOid = RelationGetRelid(rel);
}

/* Hands a row to slot. The slot frees what it holds, and a scan runs in a per-tuple memory context that is reset under it, so the row
 * moves into the slot's own context (as the heap's buffer slots do) and the caller's copy is released */
void
sift_tbl_store(TupleTableSlot *slot, HeapTuple tup)
{
	sift_tbl_slot_store_tuple(slot, tup);
	heap_freetuple(tup);
}

static bool
fetch_row(Relation rel, SiftTblRel *st, ItemPointer tid, SiftTblRowVer *rv, bool lazy)
{
	BlockNumber vblock = ItemPointerGetBlockNumberNoCheck(tid);
	OffsetNumber off = ItemPointerGetOffsetNumberNoCheck(tid);

	if (off < 1 || off > SIFT_TBL_MAX_OFF)
		return false;
	for (int retry = 0; retry < 2; retry++)
	{
		for (int i = 0; i < st->nwbuf; i++)
		{
			SiftTblSeg *seg = &st->wbuf[i];
			BlockNumber blk;
			Buffer		buf;
			const SiftTblRec *rec;

			if (vblock < seg->vbase || vblock >= seg->vbase + seg->vcap)
				continue;
			blk = sift_tbl_wbuf_page(rel, seg, vblock - seg->vbase);
			if (!BlockNumberIsValid(blk))
				return false;
			buf = sift_lane_read_locked(rel, blk, BUFFER_LOCK_SHARE);
			sift_store_check_page(rel, buf, SIFT_PT_WBUFDATA, seg->gen);
			rec = sift_tbl_page_rec(BufferGetPage(buf), seg->gen, off);
			if (rec == NULL)
			{
				UnlockReleaseBuffer(buf);
				return false;
			}
			sift_tbl_rowver(rv, tid, rec);
			sift_tbl_rowver_tuple(rel, rv, rec, seg->gen, tid);
			UnlockReleaseBuffer(buf);
			return true;
		}
		if (retry == 0 && (vblock >= SIFT_TBL_NEXT_VBLOCK(&st->dir->meta) || !st->initialized))
			sift_tbl_refresh(rel, st);
		else
			break;
	}
	return sift_tbl_group_fetch(rel, st, tid, rv, lazy);
}

bool
sift_tbl_fetch_row(Relation rel, SiftTblRel *st, ItemPointer tid, SiftTblRowVer *rv)
{
	return fetch_row(rel, st, tid, rv, false);
}

bool
sift_tbl_fetch_lazy(Relation rel, SiftTblRel *st, ItemPointer tid, SiftTblRowVer *rv)
{
	return fetch_row(rel, st, tid, rv, true);
}

void
sift_tbl_fetch_tuple(Relation rel, SiftTblRel *st, ItemPointer tid, SiftTblRowVer *rv)
{
	if (rv->tuple == NULL && !fetch_row(rel, st, tid, rv, false))
		SIFT_TBL_RETRY("could not read the row (%u,%u) of \"%s\"", ItemPointerGetBlockNumberNoCheck(tid),
				ItemPointerGetOffsetNumberNoCheck(tid), RelationGetRelationName(rel));
}

void
sift_tbl_rec_flag(Relation rel, SiftTblRel *st, ItemPointer tid, uint16 set, uint16 clear)
{
	BlockNumber vblock = ItemPointerGetBlockNumberNoCheck(tid);

	for (int i = 0; i < st->nwbuf; i++)
	{
		SiftTblSeg *seg = &st->wbuf[i];
		BlockNumber blk;
		Buffer		buf;
		SiftXlog state;
		Page		page;
		SiftTblRec *rec;

		if (vblock < seg->vbase || vblock >= seg->vbase + seg->vcap)
			continue;
		blk = sift_tbl_wbuf_page(rel, seg, vblock - seg->vbase);
		if (!BlockNumberIsValid(blk))
			break;
		buf = sift_lane_read_locked(rel, blk, BUFFER_LOCK_EXCLUSIVE);
		sift_store_check_page(rel, buf, SIFT_PT_WBUFDATA, seg->gen);
		if (sift_tbl_page_rec(BufferGetPage(buf), seg->gen, ItemPointerGetOffsetNumberNoCheck(tid)) != NULL)
		{
			state = sift_xlog_start(rel);
			page = sift_xlog_register(&state, buf, 0);
			rec = (SiftTblRec *) (SiftPageGetData(page) + TBL_PAGE(page)->slot[ItemPointerGetOffsetNumberNoCheck(tid) - 1]);
			rec->flags = (rec->flags | set) & ~clear;
			sift_xlog_finish(&state);
		}
		UnlockReleaseBuffer(buf);
		return;
	}
}
