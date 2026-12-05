/*
 * test/unit/col/granule/part/limits.c - col/granule/part/{read,write,join}.c, col/f2/part/read.c, and col/granule/put.c:
 *   - sift_lazy_granule_open_batch splits batched slab reads past 64 MiB, avoids uint32 wraparound, and uses MemoryContextAllocHuge for wide granules (> 1 GiB)
 *   - read_str_dict clamps its initial guess to MaxAllocSize and uses huge allocs past 256 MiB
 *   - sift_part_read_section uses MemoryContextAllocHuge for > 1 GiB sections
 *   - sift_granule_assemble handles >= 1 GiB single-row granules without StringInfo failure
 *   - sift_part_read_nonnull_rows reads a compressed chunk shorter than its uncompressed validity list
 *   - sift_granule_chunk_put and the wide string chunk refuse a chunk of more values than a granule holds
 *   - a string chunk short of the wide threshold has a compressor bound that fits one allocation; a granule holding a wide one says so
 *   - a _tid chunk asked for no rows decodes none
 *   - sift_part_read_granule_into reads the lengths of the arrays of a wanted column of elements, past the first page of the granule
 *   - damaged parts are refused before a byte past them is read or written: a dictionary chunk whose count wraps, a granule whose offset wraps past
 *     its section, a record without its granule header, versions past their section
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include <sys/mman.h>

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/part/read.c"
#include "col/granule/part/read.c"
#include "col/granule/put.c"
#include "col/compress.h"
#include "col/f2/build/stream_write.h"

static FormData_pg_class fake_class;
static RelationData fake_rel = {.rd_rel = &fake_class};
static PGAlignedBlock fake_page_buf;
char	   *BufferBlocks = fake_page_buf.data;

/* Recorded calls to sift_ios_exec_slices / read_page during sift_lazy_granule_open_batch */
static int exec_calls;
static uint32 exec_nslices[16];
static uint32 exec_max_dst[16];
static uint32 exec_nreqs[16];

const char *
sift_index_ident(Relation index)
{
	(void) index;
	return "items_col";
}

uint32
sift_crc32c(const void *data, Size len)
{
	(void) data;
	(void) len;
	return 0;
}

Buffer
sift_blk_read(Relation rel, BlockNumber blkno, int mode)
{
	SiftGranuleHeader hdr = {.magic = SIFT_GRANULE_MAGIC,.nrows = 1,.nchunks = 2};
	int			c = exec_calls++;

	(void) rel;
	(void) blkno;
	(void) mode;
	SIFT_CHECK(c < 16);
	exec_nreqs[c] = 1;
	exec_nslices[c] = 1;
	exec_max_dst[c] = SIFT_PAGE_PAYLOAD;
	memset(fake_page_buf.data, 0, BLCKSZ);
	memcpy(SiftPageGetData(fake_page_buf.data), &hdr, sizeof(hdr));
	return 1;
}

void
sift_page_expect(Relation rel, Page page, BlockNumber blk, SiftPageType type, uint64 gen, uint32 part_id)
{
	(void) rel;
	(void) page;
	(void) blk;
	(void) type;
	(void) gen;
	(void) part_id;
}

void
UnlockReleaseBuffer(Buffer buffer)
{
	(void) buffer;
}

void
sift_ios_exec_slices(Relation rel, const SiftBlockReq *reqs, uint32 nreqs, const SiftCopySlice *slices, char *dst_base,
					 SiftPageType expect_type, uint64 expect_gen, uint32 expect_part_id, SiftIoMode mode)
{
	int			c = exec_calls++;
	uint32		max_end = 0;

	(void) rel;
	(void) expect_type;
	(void) expect_gen;
	(void) expect_part_id;
	(void) mode;
	SIFT_CHECK(c < 16);
	exec_nreqs[c] = nreqs;
	exec_nslices[c] = 0;
	for (uint32 i = 0; i < nreqs; i++)
		exec_nslices[c] += reqs[i].slice_count;
	for (uint32 i = 0; i < exec_nslices[c]; i++)
	{
		SiftGranuleHeader hdr = {.magic = SIFT_GRANULE_MAGIC,.nrows = 1,.nchunks = 2};
		uint32		end = slices[i].dst_off + slices[i].len;

		if (end > max_end)
			max_end = end;
		/* Write a valid SiftGranuleHeader at the start of each granule prefix */
		if (slices[i].page_off == 0 && slices[i].len >= sizeof(hdr))
			memcpy(dst_base + slices[i].dst_off, &hdr, sizeof(hdr));
	}
	exec_max_dst[c] = max_end;
}

void
sift_tier_host_read(Relation rel, struct SiftTierRemote *remote, uint64 off, uint64 len, void *dst)
{
	(void) rel;
	(void) remote;
	(void) off;
	if (len > 0)
		memset(dst, 0x5A, Min(len, 64));
}

static SiftPart *
make_part(uint32 ngranules, uint64 stream_bytes, bool remote)
{
	SiftPart   *p = palloc0(sizeof(SiftPart));
	static SiftSecDirEntry sec;
	static SiftExtent ext;
	static uint64 pstart;
	static char fake_remote[8];

	sec = (SiftSecDirEntry) {.tag = SEC_GRANULES,.flags = SIFT_SEC_FLAG_REQUIRED | SIFT_SEC_FLAG_NO_CRC,.off = 0,.len = stream_bytes};
	ext = (SiftExtent) {.start = 100,.nblocks = (uint32) SIFT_PAYLOAD_PAGES(stream_bytes)};
	pstart = 0;
	p->hdr.ncols = 1;
	p->hdr.nsec = 1;
	p->hdr.ngranules = ngranules;
	p->hdr.stream_bytes = stream_bytes;
	p->hdr.total_extents = 1;
	p->secdir = &sec;
	p->extents = &ext;
	p->pagestart = &pstart;
	p->remote = remote ? (struct SiftTierRemote *) fake_remote : NULL;
	return p;
}

static void
run_batch_split(void *arg)
{
	(void) arg;
	const uint32 glen = 2560u * SIFT_PAGE_PAYLOAD;	/* ~20.8 MiB per granule: 4 granules = ~83 MiB > 64 MiB */
	SiftPart   *p = make_part(4, (uint64) 4 * glen, false);
	SiftGranuleDesc dir[4];
	uint32		ids[4] = {0, 1, 2, 3};
	SiftLazyGranule batch[4];

	for (uint32 i = 0; i < 4; i++)
		dir[i] = (SiftGranuleDesc) {.data_off = (uint64) i * glen,.data_len = glen,.nrows = 1};
	exec_calls = 0;
	sift_lazy_granule_open_batch(&fake_rel, p, dir, ids, 4, batch);
	SIFT_CHECK(exec_calls == 2);
	SIFT_CHECK(exec_nslices[0] == 3);
	SIFT_CHECK(exec_nslices[1] == 1);
	SIFT_CHECK(exec_max_dst[0] <= (64u << 20));
}

static void
run_batch_wide_wrap(void *arg)
{
	(void) arg;
	const uint32 glen = 148000u * SIFT_PAGE_PAYLOAD;	/* ~1.20 GiB per granule: 2 granules = ~2.4 GiB > 1 GiB palloc */
	SiftPart   *p = make_part(4, (uint64) 4 * glen, false);
	SiftGranuleDesc dir[4];
	uint32		ids[4] = {0, 1, 2, 3};
	SiftLazyGranule batch[4];

	for (uint32 i = 0; i < 4; i++)
		dir[i] = (SiftGranuleDesc) {.data_off = (uint64) i * glen,.data_len = glen,.nrows = 1};
	exec_calls = 0;
	sift_lazy_granule_open_batch(&fake_rel, p, dir, ids, 2, batch);
	SIFT_CHECK(exec_calls == 2);
	SIFT_CHECK(exec_nslices[0] == 1 && exec_max_dst[0] <= SIFT_PAGE_PAYLOAD);
	SIFT_CHECK(exec_nslices[1] == 1 && exec_max_dst[1] <= SIFT_PAGE_PAYLOAD);
}

static void
run_str_dict_over_256mb(void *arg)
{
	(void) arg;
	uint64		dict_len = (uint64) MaxAllocSize / 4 + 1024;	/* 256 MiB + 1 KiB: len * 4 > 1 GiB */
	char	   *sec = MemoryContextAllocHuge(CurrentMemoryContext, dict_len);
	StringInfoData blob;
	uint32		off[2] = {0, 5};
	uint32		hdr[2];
	SiftPart	p = {0};
	SiftDictsEntry e = {.col = 0,.nchunks = SIFT_DICT_PACK_NC(SIFT_DICT_KIND_STR, 1),.n = 1,.off = 0,.len = dict_len};
	SiftPartDict d = {0};
	SiftCcPolicy pol;

	sift_cc_policy_default(&pol);
	initStringInfo(&blob);
	sift_cc_encode_strs(&blob, off, "hello", 1, &pol, NULL);
	hdr[0] = (uint32) blob.len;
	hdr[1] = 1;
	memcpy(sec, hdr, 8);
	memcpy(sec + 8, blob.data, blob.len);
	read_str_dict(&fake_rel, &p, CurrentMemoryContext, sec, &e, &d);
	SIFT_CHECK(d.n == 1 && d.off[1] == 5 && memcmp(d.bytes, "hello", 5) == 0);
}

static void
run_read_section_huge(void *arg)
{
	(void) arg;
	uint64		slen = (uint64) MaxAllocSize + 4096;
	SiftPart   *p = make_part(1, slen, true);
	uint64		got_len = 0;
	char	   *sec = sift_part_read_section(&fake_rel, p, SEC_GRANULES, &got_len);

	SIFT_CHECK(sec != NULL && got_len == slen && sec[0] == 0x5A);
}

static void
run_granule_assemble_huge(void *arg)
{
	(void) arg;
	const uint32 body_len = 600u << 20;	/* 2 chunks * 600 MiB = 1.2 GiB > MaxAllocSize */
	char	   *chunk0 = mmap(NULL, body_len, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
	char	   *chunk1 = mmap(NULL, body_len, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
	SiftPartBuf bodies[2] = {
		{.data = chunk0,.len = body_len,.cap = body_len},
		{.data = chunk1,.len = body_len,.cap = body_len}
	};
	SiftChunkRef refs[2] = {{.nnonnull = 1}, {.nnonnull = 1}};
	uint64		tid = 1;
	SiftGranuleIn in = {.nrows = 1,.ncols = 1,.tid = &tid,.all_frozen = true};
	SiftPartBuf out = {0};
	SiftGranuleDesc gd;

	SIFT_CHECK(chunk0 != MAP_FAILED && chunk1 != MAP_FAILED);
	gd = sift_granule_assemble_buf(&out, &in, bodies, refs);
	SIFT_CHECK(gd.data_len >= 2 * body_len && out.len == gd.data_len);
	munmap(chunk0, body_len);
	munmap(chunk1, body_len);
}

static void
run_zones_size_and_alloc(void *arg)
{
	(void) arg;
	Size		huge_bytes = sift_part_zones_bytes(65536, 32768);
	Size		alloc_bytes = sift_part_zones_bytes(100, 450000);	/* 1.08 GB > MaxAllocSize */
	SiftZone   *z;

	SIFT_CHECK(huge_bytes == (Size) 65536 * 32768 * sizeof(SiftZone));
	SIFT_CHECK(alloc_bytes > MaxAllocSize);
	z = MemoryContextAllocExtended(CurrentMemoryContext, alloc_bytes, MCXT_ALLOC_HUGE | MCXT_ALLOC_ZERO);
	SIFT_CHECK(z != NULL && z[0].flags == 0);
}

/* 240 rows of 8192 with a value, listed (a validity of 488 bytes) in a chunk zstd compresses to fewer bytes than that */
static void
run_nonnull_compressed(void *arg)
{
	enum { NN = 240 };
	SiftPart   *p = make_part(1, BLCKSZ, false);
	bool	   *isnull = palloc(SIFT_GRANULE_ROWS);
	double	   *vals = palloc(SIFT_GRANULE_ROWS * sizeof(double));
	SiftColIn	col = {.kind = SIFT_CELL_F8,.f = vals,.isnull = isnull};
	SiftChunkOpts opt = {.tier = SIFT_TIER_COLD_L2,.alg = SIFT_CC_ALG_ZSTD};
	const uint32 hlen = offsetof(SiftGranuleHeader, chunks) + 2 * sizeof(SiftChunkRef);
	SiftGranuleHeader *hdr = palloc0(hlen);
	SiftChunkRef *ref = &hdr->chunks[1];
	StringInfoData rec;
	SiftGranuleDesc gd = {.nrows = SIFT_GRANULE_ROWS};
	uint16		out[SIFT_GRANULE_ROWS / SIFT_NULL_SPARSE_MAX_DIV];
	StringInfoData body;

	(void) arg;
	for (int r = 0; r < SIFT_GRANULE_ROWS; r++)
	{
		isnull[r] = r >= NN;
		vals[r] = r % 2 ? M_PI : M_E;
	}
	initStringInfo(&body);
	*hdr = (SiftGranuleHeader) {.magic = SIFT_GRANULE_MAGIC,.nrows = SIFT_GRANULE_ROWS,.nchunks = 2};
	sift_chunk_put(&body, &col, SIFT_GRANULE_ROWS, ref, &opt);
	ref->off = hlen;
	ref->len = body.len;
	SIFT_CHECKF(ref->flags & SIFT_CHUNK_COMPRESSED, "enc %x, %d bytes", ref->enc, body.len);
	SIFT_CHECKF(sift_chunk_validity_len(ref, SIFT_GRANULE_ROWS) > ref->len, "chunk of %u bytes", ref->len);
	initStringInfo(&rec);
	appendBinaryStringInfo(&rec, (char *) hdr, hlen);
	appendBinaryStringInfo(&rec, body.data, body.len);
	gd.data_len = rec.len;
	p->hdr.flags |= SIFT_PART_FLAG_INLINE_STREAM;
	p->inline_payload = rec.data;
	p->inline_len = rec.len;
	SIFT_CHECK(sift_part_read_nonnull_rows(&fake_rel, p, &gd, 0, out, lengthof(out)) == NN);
	for (int r = 0; r < NN; r++)
		SIFT_CHECK(out[r] == r);
}

/* One row whose array holds a value past what one chunk can, each element an exception: its chunk is refused before the masks of its exceptions overrun */
static void
run_row_elems_past_granule(void *arg)
{
	enum { NE = SIFT_GRANULE_ROWS + 1 };
	uint32		eoff[2] = {0, NE};
	int64		len = NE;
	uint64		tid = 1;
	bool	   *isnull = palloc(NE);
	uint8	   *tag = palloc(NE);
	int64	   *vals = palloc0(NE * sizeof(int64));
	SiftColIn	cols[2] = {{.kind = SIFT_CELL_INT,.i = &len,.hint = SIFT_CHINT_LIST,.eoff = eoff},
						   {.kind = SIFT_CELL_INT,.i = vals,.isnull = isnull,.tag = tag,.group1 = 1}};
	SiftGranuleIn in = {.nrows = 1,.ncols = 2,.tid = &tid,.cols = cols};
	StringInfoData body;
	SiftChunkRef ref;

	(void) arg;
	memset(isnull, true, NE);
	memset(tag, SIFT_COLTAG_OBJECT, NE);
	sift_granule_chunk_put(&body, &ref, &in, 2);
}

/* A chunk of wide strings (the bytes of a whole chunk) of more values than a granule, each an exception: refused before its prefix is laid */
static void
run_wide_str_past_granule(void *arg)
{
	enum { NE = SIFT_GRANULE_ROWS + 1 };
	uint32	   *slen = palloc(NE * sizeof(uint32));
	uint8	   *tag = palloc(NE);
	SiftColIn	col = {.kind = SIFT_CELL_STR,.slen = slen,.tag = tag};
	SiftPartBuf body = {0};
	SiftChunkRef ref = {0};

	(void) arg;
	for (int i = 0; i < NE; i++)
		slen[i] = 1 << 17;
	memset(tag, SIFT_COLTAG_OBJECT, NE);
	(void) sift_chunk_put_wide_str_buf(&body, &col, NE, &ref, &(SiftChunkOpts) {0});
}

/*
 * The wide threshold: below it the bound of every compressor fits one allocation and the raw bytes leave room for the lengths and prefix; at it the chunk is wide, nulls not counted. A
 * granule adds up the strings and payloads of all its columns and the most its values take past them, so it is wide a little before a chunk of it is, or with no wide chunk at all.
 */
static void
run_wide_threshold(void *arg)
{
	uint32		slen[3] = {(uint32) (SIFT_CHUNK_WIDE_STR_MIN / 2), (uint32) (SIFT_CHUNK_WIDE_STR_MIN - SIFT_CHUNK_WIDE_STR_MIN / 2) - 1, 1};
	uint32		half[3] = {(uint32) (SIFT_CHUNK_WIDE_STR_MIN / 2), 0, 0};
	uint32		xplen[3] = {0, 0, 1};
	bool		isnull[3] = {false, false, true};
	SiftColIn	cols[2] = {{.kind = SIFT_CELL_INT}, {.kind = SIFT_CELL_STR,.slen = slen,.isnull = isnull}};
	SiftColIn	two[2] = {{.kind = SIFT_CELL_STR,.slen = half}, {.kind = SIFT_CELL_STR,.slen = half}};
	SiftGranuleIn in = {.nrows = 3,.ncols = 2,.cols = cols};

	(void) arg;
	for (int alg = SIFT_CC_ALG_LZ4; alg <= SIFT_CC_ALG_ZSTD; alg++)
	{
		Size		bound = sift_colz_bound(alg, SIFT_CHUNK_WIDE_STR_MIN - 1);

		SIFT_CHECKF(bound > 0 && bound <= MaxAllocSize, "alg %d: bound %zu below the wide threshold", alg, bound);
	}
	SIFT_CHECK(MaxAllocSize - SIFT_CHUNK_WIDE_STR_MIN >= (uint64) SIFT_GRANULE_ROWS * 2 * sizeof(int64) + 65536);
	SIFT_CHECK(!sift_chunk_str_wide(&cols[1], 3) && sift_granule_has_wide_str(&in));
	slen[1] -= 4096;
	SIFT_CHECK(!sift_granule_has_wide_str(&in));
	cols[1].xplen = xplen;
	xplen[2] = 4097;
	SIFT_CHECK(sift_chunk_str_wide(&cols[1], 3) && sift_granule_has_wide_str(&in));
	cols[1].xplen = NULL;
	slen[1] += 4096;
	isnull[2] = false;
	SIFT_CHECK(sift_chunk_str_wide(&cols[1], 3) && sift_granule_has_wide_str(&in));
	in.cols = two;
	SIFT_CHECK(!sift_chunk_str_wide(&two[0], 3) && !sift_chunk_str_wide(&two[1], 3) && sift_granule_has_wide_str(&in));
}

/* A _tid chunk of steps between heap blocks asked for none of its rows writes none */
static void
run_tids_head_none(void *arg)
{
	enum { NT = 64 };
	uint64		tid[NT],
				out[NT];
	StringInfoData s;
	SiftChunkRef ref = {0};
	uint8		mode;
	SiftChunk	c = {.enc = SIFT_CENC_TID_BLOCK};

	(void) arg;
	for (int i = 0; i < NT; i++)
		tid[i] = ((uint64) (10 + i / 4) << 16) | (1 + i % 4);
	sift_sb_init(&s);
	sift_tid_plan_begin(SIFT_TID_MODE_SEQ_DELTA, 0);
	sift_chunk_put_tids(&s, tid, NT, &ref, &(SiftChunkOpts) {0});
	sift_tid_plan_end(&mode, NULL);
	SIFT_CHECK(mode == SIFT_TID_MODE_SEQ_DELTA);
	c.body = memcpy(palloc(s.len), s.data, s.len);
	c.body_len = s.len;
	memset(out, 0xAB, sizeof(out));
	sift_chunk_tids_head(&c, NT, 0, out);
	SIFT_CHECK(out[0] == UINT64CONST(0xABABABABABABABAB));
	sift_chunk_tids_head(&c, NT, NT, out);
	SIFT_CHECK(memcmp(out, tid, sizeof(tid)) == 0);
}

/* A granule whose chunk of lengths lies two pages past its chunk of elements: a read of the elements alone takes the lengths that count them */
static void
run_elems_lengths_read(void *arg)
{
	enum { NR = 4, NE = 6, GAP = 2 * BLCKSZ };
	uint32		eoff[NR + 1] = {0, 2, 5, 5, 6};
	int64		lens[NR] = {2, 3, 0, 1};
	int64		elems[NE] = {10, 11, 12, 13, 14, 15};
	uint64		tids[NR] = {1, 2, 3, 4};
	SiftColIn	cols[2] = {{.kind = SIFT_CELL_INT,.i = lens,.hint = SIFT_CHINT_LIST,.eoff = eoff},
						   {.kind = SIFT_CELL_INT,.i = elems,.group1 = 1}};
	SiftGranuleIn in = {.nrows = NR,.ncols = 2,.tid = tids,.cols = cols};
	const uint32 hlen = offsetof(SiftGranuleHeader, chunks) + 3 * sizeof(SiftChunkRef);
	SiftGranuleHeader *hdr = palloc0(hlen);
	StringInfoData lbody,
				ebody,
				rec;
	SiftPart   *p = make_part(1, BLCKSZ, false);
	SiftGranuleDesc gd = {.nrows = NR};
	bool		want[2] = {false, true};
	uint8		tags[SIFT_GRANULE_ROWS];
	char	   *got;
	SiftGranuleView v;

	(void) arg;
	*hdr = (SiftGranuleHeader) {.magic = SIFT_GRANULE_MAGIC,.nrows = NR,.nchunks = 3};
	sift_granule_chunk_put(&lbody, &hdr->chunks[1], &in, 1);
	sift_granule_chunk_put(&ebody, &hdr->chunks[2], &in, 2);
	initStringInfo(&rec);
	appendBinaryStringInfo(&rec, (char *) hdr, hlen);
	hdr->chunks[0].off = rec.len;
	hdr->chunks[2].off = rec.len;
	hdr->chunks[2].len = ebody.len;
	appendBinaryStringInfo(&rec, ebody.data, ebody.len);
	appendBinaryStringInfo(&rec, palloc0(GAP), GAP);
	hdr->chunks[1].off = rec.len;
	hdr->chunks[1].len = lbody.len;
	appendBinaryStringInfo(&rec, lbody.data, lbody.len);
	memcpy(rec.data, hdr, hlen);
	gd.data_len = rec.len;
	p->hdr.ncols = 2;
	p->hdr.flags |= SIFT_PART_FLAG_INLINE_STREAM;
	p->secdir->len = rec.len;
	p->inline_payload = rec.data;
	p->inline_len = rec.len;
	got = memset(palloc(rec.len), 0xA5, rec.len);
	sift_part_read_granule_into(&fake_rel, p, 0, want, &gd, got);
	v = sift_granule_open(&fake_rel, got, rec.len, &gd);
	SIFT_CHECKF(sift_granule_tags(&v, 1, tags) == NE, "the elements are counted by their lengths");
}

/* A dictionary whose chunks count more strings than its table, by a count that wraps 32 bits when added to the strings before it */
static void
run_str_dict_count_wrap(void *arg)
{
	uint32		off[2] = {0, 5};
	SiftCcPolicy pol;
	StringInfoData blob;
	StringInfoData sec;
	SiftPart	p = {0};
	SiftDictsEntry e = {.col = 0,.nchunks = SIFT_DICT_PACK_NC(SIFT_DICT_KIND_STR, 2),.n = 2};
	SiftPartDict d = {0};

	(void) arg;
	sift_cc_policy_default(&pol);
	initStringInfo(&blob);
	sift_cc_encode_strs(&blob, off, "hello", 1, &pol, NULL);
	initStringInfo(&sec);
	for (int ch = 0; ch < 2; ch++)
	{
		uint32		hdr[2] = {(uint32) blob.len, ch == 0 ? 1 : UINT32_MAX};

		appendBinaryStringInfo(&sec, (char *) hdr, 8);
		appendBinaryStringInfo(&sec, blob.data, blob.len);
	}
	e.len = sec.len;
	read_str_dict(&fake_rel, &p, CurrentMemoryContext, sec.data, &e, &d);
}

/* A directory entry whose offset and length wrap 64 bits past the section of the granules */
static void
run_granule_offset_wrap(void *arg)
{
	SiftPart   *p = make_part(1, BLCKSZ, false);
	SiftGranuleDesc gd = {.data_off = UINT64_MAX - 16,.data_len = 4096,.nrows = 1};
	char	   *rec = palloc(gd.data_len);

	(void) arg;
	sift_part_read_granule_into(&fake_rel, p, 0, NULL, &gd, rec);
}

/* The rows with a value of a column of a granule whose record does not start with a granule header: its chunk table alone is sound */
static void
run_nonnull_bad_header(void *arg)
{
	SiftPart   *p = make_part(1, BLCKSZ, false);
	char	   *rec = palloc0(BLCKSZ);
	SiftGranuleHeader *h = (SiftGranuleHeader *) rec;
	SiftGranuleDesc gd = {.data_len = BLCKSZ,.nrows = 16};
	uint16		out[16];

	(void) arg;
	h->chunks[1] = (SiftChunkRef) {.off = offsetof(SiftGranuleHeader, chunks) + 2 * sizeof(SiftChunkRef),.len = 8,.flags = SIFT_CHUNK_ALL_VALID};
	p->hdr.flags |= SIFT_PART_FLAG_INLINE_STREAM;
	p->inline_payload = rec;
	p->inline_len = BLCKSZ;
	(void) sift_part_read_nonnull_rows(&fake_rel, p, &gd, 0, out, lengthof(out));
}

/* The versions of a granule that lie past the version section of its part */
static void
run_vers_past_section(void *arg)
{
	SiftPart   *p = make_part(2, BLCKSZ, false);
	SiftSecDirEntry *secs = palloc0(2 * sizeof(SiftSecDirEntry));
	SiftGranuleDesc dir[2] = {{.nrows = 100}, {.nrows = 100}};

	(void) arg;
	secs[0] = p->secdir[0];
	secs[1] = (SiftSecDirEntry) {.tag = SEC_VERS,.off = 0,.len = 150 * sizeof(SiftRowVer)};
	p->secdir = secs;
	p->hdr.nsec = 2;
	p->aux = palloc0(sizeof(PartAux));
	p->aux->cx = CurrentMemoryContext;
	(void) sift_part_read_vers(&fake_rel, p, dir, 1);
}

int
main(void)
{
	strlcpy(fake_class.relname.data, "items_col", NAMEDATALEN);
	SIFT_CHECKF(pgshim_try(run_batch_split, NULL), "sift_lazy_granule_open_batch splits past 64 MiB: %s", pgshim_errmsg);
	pgshim_reset();
	SIFT_CHECKF(pgshim_try(run_batch_wide_wrap, NULL), "sift_lazy_granule_open_batch handles >1 GiB granules without uint32 wrap: %s", pgshim_errmsg);
	pgshim_reset();
	SIFT_CHECKF(pgshim_try(run_str_dict_over_256mb, NULL), "read_str_dict handles >256 MiB entry without 1 GiB palloc crash: %s", pgshim_errmsg);
	pgshim_reset();
	SIFT_CHECKF(pgshim_try(run_read_section_huge, NULL), "sift_part_read_section handles >1 GiB section: %s", pgshim_errmsg);
	pgshim_reset();
	SIFT_CHECKF(pgshim_try(run_granule_assemble_huge, NULL), "sift_granule_assemble_buf handles >=1 GiB granule: %s", pgshim_errmsg);
	pgshim_reset();
	SIFT_CHECKF(pgshim_try(run_zones_size_and_alloc, NULL), "SEC_ZONES handles 64-bit nc * ng and >1 GiB alloc: %s", pgshim_errmsg);
	pgshim_reset();
	SIFT_CHECKF(pgshim_try(run_nonnull_compressed, NULL), "a compressed chunk is not measured by its uncompressed validity: %s", pgshim_errmsg);
	pgshim_reset();
	SIFT_CHECKF(!pgshim_try(run_row_elems_past_granule, NULL) && strstr(pgshim_errmsg, "past the 8192 of a granule") != NULL,
				"a chunk of more elements than a granule holds is refused: %s", pgshim_errmsg);
	pgshim_reset();
	SIFT_CHECKF(!pgshim_try(run_wide_str_past_granule, NULL) && strstr(pgshim_errmsg, "past the 8192 of a granule") != NULL,
				"a wide string chunk of more values than a granule holds is refused: %s", pgshim_errmsg);
	pgshim_reset();
	SIFT_CHECKF(pgshim_try(run_wide_threshold, NULL), "the wide string threshold: %s", pgshim_errmsg);
	pgshim_reset();
	SIFT_CHECKF(pgshim_try(run_tids_head_none, NULL), "a _tid chunk asked for no rows: %s", pgshim_errmsg);
	pgshim_reset();
	SIFT_CHECKF(pgshim_try(run_elems_lengths_read, NULL), "a read of elements takes their lengths: %s", pgshim_errmsg);
	pgshim_reset();
	SIFT_CHECKF(!pgshim_try(run_str_dict_count_wrap, NULL) && strstr(pgshim_errloc, " read_str_dict") != NULL,
				"a dictionary chunk whose count wraps is refused: %s at %s", pgshim_errmsg, pgshim_errloc);
	pgshim_reset();
	SIFT_CHECKF(!pgshim_try(run_granule_offset_wrap, NULL) && strstr(pgshim_errloc, " sift_part_read_granule_into") != NULL,
				"a granule whose offset wraps past its section is refused: %s at %s", pgshim_errmsg, pgshim_errloc);
	pgshim_reset();
	SIFT_CHECKF(!pgshim_try(run_nonnull_bad_header, NULL) && strstr(pgshim_errloc, " sift_part_read_nonnull_rows") != NULL,
				"the rows of a granule without its header are refused: %s at %s", pgshim_errmsg, pgshim_errloc);
	pgshim_reset();
	SIFT_CHECKF(!pgshim_try(run_vers_past_section, NULL) && strstr(pgshim_errloc, " sift_part_read_vers") != NULL,
				"versions past their section are refused: %s at %s", pgshim_errmsg, pgshim_errloc);
	pgshim_reset();
	return sift_check_summary();
}
