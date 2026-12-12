/*
 * test/unit/bm25/writer_posblk_huge.c - 64-bit directory array sizing in writer.c (sbdir/adir/fdir
 * past MaxAllocSize without uint32 maxsb*ncols overflow) and Size-length huge byte buffers in
 * posblk.c / pos.c / postw/ past 1 GiB (MaxAllocSize).
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "bm25/posblk.c"
#include "bm25/pos.c"
#include "bm25/postw/postw.c"
#include "bm25/postw/spool.c"
#include "bm25/writer.c"

void
sift_sw_write(SiftStreamWriter *sw, const void *data, size_t len)
{
}

uint64
sift_sw_tell(const SiftStreamWriter *sw)
{
	return 0;
}

void
sift_sr_unlock(SiftStreamReader *sr)
{
}

const void *
sift_sr_get(SiftStreamReader *sr, uint64 off, size_t len, void *buf)
{
	memset(buf, 0, len);
	return buf;
}

/* 280M occurrences: 280M * 5 + 8 > 1.4 GB > MaxAllocSize; tests huge SiftPosBytes growth */
#define BIG_GAPS	((Size) 280000000)

typedef struct LebArg
{
	const uint8 *blk;
	uint32		blen;
	SiftPosBytes out;
	Size		lend[SIFT_POS_EVERY];
	bool		ok;
} LebArg;

static void
run_leb(void *arg)
{
	LebArg	   *a = arg;

	a->out = (SiftPosBytes) {.mcxt = CurrentMemoryContext};
	a->ok = sift_posblk_leb(a->blk, a->blen, 1, &a->out, a->lend);
}

static void
check_posblk_leb_huge(void)
{
	uint8	   *rec = MemoryContextAllocHuge(CurrentMemoryContext, 16 + BIG_GAPS * 2);
	uint8	   *p = rec;
	uint32		more = BIG_GAPS - 1;
	SiftPosBytes blk = {.mcxt = CurrentMemoryContext};
	LebArg		a;

	*p++ = 1;
	for (; more >= 0x80; more >>= 7)
		*p++ = (uint8) (more | 0x80);
	*p++ = (uint8) more;
	for (Size i = 0; i < BIG_GAPS; i++)
	{
		*p++ = 0x80;
		*p++ = 0x01;
	}
	sift_posblk_put(rec, p - rec, 1, &blk);
	pfree(rec);
	a = (LebArg) {.blk = blk.data, .blen = (uint32) blk.len};
	SIFT_CHECKF(pgshim_try(run_leb, &a), "sift_posblk_leb huge failed: %s", pgshim_errmsg);
	SIFT_CHECK(a.ok);
	SIFT_CHECKF(a.out.cap > MaxAllocSize, "leb cap %zu <= MaxAllocSize", (size_t) a.out.cap);
	SIFT_CHECKF(a.out.len == (Size) (p - rec), "leb len mismatch");
	pfree(a.out.data);
	pfree(blk.data);
}

static void
run_pos_next_huge(void *arg)
{
	SiftPosReader *r = arg;
	uint32		len = 0;

	(void) sift_post_pos_next(r, &len);
}

/* Grow SiftPosReader.buf past MaxAllocSize when a single record exceeds cap / 2 */
static void
check_pos_reader_huge(void)
{
	Size		half = MaxAllocSize / 2 + 16;
	Size		rec_gaps = half;
	SiftPostingCursor c = {.nck = 0, .poslen = (uint32) (half + 1024), .mcxt = CurrentMemoryContext};
	SiftPosReader r = {.c = &c, .cap = half, .len = half, .pos = 0, .next = half, .recs = half + 1024};
	uint8	   *p;
	uint32		more = (uint32) (rec_gaps - 1);

	r.buf = MemoryContextAllocHuge(CurrentMemoryContext, half);
	memset(r.buf, 0, half);
	p = r.buf;
	*p++ = 1;
	for (; more >= 0x80; more >>= 7)
		*p++ = (uint8) (more | 0x80);
	*p++ = (uint8) more;
	SIFT_CHECKF(pgshim_try(run_pos_next_huge, &r), "sift_post_pos_next huge failed: %s", pgshim_errmsg);
	SIFT_CHECKF(r.cap > MaxAllocSize, "reader cap %zu <= MaxAllocSize", (size_t) r.cap);
	pfree(r.buf);
}

static void
run_flush_sb(void *arg)
{
	flush_sb(arg);
}

/*
 * Exercise flush_sb() growing sbdir/adir/fdir past MaxAllocSize:
 * maxsb = 4194304 -> 8388608; with ncols = 4 (40 B/entry -> 1.34 GB),
 * then fdir alone at maxsb = 8388608 -> 16777216 with nf = 5 (1.34 GB).
 */
static void
check_writer_dir_huge(void)
{
	SiftSegmentWriter w = {.pool = {.budget = sift_merge_writer_bytes(128 * 1024)}};
	uint64		offmask[SIFT_SB_PAGES * SIFT_OFFMASK_WORDS] = {0};
	uint16		dl[1] = {1};

	w.mcxt = CurrentMemoryContext;
	w.fmt = SIFT_SEGFMT_RANKBITS;
	w.offmask = offmask;
	w.dl = dl;
	w.slotcap = 1;
	w.pool.used = OFFMASK_BYTES + slot_bytes(&w, w.slotcap);
	w.nslots = 1;
	w.pagemask[0] = 1;
	w.maxoff[0] = 1;
	w.offmask[0] = 1;
	w.sb_ndocs = 1;
	w.sb_maxdl = 1;
	w.maxsb = 4194304;
	w.nsb = w.maxsb;
	w.sbdir = MemoryContextAllocHuge(CurrentMemoryContext, (Size) w.maxsb * sizeof(SiftDocSBRef));
	sift_segw_attrs(&w, &(SiftAttrSrc) {.ncols = 4});
	SIFT_CHECKF(pgshim_try(run_flush_sb, &w), "writer adir grow failed: %s", pgshim_errmsg);
	SIFT_CHECK(w.maxsb == 8388608);
	pfree(w.adir);
	for (int c = 0; c < w.attr.ncols; c++)
		sift_spool_close(w.arecs[c]);
	w.adir = NULL;
	w.attr.ncols = 0;

	w.pagemask[0] = 1;
	w.maxoff[0] = 1;
	w.offmask[0] = 1;
	w.sb_ndocs = 1;
	w.sb_maxdl = 1;
	w.nslots = 1;
	w.nsb = w.maxsb;
	sift_segw_fields(&w, 5);
	for (int f = 0; f < w.nf; f++)
		w.fdl[f] = 1;
	SIFT_CHECKF(pgshim_try(run_flush_sb, &w), "writer fdir grow failed: %s", pgshim_errmsg);
	SIFT_CHECK(w.maxsb == 16777216);
	sift_spool_close(w.frecs);
	pfree(w.fdl);
	pfree(w.fdir);
	pfree(w.sbdir);
}

int
main(void)
{
	check_posblk_leb_huge();
	check_pos_reader_huge();
	check_writer_dir_huge();
	return sift_check_summary();
}
