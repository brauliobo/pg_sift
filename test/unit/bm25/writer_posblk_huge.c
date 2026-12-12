/*
 * test/unit/bm25/writer_posblk_huge.c - spooled document, attribute and field directories in writer.c, and huge byte buffers in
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
check_writer_dirs(void)
{
	SiftSegmentWriter w = {.pool = {.budget = 64 * 1024},.fmt = SIFT_SEGFMT_FIELDDL,.slotcap = 1};
	uint64		offmask[SIFT_SB_PAGES * SIFT_OFFMASK_WORDS] = {0};
	uint16		dl[1] = {1};
	const int	nsb = 80;

	w.mcxt = CurrentMemoryContext;
	w.offmask = offmask;
	w.dl = dl;
	w.pool.used = OFFMASK_BYTES + slot_bytes(&w, w.slotcap);
	w.sbdir = sift_spool_pool(&w.pool);
	sift_segw_attrs(&w, &(SiftAttrSrc) {.ncols = 2});
	sift_segw_fields(&w, 2);
	for (int i = 0; i < nsb; i++)
	{
		w.sb = 2 * i;
		w.pagemask[0] = w.maxoff[0] = w.offmask[0] = 1;
		w.sb_ndocs = w.sb_maxdl = w.nslots = w.dl[0] = 1;
		w.fdl[0] = w.fdl[1] = 1;
		flush_sb(&w);
	}
	SIFT_CHECK(w.nsb == nsb);
	SIFT_CHECK(sift_spool_len(w.sbdir) == nsb * sizeof(SiftDocSBRef));
	SIFT_CHECK(sift_spool_len(w.adir) == nsb * w.attr.ncols * sizeof(SiftAttrDirEntry));
	SIFT_CHECK(sift_spool_len(w.fdir) == nsb * w.nf * sizeof(SiftFieldDlRef));
	sift_spool_rewind(w.sbdir);
	for (int i = 0; i < nsb; i++)
	{
		SiftDocSBRef ref;

		sift_spool_read(w.sbdir, &ref, sizeof(ref));
		SIFT_CHECK(ref.sb == 2 * i && ref.ndocs == 1);
	}
	for (int c = 0; c < w.attr.ncols; c++)
		sift_spool_close(w.arecs[c]);
	sift_spool_close(w.sbdir);
	sift_spool_close(w.adir);
	sift_spool_close(w.fdir);
	sift_spool_close(w.frecs);
	pfree(w.fdl);
}

int
main(void)
{
	check_posblk_leb_huge();
	check_pos_reader_huge();
	check_writer_dirs();
	return sift_check_summary();
}
