/*
 * col/f2/scope/prebuilt.c - the validation of the summaries of a concurrent build. The first pass writes them over its parts as SIFT_SCOPEREF_PREBUILT, which no read opens, keeping the
 * pairs it read (SEC_SCOPE_MEMBER_KEYS): its journals vouch for no edit made before they were validated. The validation pass compares those pairs with the ones it reads (sift_spm_diff)
 * and the parts with the manifest: nothing changed rewrites ONLY hot_hdr with the new stamps/epoch and stream-copies every compressed chunk verbatim (0 decompression, 0 recompression);
 * added parts and changed members are patched in one pass.
 */
#include "postgres.h"

#include "port/pg_crc32c.h"
#include "storage/bufmgr.h"

#include "col/compress.h"
#include "core/shm/dsmreg.h"
#include "col/f2/scope/scope.h"
#include "col/scope/scope.h"
#include "core/f2/meta.h"
#include "core/page_io.h"
#include "core/xlog.h"
#ifdef SIFT_TESTING
#include "funcapi.h"
#endif

#include "col/f2/scope/build_int.h"
#include "col/f2/scope/dims.h"
#include "col/f2/scope/list_meas.h"
#include "col/f2/scope/map_meas.h"
#include "col/f2/scope/mem.h"
#include "core/sql/sql.h"

/* A prebuilt summary the validation can patch: of the schema and measures of now, with the pairs it was built from kept once each, as an uncoded member reads them */
static SiftScopePairMap *
patchable(const SiftF2Store *store, SiftF2ScopeCfg *cfg, const SiftScopeMeta *old)
{
	if (old->hdr.schema_hash != store->schema->hash || !sift_f2s_base_bins_match(cfg, old) ||
		!sift_f2s_map_cuts_match(cfg, &old->map_meas) || !sift_f2s_lists_buckets_match(store, cfg, old) ||
		!sift_f2s_maps_of(cfg, store, old) ||
		!sift_f2s_lists_of(cfg, store, old) || sift_f2s_stored_measures(cfg, old) != cfg->shape.nmeas ||
		((old->hdr.flags & SIFT_SMETA_DSETS) != 0) != (cfg->shape.ndsets > 0) ||
		(cfg->shape.ndsets >= 2 ? cfg->dset_filter_meas : -1) != sift_scope_dset_filter_meas(old) ||
		(old->hdr.flags & (SIFT_SMETA_CODED_MEM | SIFT_SMETA_MULTISET)))
		return NULL;
	return sift_scope_member_pairmap(old);
}

bool
sift_f2_scope_prebuildable(Relation rel)
{
	SiftF2Store *store = sift_f2_store_open(rel);
	const int	nscope = sift_f2s_nscopes(store);

	for (int s = 0; s < nscope; s++)
	{
		SiftF2ScopeCfg cfg;

		if (!sift_f2s_supported(rel, store, s))
			continue;
		sift_f2s_cfg(rel, store, s, &cfg);
		if (!sift_f2s_mem_leaf(&store->schema->cols[cfg.member_leaf]) &&
			!sift_scope_pairs_multiset(rel, cfg.spec))
			return true;
	}
	return false;
}

typedef struct FlipSpan
{
	uint64		dst_off;
	uint64		src_off;
	uint64		len;
} FlipSpan;

typedef struct FastFlipCtx
{
	const ScopeChunkReader *r;
	const char *meta;			/* bytes [0, meta_len) of the section */
	uint64		meta_len;
	const char *hot;			/* then the packed hot header, kept apart so that neither passes MaxAllocSize */
	uint64		hot_len;
	const FlipSpan *spans;
	int			nspans;
	int			cur;
} FastFlipCtx;

#ifdef SIFT_TESTING
static struct
{
	int64		flips;
	int64		spans_copied;
	int64		bytes_copied;
} fast_flip_stats;

PG_FUNCTION_INFO_V1(sift_test_f2_fast_flip_stats);

Datum
sift_test_f2_fast_flip_stats(PG_FUNCTION_ARGS)
{
	bool		reset = PG_GETARG_BOOL(0);
	Datum		v[3];
	bool		n[3] = {false};

	v[0] = Int64GetDatum(fast_flip_stats.flips);
	v[1] = Int64GetDatum(fast_flip_stats.spans_copied);
	v[2] = Int64GetDatum(fast_flip_stats.bytes_copied);
	if (reset)
		memset(&fast_flip_stats, 0, sizeof(fast_flip_stats));
	PG_RETURN_DATUM(sift_result_row(fcinfo, v, n));
}
#endif

static void
fast_flip_fill(void *arg, uint64 off, uint64 len, char *out)
{
	FastFlipCtx *ctx = arg;

	while (len > 0)
	{
		if (off < ctx->meta_len + ctx->hot_len)
		{
			const bool	in_meta = off < ctx->meta_len;
			const uint64 take = Min(len, (in_meta ? ctx->meta_len : ctx->meta_len + ctx->hot_len) - off);

			memcpy(out, in_meta ? ctx->meta + off : ctx->hot + (off - ctx->meta_len), (Size) take);
			off += take;
			out += take;
			len -= take;
			continue;
		}
		if (ctx->cur > 0 && ctx->spans[ctx->cur - 1].dst_off + ctx->spans[ctx->cur - 1].len > off)
			ctx->cur = 0;
		while (ctx->cur < ctx->nspans && ctx->spans[ctx->cur].dst_off + ctx->spans[ctx->cur].len <= off)
			ctx->cur++;
		SIFT_INVARIANT(ctx->cur < ctx->nspans, "scope fast_flip: offset %llu past stream end", (unsigned long long) off);
		if (off < ctx->spans[ctx->cur].dst_off)
		{
			uint64		pad = Min(len, ctx->spans[ctx->cur].dst_off - off);

			memset(out, 0, (Size) pad);
			off += pad;
			out += pad;
			len -= pad;
		}
		else
		{
			const FlipSpan *s = &ctx->spans[ctx->cur];
			uint64		take = Min(len, s->dst_off + s->len - off);

			sift_part_read_section_bytes(ctx->r->rel, ctx->r->part, ctx->r->sec,
										 s->src_off + (off - s->dst_off), take, out);
			off += take;
			out += take;
			len -= take;
		}
	}
}

static uint64
place_verbatim(uint64 *pos, uint64 src_off, uint64 len, bool align_page, FlipSpan *spans, int *nspans)
{
	uint64		placed;

	if (len == 0)
		return *pos;
	if (align_page && SIFT_PAYLOAD_PAGES(len) == 1 &&
		SIFT_PAYLOAD_PAGE(*pos + len - 1) != SIFT_PAYLOAD_PAGE(*pos))
		*pos = SIFT_PAYLOAD_BYTES(SIFT_PAYLOAD_PAGE(*pos) + 1);
	placed = *pos;
	spans[(*nspans)++] = (FlipSpan) {.dst_off = placed,.src_off = src_off,.len = len};
	*pos += len;
	return placed;
}

#define SIFT_CRC32C_POLY UINT32_C(0x82F63B78)

static uint32
gf2_matrix_times(const uint32 *mat, uint32 vec)
{
	uint32		sum = 0;

	while (vec != 0)
	{
		if (vec & 1U)
			sum ^= *mat;
		vec >>= 1;
		mat++;
	}
	return sum;
}

static void
gf2_matrix_square(uint32 *square, const uint32 *mat)
{
	for (int i = 0; i < 32; i++)
		square[i] = gf2_matrix_times(mat, mat[i]);
}

/* Shift a CRC32C difference across len trailing zero bytes in O(log len) over GF(2). */
static uint32
crc32c_shift_zeros(uint32 delta, uint64 len)
{
	uint32		even[32];
	uint32		odd[32];
	uint32		row = 1U;

	if (delta == 0 || len == 0)
		return delta;
	odd[0] = SIFT_CRC32C_POLY;
	for (int i = 1; i < 32; i++)
	{
		odd[i] = row;
		row <<= 1;
	}
	gf2_matrix_square(even, odd);	/* 2 bits */
	gf2_matrix_square(odd, even);	/* 4 bits */
	for (;;)
	{
		gf2_matrix_square(even, odd);	/* 8 bits = 1 byte on first iter */
		if (len & 1U)
			delta = gf2_matrix_times(even, delta);
		len >>= 1;
		if (len == 0)
			break;
		gf2_matrix_square(odd, even);
		if (len & 1U)
			delta = gf2_matrix_times(odd, delta);
		len >>= 1;
		if (len == 0)
			break;
	}
	return delta;
}

static uint64
hot_hdr_slot_end(const ScopeChunkReader *r)
{
	uint64		end = r->sec->len;

	if (r->hdr.cold_stream_off < end)
		end = r->hdr.cold_stream_off;
	for (uint16 c = 0; c < r->hdr.nchunks; c++)
	{
		if (r->chunks[c].hot_len > 0 && r->chunks[c].hot_off < end)
			end = r->chunks[c].hot_off;
		if (r->chunks[c].cold_len > 0 && r->chunks[c].cold_off < end)
			end = r->chunks[c].cold_off;
	}
	if (r->hdr.reserved[1] > 0 && r->hdr.reserved[0] < end)
		end = r->hdr.reserved[0];
	if (r->em_len > 0 && r->em_off < end)
		end = r->em_off;
	if (r->dict_len > 0 && r->dict_off < end)
		end = r->dict_off;
	if (r->dset_stream.blob_len > 0 && r->dset_stream.blob_off < end)
		end = r->dset_stream.blob_off;
	if (r->lazy_groups.blob_len > 0 && r->lazy_groups.blob_off < end)
		end = r->lazy_groups.blob_off;
	if (r->opt_dir.blob_len > 0 && r->opt_dir.blob_off < end)
		end = r->opt_dir.blob_off;
	return end;
}

/* sift.test_dsm_fail names scope_flip: the flip fails with a page of its record locked */
static void
flip_fault(void)
{
#ifdef SIFT_TESTING
	if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "scope_flip") != NULL)
		ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("sift test: the in-place flip of a prebuilt summary fails with a page locked (scope_flip)")));	/* check-errors: allow */
#endif
}

/* The working copy of blk in x: the buffer is locked and registered the first time a patch asks for it */
static Page
flip_page(SiftXlog *x, Relation rel, BlockNumber blk, Page *orig)
{
	for (int i = 0; i < x->n; i++)
		if (BufferGetBlockNumber(x->buf[i]) == blk)
		{
			*orig = BufferGetPage(x->buf[i]);
			return x->page[i];
		}
	{
		Page		work = sift_xlog_register(x, sift_blk_read(rel, blk, BUFFER_LOCK_EXCLUSIVE), 0);

		*orig = BufferGetPage(x->buf[x->n - 1]);
		flip_fault();
		return work;
	}
}

/* The payload pages [stream_off, stream_off + n) spans */
static uint64
stream_pages(uint64 stream_off, uint64 n, uint64 *first)
{
	*first = SIFT_PAYLOAD_PAGE(stream_off);
	return n == 0 ? 0 : SIFT_PAYLOAD_PAGE(stream_off + n - 1) - *first + 1;
}

/*
 * The in-place overwrite of [stream_off, stream_off + len + zero_tail) on a PREBUILT data-stream part (unreferenced by any active reader), into the record x: the exact CRC32C
 * delta of the range
 */
static uint32
patch_stream_range(SiftXlog *x, Relation rel, const SiftPart *part, uint64 stream_off, const char *data, uint64 len, uint64 zero_tail)
{
	uint64		total = len + zero_tail;
	uint64		off = stream_off;
	uint64		done = 0;
	pg_crc32c	old_crc,
				new_crc;

	if (total == 0)
		return 0;
	INIT_CRC32C(old_crc);
	INIT_CRC32C(new_crc);
	while (done < total)
	{
		uint64		in_page = SIFT_PAYLOAD_OFF(off);
		uint64		take = Min(total - done, SIFT_PAGE_PAYLOAD - in_page);
		BlockNumber blk = sift_part_page_block(part, SIFT_PAYLOAD_PAGE(off));
		Page		orig,
					work = flip_page(x, rel, blk, &orig);
		char	   *dst;

		sift_page_expect(rel, orig, blk, SIFT_PT_DATA, part->hdr.part_gen, part->hdr.part_id);
		if (in_page + take > SiftPageGetUsed(orig))
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Block %u: in-place scope patch [%llu, %llu) exceeds used %u.",
							 blk, (unsigned long long) in_page, (unsigned long long) (in_page + take), SiftPageGetUsed(orig));
		dst = SiftPageGetData(work) + in_page;
		COMP_CRC32C(old_crc, SiftPageGetData(orig) + in_page, (Size) take);
		if (done < len)
		{
			uint64		copy = Min(take, len - done);

			memcpy(dst, data + done, (Size) copy);
			if (copy < take)
				memset(dst + copy, 0, (Size) (take - copy));
		}
		else
			memset(dst, 0, (Size) take);
		COMP_CRC32C(new_crc, dst, (Size) take);
		off += take;
		done += take;
	}
	FIN_CRC32C(old_crc);
	FIN_CRC32C(new_crc);
	return old_crc ^ new_crc;
}

/* The part header in the record x: the cth and hot header written where the stream is inline, else the CRC of the section changed by crc_delta */
static void
patch_header_page(SiftXlog *x, Relation rel, const SiftPart *part, const ScopeChunkTreeHdr *cth,
				  const char *hdr_data, uint32 hdr_len, uint32 hot_hdr_off, uint64 hdr_span,
				  uint32 crc_delta, bool inline_stream)
{
	Page		orig,
				hpage = flip_page(x, rel, part->header_blk, &orig);
	SiftPartHeaderData *ph;
	SiftSecDirEntry *sdir;
	int			sec_idx = -1;

	sift_page_expect(rel, orig, part->header_blk, SIFT_PT_PARTHDR, part->hdr.part_gen, part->hdr.part_id);
	if (!sift_page_sum_ok(orig))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Block %u: part header checksum mismatch.", part->header_blk);
	ph = (SiftPartHeaderData *) SiftPageGetData(hpage);
	sdir = (SiftSecDirEntry *) (SiftPageGetData(hpage) + ph->secdir_off);
	for (uint16 i = 0; i < ph->nsec; i++)
		if (sdir[i].tag == SEC_SCOPE_HDR)
		{
			sec_idx = (int) i;
			break;
		}
	if (sec_idx < 0)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Block %u: missing scope section directory entry.", part->header_blk);
	if (inline_stream)
	{
		char	   *sec_base = SiftPageGetData(hpage) + sdir[sec_idx].off;

		memcpy(sec_base, cth, sizeof(*cth));
		memcpy(sec_base + hot_hdr_off, hdr_data, hdr_len);
		if (hdr_span > hdr_len)
			memset(sec_base + hot_hdr_off + hdr_len, 0, (Size) (hdr_span - hdr_len));
		if (!(sdir[sec_idx].flags & SIFT_SEC_FLAG_NO_CRC))
			sdir[sec_idx].crc32c = sift_crc32c(sec_base, sdir[sec_idx].len);
	}
	else if (!(sdir[sec_idx].flags & SIFT_SEC_FLAG_NO_CRC))
		sdir[sec_idx].crc32c ^= crc_delta;
	sift_page_seal(hpage);
}

/* The pages of the stream the flip patches (cth and hot header) and the header page fit one record, which a crash or an error leaves whole or not written at all */
static bool
flip_fits_one_record(uint64 sec_off, uint32 hot_hdr_off, uint64 hdr_span)
{
	uint64		a0,
				b0,
				na = stream_pages(sec_off, sizeof(ScopeChunkTreeHdr), &a0),
				nb = stream_pages(sec_off + hot_hdr_off, hdr_span, &b0);
	int64		shared = (int64) Min(a0 + na, b0 + nb) - (int64) Max(a0, b0);

	return na + nb - Max(shared, 0) + 1 <= MAX_GENERIC_XLOG_PAGES;
}

/*
 * Zero-copy in-place PREBUILT -> ACTIVE flip: patches ONLY cth + hot_hdr + part header CRC32C on the existing PREBUILT part's blocks, in one record, when the re-packed hot_hdr fits its
 * reserved slot and the pages fit a record. Returns the exact same header_blk and meta_gen (part->hdr.part_gen) so no blocks are copied or freed into fsm_free. Safe because PREBUILT
 * summaries are invisible to readers (!indisvalid).
 */
static bool
fast_flip_inplace(Relation rel, int ord, const ScopeChunkReader *r, const ScopeChunkTreeHdr *cth,
				  const char *new_hdr_data, uint32 new_hdr_len, uint32 nkeys, SiftManifestScopeRef *ref)
{
	const SiftPart *part = r->part;
	const SiftSecDirEntry *sec = r->sec;
	uint64		slot_end,
				slot_cap,
				hdr_span;
	bool		inline_stream;
	SiftXlog   *x;
	uint32		holdoff = InterruptHoldoffCount;

	if (part == NULL || sec == NULL || part->is_packed || part->remote != NULL ||
		part->header_blk == InvalidBlockNumber || part->hdr.nrows != nkeys || sec->tag != SEC_SCOPE_HDR)
		return false;
	if (r->hdr.hot_hdr_off < sizeof(*cth) || r->hdr.hot_hdr_off > sec->len)
		return false;
	slot_end = hot_hdr_slot_end(r);
	if (slot_end < r->hdr.hot_hdr_off || slot_end > sec->len)
		return false;
	slot_cap = slot_end - r->hdr.hot_hdr_off;
	hdr_span = Max((uint64) r->hdr.hot_hdr_len, (uint64) new_hdr_len);
	if (hdr_span > slot_cap)
		return false;
	inline_stream = (part->hdr.flags & SIFT_PART_FLAG_INLINE_STREAM) != 0;
	if (inline_stream ? !(sec->flags & SIFT_SEC_FLAG_INLINE) || sec->len < sizeof(*cth)
		: (sec->flags & SIFT_SEC_FLAG_INLINE) || part->hdr.total_extents == 0 || sec->off + sec->len > part->hdr.stream_bytes ||
		!flip_fits_one_record(sec->off, r->hdr.hot_hdr_off, hdr_span))
		return false;
	x = palloc0(sizeof(SiftXlog));
	PG_TRY();
	{
		*x = sift_xlog_start(rel);
		if (inline_stream)
			patch_header_page(x, rel, part, cth, new_hdr_data, new_hdr_len, r->hdr.hot_hdr_off, hdr_span, 0, true);
		else
		{
			uint32		delta_cth = patch_stream_range(x, rel, part, sec->off, (const char *) cth, sizeof(*cth), 0),
						delta_hdr = patch_stream_range(x, rel, part, sec->off + r->hdr.hot_hdr_off, new_hdr_data, new_hdr_len, hdr_span - new_hdr_len);
			uint32		crc_delta = crc32c_shift_zeros(delta_cth, sec->len - sizeof(*cth)) ^
				crc32c_shift_zeros(delta_hdr, sec->len - (r->hdr.hot_hdr_off + hdr_span));

			patch_header_page(x, rel, part, NULL, NULL, 0, 0, 0, crc_delta, false);
		}
		sift_xlog_done(x);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(x, holdoff, InvalidBuffer);
		PG_RE_THROW();
	}
	PG_END_TRY();
	pfree(x);
	sift_scope_hot_cache_forget(&rel->rd_locator);
#ifdef SIFT_TESTING
	if (!(sec->flags & SIFT_SEC_FLAG_NO_CRC) && sec->len <= (UINT64CONST(64) << 20))
	{
		MemoryContext vcx = sift_mem_allocset_create(CurrentMemoryContext, "sift fast_flip crc verify");
		MemoryContext old_cx = MemoryContextSwitchTo(vcx);
		SiftPart   *verify_part = sift_part_open(rel, part->header_blk, part->hdr.part_gen, 0);
		uint64		verify_len = 0;
		void	   *verify_buf = sift_part_read_section(rel, verify_part, SEC_SCOPE_HDR, &verify_len);

		SIFT_INVARIANT(verify_buf != NULL && verify_len == sec->len,
					   "in-place fast_flip: full-section CRC32C verification failed");
		MemoryContextSwitchTo(old_cx);
		MemoryContextDelete(vcx);
	}
	fast_flip_stats.flips++;
#endif
	*ref = (SiftManifestScopeRef) {
		.scope_ord = (uint16) ord,
		.flags = SIFT_SCOPEREF_ACTIVE,
		.header_blk = part->header_blk,
		.meta_gen = part->hdr.part_gen,
	};
	return true;
}

/*
 * Zero-decompression, zero-recompression CIC Phase 2 fast-flip: unpacks ONLY the tiny hot_hdr
 * block, stamps new meta_epoch + journal stamps in SiftScopeMetaHeader, re-packs hot_hdr with
 * LZ4, and patches cth + hot_hdr + part header CRC in-place when it fits the PREBUILT slot
 * (0 bytes copied, 0 fsm_free churn), falling back to verbatim stream-copy otherwise.
 */
static bool
fast_flip_write(Relation rel, int ord, const SiftScopeMeta *old, const SiftScopeBuildSpec *spec,
				uint64 gen, uint32 nkeys, SiftManifestScopeRef *ref)
{
	ScopeChunkReader *r = old->chunk_reader;
	char	   *hot_hdr_raw;
	uint64		head_part,
				tail_part,
				hdr_off_in_buf = 0;
	bool		found_hdr = false;
	SiftScopeTrailer tr;
	SiftScopeSecEntry dir[SIFT_SCOPE_SECTIONS_CAP];
	SiftScopeMetaHeader mh;
	StringInfoData hot_hdr_lz4;
	StringInfoData prefix;
	ScopeChunkTreeHdr cth;
	ScopeKeyRangeChunk *chunks;
	FlipSpan	spans[2 * SIFT_SCOPE_CTREE_MAX_CHUNKS + 5];
	int			nflip = 0;
	int			nspans;
	uint64		chunks_off,
				meta_end,
				pos,
				em_off = 0,
				em_len = 0,
				dict_off = 0,
				dict_len = 0;
	ScopePackedRange dset_rng = r->dset_stream,
				lazy_rng = r->lazy_groups,
				opt_dir_rng = r->opt_dir;
	FastFlipCtx ctx;
	SiftSecInput sec = {.tag = SEC_SCOPE_HDR,.flags = SIFT_SEC_FLAG_REQUIRED};

	if (r == NULL || r->hdr.magic != SIFT_SCOPE_CTREE_MAGIC ||
		(r->hdr.version != SIFT_SCOPE_CTREE_VER_OPT_SPLIT && r->hdr.version != SIFT_SCOPE_CTREE_VER && r->hdr.version != SIFT_SCOPE_CTREE_VER_V4) ||
		r->hdr.nchunks == 0 || r->hdr.nchunks > SIFT_SCOPE_CTREE_MAX_CHUNKS || r->hdr.hot_hdr_raw_len == 0)
		return false;
	head_part = r->dict_start - r->hot_hdr_start;
	tail_part = r->rawlen - r->tail_start;
	if (head_part + tail_part != r->hdr.hot_hdr_raw_len || tail_part < sizeof(tr))
		return false;

	hot_hdr_raw = palloc(r->hdr.hot_hdr_raw_len);
	if (r->hdr.hot_hdr_len == r->hdr.hot_hdr_raw_len)
		sift_scope_ctree_packed_read(r, r->hdr.hot_hdr_off, r->hdr.hot_hdr_len, hot_hdr_raw);
	else
	{
		char	   *packed = palloc(r->hdr.hot_hdr_len);

		sift_scope_ctree_packed_read(r, r->hdr.hot_hdr_off, r->hdr.hot_hdr_len, packed);
		sift_colz_require(SIFT_CC_ALG_LZ4, "scope hot header");
		if (!sift_colz_decompress(SIFT_CC_ALG_LZ4, packed, r->hdr.hot_hdr_len, hot_hdr_raw, r->hdr.hot_hdr_raw_len))
			SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid compressed scope hot header.");
		pfree(packed);
	}
	if (r->hdr.hot_hdr_crc != sift_crc32c(hot_hdr_raw, r->hdr.hot_hdr_raw_len))
		SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Scope hot header checksum mismatch.");

	memcpy(&tr, hot_hdr_raw + r->hdr.hot_hdr_raw_len - sizeof(tr), sizeof(tr));
	if (tr.magic != SIFT_SCOPE_META_MAGIC || tr.nsec > SIFT_SCOPE_SECTIONS_CAP ||
		tr.dir_off < r->tail_start || tr.dir_off - r->tail_start + (uint64) tr.nsec * sizeof(dir[0]) > tail_part - sizeof(tr))
	{
		pfree(hot_hdr_raw);
		return false;
	}
	memcpy(dir, hot_hdr_raw + head_part + (tr.dir_off - r->tail_start), (Size) tr.nsec * sizeof(dir[0]));
	for (uint32 i = 0; i < tr.nsec; i++)
		if (dir[i].tag == SEC_SCOPE_HDR && dir[i].len >= sizeof(mh) &&
			dir[i].off >= r->hot_hdr_start && dir[i].off + sizeof(mh) <= r->dict_start)
		{
			hdr_off_in_buf = dir[i].off - r->hot_hdr_start;
			found_hdr = true;
			break;
		}
	if (!found_hdr)
	{
		pfree(hot_hdr_raw);
		return false;
	}
	memcpy(&mh, hot_hdr_raw + hdr_off_in_buf, sizeof(mh));
	mh.meta_epoch = gen;
	memcpy(mh.stamps, spec->stamps, sizeof(mh.stamps));
	memcpy(hot_hdr_raw + hdr_off_in_buf, &mh, sizeof(mh));

	cth = r->hdr;
	cth.hot_hdr_crc = sift_crc32c(hot_hdr_raw, r->hdr.hot_hdr_raw_len);
	sift_scope_lz4_pack(hot_hdr_raw, r->hdr.hot_hdr_raw_len, &hot_hdr_lz4);
	pfree(hot_hdr_raw);
	cth.hot_hdr_len = (uint32) hot_hdr_lz4.len;
	if (r->nextents != 0)
	{
		*ref = sift_f2s_write_root_header(rel, ord, r, &cth, hot_hdr_lz4.data, gen, nkeys);
#ifdef SIFT_TESTING
		fast_flip_stats.flips++;
#endif
		pfree(hot_hdr_lz4.data);
		return true;
	}
	if (fast_flip_inplace(rel, ord, r, &cth, hot_hdr_lz4.data, (uint32) hot_hdr_lz4.len, nkeys, ref))
	{
		pfree(hot_hdr_lz4.data);
		return true;
	}

	nspans = (int) r->nspans;
	chunks_off = sizeof(cth) + (uint64) nspans * sizeof(ScopePlaneSpan);
	meta_end = chunks_off + (uint64) cth.nchunks * sizeof(ScopeKeyRangeChunk) +
		4 * sizeof(uint64) + sizeof(int) + 6 * sizeof(uint64) +
		(cth.version >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT ? 3 * sizeof(ScopePackedRange) :
		 cth.version >= SIFT_SCOPE_CTREE_VER ? 2 * sizeof(ScopePackedRange) : 0);
	if (meta_end >= MaxAllocSize)
	{
		pfree(hot_hdr_lz4.data);
		return false;
	}
	cth.chunks_off = chunks_off;
	cth.hot_hdr_off = (uint32) meta_end;
	cth.hot_hdr_len = (uint32) hot_hdr_lz4.len;

	chunks = palloc((Size) cth.nchunks * sizeof(*chunks));
	memcpy(chunks, r->chunks, (Size) cth.nchunks * sizeof(*chunks));
	pos = meta_end + (uint64) hot_hdr_lz4.len;
	for (uint16 c = 0; c < cth.nchunks; c++)
		chunks[c].hot_off = place_verbatim(&pos, r->chunks[c].hot_off, r->chunks[c].hot_len, true, spans, &nflip);
	cth.cold_stream_off = pos;
	for (uint16 c = 0; c < cth.nchunks; c++)
		chunks[c].cold_off = place_verbatim(&pos, r->chunks[c].cold_off, r->chunks[c].cold_len, true, spans, &nflip);
	if (r->hdr.reserved[1] > 0)
	{
		cth.reserved[0] = place_verbatim(&pos, r->hdr.reserved[0], r->hdr.reserved[1], false, spans, &nflip);
		cth.reserved[1] = r->hdr.reserved[1];
	}
	else
		cth.reserved[0] = cth.reserved[1] = 0;
	if (r->em_len > 0)
	{
		em_off = place_verbatim(&pos, r->em_off, r->em_len, false, spans, &nflip);
		em_len = r->em_len;
	}
	if (r->dict_len > 0)
	{
		dict_off = place_verbatim(&pos, r->dict_off, r->dict_len, false, spans, &nflip);
		dict_len = r->dict_len;
	}
	if (dset_rng.blob_len > 0)
		dset_rng.blob_off = place_verbatim(&pos, dset_rng.blob_off, dset_rng.blob_len, false, spans, &nflip);
	if (lazy_rng.blob_len > 0)
		lazy_rng.blob_off = place_verbatim(&pos, lazy_rng.blob_off, lazy_rng.blob_len, false, spans, &nflip);
	if (opt_dir_rng.blob_len > 0)
		opt_dir_rng.blob_off = place_verbatim(&pos, opt_dir_rng.blob_off, opt_dir_rng.blob_len, false, spans, &nflip);

	initStringInfo(&prefix);
	appendBinaryStringInfo(&prefix, (const char *) &cth, (int) sizeof(cth));
	if (nspans > 0)
		appendBinaryStringInfo(&prefix, (const char *) r->spans, (int) ((Size) nspans * sizeof(ScopePlaneSpan)));
	appendBinaryStringInfo(&prefix, (const char *) chunks, (int) ((Size) cth.nchunks * sizeof(*chunks)));
	appendBinaryStringInfo(&prefix, (const char *) &r->cold_end, (int) sizeof(r->cold_end));
	appendBinaryStringInfo(&prefix, (const char *) &r->hot_hdr_start, (int) sizeof(r->hot_hdr_start));
	appendBinaryStringInfo(&prefix, (const char *) &r->route_start, (int) sizeof(r->route_start));
	appendBinaryStringInfo(&prefix, (const char *) &r->tail_start, (int) sizeof(r->tail_start));
	appendBinaryStringInfo(&prefix, (const char *) &nspans, (int) sizeof(nspans));
	appendBinaryStringInfo(&prefix, (const char *) &r->em_start, (int) sizeof(r->em_start));
	appendBinaryStringInfo(&prefix, (const char *) &em_off, (int) sizeof(em_off));
	appendBinaryStringInfo(&prefix, (const char *) &em_len, (int) sizeof(em_len));
	appendBinaryStringInfo(&prefix, (const char *) &r->dict_start, (int) sizeof(r->dict_start));
	appendBinaryStringInfo(&prefix, (const char *) &dict_off, (int) sizeof(dict_off));
	appendBinaryStringInfo(&prefix, (const char *) &dict_len, (int) sizeof(dict_len));
	if (cth.version >= SIFT_SCOPE_CTREE_VER)
	{
		appendBinaryStringInfo(&prefix, (const char *) &dset_rng, (int) sizeof(dset_rng));
		appendBinaryStringInfo(&prefix, (const char *) &lazy_rng, (int) sizeof(lazy_rng));
		if (cth.version >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT)
			appendBinaryStringInfo(&prefix, (const char *) &opt_dir_rng, (int) sizeof(opt_dir_rng));
	}
	SIFT_INVARIANT((uint64) prefix.len == meta_end, "scope fast_flip: prefix size mismatch");

	ctx = (FastFlipCtx) {.r = r,.meta = prefix.data,.meta_len = meta_end,.hot = hot_hdr_lz4.data,.hot_len = (uint64) hot_hdr_lz4.len,.spans = spans,.nspans = nflip};
	sec.len = pos;
	sec.fill = fast_flip_fill;
	sec.fill_arg = &ctx;
	*ref = sift_f2s_write_summary(rel, ord, &sec, gen, nkeys, NULL);
#ifdef SIFT_TESTING
	fast_flip_stats.flips++;
	fast_flip_stats.spans_copied += nflip;
	for (int i = 0; i < nflip; i++)
		fast_flip_stats.bytes_copied += (int64) spans[i].len;
#endif
	pfree(prefix.data);
	pfree(hot_hdr_lz4.data);
	pfree(chunks);
	return true;
}

static SiftConnKeys
changed_since(const SiftScopePairMap *then, const SiftScopePairMap *now)
{
	SiftScopeDirty *dirty;
	uint32		nd = sift_spm_diff(then, now, &dirty);
	SiftConnKeys changed = {0};
	uint32		n = 0;

	for (uint32 i = 0; i < nd; i++)
		n += dirty[i].nmembers;
	if (n > 0)
	{
		changed.keys = palloc_array(int64, n);
		for (uint32 i = 0; i < nd; i++)
		{
			memcpy(changed.keys + changed.n, dirty[i].members, (Size) dirty[i].nmembers * sizeof(int64));
			changed.n += dirty[i].nmembers;
		}
	}
	pfree(dirty);
	return changed;
}

SiftManifestScopeRef
sift_f2s_validate_one(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *base, const SiftManifestRead *mr, Snapshot snap)
{
	SiftF2ScopeCfg cfg = *base;
	SiftScopeMeta old;
	SiftScopePairMap *then;
	SiftScopePairMap *pm;
	SiftF2PartDiff diff;
	SiftConnKeys changed;
	SiftManifestScopeRef ref;

	if (!sift_f2s_prebuilt(rel, base->ord, &old))
	{
		sift_f2_scope_refreshes.prebuilt_rebuilt++;
		return sift_f2s_build_one(heap, rel, store, base, mr, snap);
	}
	then = patchable(store, &cfg, &old);
	sift_f2s_diff_parts(rel, &old, mr, &diff);
	if (then == NULL || diff.added_rows > diff.kept_rows)
	{
		sift_scope_meta_close(&old);
		sift_f2_scope_refreshes.prebuilt_rebuilt++;
		return sift_f2s_build_one(heap, rel, store, base, mr, snap);
	}
	cfg.mem = sift_f2s_mem_open(heap, rel, store, &cfg, true);
	pm = sift_f2s_load_pairs(heap, rel, &cfg, snap, sift_f2s_key_map(heap, rel, cfg.spec, true), true);
	changed = changed_since(then, pm);
	if (changed.n == 0 && diff.nadded == 0 && diff.nretired == 0 && old.chunk_reader != NULL)
	{
		uint64		gen = sift_manifest_new_gen(rel, 1);
		SiftScopeBuildSpec spec;

		sift_f2s_cfg_rings_of(&cfg, store, &old);
		sift_f2s_dims_of(&cfg, store, &old);
		sift_f2s_spec_init(rel, store, &cfg, snap, gen, &spec);
		if (fast_flip_write(rel, cfg.ord, &old, &spec, gen, pm->nkeys, &ref))
		{
			sift_f2_scope_refreshes.prebuilt_flipped++;
			SIFT_SCOPE_NOTE("fast_flip", false);
			sift_spm_free(pm);
			sift_spm_free(then);
			sift_scope_meta_close(&old);
			return ref;
		}
	}
	if (!sift_f2s_refresh_write(&(SiftScopeStorage) {rel, rel}, heap, store, &cfg, mr, snap, &old, &diff, &changed, pm, &ref, NULL))
	{
		sift_spm_free(then);
		sift_scope_meta_close(&old);
		sift_f2_scope_refreshes.prebuilt_rebuilt++;
		return sift_f2s_build_one(heap, rel, store, base, mr, snap);
	}
	if (changed.n == 0 && diff.nadded == 0 && diff.nretired == 0)
		sift_f2_scope_refreshes.prebuilt_flipped++;
	else
		sift_f2_scope_refreshes.prebuilt_patched++;
	sift_spm_free(then);
	sift_scope_meta_close(&old);
	return ref;
}
