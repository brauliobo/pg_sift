/*
 * test/unit/col/f2/f24_blocked_wide_rowpack.c - Format 2.4 Lane F24-C unit tests:
 *  1. 64 KiB independently compressed per-block-CRC32C sections (SEC_PREAGG, SEC_PREAGG_ROLLUP, SEC_DERIVED_LIST)
 *     + selective bounded decode + CRC fault injection + legacy unblocked read compatibility.
 *  2. Wide v3 stream directory CRC & footer header CRC + Wide 1/2 read compatibility.
 *  3. Row-Pack v2 header/col metadata CRC & per-block 4 B CRC32C + Row-Pack v1 read compatibility.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "port/pg_crc32c.h"

#include "col/f2/part/sec_comp.c"
#include "col/f2/part/read.c"
#include "col/f2/part/wide.c"
#include "table/f2/row/pack.c"

#include "test/common/check.h"
#include "test/common/pgshim.h"

volatile sig_atomic_t InterruptPending = false;
static char fake_stream[1024 * 1024];

void
ProcessInterrupts(void)
{
}

MemoryContext
GetMemoryChunkContext(void *pointer)
{
	return CurrentMemoryContext;
}



void
sift_tier_host_read(Relation rel, struct SiftTierRemote *remote, uint64 off, uint64 len, void *dst)
{
	memcpy(dst, fake_stream + off, len);
}

void
sift_tier_host_read_ranges(Relation rel, struct SiftTierRemote *remote, const SiftByteRange *ranges, int n, char *dst_base)
{
	for (int i = 0; i < n; i++)
		memcpy(dst_base + ranges[i].dst_off, fake_stream + ranges[i].off, ranges[i].len);
}

void
sift_ios_wide_note_stream(void)
{
}

const char *
sift_index_ident(Relation index)
{
	return "f24_test_rel";
}

void
sift_ios_wide_note_disk(uint64 bytes)
{
}

typedef struct ErrCall
{
	Relation	rel;
	const SiftPart *part;
	const SiftSecDirEntry *sec;
	SiftSecBlockDir *dir;
	SiftWidePart *wp;
	uint64		off;
	uint64		len;
	void	   *dst;
	uint32		id;
} ErrCall;

static void
call_blocked_dir(void *arg)
{
	ErrCall    *c = arg;

	(void) sift_part_blocked_dir_open(c->rel, c->part, c->sec, CurrentMemoryContext);
}

static bool
expect_error_blocked_dir(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec)
{
	ErrCall		c = {.rel = rel,.part = part,.sec = sec};

	return !pgshim_try(call_blocked_dir, &c);
}

static void
call_blocked_slice(void *arg)
{
	ErrCall    *c = arg;

	sift_part_blocked_read_slice(c->rel, c->part, c->sec, c->dir, c->off, c->len, c->dst);
}

static bool
expect_error_blocked_slice(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec,
						   SiftSecBlockDir *dir, uint64 off, uint64 len, void *dst)
{
	ErrCall		c = {.rel = rel,.part = part,.sec = sec,.dir = dir,.off = off,.len = len,.dst = dst};

	return !pgshim_try(call_blocked_slice, &c);
}

static void
call_wide_open(void *arg)
{
	ErrCall    *c = arg;

	(void) sift_wide_open(c->rel, c->part);
}

static bool
expect_error_wide_open(Relation rel, const SiftPart *part)
{
	ErrCall		c = {.rel = rel,.part = part};

	return !pgshim_try(call_wide_open, &c);
}

static void
call_wide_stream(void *arg)
{
	ErrCall    *c = arg;

	(void) wide_load_stream_dir(c->rel, c->part, c->wp, c->id);
}

static bool
expect_error_wide_stream(Relation rel, const SiftPart *part, SiftWidePart *wp, uint32 sid)
{
	ErrCall		c = {.rel = rel,.part = part,.wp = wp,.id = sid};

	return !pgshim_try(call_wide_stream, &c);
}

static void
call_rpack_read(void *arg)
{
	ErrCall    *c = arg;

	(void) sift_row_pack_read_block(c->rel, c->part, c->id);
}

static bool
expect_error_rpack_read(Relation rel, const SiftPart *part, uint32 blk)
{
	ErrCall		c = {.rel = rel,.part = part,.id = blk};

	return !pgshim_try(call_rpack_read, &c);
}

static void
fill_pattern_cb(void *arg, uint64 off, uint64 len, char *out)
{
	const char *base = arg;

	memcpy(out, base + off, (Size) len);
}

static void
test_blocked_sections(void)
{
	const uint64 raw_len = 300 * 1024;	/* 5 blocks of 64 KiB */
	const uint16 tags[3] = {SEC_PREAGG, SEC_PREAGG_ROLLUP, SEC_DERIVED_LIST};
	char	   *raw = palloc(raw_len);
	char		slice[4096];
	RelationData reld = {0};
	FormData_pg_class rd_rel = {0};

	reld.rd_rel = &rd_rel;
	strcpy(NameStr(rd_rel.relname), "f24_test_rel");

	for (uint64 i = 0; i < raw_len; i++)
		raw[i] = (char) ((i / 64 + (i % 19) * 3) & 0xFF);

	SIFT_CHECK(SIFT_F24_BLOCKED_SECTIONS == (UINT64CONST(1) << 38));
	SIFT_CHECK((SIFT_F24_BLOCKED_SECTIONS & (SIFT_F23_EXC_CLASS | SIFT_F23_BLOCK_SECTIONS)) == 0);
	SIFT_CHECK((SIFT_KNOWN_COMPAT_MASK & SIFT_F24_BLOCKED_SECTIONS) == SIFT_F24_BLOCKED_SECTIONS);

	for (int t = 0; t < 3; t++)
	{
		SiftSecInput sec_in = {.tag = tags[t],.data = raw,.len = raw_len};
		MemoryContext cx = sift_part_compress_sections(&sec_in, 1, true);
		SiftPart	part = {0};
		SiftSecDirEntry sdir = {0};
		SiftExtent	ext = {0, 1};
		SiftSecBlockHdr bh;
		uint64		full_len = 0;
		char	   *full;

		SIFT_CHECK(cx != NULL);
		SIFT_CHECK((sec_in.flags & SIFT_SEC_FLAG_BLOCKED) != 0);
		SIFT_CHECK((sec_in.flags & SIFT_SEC_FLAG_COMPRESSED) == 0);
		SIFT_CHECK(sec_in.len < raw_len);

		memcpy(&bh, sec_in.data, sizeof(bh));
		SIFT_CHECK(bh.magic == SIFT_SEC_BLK_MAGIC && bh.version == SIFT_SEC_BLK_VER);
		SIFT_CHECK(bh.block_size == SIFT_SEC_BLOCK_SIZE && bh.nblocks == 5 && bh.raw_len == raw_len);

		memcpy(fake_stream, sec_in.data, sec_in.len);
		sdir = (SiftSecDirEntry) {
			.tag = tags[t],
			.flags = sec_in.flags,
			.crc32c = sift_crc32c(sec_in.data, sec_in.len),
			.off = 0,
			.len = sec_in.len
		};
		part.hdr.nsec = 1;
		part.hdr.stream_bytes = sec_in.len;
		part.secdir = &sdir;
		part.extents = &ext;
		part.remote = (struct SiftTierRemote *) 1;

		/* Section length must open directory only, decoding 0 blocks */
		sift_blocked_sec_stats_reset();
		SIFT_CHECK(sift_part_section_length(&reld, &part, &sdir) == raw_len);
		SIFT_CHECK(sift_blocked_sec_stats()->blocks_decoded == 0);
		SIFT_CHECK(sift_blocked_sec_stats()->dir_opens == 1);

		/* Selective read in block 3 decodes ONLY block 3 (64 KiB << 300 KiB) */
		sift_part_read_section_bytes(&reld, &part, &sdir, 3 * SIFT_SEC_BLOCK_SIZE + 512, 256, slice);
		SIFT_CHECK(memcmp(slice, raw + 3 * SIFT_SEC_BLOCK_SIZE + 512, 256) == 0);
		SIFT_CHECK(sift_blocked_sec_stats()->blocks_decoded == 1);
		SIFT_CHECK(sift_blocked_sec_stats()->bytes_decoded == SIFT_SEC_BLOCK_SIZE);

		/* Second read in block 3 hits 1-block cache */
		sift_part_read_section_bytes(&reld, &part, &sdir, 3 * SIFT_SEC_BLOCK_SIZE + 1024, 128, slice);
		SIFT_CHECK(memcmp(slice, raw + 3 * SIFT_SEC_BLOCK_SIZE + 1024, 128) == 0);
		SIFT_CHECK(sift_blocked_sec_stats()->blocks_decoded == 1);
		SIFT_CHECK(sift_blocked_sec_stats()->cache_hits == 1);

		/* Cross-block read spanning block 1 and block 2 decodes 2 blocks */
		sift_part_read_section_bytes(&reld, &part, &sdir, 2 * SIFT_SEC_BLOCK_SIZE - 100, 200, slice);
		SIFT_CHECK(memcmp(slice, raw + 2 * SIFT_SEC_BLOCK_SIZE - 100, 200) == 0);
		SIFT_CHECK(sift_blocked_sec_stats()->blocks_decoded == 3);

		/* Check passes on valid blocked section */
		sift_part_check_blocked_section(&reld, &part, &sdir);

		/* Full section read matches bit-for-bit */
		full = sift_part_read_section(&reld, &part, tags[t], &full_len);
		SIFT_CHECK(full_len == raw_len && memcmp(full, raw, raw_len) == 0);
		pfree(full);

		/* Fault injection: corrupt block 2 payload -> block 0 still reads, block 2 rejects */
		{
			SiftSecBlockDir *dir = sift_part_blocked_dir_open(&reld, &part, &sdir, CurrentMemoryContext);
			const uint64 b2_mid = dir->descs[2].off + dir->descs[2].comp_len / 2;

			fake_stream[b2_mid] ^= 0x5A;
			sift_part_blocked_read_slice(&reld, &part, &sdir, dir, 0, 64, slice);
			SIFT_CHECK(memcmp(slice, raw, 64) == 0);
			SIFT_CHECK(expect_error_blocked_slice(&reld, &part, &sdir, dir, 2 * SIFT_SEC_BLOCK_SIZE, 64, slice));
			fake_stream[b2_mid] ^= 0x5A;
			pfree(dir);
		}

		/* Fault injection: corrupt directory entry -> dir open rejects */
		fake_stream[sizeof(SiftSecBlockHdr) + offsetof(SiftSecBlockDesc, flags)] ^= 0x5A;
		SIFT_CHECK(expect_error_blocked_dir(&reld, &part, &sdir));
		fake_stream[sizeof(SiftSecBlockHdr) + offsetof(SiftSecBlockDesc, flags)] ^= 0x5A;

		MemoryContextDelete(cx);
	}

	/* Legacy unblocked Format 2.1-2.3 compatibility */
	{
		SiftSecInput sec_in = {.tag = SEC_PREAGG,.data = raw,.len = raw_len};
		MemoryContext cx = sift_part_compress_sections(&sec_in, 1, false);
		SiftPart	part = {0};
		SiftSecDirEntry sdir = {0};
		SiftExtent	ext = {0, 1};

		SIFT_CHECK(cx != NULL);
		SIFT_CHECK((sec_in.flags & SIFT_SEC_FLAG_COMPRESSED) != 0);
		SIFT_CHECK((sec_in.flags & SIFT_SEC_FLAG_BLOCKED) == 0);
		memcpy(fake_stream, sec_in.data, sec_in.len);
		sdir = (SiftSecDirEntry) {.tag = SEC_PREAGG,.flags = sec_in.flags,.crc32c = sift_crc32c(sec_in.data, sec_in.len),.off = 0,.len = sec_in.len};
		part.hdr.nsec = 1;
		part.hdr.stream_bytes = sec_in.len;
		part.secdir = &sdir;
		part.extents = &ext;
		part.remote = (struct SiftTierRemote *) 1;
		sift_part_read_section_bytes(&reld, &part, &sdir, 12345, 512, slice);
		SIFT_CHECK(memcmp(slice, raw + 12345, 512) == 0);
		MemoryContextDelete(cx);
	}

	/* Streaming .fill SEC_LOOKUP_DEPS > 4 MiB compresses via blocked Zstd/LZ4 */
	{
		const uint64 big_len = (UINT64CONST(4) << 20) + 12345;
		char	   *big = palloc(big_len);
		SiftSecInput sec_in = {
			.tag = SEC_LOOKUP_DEPS,
			.len = big_len,
			.fill = fill_pattern_cb,
			.fill_arg = big
		};
		MemoryContext cx;
		SiftPart	part = {0};
		SiftSecDirEntry sdir = {0};
		SiftExtent	ext = {0, 1};
		uint64		full_len = 0;
		char	   *full;

		for (uint64 i = 0; i < big_len; i++)
			big[i] = (char) (((i / 128) + (i % 31) * 7) & 0xFF);

		cx = sift_part_compress_sections(&sec_in, 1, true);
		SIFT_CHECK(cx != NULL);
		SIFT_CHECK((sec_in.flags & SIFT_SEC_FLAG_BLOCKED) != 0);
		SIFT_CHECK((sec_in.flags & SIFT_SEC_FLAG_COMPRESSED) == 0);
		SIFT_CHECK(sec_in.fill == NULL);
		SIFT_CHECK(sec_in.len < sizeof(fake_stream));
		SIFT_CHECK(sec_in.len * 4 < big_len);

		memcpy(fake_stream, sec_in.data, sec_in.len);
		sdir = (SiftSecDirEntry) {
			.tag = SEC_LOOKUP_DEPS,
			.flags = sec_in.flags,
			.crc32c = sift_crc32c(sec_in.data, sec_in.len),
			.off = 0,
			.len = sec_in.len
		};
		part.hdr.nsec = 1;
		part.hdr.stream_bytes = sec_in.len;
		part.secdir = &sdir;
		part.extents = &ext;
		part.remote = (struct SiftTierRemote *) 1;

		SIFT_CHECK(sift_part_section_length(&reld, &part, &sdir) == big_len);
		sift_part_read_section_bytes(&reld, &part, &sdir, (UINT64CONST(4) << 20) - 64, 256, slice);
		SIFT_CHECK(memcmp(slice, big + (UINT64CONST(4) << 20) - 64, 256) == 0);
		sift_part_check_blocked_section(&reld, &part, &sdir);
		full = sift_part_read_section(&reld, &part, SEC_LOOKUP_DEPS, &full_len);
		SIFT_CHECK(full_len == big_len && memcmp(full, big, big_len) == 0);
		pfree(full);
		MemoryContextDelete(cx);
		pfree(big);
	}

	/* In-memory SEC_LOOKUP_DEPS > 64 KiB compresses as one frame (full-section readers) */
	{
		SiftSecInput sec_in = {.tag = SEC_LOOKUP_DEPS,.data = raw,.len = raw_len};
		MemoryContext cx = sift_part_compress_sections(&sec_in, 1, true);
		SiftPart	part = {0};
		SiftSecDirEntry sdir = {0};
		SiftExtent	ext = {0, 1};
		uint64		full_len = 0;
		char	   *full;

		SIFT_CHECK(cx != NULL);
		SIFT_CHECK((sec_in.flags & SIFT_SEC_FLAG_COMPRESSED) != 0);
		SIFT_CHECK((sec_in.flags & SIFT_SEC_FLAG_BLOCKED) == 0);
		memcpy(fake_stream, sec_in.data, sec_in.len);
		sdir = (SiftSecDirEntry) {.tag = SEC_LOOKUP_DEPS,.flags = sec_in.flags,.crc32c = sift_crc32c(sec_in.data, sec_in.len),.off = 0,.len = sec_in.len};
		part.hdr.nsec = 1;
		part.hdr.stream_bytes = sec_in.len;
		part.secdir = &sdir;
		part.extents = &ext;
		part.remote = (struct SiftTierRemote *) 1;
		full = sift_part_read_section(&reld, &part, SEC_LOOKUP_DEPS, &full_len);
		SIFT_CHECK(full_len == raw_len && memcmp(full, raw, raw_len) == 0);
		pfree(full);
		MemoryContextDelete(cx);
	}

	pfree(raw);
}

static void
test_wide_v3_and_compat(void)
{
	RelationData reld = {0};
	FormData_pg_class rd_rel = {0};
	const uint16 versions[3] = {SIFT_WIDE_FORMAT_VER_1, SIFT_WIDE_FORMAT_VER_V2, SIFT_WIDE_FORMAT_VER};

	reld.rd_rel = &rd_rel;
	strcpy(NameStr(rd_rel.relname), "f24_wide_rel");

	for (int vi = 0; vi < 3; vi++)
	{
		const uint16 ver = versions[vi];
		char		payload[256] = {0};
		SiftWideStreamHdr sh = {
			.magic = SIFT_WIDE_STREAM_MAGIC,
			.version = ver,
			.stream_id = SIFT_WIDE_STREAM_HDR,
			.block_size = SIFT_WIDE_BLOCK_SIZE,
			.nblocks = 1,
			.raw_bytes = 16,
			.disk_bytes = sizeof(SiftWideStreamHdr) + sizeof(SiftWideBlockDesc) + 16
		};
		SiftWideBlockDesc bd = {
			.file_off = sizeof(SiftWideStreamHdr) + sizeof(SiftWideBlockDesc),
			.comp_len = 16,
			.raw_len = 16,
			.crc32c = sift_crc32c("0123456789abcdef", 16),
			.alg = SIFT_CC_ALG_NONE,
			.flags = 0
		};
		SiftWideStreamLoc slocs[2] = {
			{.phys_off = 0,.phys_len = sh.disk_bytes},
			{.phys_off = sh.disk_bytes,.phys_len = 0}
		};
		WideIdxHdr	ih = {
			.magic = SIFT_WIDE_IDX_MAGIC,
			.version = ver,
			.ngranules = 0,
			.nstreams = 1
		};
		SiftWideMeta wm = {
			.magic = SIFT_WIDE_META_MAGIC,
			.version = ver,
			.nstreams = 1,
			.ngranules = 0,
			.block_size = SIFT_WIDE_BLOCK_SIZE,
			.idx_phys_off = sh.disk_bytes,
			.idx_phys_len = sizeof(WideIdxHdr) + sizeof(slocs),
			.phys_bytes = sh.disk_bytes + sizeof(WideIdxHdr) + sizeof(slocs)
		};
		SiftPart	part = {0};
		SiftSecDirEntry sdir = {.tag = SEC_WIDE_STREAMS,.flags = SIFT_SEC_FLAG_INLINE,.off = 0,.len = sizeof(wm)};
		SiftExtent	ext = {0, 1};
		uint64		pstart = 0;
		SiftPartReadPage rpage = {0};
		pg_crc32c	crc;
		SiftWidePart *wp;

		INIT_CRC32C(crc);
		COMP_CRC32C(crc, &sh, sizeof(sh));
		if (ver >= SIFT_WIDE_FORMAT_VER)
			COMP_CRC32C(crc, &bd, sizeof(bd));
		FIN_CRC32C(crc);
		sh.crc32c = crc;

		INIT_CRC32C(crc);
		if (ver >= SIFT_WIDE_FORMAT_VER)
			COMP_CRC32C(crc, &ih, sizeof(ih));
		COMP_CRC32C(crc, slocs, sizeof(slocs));
		FIN_CRC32C(crc);
		ih.crc32c = crc;

		wm.crc32c = sift_crc32c(&wm, sizeof(wm));

		memcpy(rpage.data, &sh, sizeof(sh));
		memcpy(rpage.data + sizeof(sh), &bd, sizeof(bd));
		memcpy(rpage.data + sizeof(sh) + sizeof(bd), "0123456789abcdef", 16);
		memcpy(rpage.data + wm.idx_phys_off, &ih, sizeof(ih));
		memcpy(rpage.data + wm.idx_phys_off + sizeof(ih), slocs, sizeof(slocs));

		memcpy(payload, &wm, sizeof(wm));
		part.hdr.nsec = 1;
		part.hdr.total_extents = 1;
		part.hdr.flags = SIFT_PART_FLAG_INLINE_STREAM;
		part.inline_payload = payload;
		part.inline_len = sizeof(wm);
		part.secdir = &sdir;
		part.extents = &ext;
		part.pagestart = &pstart;
		rpage.part = &part;
		rpage.block = 0;
		part.read_page = &rpage;

		/* Valid 1/2/3 open + stream dir load must succeed */
		wp = sift_wide_open(&reld, &part);
		SIFT_CHECK(wp != NULL);
		SIFT_CHECK(wide_load_stream_dir(&reld, &part, wp, SIFT_WIDE_STREAM_HDR) != NULL);

		if (ver == SIFT_WIDE_FORMAT_VER)
		{
			/* Flip WideIdxHdr.pad -> Wide v3 footer CRC must reject */
			rpage.data[wm.idx_phys_off + offsetof(WideIdxHdr, pad)] ^= 0x5A;
			SIFT_CHECK(expect_error_wide_open(&reld, &part));
			rpage.data[wm.idx_phys_off + offsetof(WideIdxHdr, pad)] ^= 0x5A;

			/* Flip SiftWideBlockDesc.flags -> Wide v3 stream CRC must reject */
			wp = sift_wide_open(&reld, &part);
			rpage.data[sizeof(sh) + offsetof(SiftWideBlockDesc, flags)] ^= 0x5A;
			SIFT_CHECK(expect_error_wide_stream(&reld, &part, wp, SIFT_WIDE_STREAM_HDR));
			rpage.data[sizeof(sh) + offsetof(SiftWideBlockDesc, flags)] ^= 0x5A;
		}
	}
}

static void
test_rowpack_v2_and_legacy_compat(void)
{
	enum { N = 130 };
	static uint64 tid[N];
	static int64 v[N];
	SiftColIn	col = {.kind = SIFT_CELL_INT,.i = v};
	SiftRows	rows = {.nrows = N,.ncols = 1,.tid = tid,.cols = &col};
	StringInfoData out;
	RelationData reld = {0};
	FormData_pg_class rd_rel = {0};
	SiftPart	part = {0};
	SiftSecDirEntry sdir = {0};
	SiftExtent	ext = {0, 1};

	reld.rd_rel = &rd_rel;
	strcpy(NameStr(rd_rel.relname), "f24_rpack_rel");

	for (int r = 0; r < N; r++)
	{
		tid[r] = ((uint64) (r + 1) << 16) | 1;
		v[r] = r * 11;
	}
	initStringInfo(&out);
	SIFT_CHECK(sift_row_pack_build(&rows, UINT64_C(1) << 30, &out));

	memcpy(fake_stream, out.data, out.len);
	sdir = (SiftSecDirEntry) {.tag = SEC_ROW_PACK,.flags = 0,.off = 0,.len = out.len};
	part.hdr.nsec = 1;
	part.hdr.ncols = 1;
	part.hdr.nrows = N;
	part.hdr.stream_bytes = out.len;
	part.secdir = &sdir;
	part.extents = &ext;
	part.remote = (struct SiftTierRemote *) 1;

	/* Valid v2 check passes */
	sift_row_pack_check(&reld, &part, N);

	/* Corrupt SiftRowPackCol.pad16 -> v2 header/col metadata CRC rejects */
	fake_stream[sizeof(SiftRowPackHdr) + offsetof(SiftRowPackCol, pad16)] ^= 0x5A;
	SIFT_CHECK(expect_error_rpack_read(&reld, &part, 0));
	fake_stream[sizeof(SiftRowPackHdr) + offsetof(SiftRowPackCol, pad16)] ^= 0x5A;

	/* Corrupt block 0 payload -> v2 per-block CRC rejects while block 1 still reads */
	{
		SiftRowPackHdr rh;
		SiftRowPackBlockEntryV2 ev2;
		uint64		b0_off;

		memcpy(&rh, fake_stream, sizeof(rh));
		memcpy(&ev2, fake_stream + rh.dir_off, sizeof(ev2));
		b0_off = rh.data_off + (uint64) ev2.base.off_qwords * 8 + ev2.base.comp_len / 2;
		fake_stream[b0_off] ^= 0x5A;
		SIFT_CHECK(expect_error_rpack_read(&reld, &part, 0));
		pfree(sift_row_pack_read_block(&reld, &part, 1));
		fake_stream[b0_off] ^= 0x5A;
	}

	/* Legacy Row-Pack v1 read compatibility */
	{
		StringInfoData v1;
		SiftRowPackHdr hdr = {SIFT_ROW_PACK_MAGIC, SIFT_ROW_PACK_VER_1, 0, 1, SIFT_ROW_PACK_ROWS, 1, 1,
			sizeof(SiftRowPackHdr) + sizeof(SiftRowPackCol), 0};
		SiftRowPackCol pc = {.kind = SIFT_CELL_INT,.width = 8,.base = 0};
		SiftRowPackBlockEntry e = {.off_qwords = 0,.nrows = 1,.codec_flags = SIFT_RPACK_CODEC_RAW};
		uint32		roff[2] = {8, 8 + 8 + 1 + 2 + 8};
		uint64		rtid = 42;
		uint8		nbm = 0;
		uint16		fbytes = 8;
		uint64		rval = 999;
		SiftRowPackBlk *b;
		SiftRowPackRow *rr;
		SiftF2Cell	cell;

		e.raw_len = e.comp_len = sizeof(roff) + 8 + 1 + 2 + 8;
		hdr.data_off = hdr.dir_off + sizeof(e);
		initStringInfo(&v1);
		appendBinaryStringInfo(&v1, (const char *) &hdr, sizeof(hdr));
		appendBinaryStringInfo(&v1, (const char *) &pc, sizeof(pc));
		appendBinaryStringInfo(&v1, (const char *) &e, sizeof(e));
		appendBinaryStringInfo(&v1, (const char *) roff, sizeof(roff));
		appendBinaryStringInfo(&v1, (const char *) &rtid, sizeof(rtid));
		appendBinaryStringInfo(&v1, (const char *) &nbm, sizeof(nbm));
		appendBinaryStringInfo(&v1, (const char *) &fbytes, sizeof(fbytes));
		appendBinaryStringInfo(&v1, (const char *) &rval, sizeof(rval));

		memcpy(fake_stream, v1.data, v1.len);
		sdir.len = v1.len;
		part.hdr.stream_bytes = v1.len;
		part.hdr.nrows = 1;
		b = sift_row_pack_read_block(&reld, &part, 0);
		SIFT_CHECK(sift_row_pack_holds(b, 0, 42));
		rr = sift_row_pack_row(b, 0);
		SIFT_CHECK(sift_row_pack_cell(rr, 0, &cell) == SIFT_RPACK_VALUE && cell.i == 999);
		pfree(rr);
		pfree(b);
		pfree(v1.data);
	}
	pfree(out.data);
}

int
main(void)
{
	test_blocked_sections();
	test_wide_v3_and_compat();
	test_rowpack_v2_and_legacy_compat();
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
Buffer sift_blk_read(Relation rel, BlockNumber blk, int lockmode) { pgshim_unreached("sift_blk_read"); }
void sift_ios_begin_range(SiftExtentReadStream *ios, Relation rel, const SiftExtent *extents, const uint64 *pagestart, uint32 nextents, uint64 first_lpage, uint64 end_lpage, SiftPageType expect_type, uint64 expect_gen, uint32 expect_part_id, SiftIoMode mode) { pgshim_unreached("sift_ios_begin_range"); }
void sift_ios_end(SiftExtentReadStream *ios) { pgshim_unreached("sift_ios_end"); }
Buffer sift_ios_next(SiftExtentReadStream *ios, SiftIoBufMeta *meta) { pgshim_unreached("sift_ios_next"); }
void sift_ios_wide_read_block(const SiftBlockCacheKey *key, uint32 slice_off, uint32 slice_len, char *dst, SiftBlockLoadFn loader, void *loader_arg) { pgshim_unreached("sift_ios_wide_read_block"); }
void sift_page_expect(Relation rel, Page page, BlockNumber blk, SiftPageType type, uint64 gen, uint32 part_id) { pgshim_unreached("sift_page_expect"); }
