/*
 * col/f2/scope/chunk_pack.c - Packs a flat Format 2 scope summary into a Chunked/Page-Tree SEC_SCOPE_HDR stream:
 *   - LZ4 hot_hdr (KEYDIR, DIMS_META, MAP_MEAS, HDR, section dir, trailer)
 *   - Hot Stream and Cold Stream key-range-aligned chunks (ZSTD + byte-plane transposition)
 *   - Independent sub-chunked ZSTD sections for SEC_SCOPE_DICT, SEC_SCOPE_ENTITY_MONTH, and SEC_SCOPE_ENT_ROUTE / SEC_SCOPE_MEMBER_KEYS
 *   - Per-chunk and per-sub-chunk verbatim reuse on incremental refresh (honoring chunk_dirty)
 */
#include "postgres.h"

#include "utils/memutils.h"

#include "col/compress.h"
#include "col/f2/cube/emit_stream.h"
#include "col/f2/cube/opt_stream.h"
#include "col/f2/cube/wire.h"
#include "col/f2/scope/chunk_cow.h"
#include "col/f2/scope/chunk_tree.h"
#include "col/f2/store/store.h"
#include "core/bounds.h"
#include "core/f2/meta.h"
#include "core/memtrack.h"
#include "core/page_io.h"

static void
planes_move_bytes(char *to, const char *from, const ScopePlaneSpan *s, bool put)
{
	for (uint64 r = 0; r < s->nrec; r++)
		for (uint32 b = 0; b < s->width; b++)
		{
			const uint64 rec = r * s->width + b,
						plane = b * s->nrec + r;

			to[put ? plane : rec] = from[put ? rec : plane];
		}
}

static bool
clip_span(const ScopePlaneSpan *s, uint64 off, uint32 len, uint32 *first, uint32 *end)
{
	const uint64 s_off = s->off;
	if (off + len <= s_off || off >= s_off + (uint64) s->nrec * s->width)
		return false;
	*first = off <= s_off ? 0 : (uint32) ((off - s_off + s->width - 1) / s->width);
	*end = (uint32) Min((uint64) s->nrec, (off + len - s_off) / s->width);
	return *end > *first && *end - *first >= 2;
}

bool
sift_scope_chunk_planes(char *to, const char *from, uint64 off, uint32 len,
						const ScopePlaneSpan *spans, uint32 nspans, bool put)
{
	bool		moved = false;

	for (uint32 i = 0; i < nspans; i++)
	{
		const ScopePlaneSpan *s = &spans[i];
		uint32		first,
					end;

		if (!clip_span(s, off, len, &first, &end))
			continue;
		if (!moved)
			memcpy(to, from, len);
		moved = true;
		{
			uint32		at = (uint32) (s->off + (uint64) first * s->width - off);

			planes_move_bytes(to + at, from + at, &(ScopePlaneSpan) {.nrec = end - first, .width = s->width}, put);
		}
	}
	return moved;
}

typedef struct ClipSpan
{
	uint32		at;
	uint32		nrec;
	uint32		width;
} ClipSpan;

static uint32
collect_clipped_spans(uint64 off, uint32 len, const ScopePlaneSpan *spans, uint32 nspans, ClipSpan *out)
{
	uint32		n = 0;

	for (uint32 i = 0; i < nspans; i++)
	{
		const ScopePlaneSpan *s = &spans[i];
		uint32		first,
					end;

		if (!clip_span(s, off, len, &first, &end))
			continue;
		out[n++] = (ClipSpan) {.at = (uint32) (s->off + (uint64) first * s->width - off),
							   .nrec = end - first,.width = s->width};
	}
	return n;
}

static bool
spans_match_relative(uint64 old_off, uint64 new_off, uint32 len,
					 const ScopePlaneSpan *old_spans, uint32 old_nspans,
					 const ScopePlaneSpan *new_spans, uint32 new_nspans)
{
	ClipSpan	a[SIFT_SCOPE_SECTIONS_CAP],
				b[SIFT_SCOPE_SECTIONS_CAP];
	uint32		na = collect_clipped_spans(old_off, len, old_spans, old_nspans, a);
	uint32		nb = collect_clipped_spans(new_off, len, new_spans, new_nspans, b);

	if (na != nb)
		return false;
	return na == 0 || memcmp(a, b, (Size) na * sizeof(ClipSpan)) == 0;
}

/* Writes a chunk where a read of it touches the fewest pages: a chunk that fits a page never straddles two; returns its offset */
static uint64
write_chunk(SiftScopeWrite *out, const char *data, uint32 len)
{
	sift_scope_align_chunk_out(out, len);
	sift_scope_write(out, data, len);
	return out->len - len;
}

#define SIFT_SCOPE_DERIVED_LEVEL 9

/* A stream that may pack into one page: up to two sub-chunks */
static bool
small_stream(uint64 len)
{
	return len <= SIFT_SCOPE_COMPACT_BYTES;
}

static int
stream_level(uint64 len)
{
	return small_stream(len) ? SIFT_SCOPE_PACK_LEVEL : SIFT_SCOPE_BULK_LEVEL;
}

/* The hot chunks no read of which decodes more than one page: 1 when the whole stream packs into one, else sized by its packed pages */
static uint64
hot_chunks(const SiftScopeSection *raw_obj, uint64 start, uint64 len, const ScopePlaneSpan *spans, uint32 nspans)
{
	StringInfoData whole;
	uint64		pages;

	if (len > SIFT_SCOPE_CHUNK_BYTES)
		return SIFT_PAYLOAD_PAGES(len);
	sift_scope_pack_subs(raw_obj, start, (uint32) len, spans, nspans, SIFT_SCOPE_PACK_LEVEL, &whole, NULL);
	pages = whole.len <= SIFT_PAGE_PAYLOAD ? 1 : Min(SIFT_PAYLOAD_PAGES(len), SIFT_PAYLOAD_PAGES((uint64) whole.len + (uint64) whole.len / 4));
	pfree(whole.data);
	return pages;
}

static uint32
choose_nchunks(uint64 hot, uint64 cold_bytes, uint32 max_chunks)
{
	uint64		by_cold = cold_bytes <= SIFT_SCOPE_COMPACT_BYTES ? 1 : (cold_bytes + SIFT_SCOPE_CHUNK_BYTES - 1) / SIFT_SCOPE_CHUNK_BYTES;

	return (uint32) Max(1, Min(Max(hot, by_cold), max_chunks));
}

/* Packs a single blob (<= 128 KiB) with optional L1 exact-member delta and byte-plane transposition */
static void
pack_single_blob(const SiftScopeSection *raw_obj, uint64 start, uint32 rlen, uint64 cold_end,
				 const ScopePlaneSpan *spans, uint32 nspans, int level, StringInfo out, uint32 *raw_crc_out)
{
	char	   *raw = palloc(rlen), *work = NULL, *planes = NULL;
	const char *zsrc;
	Size		cap = Max(sift_colz_bound(SIFT_CC_ALG_ZSTD, rlen), (Size) rlen);
	char	   *packed = palloc(cap);
	Size		clen;
	uint32		crc,
				nsub = 1,
				take;
	bool		l1_delta = false,
				transposed = false,
				compressed;
	ScopeSubChunk sub;

	sift_scope_chunk_raw_read(raw_obj, start, rlen, raw);
	crc = sift_crc32c(raw, rlen);
	if (raw_crc_out != NULL)
		*raw_crc_out = crc;
	zsrc = raw;
	if (spans != NULL && nspans > 0)
	{
		work = palloc(rlen);
		l1_delta = sift_scope_l1_exact_delta(work, raw, start, rlen, cold_end, spans, nspans, true);
		if (l1_delta)
			zsrc = work;
		planes = palloc(rlen);
		transposed = sift_scope_chunk_planes(planes, zsrc, start, rlen, spans, nspans, true);
		if (transposed)
			zsrc = planes;
	}
	clen = sift_colz_compress(SIFT_CC_ALG_ZSTD, transposed && start < cold_end ? SIFT_SCOPE_PACK_LEVEL : level, zsrc, rlen, packed, cap);
	compressed = clen > 0 && clen < (Size) rlen;
	take = compressed ? (uint32) clen : rlen;
	sub = (ScopeSubChunk) {.off = sizeof(nsub) + sizeof(sub),.crc = crc,
						   .len = take | (compressed && transposed ? SIFT_SCOPE_SUB_PLANES : 0) | (compressed && l1_delta ? SIFT_SCOPE_SUB_L1_DELTA : 0)};
	initStringInfo(out);
	appendBinaryStringInfo(out, (const char *) &nsub, sizeof(nsub));
	appendBinaryStringInfo(out, (const char *) &sub, sizeof(sub));
	appendBinaryStringInfo(out, compressed ? packed : raw, (int) take);
	pfree(packed);
	if (planes != NULL) pfree(planes);
	if (work != NULL) pfree(work);
	pfree(raw);
}

static uint64
estimate_packed(const SiftScopeSection *obj, uint64 start, uint64 len, uint64 cold_end, const ScopePlaneSpan *spans, uint32 nspans)
{
	const uint32 sample_len = (uint32) Min(len, SIFT_SCOPE_CHUNK_BYTES);
	const uint32 samples = sample_len == 0 ? 0 : (uint32) Min(8, len / sample_len);
	uint64		bytes = 0;

	for (uint32 n = 0; n < samples; n++)
	{
		StringInfoData blob;
		uint64		off = start + (len - sample_len) * n / Max(1U, samples - 1);

		pack_single_blob(obj, off, sample_len, cold_end, spans, nspans, SIFT_SCOPE_BULK_LEVEL, &blob, NULL);
		bytes += blob.len;
		pfree(blob.data);
	}
	return samples == 0 ? 0 : len * bytes / (samples * sample_len);
}

static void
read_raw_cb(const void *src, uint64 off, uint32 n, char *buf)
{
	sift_scope_chunk_raw_read((const SiftScopeSection *) src, off, n, buf);
}

static void
crc_sink_cb(void *dst, const char *buf, uint32 n)
{
	pg_crc32c  *crc = (pg_crc32c *) dst;

	COMP_CRC32C(*crc, buf, n);
}

static uint32
raw_range_crc(const SiftScopeSection *raw_obj, uint64 off, uint32 len)
{
	pg_crc32c	crc;

	INIT_CRC32C(crc);
	sift_scope_chunk_stream_range(off, len, read_raw_cb, raw_obj, crc_sink_cb, &crc);
	FIN_CRC32C(crc);
	return crc;
}

/* Writes raw [start, start + rlen) as one chunk: copies old compressed bytes verbatim when CRC/len/plane-span match */
static uint32
put_chunk(const SiftScopeSection *raw_obj, SiftScopeWrite *out, uint64 start, uint32 rlen, uint64 cold_end, const ScopePlaneSpan *spans, uint32 nspans, int level,
		  bool align_page, ScopeChunkReader *old, uint64 old_off, uint32 old_len, uint32 old_crc, bool can_reuse, uint64 *off, uint32 *crc, ScopeSubIndexPatch *patch)
{
	uint32	   *pack_crc = crc;

	*off = out->len;
	*crc = 0;
	*patch = (ScopeSubIndexPatch) {0};
	if (rlen == 0)
		return 0;
#ifdef SIFT_TESTING
	sift_f2_scope_chunk_stats.last_total_chunks++;
#endif
	if (can_reuse && old != NULL && old_len > 0)
	{
		*crc = raw_range_crc(raw_obj, start, rlen);
		pack_crc = NULL;
		if (old_crc == *crc)
		{
			*off = sift_scope_copy_reused_chunk(out, old, old_off, old_len, align_page);
#ifdef SIFT_TESTING
			sift_f2_scope_chunk_stats.last_reused_chunks++;
#endif
			return old_len;
		}
	}
#ifdef SIFT_TESTING
	sift_f2_scope_chunk_stats.scope_chunks_rewritten++;
#endif
	if (rlen <= SIFT_SCOPE_CHUNK_BYTES)
	{
		StringInfoData blob;
		uint32		blen;

		pack_single_blob(raw_obj, start, rlen, cold_end, spans, nspans, level, &blob, pack_crc);
		blen = (uint32) blob.len;
		if (align_page)
			*off = write_chunk(out, blob.data, blen);
		else
		{
			*off = out->len;
			sift_scope_write(out, blob.data, blen);
		}
		if (out->mark != NULL) out->mark(out->arg, *off, blen, SEC_SCOPE_COW_CHUNK);
		pfree(blob.data);
		return blen;
	}
	{
		uint64		plen;

		*off = out->len;
		plen = sift_scope_pack_subs_to(raw_obj, start, rlen, spans, nspans, level, out, pack_crc, patch);
		if (plen > UINT32_MAX)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("scope summary packed chunk exceeds 4 GiB limit"),
							errhint("Use fewer keys per member or cluster the scope.")));
		if (out->mark != NULL && plen > 0) out->mark(out->arg, *off, plen, SEC_SCOPE_COW_CHUNK);
		return (uint32) plen;
	}
}

static void
put_planned_chunk(const SiftScopeSection *raw_obj, SiftScopeWrite *out, const ScopeStreamChunkPlan *p,
				  uint64 cold_end, const ScopePlaneSpan *spans, uint32 nspans, int level, bool is_hot,
				  ScopeChunkReader *old_ctree, ScopeKeyRangeChunk *ch, ScopeSubIndexPatch *patches, uint32 *npatches)
{
	ScopeSubIndexPatch patch = {0};
	uint64		chunk_off;
	uint32		chunk_crc,
				chunk_len;

	if (p->borrowed)
	{
		chunk_off = sift_scope_copy_reused_chunk(out, old_ctree, p->old_off, p->old_len, is_hot);
		chunk_len = p->old_len;
		chunk_crc = p->old_crc;
#ifdef SIFT_TESTING
		sift_f2_scope_chunk_stats.last_total_chunks++;
		sift_f2_scope_chunk_stats.last_reused_chunks++;
#endif
	}
	else
		chunk_len = put_chunk(raw_obj, out, p->off, p->rlen, cold_end, spans, nspans, level, is_hot, old_ctree,
							  p->old_off, p->old_len, p->old_crc, p->can_reuse, &chunk_off, &chunk_crc, &patch);
	if (is_hot)
	{
		ch->hot_off = chunk_off;
		ch->hot_len = chunk_len;
		ch->hot_crc = chunk_crc;
	}
	else
	{
		ch->cold_off = chunk_off;
		ch->cold_len = chunk_len;
		ch->cold_crc = chunk_crc;
	}
	if (patch.index != NULL)
		patches[(*npatches)++] = patch;
}

static bool
pack_stopped(const SiftScopeWrite *out)
{
	return out->stop != NULL && out->stop();
}

/* Packs all nchunks of either the hot or cold stream in exact chunk order, batching small <= 64 KiB chunks onto pool threads when available */
static bool
pack_stream_chunks(const SiftScopeSection *raw_obj, SiftScopeWrite *out,
				   const ScopeStreamSeg *segs, uint16 nsegs,
				   const ScopeStreamSeg *hot_segs, uint16 nhot_segs,
				   uint16 nchunks, uint64 stream_end, uint64 cold_end,
				   const ScopePlaneSpan *spans, uint32 nspans, int level,
				   bool is_hot, ScopeChunkReader *old_ctree, bool old_compact,
				   const bool *chunk_dirty, ScopeKeyRangeChunk *chunks,
				   ScopeSubIndexPatch *patches, uint32 *npatches)
{
	ScopeStreamChunkPlan plan[SIFT_SCOPE_CTREE_MAX_CHUNKS];
	bool		selected[SIFT_SCOPE_CTREE_MAX_CHUNKS] = {0};
	uint64		old_stream_off = is_hot ? (old_ctree != NULL ? old_ctree->cold_end : 0) : 0;
	uint32		nsmall = 0;

	for (uint16 c = 0; c < nsegs; c++)
		if (segs[c].reused != 0)
			selected[segs[c].reused - 1] = true;
	for (uint16 c = 0; c < nchunks; c++)
	{
		const uint64 s_off = c < nsegs ? segs[c].off : stream_end;
		const uint64 s_raw = c < nsegs ? segs[c].len : 0;
		const uint16 reused = c < nsegs ? segs[c].reused : 0;
		const uint16 prev = reused > 0 ? reused - 1 : c;
		const bool	had = old_ctree != NULL && prev < old_ctree->hdr.nchunks && (reused != 0 || !selected[prev]);
		const uint64 source_off = reused == 0 ? old_stream_off :
			(is_hot ? old_ctree->cold_end + old_ctree->hot_start[prev] : old_ctree->cold_start[prev]);
		const bool	stable_cow = out->reference_reused || out->mark_reused != NULL;
		const bool	dirty = had && chunk_dirty != NULL && chunk_dirty[prev] && !stable_cow &&
			(is_hot || !(c < nhot_segs && hot_segs[c].has_keys));
		const ScopeKeyRangeChunk *was = (had && !old_compact && !dirty) ?
			&old_ctree->chunks[prev] : NULL;
		const uint32 was_raw = was != NULL ? (is_hot ? was->hot_raw_len : was->cold_raw_len) : 0;
		const uint32 was_len = was != NULL ? (is_hot ? was->hot_len : was->cold_len) : 0;
		bool		can_reuse = false;

		if (s_raw > UINT32_MAX)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("%s", is_hot ? "scope summary hot chunk exceeds 4 GiB limit" : "scope summary cold chunk exceeds 4 GiB limit"),
							errhint("Use fewer keys per member or cluster the scope.")));
		if (was != NULL && was_raw == (uint32) s_raw && was_len > 0)
			can_reuse = spans_match_relative(source_off, s_off, (uint32) s_raw,
											 old_ctree->spans, old_ctree->nspans, spans, nspans);
		*(is_hot ? &chunks[c].hot_raw_len : &chunks[c].cold_raw_len) = (uint32) s_raw;
		plan[c] = (ScopeStreamChunkPlan) {
			.off = s_off,
			.rlen = (uint32) s_raw,
			.old_off = was != NULL ? (is_hot ? was->hot_off : was->cold_off) : 0,
			.old_len = was_len,
			.old_crc = was != NULL ? (is_hot ? was->hot_crc : was->cold_crc) : 0,
			.can_reuse = can_reuse
		};
		const bool	old_ref_ok = out->reference_reused
			? (plan[c].old_off & SIFT_SCOPE_EXTENT_BIT) != 0
			: (out->mark_reused != NULL && old_ctree != NULL && old_ctree->cow != NULL &&
			   sift_scope_cow_has_range(old_ctree->cow, plan[c].old_off, plan[c].old_len, SEC_SCOPE_COW_CHUNK));

		plan[c].borrowed = can_reuse && stable_cow && old_ref_ok &&
			(reused > 0 || sift_scpool_same_source(raw_obj, s_off, s_raw, old_ctree, source_off));
		if (old_ctree != NULL && c < old_ctree->hdr.nchunks)
			old_stream_off += is_hot ? old_ctree->chunks[c].hot_raw_len : old_ctree->chunks[c].cold_raw_len;
		if (!plan[c].borrowed && s_raw > 0 && s_raw <= SIFT_SCOPE_CHUNK_BYTES)
			nsmall++;
	}

	if (nsmall < 2 || !sift_scope_pack_par_ready(nsmall))
	{
		for (uint16 c = 0; c < nchunks; c++)
		{
			if (pack_stopped(out))
				return false;
			put_planned_chunk(raw_obj, out, &plan[c], cold_end, spans, nspans, level, is_hot, old_ctree, &chunks[c], patches, npatches);
		}
		return true;
	}

	for (uint16 c0 = 0; c0 < nchunks;)
	{
		uint16		c1 = c0;
		uint32		run_small = 0;

		if (pack_stopped(out))
			return false;
		if (plan[c0].rlen > SIFT_SCOPE_CHUNK_BYTES)
		{
			put_planned_chunk(raw_obj, out, &plan[c0], cold_end, spans, nspans, level, is_hot, old_ctree, &chunks[c0], patches, npatches);
			c0++;
			continue;
		}
		while (c1 < nchunks && plan[c1].rlen <= SIFT_SCOPE_CHUNK_BYTES)
		{
			if (plan[c1].rlen > 0)
				run_small++;
			c1++;
		}
		if (run_small < 2)
		{
			for (uint16 c = c0; c < c1; c++)
				put_planned_chunk(raw_obj, out, &plan[c], cold_end, spans, nspans, level, is_hot, old_ctree, &chunks[c], patches, npatches);
		}
		else
			sift_scope_pack_small_run(raw_obj, out, &plan[c0], c1 - c0, cold_end, spans, nspans, level, is_hot, old_ctree, &chunks[c0]);
		c0 = c1;
	}
	return true;
}

static bool ctree_pack_impl(const SiftScopeSection *raw_obj, SiftScopeWrite *out,
							ScopeChunkReader *old_ctree, const bool *chunk_dirty,
							uint64 chunk_max_raw, bool reserve_hot_hdr);

bool
sift_scope_ctree_pack(const SiftScopeSection *raw_obj, SiftScopeWrite *out,
					  ScopeChunkReader *old_ctree, const bool *chunk_dirty)
{
	return ctree_pack_impl(raw_obj, out, old_ctree, chunk_dirty, SIFT_SCOPE_CHUNK_MAX_RAW, false);
}

bool
sift_scope_ctree_pack_prebuilt(const SiftScopeSection *raw_obj, SiftScopeWrite *out)
{
	return ctree_pack_impl(raw_obj, out, NULL, NULL, SIFT_SCOPE_CHUNK_MAX_RAW, true);
}

bool
sift_scope_ctree_pack_ex(const SiftScopeSection *raw_obj, SiftScopeWrite *out,
						 ScopeChunkReader *old_ctree, const bool *chunk_dirty,
						 uint64 chunk_max_raw)
{
	return ctree_pack_impl(raw_obj, out, old_ctree, chunk_dirty, chunk_max_raw, false);
}

typedef struct ScopeColdInput
{
	const SiftScopeSection *raw;
	ScopePackedRange monthmap;
} ScopeColdInput;

static void
read_cold(void *arg, uint64 off, uint64 len, void *dst)
{
	const ScopeColdInput *src = arg;
	const ScopePackedRange *mm = &src->monthmap;
	const uint64 lo = Max(off, mm->raw_off);
	const uint64 hi = Min(off + len, mm->raw_off + mm->raw_len);

	sift_scope_chunk_raw_read(src->raw, off, len, dst);
	if (hi > lo)
		memset((char *) dst + lo - off, 0, hi - lo);
}

static bool
pack_aux_subs(const SiftScopeSection *raw_obj, uint64 start, uint64 raw_len,
			  const ScopePlaneSpan *spans, uint32 nspans, SiftScopeWrite *out,
			  ScopeChunkReader *old_ctree, uint64 old_off, uint64 old_len, uint64 old_start, uint64 old_raw_len,
			  uint64 *out_off, uint64 *out_len, ScopeSubIndexPatch *patches, uint32 *npatches)
{
	ScopeSubIndexPatch patch = {0};

	if (raw_len == 0)
		return true;
	if (pack_stopped(out)) return false;
	*out_off = out->len;
	*out_len = sift_scope_pack_or_reuse_subs(raw_obj, start, raw_len, spans, nspans,
											 out->mark != NULL && !small_stream(raw_len) ? SIFT_SCOPE_DERIVED_LEVEL : stream_level(raw_len), out, old_ctree,
											 old_ctree != NULL ? old_off : 0, old_ctree != NULL ? old_len : 0,
											 old_ctree != NULL ? old_start : 0, old_ctree != NULL ? old_raw_len : 0,
											 out_off, &patch);
	if (patch.index != NULL)
		patches[(*npatches)++] = patch;
	return true;
}

static bool
ctree_pack_impl(const SiftScopeSection *raw_obj, SiftScopeWrite *out,
				ScopeChunkReader *old_ctree, const bool *chunk_dirty,
				uint64 chunk_max_raw, bool reserve_hot_hdr)
{
	SiftScopeTrailer tr;
	SiftScopeSecEntry dir[SIFT_SCOPE_SECTIONS_CAP];
	SiftScopeMetaHeader mh = {0};
	ScopePlaneSpan spans[SIFT_SCOPE_SECTIONS_CAP];
	int			nspans;
	uint64		cold_end = 0,
				hot_hdr_start = 0,
				dict_start = 0,
				dict_off = 0,
				dict_len = 0,
				dict_meta_off = 0,
				em_start = 0,
				em_sec_len = 0,
				em_off = 0,
				em_len = 0,
				em_meta_off = 0,
				route_start = 0,
				pair_data = 0,
				tail_start;
	bool		wide_keys;
	bool		have_cold_end = false, have_hot_hdr = false, have_dict = false, have_em = false, have_route = false;
	uint64		hdr_off = 0,
				chunks_off = 0;
	ScopeChunkTreeHdr cth = {.magic = SIFT_SCOPE_CTREE_MAGIC, .version = SIFT_SCOPE_CTREE_VER};
	ScopeKeyRangeChunk *chunks;
	ScopeStreamSeg hot_segs[SIFT_SCOPE_CTREE_MAX_CHUNKS],
				cold_segs[SIFT_SCOPE_CTREE_MAX_CHUNKS];
	uint16		nhot_segs,
				ncold_segs,
				nchunks,
				target, cold_target, hot_target;
	ScopeKeyLayout kl = {.obj = raw_obj};
	uint64		hot_data_len,
				cold_data_len,
				dict_raw_len,
				em_raw_len,
				route_raw_len,
				hot_hdr_raw_len;
	uint64		cold_cap = chunk_max_raw, hot_cap = chunk_max_raw;
	char	   *hot_hdr_buf;
	StringInfoData hot_hdr_lz4;
	ScopeSubIndexPatch patches[2 * SIFT_SCOPE_CTREE_MAX_CHUNKS + 6];
	uint32		npatches = 0;
	ScopeColdInput cold = {.raw = raw_obj};
	const SiftScopeSection masked = {.len = raw_obj->len,.read = read_cold,.arg = &cold};
	uint64		monthmap_meta = 0, dset_meta_off = 0, lazy_meta_off = 0, opt_dir_meta_off = 0, opt_start = 0;
	ScopePackedRange dset_rng = {0}, lazy_rng = {0}, opt_dir_rng = {0};
	bool		complete = false;

	sift_phase_visit(sift_resource_id(scope_cube_pack, ctree_pack_impl_visits, count));
	if (pack_stopped(out)) return false;
#ifdef SIFT_TESTING
	sift_f2_scope_chunk_stats.last_reused_chunks = sift_f2_scope_chunk_stats.last_total_chunks = 0;
	sift_f2_scope_chunk_stats.extent_writes = sift_f2_scope_chunk_stats.extent_reuses = 0;
	sift_f2_scope_chunk_stats.reused_bytes_written = sift_f2_scope_chunk_stats.extent_payload_written = sift_f2_scope_chunk_stats.extent_bytes_written = 0;
	sift_f2_scope_chunk_stats.clean_payload_bytes_reencoded = sift_f2_scope_chunk_stats.cow_spans_reused_early = sift_f2_scope_chunk_stats.cow_spans_deduped_late = 0;
	sift_f2_scope_chunk_stats.em_spans_reused_early = sift_f2_scope_chunk_stats.em_spans_rebuilt = sift_f2_scope_chunk_stats.em_cubes_reencoded = 0;
	sift_f2_scope_chunk_stats.packed_temp_bytes = sift_f2_scope_chunk_stats.cow_bytes_written = 0;
#endif
	nspans = sift_scope_plane_spans(raw_obj, spans);
	SIFT_INVARIANT(nspans >= 0, "scope summary: invalid chunk layout");
	sift_scope_chunk_raw_read(raw_obj, raw_obj->len - sizeof(tr), sizeof(tr), &tr);
	sift_scope_chunk_raw_read(raw_obj, tr.dir_off, tr.nsec * sizeof(*dir), dir);
	tail_start = tr.dir_off;
	for (uint32 i = 0; i < tr.nsec; i++)
	{
		if (dir[i].tag == SEC_SCOPE_HDR)
			sift_scope_chunk_raw_read(raw_obj, dir[i].off, sizeof(mh), &mh);
		if (out->mark != NULL && dir[i].tag == SEC_SCOPE_MONTHMAP)
			cold.monthmap = (ScopePackedRange) {.raw_off = dir[i].off,.raw_len = dir[i].len};
		if (dir[i].tag == SEC_SCOPE_L1)
		{
			uint32		nrec;
			uint64		roff,
						pool;
			bool		off64;

			if (sift_scope_read_footer_meta(raw_obj, &dir[i], sizeof(SiftScopeL1Node), &nrec, &roff, &pool, &off64))
			{
				kl.l1_descs_base = roff;
				kl.l1_nnodes = nrec;
				kl.l1_off64 = off64;
				kl.l1_hi_base = roff + (uint64) nrec * sizeof(SiftScopeL1Node);
			}
		}
		if (dir[i].tag == SEC_SCOPE_L2 && !have_cold_end)
		{
			uint32		nrec;
			uint64		roff,
						pool;

			cold_end = dir[i].off;
			have_cold_end = true;
			if (sift_scope_read_footer_meta(raw_obj, &dir[i], sizeof(SiftScopeL2Root), &nrec, &roff, &pool, NULL))
				kl.l2_roots_base = roff;
		}
		if (dir[i].tag == SEC_SCOPE_KEYDIR && !have_hot_hdr)
		{
			hot_hdr_start = dir[i].off;
			have_hot_hdr = true;
		}
		if (dir[i].tag == SEC_SCOPE_DICT && !have_dict)
		{
			dict_start = dir[i].off;
			have_dict = true;
		}
		if (dir[i].tag == SEC_SCOPE_ENTITY_MONTH && !have_em)
		{
			em_start = dir[i].off;
			em_sec_len = dir[i].len;
			have_em = true;
		}
		if (out->mark != NULL && have_em &&
			((dir[i].tag == SEC_SCOPE_MEMBER_KEYS) ||
			 (dir[i].tag == SEC_SCOPE_PAIR_CKPT_V2 && dir[i].len >= sizeof(SiftPairCkptV2Hdr))))
			pair_data = dir[i].off + (dir[i].tag == SEC_SCOPE_PAIR_CKPT_V2 ? sizeof(SiftPairCkptV2Hdr) : sizeof(SiftEntRouteHeader));
		if ((dir[i].tag == SEC_SCOPE_ENT_ROUTE || dir[i].tag == SEC_SCOPE_MEMBER_KEYS ||
			 dir[i].tag == SEC_SCOPE_PAIR_CKPT_V2 || dir[i].tag == SEC_SCOPE_MEMBER_POSTINGS ||
			 dir[i].tag == SEC_SCOPE_PART_CONTRIB || dir[i].tag == SEC_SCOPE_KEY_PART_ROUTE ||
			 dir[i].tag == SEC_SCOPE_PART_CUBES) && !have_route)
			route_start = dir[i].off, have_route = true;
		if ((dir[i].tag == SEC_SCOPE_MEMBER_POSTINGS || dir[i].tag == SEC_SCOPE_PART_CONTRIB ||
			 dir[i].tag == SEC_SCOPE_KEY_PART_ROUTE) && pair_data != 0 && route_start < pair_data)
			route_start = dir[i].off, have_route = true;
		if (dir[i].tag == SEC_SCOPE_DSET_STREAMS)
			dset_rng = (ScopePackedRange) {.raw_off = dir[i].off, .raw_len = dir[i].len};
		if (dir[i].tag == SEC_SCOPE_LAZY_GROUPS)
			lazy_rng = (ScopePackedRange) {.raw_off = dir[i].off, .raw_len = dir[i].len};
		if (dir[i].tag == SEC_SCOPE_OPT_DIR)
			opt_dir_rng = (ScopePackedRange) {.raw_off = dir[i].off, .raw_len = dir[i].len};
	}
	if (opt_dir_rng.raw_len > 0)
		cth.version = SIFT_SCOPE_CTREE_VER_OPT_SPLIT;
	opt_start = dset_rng.raw_len > 0 ? dset_rng.raw_off :
		(lazy_rng.raw_len > 0 ? lazy_rng.raw_off :
		 (opt_dir_rng.raw_len > 0 ? opt_dir_rng.raw_off : tail_start));
	if (!have_route || (pair_data != 0 && route_start < pair_data)) route_start = opt_start;
	if (!have_em) em_start = route_start;
	if (!have_dict) dict_start = em_start;
	if (!have_hot_hdr) hot_hdr_start = dict_start;
	if (!have_cold_end) cold_end = hot_hdr_start;

	cold_data_len = cold_end;
	hot_data_len = hot_hdr_start - cold_end;
	hot_hdr_raw_len = (dict_start - hot_hdr_start) + (raw_obj->len - tail_start);
	dict_raw_len = em_start - dict_start;
	em_raw_len = route_start - em_start;
	route_raw_len = opt_start - route_start;
	kl.nkeys = mh.nkeys;

	const uint32 max_chunks = out->mark != NULL ?
		Min((uint32) SIFT_SCOPE_CTREE_MAX_CHUNKS, Max((uint32) 128, kl.nkeys / 8)) : 128;

	if (old_ctree != NULL && old_ctree->hdr.nchunks > 1 && old_ctree->hdr.nchunks <= SIFT_SCOPE_CTREE_MAX_CHUNKS &&
		(old_ctree->nextents > 0 || old_ctree->cow != NULL || (raw_obj->len >= old_ctree->rawlen / 2 && raw_obj->len <= old_ctree->rawlen * 2)))
		target = old_ctree->hdr.nchunks;
	else
	{
		target = (uint16) choose_nchunks(hot_chunks(raw_obj, cold_end, hot_data_len, spans, (uint32) nspans), cold_data_len, max_chunks);
		if (target > 1 && kl.nkeys > 1 && hot_data_len + cold_data_len >= 16 * SIFT_SCOPE_CHUNK_BYTES)
			target = (uint16) Min((uint32) SIFT_SCOPE_CTREE_MAX_CHUNKS, Max((uint32) target, (uint32) 128));
	}
	cold_target = hot_target = target;
	wide_keys = out->mark != NULL && hot_data_len > SIFT_PAYLOAD_BYTES(kl.nkeys);
	if (wide_keys && old_ctree == NULL)
	{
		cold_target = Min(target, 1 + cold_data_len / SIFT_SCOPE_CHUNK_BYTES);
		hot_target = Min(target, 1 + hot_data_len / SIFT_SCOPE_CHUNK_BYTES);
	}
	if (out->reference_reused && old_ctree == NULL && hot_data_len + cold_data_len >= SIFT_SCOPE_COW_SAMPLE_MIN)
	{
		const uint64 cold = estimate_packed(raw_obj, 0, cold_data_len, cold_end, spans, (uint32) nspans);
		const uint64 hot = estimate_packed(raw_obj, cold_end, hot_data_len, cold_end, spans, (uint32) nspans);
		const uint64 half = SIFT_SCOPE_COW_TARGET_PACKED / 2;
		const uint64 packed_cap = SIFT_SCOPE_COW_TARGET_PACKED + 2 * (UINT64CONST(1) << 20);

		cold_cap = (uint64) Min((SiftU128) chunk_max_raw, (SiftU128) cold_data_len * packed_cap / Max(cold, 1));
		hot_cap = (uint64) Min((SiftU128) chunk_max_raw, (SiftU128) hot_data_len * packed_cap / Max(hot, 1));

		cold_target = (uint16) Min(SIFT_SCOPE_CTREE_MAX_CHUNKS, Max(1, (cold + half) / SIFT_SCOPE_COW_TARGET_PACKED));
		hot_target = (uint16) Min(SIFT_SCOPE_CTREE_MAX_CHUNKS, Max(1, (hot + half) / SIFT_SCOPE_COW_TARGET_PACKED));
	}

	const bool	stable_cow = out->reference_reused || out->mark_reused != NULL;
	const bool	split_footers = out->mark != NULL;
	bool		direct_hot = false, direct_cold = false;

	if (out->mark_reused != NULL && old_ctree != NULL && old_ctree->cow != NULL)
	{
		nhot_segs = sift_scope_preserve_stream_direct(raw_obj, old_ctree, true, cold_end, hot_hdr_start, hot_segs);
		direct_hot = nhot_segs > 0;
		ncold_segs = sift_scope_preserve_stream_direct(raw_obj, old_ctree, false, 0, cold_end, cold_segs);
		direct_cold = ncold_segs > 0;
	}
	if (!direct_hot)
	{
		nhot_segs = sift_scope_partition_stream_ex(&kl, dir, tr.nsec, cold_end, hot_hdr_start, hot_target, hot_cap,
												   stable_cow, split_footers, hot_segs);
		if (stable_cow && old_ctree != NULL && (old_ctree->nextents > 0 || old_ctree->cow != NULL))
			nhot_segs = sift_scope_preserve_stream(raw_obj, old_ctree, true, hot_segs, nhot_segs);
	}
	if (!direct_cold)
	{
		ncold_segs = sift_scope_partition_stream_ex(&kl, dir, tr.nsec, 0, cold_end, cold_target, cold_cap,
													stable_cow, split_footers, cold_segs);
		if (stable_cow && old_ctree != NULL && (old_ctree->nextents > 0 || old_ctree->cow != NULL))
			ncold_segs = sift_scope_preserve_stream(raw_obj, old_ctree, false, cold_segs, ncold_segs);
	}
	nchunks = Max(1, Max(nhot_segs, ncold_segs));
	chunks = palloc0(nchunks * sizeof(*chunks));
	sift_scope_fill_chunk_keys(raw_obj, &kl, old_ctree, stable_cow, direct_hot && direct_cold,
							   hot_segs, nhot_segs, cold_segs, ncold_segs, chunks, nchunks);

	cth.nchunks = nchunks;
	cth.raw_total_len = raw_obj->len;

	hdr_off = out->len;
	sift_scope_write(out, &cth, sizeof(cth));
	sift_scope_write(out, spans, (uint64) nspans * sizeof(ScopePlaneSpan));
	chunks_off = out->len;
	sift_scope_write(out, chunks, (uint64) nchunks * sizeof(*chunks));
	sift_scope_write(out, &cold_end, sizeof(cold_end));
	sift_scope_write(out, &hot_hdr_start, sizeof(hot_hdr_start));
	sift_scope_write(out, &route_start, sizeof(route_start));
	sift_scope_write(out, &tail_start, sizeof(tail_start));
	sift_scope_write(out, &nspans, sizeof(nspans));
	sift_scope_write(out, &em_start, sizeof(em_start));
	em_meta_off = out->len;
	sift_scope_write(out, &em_off, sizeof(em_off));
	sift_scope_write(out, &em_len, sizeof(em_len));
	sift_scope_write(out, &dict_start, sizeof(dict_start));
	dict_meta_off = out->len;
	sift_scope_write(out, &dict_off, sizeof(dict_off));
	sift_scope_write(out, &dict_len, sizeof(dict_len));
	if (out->mark != NULL)
	{
		monthmap_meta = out->len;
		sift_scope_write(out, &cold.monthmap, sizeof(cold.monthmap));
	}
	dset_meta_off = out->len;
	sift_scope_write(out, &dset_rng, sizeof(dset_rng));
	lazy_meta_off = out->len;
	sift_scope_write(out, &lazy_rng, sizeof(lazy_rng));
	if (cth.version >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT)
	{
		opt_dir_meta_off = out->len;
		sift_scope_write(out, &opt_dir_rng, sizeof(opt_dir_rng));
	}

	if (hot_hdr_raw_len >= MaxAllocSize || out->len > UINT32_MAX)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("scope summary hot header exceeds size limit"),
						errhint("Use fewer keys per member or cluster the scope.")));
	/* check-memory: allow hot_hdr metadata fits in summary header */
	hot_hdr_buf = MemoryContextAllocHuge(CurrentMemoryContext, Max(hot_hdr_raw_len, 1));
	sift_scope_chunk_raw_read(raw_obj, hot_hdr_start, dict_start - hot_hdr_start, hot_hdr_buf);
	sift_scope_chunk_raw_read(raw_obj, tail_start, raw_obj->len - tail_start, hot_hdr_buf + (dict_start - hot_hdr_start));
	sift_scope_lz4_pack(hot_hdr_buf, hot_hdr_raw_len, &hot_hdr_lz4);
	cth.hot_hdr_off = (uint32) out->len;
	cth.hot_hdr_len = hot_hdr_lz4.len;
	cth.hot_hdr_raw_len = (uint32) hot_hdr_raw_len;
	cth.hot_hdr_crc = sift_crc32c(hot_hdr_buf, hot_hdr_raw_len);
	sift_scope_write(out, hot_hdr_lz4.data, hot_hdr_lz4.len);
	if (reserve_hot_hdr && hot_hdr_raw_len > (uint64) hot_hdr_lz4.len)
	{
		static const char zeros[SIFT_SCOPE_PREBUILT_HDR_PAD] = {0};
		uint64		pad = Min(hot_hdr_raw_len - (uint64) hot_hdr_lz4.len, (uint64) SIFT_SCOPE_PREBUILT_HDR_PAD);

		sift_scope_write(out, zeros, pad);
	}
	pfree(hot_hdr_lz4.data);
	pfree(hot_hdr_buf);

	/* 2. Hot Stream chunks, 3. Cold Stream chunks (or single inline-page compact blob for small summaries) */
	{
		bool		packed_compact = false;
		const uint64 inline_cap = SIFT_PAGE_PAYLOAD - sizeof(SiftPartHeaderData) - sizeof(SiftSecDirEntry);

		if (nchunks == 1 && cold_data_len > 0 && hot_data_len > 0 &&
			cold_data_len + hot_data_len <= SIFT_SCOPE_COMPACT_BYTES &&
			em_raw_len == 0 && route_raw_len <= SIFT_SCOPE_CHUNK_BYTES && dset_rng.raw_len <= SIFT_SCOPE_CHUNK_BYTES && lazy_rng.raw_len <= SIFT_SCOPE_CHUNK_BYTES && opt_dir_rng.raw_len <= SIFT_SCOPE_CHUNK_BYTES && dict_raw_len <= SIFT_SCOPE_CHUNK_BYTES)
		{
			StringInfoData compact;
			uint32		whole_crc = 0;
			uint64		dict_bound = dict_raw_len > 0 ? dict_raw_len + sizeof(uint32) + sizeof(ScopeSubChunk) : 0;

			pack_single_blob(out->mark != NULL ? &masked : raw_obj, 0, (uint32) (cold_data_len + hot_data_len), cold_end,
							 spans, (uint32) nspans, SIFT_SCOPE_PACK_LEVEL, &compact, &whole_crc);
			if (MAXALIGN(out->len + (uint64) compact.len + dict_bound) <= inline_cap)
			{
				chunks[0].hot_raw_len = (uint32) hot_data_len;
				chunks[0].cold_raw_len = (uint32) cold_data_len;
				chunks[0].hot_off = write_chunk(out, compact.data, (uint32) compact.len);
				chunks[0].hot_len = (uint32) compact.len;
				if (out->mark != NULL) out->mark(out->arg, chunks[0].hot_off, chunks[0].hot_len, SEC_SCOPE_COW_CHUNK);
				chunks[0].hot_crc = whole_crc;
				chunks[0].cold_off = 0;
				chunks[0].cold_len = 0;
				chunks[0].cold_crc = 0;
				cth.cold_stream_off = out->len;
				packed_compact = true;
#ifdef SIFT_TESTING
				sift_f2_scope_chunk_stats.last_total_chunks = 1;
				sift_f2_scope_chunk_stats.scope_chunks_rewritten++;
#endif
			}
			pfree(compact.data);
		}
		if (!packed_compact)
		{
			const bool	old_compact = old_ctree != NULL && old_ctree->hdr.nchunks == 1 &&
				old_ctree->chunks[0].cold_len == 0 && old_ctree->chunks[0].cold_raw_len > 0;

			if (!pack_stream_chunks(raw_obj, out, hot_segs, nhot_segs, hot_segs, nhot_segs,
							   nchunks, hot_hdr_start, cold_end, spans, (uint32) nspans,
							   out->mark != NULL ? SIFT_SCOPE_DERIVED_LEVEL : stream_level(hot_data_len), true, old_ctree, old_compact,
									chunk_dirty, chunks, patches, &npatches))
				goto cleanup;
			cth.cold_stream_off = out->len;
			if (!pack_stream_chunks(out->mark != NULL ? &masked : raw_obj, out, cold_segs, ncold_segs, hot_segs, nhot_segs,
							   nchunks, cold_end, cold_end, spans, (uint32) nspans,
							   out->mark != NULL ? SIFT_SCOPE_DERIVED_LEVEL : stream_level(cold_data_len), false, old_ctree, old_compact,
									chunk_dirty, chunks, patches, &npatches))
				goto cleanup;
		}
	}

	/* 4. Pack independent ZSTD sub-chunked sections: route, entity_month, dictionary (reusing unchanged sub-chunks) */
	if (route_raw_len > 0 && out->mark != NULL && !pack_stopped(out))
		cth.reserved[1] = sift_scope_pack_route_subs(raw_obj, dir, tr.nsec, route_start, route_raw_len,
													 !small_stream(route_raw_len) ? SIFT_SCOPE_DERIVED_LEVEL : stream_level(route_raw_len),
													 out, old_ctree, &cth.reserved[0]);
	else if (!pack_aux_subs(raw_obj, route_start, route_raw_len, spans, (uint32) nspans, out, old_ctree,
				  old_ctree != NULL ? old_ctree->hdr.reserved[0] : 0, old_ctree != NULL ? old_ctree->hdr.reserved[1] : 0,
				  old_ctree != NULL ? old_ctree->route_start : 0,
				  old_ctree != NULL ? ((old_ctree->dset_stream.raw_len > 0 ? old_ctree->dset_stream.raw_off :
										old_ctree->lazy_groups.raw_len > 0 ? old_ctree->lazy_groups.raw_off : old_ctree->tail_start) - old_ctree->route_start) : 0,
				  &cth.reserved[0], &cth.reserved[1], patches, &npatches))
		goto cleanup;
	if (dset_rng.raw_len > 0 && !pack_stopped(out))
		dset_rng.blob_len = sift_scope_pack_opt_subs(raw_obj, dset_rng.raw_off, dset_rng.raw_len, &opt_dir_rng, SIFT_OPT_STREAM_MAGIC_DSET, out->mark != NULL && !small_stream(dset_rng.raw_len) ? SIFT_SCOPE_DERIVED_LEVEL : stream_level(dset_rng.raw_len), out, old_ctree, old_ctree != NULL ? old_ctree->dset_stream.blob_off : 0, old_ctree != NULL ? old_ctree->dset_stream.blob_len : 0, old_ctree != NULL ? old_ctree->dset_stream.raw_off : 0, old_ctree != NULL ? old_ctree->dset_stream.raw_len : 0, &dset_rng.blob_off, &patches[npatches]);
	if (dset_rng.raw_len > 0 && patches[npatches].index != NULL) npatches++;
	if (lazy_rng.raw_len > 0 && !pack_stopped(out))
		lazy_rng.blob_len = sift_scope_pack_opt_subs(raw_obj, lazy_rng.raw_off, lazy_rng.raw_len, &opt_dir_rng, SIFT_OPT_STREAM_MAGIC_GROUP, out->mark != NULL && !small_stream(lazy_rng.raw_len) ? SIFT_SCOPE_DERIVED_LEVEL : stream_level(lazy_rng.raw_len), out, old_ctree, old_ctree != NULL ? old_ctree->lazy_groups.blob_off : 0, old_ctree != NULL ? old_ctree->lazy_groups.blob_len : 0, old_ctree != NULL ? old_ctree->lazy_groups.raw_off : 0, old_ctree != NULL ? old_ctree->lazy_groups.raw_len : 0, &lazy_rng.blob_off, &patches[npatches]);
	if (lazy_rng.raw_len > 0 && patches[npatches].index != NULL) npatches++;
	if (opt_dir_rng.raw_len > 0 && !pack_stopped(out))
		opt_dir_rng.blob_len = sift_scope_pack_opt_dir(raw_obj, opt_dir_rng.raw_off, opt_dir_rng.raw_len,
													   out, old_ctree, &opt_dir_rng.blob_off);
	if (em_raw_len > 0 && out->mark != NULL)
	{
		em_off = out->len;
		em_len = sift_scope_em_pack(raw_obj, em_start, em_raw_len, em_sec_len, pair_data, old_ctree, out);
	}
	else if (!pack_aux_subs(raw_obj, em_start, em_raw_len, NULL, 0, out, old_ctree,
				  old_ctree != NULL ? old_ctree->em_off : 0, old_ctree != NULL ? old_ctree->em_len : 0,
				  old_ctree != NULL ? old_ctree->em_start : 0, old_ctree != NULL ? (old_ctree->route_start - old_ctree->em_start) : 0,
				  &em_off, &em_len, patches, &npatches))
		goto cleanup;
	if (!pack_aux_subs(raw_obj, dict_start, dict_raw_len, NULL, 0, out, old_ctree,
				  old_ctree != NULL ? old_ctree->dict_off : 0, old_ctree != NULL ? old_ctree->dict_len : 0,
				  old_ctree != NULL ? old_ctree->dict_start : 0, old_ctree != NULL ? (old_ctree->em_start - old_ctree->dict_start) : 0,
				  &dict_off, &dict_len, patches, &npatches))
		goto cleanup;
	if (cold.monthmap.raw_len > 0)
	{
		ScopeSubIndexPatch patch = {0};

		cold.monthmap.blob_off = out->len;
		if (out->mark_reused != NULL && old_ctree != NULL && old_ctree->cow != NULL &&
			old_ctree->monthmap.raw_len == cold.monthmap.raw_len && old_ctree->monthmap.blob_len > 0 &&
			sift_scpool_same_source(raw_obj, cold.monthmap.raw_off, cold.monthmap.raw_len, old_ctree, old_ctree->monthmap.raw_off) &&
			out->mark_reused(out->arg, old_ctree->monthmap.blob_off, old_ctree->monthmap.blob_len, SEC_SCOPE_COW_MM))
		{
			cold.monthmap.blob_len = old_ctree->monthmap.blob_len; out->len += cold.monthmap.blob_len;
		}
		else
		{
			cold.monthmap.blob_len = sift_scope_pack_subs_to(raw_obj, cold.monthmap.raw_off, cold.monthmap.raw_len,
															NULL, 0, SIFT_SCOPE_BULK_LEVEL, out, NULL, &patch);
			if (pack_stopped(out)) goto cleanup;
			if (patch.index != NULL) patches[npatches++] = patch;
			out->mark(out->arg, cold.monthmap.blob_off, cold.monthmap.blob_len, SEC_SCOPE_COW_MM);
		}
		out->write_at(out->arg, monthmap_meta, &cold.monthmap, sizeof(cold.monthmap));
	}
	cth.chunks_off = chunks_off;
	if (out->write_at != NULL)
	{
		out->write_at(out->arg, hdr_off, &cth, sizeof(cth));
		out->write_at(out->arg, chunks_off, chunks, (uint64) nchunks * sizeof(*chunks));
		out->write_at(out->arg, em_meta_off, &em_off, sizeof(em_off));
		out->write_at(out->arg, em_meta_off + sizeof(em_off), &em_len, sizeof(em_len));
		out->write_at(out->arg, dict_meta_off, &dict_off, sizeof(dict_off));
		out->write_at(out->arg, dict_meta_off + sizeof(dict_off), &dict_len, sizeof(dict_len));
		out->write_at(out->arg, dset_meta_off, &dset_rng, sizeof(dset_rng));
		out->write_at(out->arg, lazy_meta_off, &lazy_rng, sizeof(lazy_rng));
		if (cth.version >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT)
			out->write_at(out->arg, opt_dir_meta_off, &opt_dir_rng, sizeof(opt_dir_rng));
		for (uint32 p = 0; p < npatches; p++)
			out->write_at(out->arg, patches[p].idx_off, patches[p].index, (uint64) patches[p].nsub * sizeof(ScopeSubChunk));
	}
	else if (out->read == NULL)
	{
		StringInfo	si = out->arg;

		memcpy(si->data + hdr_off, &cth, sizeof(cth));
		memcpy(si->data + chunks_off, chunks, (Size) nchunks * sizeof(*chunks));
		memcpy(si->data + em_meta_off, &em_off, sizeof(em_off));
		memcpy(si->data + em_meta_off + sizeof(em_off), &em_len, sizeof(em_len));
		memcpy(si->data + dict_meta_off, &dict_off, sizeof(dict_off));
		memcpy(si->data + dict_meta_off + sizeof(dict_off), &dict_len, sizeof(dict_len));
		memcpy(si->data + dset_meta_off, &dset_rng, sizeof(dset_rng));
		memcpy(si->data + lazy_meta_off, &lazy_rng, sizeof(lazy_rng));
		if (cth.version >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT)
			memcpy(si->data + opt_dir_meta_off, &opt_dir_rng, sizeof(opt_dir_rng));
		for (uint32 p = 0; p < npatches; p++)
			memcpy(si->data + patches[p].idx_off, patches[p].index, (Size) patches[p].nsub * sizeof(ScopeSubChunk));
	}
#ifdef SIFT_TESTING
	sift_f2_scope_opt_stats.dset_packed_bytes = (int64) dset_rng.blob_len;
	sift_f2_scope_opt_stats.lazy_group_packed_bytes = (int64) lazy_rng.blob_len;
	sift_f2_scope_chunk_stats.hot_packed_bytes = 0;
	sift_f2_scope_chunk_stats.cold_packed_bytes = 0;
	sift_f2_scope_chunk_stats.header_packed_bytes = cth.hot_hdr_len;
	sift_f2_scope_chunk_stats.route_packed_bytes = cth.reserved[1];
	sift_f2_scope_chunk_stats.entity_month_packed_bytes = em_len;
	sift_f2_scope_chunk_stats.dict_packed_bytes = dict_len;
	sift_f2_scope_chunk_stats.monthmap_packed_bytes = cold.monthmap.blob_len;
	for (uint16 c = 0; c < nchunks; c++)
	{
		sift_f2_scope_chunk_stats.hot_packed_bytes += chunks[c].hot_len;
		sift_f2_scope_chunk_stats.cold_packed_bytes += chunks[c].cold_len;
	}
#endif
	complete = true;

cleanup:
	for (uint32 p = 0; p < npatches; p++)
		pfree(patches[p].index);
	pfree(chunks);
	return complete;
}
