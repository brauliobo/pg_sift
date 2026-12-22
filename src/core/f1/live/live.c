/*
 * core/f1/live/live.c - liveness pages of immutable segments (core/f1/live/live.h).
 */
#include "core/host.h"

#include "core/f1/live/live.h"

#define corrupt(l, ...) SIFT_SEG_CORRUPT((l)->index, (l)->gen, __VA_ARGS__)

SiftSegHeaderData *
sift_seg_read_header_used(Relation index, const SiftSegEntry *entry, uint32 *usedp)
{
	Buffer		buf = ReadBuffer(index, entry->header_blk);
	Page		page;
	SiftSegHeaderData *h,
			   *copy;
	uint32		used;

	LockBuffer(buf, BUFFER_LOCK_SHARE);
	sift_store_check_page(index, buf, SIFT_PT_SEGHEADER, entry->gen);
	page = BufferGetPage(buf);
	h = (SiftSegHeaderData *) SiftPageGetData(page);
	used = SiftPageGetUsed(page);
	if (used < offsetof(SiftSegHeaderData, extents) || h->nextents > SIFT_MAX_EXTENTS ||
		used < offsetof(SiftSegHeaderData, extents) + h->nextents * sizeof(SiftExtent))
	{
		UnlockReleaseBuffer(buf);
		SIFT_SEG_CORRUPT(index, entry->gen, "Header block %u holds %u bytes.", entry->header_blk, used);
	}
	copy = palloc(used);
	memcpy(copy, h, used);
	UnlockReleaseBuffer(buf);
	*usedp = used;
	return copy;
}

SiftSegHeaderData *
sift_seg_read_header(Relation index, const SiftSegEntry *entry)
{
	uint32		used;

	return sift_seg_read_header_used(index, entry, &used);
}

int
sift_dir_clear_order(const SiftDirSnapshot *snap, int *order)
{
	int			n = 0;

	for (int scope = 1; scope >= 0; scope--)
		for (int i = 0; i < snap->nsegs; i++)
			if (snap->segs[i].kind != SIFT_SEG_TOMB && ((snap->segs[i].flags & SIFT_SEG_SCOPE) != 0) == scope)
				order[n++] = i;
	return n;
}

static void
set_dirty(SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra, void *arg)
{
	for (int i = 0; i < dir->nsegs; i++)
		if (dir->segs[i].gen == *(uint64 *) arg)
			dir->segs[i].flags |= SIFT_SEG_DIRTY;
}

/* The directory flag goes first: bits cleared under a clean flag would be ignored by readers */
void
sift_seg_mark_dirty(Relation index, SiftSegEntry *entry)
{
	if (entry->flags & SIFT_SEG_DIRTY)
		return;
	sift_dir_update(index, &(SiftDirChange) {.fn = set_dirty,.arg = &entry->gen,.extra = InvalidBuffer});
	entry->flags |= SIFT_SEG_DIRTY;
}

void
sift_live_write(SiftWriteTarget *wt, uint64 gen, uint32 nsb, uint64 nbits, BlockNumber *first, uint32 *npages)
{
	uint64		start = SIFT_LIVE_START(nsb),
				total = start + (nbits + 7) / 8;
	PGIOAlignedBlock page;

	*npages = SIFT_PAYLOAD_PAGES(total);
	*first = sift_wt_reserve(wt, *npages);
	for (uint32 i = 0; i < *npages; i++)
	{
		uint64		lo = SIFT_PAYLOAD_BYTES(i),
					hi = Min(lo + SIFT_PAGE_PAYLOAD, total);
		char	   *data = SiftPageGetData(page.data);

		sift_page_init(page.data, SIFT_PT_LIVE, gen);
		if (i == 0)
			*(SiftLiveHeaderData *) data = (SiftLiveHeaderData) {nsb, 0};
		for (uint64 b = Max(lo, start); b < hi; b++)
		{
			uint64		r = (b - start) * 8;

			data[b - lo] = nbits - r >= 8 ? 0xFF : (1 << (nbits - r)) - 1;
		}
		SiftPageSetUsed(page.data, hi - lo);
		sift_wt_put_page(wt, *first + i, page.data);
	}
}

void
sift_live_check(const SiftLive *l)
{
	uint64		total = SIFT_LIVE_START(l->nsb) + (l->nbits + 7) / 8;

	if (l->npages == 0 || total > SIFT_PAYLOAD_BYTES(l->npages))
		corrupt(l, "%u LIVE pages cannot hold %u dirty bits and %llu liveness bits.", l->npages, l->nsb,
				(unsigned long long) l->nbits);
}

uint8
sift_live_byte(const SiftLive *l, uint64 b, Buffer *buf)
{
	BlockNumber blk = l->first + SIFT_PAYLOAD_PAGE(b);
	Page		page;

	if (SIFT_PAYLOAD_PAGE(b) >= l->npages)
		corrupt(l, "Liveness byte %llu lies past %u LIVE pages.", (unsigned long long) b, l->npages);
	if (!BufferIsValid(*buf) || BufferGetBlockNumber(*buf) != blk)
	{
		if (BufferIsValid(*buf))
			UnlockReleaseBuffer(*buf);
		*buf = ReadBuffer(l->index, blk);
		LockBuffer(*buf, BUFFER_LOCK_SHARE);
		sift_store_check_page(l->index, *buf, SIFT_PT_LIVE, l->gen);
	}
	page = BufferGetPage(*buf);
	if (SIFT_PAYLOAD_OFF(b) >= SiftPageGetUsed(page))
		corrupt(l, "Liveness byte %llu lies past the written bytes of block %u.", (unsigned long long) b, blk);
	return SiftPageGetData(page)[SIFT_PAYLOAD_OFF(b)];
}

uint8
sift_live_byte_kept(const SiftLive *l, uint64 b, Buffer *pin)
{
	BlockNumber blk = l->first + SIFT_PAYLOAD_PAGE(b);
	Page		page;
	uint8		v;

	if (SIFT_PAYLOAD_PAGE(b) >= l->npages)
		corrupt(l, "Liveness byte %llu lies past %u LIVE pages.", (unsigned long long) b, l->npages);
	if (!BufferIsValid(*pin) || BufferGetBlockNumber(*pin) != blk)
	{
		if (BufferIsValid(*pin))
			ReleaseBuffer(*pin);
		*pin = ReadBuffer(l->index, blk);
	}
	LockBuffer(*pin, BUFFER_LOCK_SHARE);
	sift_store_check_page(l->index, *pin, SIFT_PT_LIVE, l->gen);
	page = BufferGetPage(*pin);
	if (SIFT_PAYLOAD_OFF(b) >= SiftPageGetUsed(page))
		corrupt(l, "Liveness byte %llu lies past the written bytes of block %u.", (unsigned long long) b, blk);
	v = SiftPageGetData(page)[SIFT_PAYLOAD_OFF(b)];
	LockBuffer(*pin, BUFFER_LOCK_UNLOCK);
	return v;
}

void
sift_live_copy(const SiftLive *l, uint64 b, uint64 len, uint8 *out)
{
	while (len > 0)
	{
		uint64		off = SIFT_PAYLOAD_OFF(b),
					n = Min(len, SIFT_PAGE_PAYLOAD - off);
		Buffer		buf = InvalidBuffer;
		Page		page;

		sift_live_byte(l, b, &buf);
		page = BufferGetPage(buf);
		if (off + n > SiftPageGetUsed(page))
			corrupt(l, "Liveness bytes %llu..%llu lie past the written bytes of block %u.",
					(unsigned long long) b, (unsigned long long) (b + n), BufferGetBlockNumber(buf));
		memcpy(out, SiftPageGetData(page) + off, n);
		UnlockReleaseBuffer(buf);
		b += n;
		out += n;
		len -= n;
	}
}

void
sift_live_dirty(const SiftLive *l, uint8 *out)
{
	sift_live_copy(l, sizeof(SiftLiveHeaderData), (l->nsb + 7) / 8, out);
}

uint32
sift_live_ndead(const SiftLive *l)
{
	SiftLiveHeaderData lh;

	sift_live_copy(l, 0, sizeof(lh), (uint8 *) &lh);
	if (lh.ndead > l->nbits)
		corrupt(l, "Liveness header counts %u dead of %llu rows.", lh.ndead, (unsigned long long) l->nbits);
	return lh.ndead;
}

void
sift_live_bits(const SiftLive *l, uint64 rank, uint32 n, uint64 *out, uint32 nwords)
{
	uint32		sh = rank % 8,
				nin = (sh + n + 7) / 8,
				nw = (n + 63) / 64;
	uint8	   *raw;

	memset(out, 0, nwords * sizeof(uint64));
	if (n == 0)
		return;
	raw = palloc0((Size) nw * 8 + 8);
	sift_live_copy(l, SIFT_LIVE_START(l->nsb) + rank / 8, nin, raw);
	/* the bit sh of the copy is the first bit of the unit: a word is the shifted halves of two loads */
	for (uint32 w = 0; w < nw; w++)
	{
		uint64		lo,
					hi;

		memcpy(&lo, raw + (Size) w * 8, 8);
		memcpy(&hi, raw + (Size) w * 8 + 8, 8);
		out[w] = sh ? (lo >> sh) | (hi << (64 - sh)) : lo;
	}
	if (n % 64)
		out[(n - 1) / 64] &= (UINT64CONST(1) << (n % 64)) - 1;
	pfree(raw);
}

StaticAssertDecl(SIFT_SB_PAGES * MaxHeapTuplesPerPage / 8 + 1 <= SIFT_PAYLOAD_BYTES(2), "the liveness bits of a unit of the most rows lie on at most three pages, which sift_live_clear clears with the header page in one GenericXLog record");

/*
 * A change in place of bytes of the run, named by their offset over the page payloads (the offset of sift_live_byte): the header page and the pages of the
 * bytes lo..hi are locked in page order and logged in one generic WAL record, and live_edit_at gives the byte of the working copy of its page. No writer
 * of the run computes an offset inside a page itself, so a byte past the first page of a bitmap lands on the page that holds it.
 */
typedef struct LiveEdit
{
	const SiftLive *l;
	SiftXlog	x;
	uint32		pg[MAX_GENERIC_XLOG_PAGES];
} LiveEdit;

static void
live_edit_begin(LiveEdit *e, const SiftLive *l, uint64 lo, uint64 hi, bool header)
{
	uint32		first = SIFT_PAYLOAD_PAGE(lo),
				last = SIFT_PAYLOAD_PAGE(hi),
				n = 0;

	if (last >= l->npages)
		corrupt(l, "Liveness byte %llu lies past %u LIVE pages.", (unsigned long long) hi, l->npages);
	if (last - first + 1 + (header && first > 0) > MAX_GENERIC_XLOG_PAGES)
		ereport(ERROR,
				(errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
				 errmsg("sift: the documents of one block group span more than %d LIVE pages", MAX_GENERIC_XLOG_PAGES - 1),
				 errhint("Run sift.merge() on the index to rewrite the segment without its dead documents.")));
	if (header && first > 0)
		e->pg[n++] = 0;
	for (uint32 p = first; p <= last; p++)
		e->pg[n++] = p;
	e->x = sift_xlog_start(l->index);
	for (uint32 i = 0; i < n; i++)
	{
		Buffer		buf = ReadBuffer(l->index, l->first + e->pg[i]);

		LockBuffer(buf, BUFFER_LOCK_EXCLUSIVE);
		sift_store_check_page(l->index, buf, SIFT_PT_LIVE, l->gen);
		sift_xlog_register(&e->x, buf, 0);
	}
}

static uint8 *
live_edit_at(const LiveEdit *e, uint64 b)
{
	int			i = 0;

	while (e->pg[i] != SIFT_PAYLOAD_PAGE(b))
		SIFT_INVARIANT(++i < e->x.n, "sift: byte %llu of the LIVE run is not on a page of the change", (unsigned long long) b);
	return (uint8 *) SiftPageGetData(e->x.page[i]) + SIFT_PAYLOAD_OFF(b);
}

static void
live_edit_end(LiveEdit *e, bool changed)
{
	if (changed)
		sift_xlog_finish(&e->x);
	else
		sift_xlog_abort(&e->x);
	for (int i = 0; i < e->x.n; i++)
		UnlockReleaseBuffer(e->x.buf[i]);
}

/* Sets the bit of the byte b of the run, in a record of its own, unless it is set */
static void
live_set_bit(const SiftLive *l, uint64 b, uint8 mask)
{
	LiveEdit	e;
	uint8	   *at;
	bool		set;

	live_edit_begin(&e, l, b, b, false);
	at = live_edit_at(&e, b);
	set = (*at & mask) != 0;
	*at |= mask;
	live_edit_end(&e, !set);
}

/*
 * The SB's dirty bit, the header page (nsb and ndead lead both headers: the count goes up here, hdr adds what the format keeps besides) and the pages of
 * the bits of the dead rows of a unit go in one GenericXLog record, which a crash applies whole or not at all: a unit of the most rows (SIFT_COL_UNIT_MAX_ROWS
 * bits) fills the record. A dirty bit past the header page (a run of more than 65,000 SBs) goes first in a record of its own, so the record keeps its pages.
 * The bits are bit numbers of the run, bit0 + bits[i], ascending.
 */
static void
live_clear(const SiftLive *l, uint64 dirty, uint8 mask, uint64 bit0, const uint64 *bits, int nd,
		   void (*hdr) (void *header, void *arg), void *arg)
{
	LiveEdit	e;
	bool		fused = SIFT_PAYLOAD_PAGE(dirty) == 0;

	if (!fused)
		live_set_bit(l, dirty, mask);
	live_edit_begin(&e, l, (bit0 + bits[0]) / 8, (bit0 + bits[nd - 1]) / 8, true);
	if (fused)
		*live_edit_at(&e, dirty) |= mask;
	for (int i = 0; i < nd; i++)
		*live_edit_at(&e, (bit0 + bits[i]) / 8) &= ~(1 << ((bit0 + bits[i]) % 8));
	((SiftLiveHeaderData *) live_edit_at(&e, 0))->ndead += nd;
	if (hdr)
		hdr(live_edit_at(&e, 0), arg);
	live_edit_end(&e, true);
}

void
sift_live_clear(const SiftLive *l, uint32 sbidx, const uint64 *dead, int nd)
{
	live_clear(l, sizeof(SiftLiveHeaderData) + sbidx / 8, 1 << (sbidx % 8), SIFT_LIVE_START(l->nsb) * 8, dead, nd, NULL, NULL);
}

#define LIVE2_BYTES(h)	((uint64) (h)->tbl_off + (uint64) (h)->nslots * sizeof(uint32))
#define LIVE2_BOUNDS_OFF(h)	TYPEALIGN(8, LIVE2_BYTES(h))

static uint32
live2_bounds_cap(uint32 nsb, uint32 nslots)
{
	uint64		max_pairs;
	uint64		want;

	if (nsb == 0 || nslots == 0)
		return 0;
	max_pairs = (uint64) nsb * nslots;
	want = Max((uint64) nsb * 16, (uint64) 256);
	return (uint32) Min(Min(max_pairs, want), (uint64) SIFT_LIVE2_BOUNDS_MAX);
}

/* Pages of the run in the making: bytes go in, full pages go out */
typedef struct LiveEmit
{
	SiftWriteTarget *wt;
	uint64		gen;
	BlockNumber first;
	uint32		next;
	uint32		used;
	PGIOAlignedBlock page;
} LiveEmit;

static void
emit_flush(LiveEmit *e)
{
	SiftPageSetUsed(e->page.data, e->used);
	sift_wt_put_page(e->wt, e->first + e->next++, e->page.data);
	e->used = 0;
}

static void
emit(LiveEmit *e, const void *data, uint64 len)
{
	while (len > 0)
	{
		uint64		n = Min(len, SIFT_PAGE_PAYLOAD - e->used);

		if (e->used == 0)
			sift_page_init(e->page.data, SIFT_PT_LIVE, e->gen);
		memcpy(SiftPageGetData(e->page.data) + e->used, data, n);
		e->used += n;
		data = (const char *) data + n;
		len -= n;
		if (e->used == SIFT_PAGE_PAYLOAD)
			emit_flush(e);
	}
}

static void
emit_zeros(LiveEmit *e, uint64 len)
{
	static const char zero[256];

	for (uint64 n; len > 0; len -= n)
	{
		n = Min(len, sizeof(zero));
		emit(e, zero, n);
	}
}

void
sift_live2_write(SiftWriteTarget *wt, uint64 gen, uint32 nsb, uint32 nslots, SiftSpool *regions, SiftSpool *rows, bool fields,
				 BlockNumber *first, uint32 *npages)
{
	SiftLive2HeaderData h = {.nsb = nsb,.nslots = nslots};
	uint64		dirty_len = TYPEALIGN(8, (nsb + 7) / 8);
	LiveEmit	e = {.wt = wt,.gen = gen};
	uint64		rowbytes = sift_spool_len(rows),
				refs = sift_spool_len(regions) / sizeof(SiftLive2RegionRef),
				end = 0;
	SiftLive2RegionRef ref = {.after = PG_UINT32_MAX};
	uint64		offsets[256];
	uint32		i = 0;
	char	   *buf = palloc(SIFT_PAGE_PAYLOAD);

	uint32		bcap = live2_bounds_cap(nsb, nslots);
	uint64		base_bytes,
				bnd_off,
				total_bytes;

	h.reg_off = sizeof(h) + dirty_len + (fields ? sizeof(((SiftLive2Dead *) NULL)->fdl) : 0);
	h.rows_off = h.reg_off + (uint64) (nsb + 1) * sizeof(uint64);
	h.tbl_off = h.rows_off + rowbytes;
	base_bytes = LIVE2_BYTES(&h);
	bnd_off = LIVE2_BOUNDS_OFF(&h);
	total_bytes = bcap > 0 ? bnd_off + sizeof(SiftLive2BoundsHdr) + (uint64) bcap * sizeof(SiftLive2BoundEntry) : base_bytes;
	*npages = SIFT_PAYLOAD_PAGES(total_bytes);
	e.first = *first = sift_wt_reserve(wt, *npages);
	emit(&e, &h, sizeof(h));
	emit_zeros(&e, h.reg_off - sizeof(h));
	sift_spool_rewind(regions);
	if (refs > 0)
	{
		sift_spool_read(regions, &ref, sizeof(ref));
		refs--;
	}
	while (i <= nsb)
	{
		uint32		n = Min(nsb + 1 - i, lengthof(offsets));

		for (uint32 j = 0; j < n; j++, i++)
		{
			if (ref.after == i)
			{
				end = ref.end;
				ref.after = PG_UINT32_MAX;
				if (refs > 0)
				{
					sift_spool_read(regions, &ref, sizeof(ref));
					refs--;
				}
			}
			offsets[j] = end;
		}
		emit(&e, offsets, n * sizeof(uint64));
	}
	sift_spool_close(regions);
	sift_spool_rewind(rows);
	for (uint64 left = rowbytes, n; left > 0; left -= n)
	{
		n = Min(left, SIFT_PAGE_PAYLOAD);
		sift_spool_read(rows, buf, n);
		emit(&e, buf, n);
	}
	sift_spool_close(rows);
	emit_zeros(&e, (uint64) nslots * sizeof(uint32));
	if (bcap > 0)
	{
		SiftLive2BoundsHdr bh = {.magic = SIFT_LIVE2_BOUNDS_MAGIC,.cap = bcap};

		emit_zeros(&e, bnd_off - base_bytes);
		emit(&e, &bh, sizeof(bh));
		emit_zeros(&e, (uint64) bcap * sizeof(SiftLive2BoundEntry));
	}
	if (e.used > 0)
		emit_flush(&e);
	SIFT_INVARIANT(e.next == *npages, "sift: LIVE run of %u pages written as %u", *npages, e.next);
	pfree(buf);
}

void
sift_live2_header(const SiftLive *l, SiftLive2HeaderData *h)
{
	uint64		dirty_start;

	sift_live_copy(l, 0, sizeof(*h), (uint8 *) h);
	dirty_start = sift_live2_dirty_start(h);
	if (h->nsb != l->nsb || (dirty_start != sizeof(*h) && dirty_start != sizeof(*h) + sizeof(((SiftLive2Dead *) NULL)->fdl)) ||
		h->rows_off != h->reg_off + (uint64) (l->nsb + 1) * sizeof(uint64) || h->tbl_off < h->rows_off ||
		h->tbl_off % sizeof(uint32) != 0 || LIVE2_BYTES(h) > SIFT_PAYLOAD_BYTES(l->npages) ||
		h->ndead > l->nbits || h->tbl_ndead > h->ndead)
		corrupt(l, "Liveness header of %u SBs, %u dead, %u slots, offsets %llu/%llu/%llu does not fit %u LIVE pages and %llu docs.",
				h->nsb, h->ndead, h->nslots, (unsigned long long) h->reg_off, (unsigned long long) h->rows_off,
				(unsigned long long) h->tbl_off, l->npages, (unsigned long long) l->nbits);
}

void
sift_live2_dirty(const SiftLive *l, const SiftLive2HeaderData *h, uint8 *out)
{
	sift_live_copy(l, sift_live2_dirty_start(h), (h->nsb + 7) / 8, out);
}

uint64
sift_live2_region(const SiftLive *l, const SiftLive2HeaderData *h, uint32 sbidx, uint64 *len)
{
	uint64		reg[2];

	sift_live_copy(l, h->reg_off + (uint64) sbidx * sizeof(uint64), sizeof(reg), (uint8 *) reg);
	if (reg[1] < reg[0] || h->rows_off + reg[1] > h->tbl_off)
		corrupt(l, "Region of SB %u spans %llu to %llu of %llu bytes.", sbidx, (unsigned long long) reg[0],
				(unsigned long long) reg[1], (unsigned long long) (h->tbl_off - h->rows_off));
	*len = reg[1] - reg[0];
	return h->rows_off + reg[0];
}

bool
sift_live2_dead_fields(const SiftLive *l, const SiftLive2HeaderData *h, uint64 *out)
{
	if (sift_live2_dirty_start(h) == sizeof(*h))
		return false;
	sift_live_copy(l, sizeof(*h), sizeof(((SiftLive2Dead *) NULL)->fdl), (uint8 *) out);
	return true;
}

static void
dead_dl_add(void *header, void *arg)
{
	SiftLive2HeaderData *h = header;
	const SiftLive2Dead *dead = arg;

	h->dead_dl += dead->dl;
	if (sift_live2_dirty_start(h) != sizeof(*h))
	{
		uint64	   *fields = (uint64 *) (h + 1);

		for (int f = 0; f < SIFT_MAX_FIELDS; f++)
			fields[f] += dead->fdl[f];
	}
}

void
sift_live2_clear(const SiftLive *l, const SiftLive2HeaderData *h, uint32 sbidx, const uint64 *bits, int nd, SiftLive2Dead *dead)
{
	live_clear(l, sift_live2_dirty_start(h) + sbidx / 8, 1 << (sbidx % 8), 0, bits, nd, dead_dl_add, dead);
}

uint32
sift_live2_dead(const SiftLive *l, const SiftLive2HeaderData *h, uint32 slot)
{
	uint32		v;

	if (slot >= h->nslots)
		corrupt(l, "Slot %u of a table of %u.", slot, h->nslots);
	sift_live_copy(l, h->tbl_off + (uint64) slot * sizeof(uint32), sizeof(v), (uint8 *) &v);
	return v;
}

void
sift_live2_dead_all(const SiftLive *l, const SiftLive2HeaderData *h, uint32 *out)
{
	sift_live_copy(l, h->tbl_off, (uint64) h->nslots * sizeof(uint32), (uint8 *) out);
}

/* The pages of the table of dead postings that differ from `dead`: a page that does not is not logged (it would cost a full page image after a checkpoint) */
static void
live2_changed_pages(const SiftLive *l, uint64 lo, uint64 hi, const uint8 *src, bool *changed)
{
	uint8		cur[SIFT_PAGE_PAYLOAD];

	for (uint64 b = lo, n; b < hi; b += n)
	{
		n = Min(hi - b, SIFT_PAGE_PAYLOAD - SIFT_PAYLOAD_OFF(b));
		sift_live_copy(l, b, n, cur);
		changed[SIFT_PAYLOAD_PAGE(b) - SIFT_PAYLOAD_PAGE(lo)] = memcmp(cur, src + (b - lo), n) != 0;
	}
}

/* Writes the table bytes of the pages first..last in one record, with the header page (tbl_ndead) when `tail` */
static void
live2_write_run(const SiftLive *l, uint64 lo, uint64 hi, const uint8 *src, uint32 first, uint32 last, bool tail)
{
	LiveEdit	e;
	uint64		b0 = Max(lo, SIFT_PAYLOAD_BYTES(first)),
				end = Min(hi, SIFT_PAYLOAD_BYTES(last + 1));

	live_edit_begin(&e, l, b0, end - 1, tail);
	for (uint64 at = b0, n; at < end; at += n)
	{
		n = Min(end - at, SIFT_PAGE_PAYLOAD - SIFT_PAYLOAD_OFF(at));
		memcpy(live_edit_at(&e, at), src + (at - lo), n);
	}
	if (tail)
		((SiftLive2HeaderData *) live_edit_at(&e, 0))->tbl_ndead = ((SiftLive2HeaderData *) live_edit_at(&e, 0))->ndead;
	live_edit_end(&e, true);
}

/* STOR[STOR-BM25-09]: fuse dirty-SB bit + live_clear into 1 GenericXLog + 4-pg batch in set_dead (-50% del WAL) */
void
sift_live2_set_dead(const SiftLive *l, const SiftLive2HeaderData *h, uint32 slot, uint32 nslots, const uint32 *dead)
{
	uint64		lo = h->tbl_off + (uint64) slot * sizeof(uint32),
				hi = lo + (uint64) nslots * sizeof(uint32);
	bool		final = slot + nslots == h->nslots;
	uint32		p0 = SIFT_PAYLOAD_PAGE(lo),
				p1 = lo == hi ? p0 : SIFT_PAYLOAD_PAGE(hi - 1),
				p = p0;
	bool	   *changed = palloc0((p1 - p0 + 1) * sizeof(bool)),
				header_done = false;
	LiveEdit	e;

	if (lo < hi)
		live2_changed_pages(l, lo, hi, (const uint8 *) dead, changed);
	while (p <= p1 && lo < hi)
	{
		uint32		q = p;
		bool		more = false;

		if (!changed[p - p0])
		{
			p++;
			continue;
		}
		while (q < p1 && changed[q + 1 - p0] && q + 1 - p < MAX_GENERIC_XLOG_PAGES)
			q++;
		for (uint32 r = q + 1; r <= p1 && !more; r++)
			more = changed[r - p0];
		if (final && !more && p > 0 && q - p + 1 == MAX_GENERIC_XLOG_PAGES)
			q--, more = true;
		live2_write_run(l, lo, hi, (const uint8 *) dead, p, q, final && !more);
		header_done = final && !more;
		if (header_done)
			break;
		p = q + 1;
	}
	if (final && !header_done)
	{
		live_edit_begin(&e, l, 0, 0, false);
		((SiftLive2HeaderData *) live_edit_at(&e, 0))->tbl_ndead = ((SiftLive2HeaderData *) live_edit_at(&e, 0))->ndead;
		live_edit_end(&e, true);
	}
	pfree(changed);
}

uint32
sift_live2_bounds_checksum(const SiftLive2BoundEntry *entries, uint32 nentries)
{
	const uint8 *p = (const uint8 *) entries;
	Size		len = (Size) nentries * sizeof(SiftLive2BoundEntry);
	uint32		h = UINT32_C(2166136261);

	for (Size i = 0; i < len; i++)
	{
		h ^= p[i];
		h *= UINT32_C(16777619);
	}
	return h;
}

static uint64
live_written_bytes(const SiftLive *l)
{
	Buffer		buf;
	uint32		used;

	if (l->npages == 0)
		return 0;
	buf = ReadBuffer(l->index, l->first + l->npages - 1);
	LockBuffer(buf, BUFFER_LOCK_SHARE);
	sift_store_check_page(l->index, buf, SIFT_PT_LIVE, l->gen);
	used = SiftPageGetUsed(BufferGetPage(buf));
	UnlockReleaseBuffer(buf);
	return SIFT_PAYLOAD_BYTES(l->npages - 1) + used;
}

bool
sift_live2_bounds_header(const SiftLive *l, const SiftLive2HeaderData *h, SiftLive2BoundsHdr *bh)
{
	uint64		off = LIVE2_BOUNDS_OFF(h),
				written;

	if (h->nsb == 0 || h->nslots == 0)
		return false;
	written = live_written_bytes(l);
	if (off + sizeof(*bh) > written)
		return false;
	sift_live_copy(l, off, sizeof(*bh), (uint8 *) bh);
	if (bh->magic != SIFT_LIVE2_BOUNDS_MAGIC)
		return false;
	if (bh->cap == 0 || bh->cap > SIFT_LIVE2_BOUNDS_MAX || bh->nentries > bh->cap ||
		off + sizeof(*bh) + (uint64) bh->cap * sizeof(SiftLive2BoundEntry) > written)
		corrupt(l, "Bound override header (%u/%u entries) does not fit %u LIVE pages.",
				bh->nentries, bh->cap, l->npages);
	return true;
}

uint32
sift_live2_bounds_read(const SiftLive *l, const SiftLive2HeaderData *h, SiftLive2BoundEntry **out, MemoryContext mcxt)
{
	uint64		off = LIVE2_BOUNDS_OFF(h);

	*out = NULL;
	for (int attempt = 0; attempt < 2; attempt++)
	{
		SiftLive2BoundsHdr bh1,
					bh2;
		SiftLive2BoundEntry *entries;

		if (!sift_live2_bounds_header(l, h, &bh1) || bh1.nentries == 0 || bh1.nentries > SIFT_LIVE2_BOUNDS_MAX)
			return 0;
		{
			const uint32 n = bh1.nentries;

			entries = MemoryContextAlloc(mcxt, (Size) n * sizeof(SiftLive2BoundEntry));
			sift_live_copy(l, off + sizeof(bh1), (uint64) n * sizeof(SiftLive2BoundEntry), (uint8 *) entries);
		}
		if (sift_live2_bounds_header(l, h, &bh2) && memcmp(&bh1, &bh2, sizeof(bh1)) == 0 &&
			sift_live2_bounds_checksum(entries, bh1.nentries) == bh1.checksum)
		{
			*out = entries;
			return bh1.nentries;
		}
		pfree(entries);
	}
	return 0;
}

static void
live2_copy_into_edit(LiveEdit *e, uint64 lo, const uint8 *src, uint64 len)
{
	for (uint64 at = lo, end = lo + len, n; at < end; at += n)
	{
		n = Min(end - at, SIFT_PAGE_PAYLOAD - SIFT_PAYLOAD_OFF(at));
		memcpy(live_edit_at(e, at), src + (at - lo), n);
	}
}

void
sift_live2_set_bounds(const SiftLive *l, const SiftLive2HeaderData *h, const SiftLive2BoundEntry *entries,
					  uint32 nentries, uint32 ndead)
{
	SiftLive2BoundsHdr cur,
				next;
	uint64		off = LIVE2_BOUNDS_OFF(h),
				ent_lo = off + sizeof(cur),
				ent_bytes = (uint64) nentries * sizeof(SiftLive2BoundEntry),
				ent_hi = ent_lo + ent_bytes,
				span_end = Max(ent_lo, ent_hi);
	uint32		p_hdr0 = SIFT_PAYLOAD_PAGE(off),
				p_end = SIFT_PAYLOAD_PAGE(span_end - 1);
	LiveEdit	e;

	if (!sift_live2_bounds_header(l, h, &cur))
		return;
	SIFT_INVARIANT(nentries <= cur.cap, "sift: %u bound overrides exceed capacity %u", nentries, cur.cap);
	next = (SiftLive2BoundsHdr) {
		.magic = SIFT_LIVE2_BOUNDS_MAGIC,
		.cap = cur.cap,
		.nentries = nentries,
		.ndead = ndead,
		.checksum = sift_live2_bounds_checksum(entries, nentries),
		.pad = 0
	};
	if (p_end - p_hdr0 + 1 <= MAX_GENERIC_XLOG_PAGES)
	{
		live_edit_begin(&e, l, off, span_end - 1, false);
		live2_copy_into_edit(&e, off, (const uint8 *) &next, sizeof(next));
		if (ent_bytes > 0)
			live2_copy_into_edit(&e, ent_lo, (const uint8 *) entries, ent_bytes);
		live_edit_end(&e, true);
		return;
	}
	if (cur.nentries > 0)
	{
		SiftLive2BoundsHdr empty = cur;

		empty.nentries = 0;
		empty.checksum = 0;
		live_edit_begin(&e, l, off, off + sizeof(empty) - 1, false);
		live2_copy_into_edit(&e, off, (const uint8 *) &empty, sizeof(empty));
		live_edit_end(&e, true);
	}
	if (ent_bytes > 0)
	{
		uint32		p0 = SIFT_PAYLOAD_PAGE(ent_lo),
					p1 = SIFT_PAYLOAD_PAGE(ent_hi - 1),
					p = p0;
		bool	   *changed = palloc0((p1 - p0 + 1) * sizeof(bool));

		live2_changed_pages(l, ent_lo, ent_hi, (const uint8 *) entries, changed);
		while (p <= p1)
		{
			uint32		q = p;

			if (!changed[p - p0])
			{
				p++;
				continue;
			}
			while (q < p1 && changed[q + 1 - p0] && q + 1 - p < MAX_GENERIC_XLOG_PAGES)
				q++;
			live2_write_run(l, ent_lo, ent_hi, (const uint8 *) entries, p, q, false);
			p = q + 1;
		}
		pfree(changed);
	}
	live_edit_begin(&e, l, off, off + sizeof(next) - 1, false);
	live2_copy_into_edit(&e, off, (const uint8 *) &next, sizeof(next));
	live_edit_end(&e, true);
}
