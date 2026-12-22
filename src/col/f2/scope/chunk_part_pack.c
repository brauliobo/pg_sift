/* L1 exact-delta byte transposition and LZ4 hot-header packing for Format 2 scope chunks. */
#include "postgres.h"

#include "col/compress.h"
#include "col/f2/cube/emit_stream.h"
#include "col/f2/cube/wire.h"
#include "col/f2/scope/chunk_cow.h"
#include "col/f2/scope/chunk_tree.h"
#include "core/cmp.h"

bool
sift_scope_l1_exact_delta(char *to, const char *from, uint64 off, uint32 len, uint64 cold_end,
						  const ScopePlaneSpan *spans, uint32 nspans, bool put)
{
	const ScopePlaneSpan *l1_span = NULL;
	uint64		footer_off,
				pool_len = 0,
				padded_pool,
				l1_off;
	uint32		footer_nrec = 0,
				footer_flags = 0;
	bool		moved = false;

	for (uint32 i = 0; i < nspans; i++)
		if (spans[i].width == sizeof(SiftScopeL1Node) && (uint64) spans[i].off < cold_end)
		{
			l1_span = &spans[i];
			break;
		}
	if (l1_span == NULL || l1_span->nrec == 0)
		return false;
	footer_off = (uint64) l1_span->off + (uint64) l1_span->nrec * sizeof(SiftScopeL1Node);
	if ((uint64) l1_span->off < off || footer_off + 16 > off + len)
		return false;
	memcpy(&footer_nrec, from + (footer_off - off), sizeof(footer_nrec));
	memcpy(&footer_flags, from + (footer_off - off) + 4, sizeof(footer_flags));
	memcpy(&pool_len, from + (footer_off - off) + 8, sizeof(pool_len));
	if (footer_nrec != l1_span->nrec || (footer_flags & SIFT_SEC_FOOTER_OFF64) != 0 || pool_len > l1_span->off)
		return false;
	padded_pool = (pool_len + 7) & ~UINT64CONST(7);
	if (padded_pool > l1_span->off)
		return false;
	l1_off = (uint64) l1_span->off - padded_pool;
	if (l1_off < off)
		return false;
	for (uint32 r = 0; r < l1_span->nrec; r++)
	{
		SiftScopeL1Node nd;
		uint32		nm,
					at;
		uint64		stack_buf[SIFT_SCOPE_EXACT_MEMBERS];
		uint64	   *tmp;

		memcpy(&nd, from + ((uint64) l1_span->off - off) + (uint64) r * sizeof(nd), sizeof(nd));
		if (nd.bloom_len == 0 || (nd.flags & SIFT_L1_HAS_BLOOM) || (nd.bloom_len & 7) != 0)
			continue;
		nm = nd.bloom_len / 8;
		if (nm <= 1 || (uint64) nd.bloom_off + nd.bloom_len > pool_len)
			continue;
		if (!moved)
		{
			if (to != from)
				memcpy(to, from, len);
			moved = true;
		}
		at = (uint32) (l1_off + nd.bloom_off - off);
		tmp = nm <= SIFT_SCOPE_EXACT_MEMBERS ? stack_buf : palloc((Size) nm * sizeof(uint64));
		if (put)
		{
			uint64		prev = 0;

			for (uint32 j = 0; j < nm; j++)
			{
				uint64		v;

				memcpy(&v, from + at + (Size) j * 8, 8);
				tmp[j] = v - prev;
				prev = v;
			}
			for (uint32 j = 0; j < nm; j++)
				for (uint32 b = 0; b < 8; b++)
					to[at + b * nm + j] = ((const char *) tmp)[(Size) j * 8 + b];
		}
		else
		{
			uint64		acc = 0;

			for (uint32 j = 0; j < nm; j++)
				for (uint32 b = 0; b < 8; b++)
					((char *) tmp)[(Size) j * 8 + b] = from[at + b * nm + j];
			for (uint32 j = 0; j < nm; j++)
			{
				acc += tmp[j];
				memcpy(to + at + (Size) j * 8, &acc, 8);
			}
		}
		if (tmp != stack_buf)
			pfree(tmp);
	}
	return moved;
}

void
sift_scope_lz4_pack(const char *raw, uint64 len, StringInfo out)
{
	const Size	cap = len > 0 && sift_colz_available(SIFT_CC_ALG_LZ4) ? sift_colz_bound(SIFT_CC_ALG_LZ4, len) : 0;
	Size		clen = 0;
	char	   *packed = NULL;

	if (len >= MaxAllocSize)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("scope summary hot header exceeds size limit"),
						errhint("Use fewer keys per member or cluster the scope.")));
	initStringInfo(out);
	if (cap > 0 && cap <= MaxAllocSize)
	{
		packed = palloc(cap);
		clen = sift_colz_compress(SIFT_CC_ALG_LZ4, 9, raw, len, packed, cap);
	}
	if (clen > 0 && clen < (Size) len)
		appendBinaryStringInfo(out, packed, (int) clen);
	else
		appendBinaryStringInfo(out, raw, (int) len);
	if (packed != NULL)
		pfree(packed);
}

bool
sift_scope_chunk_next_reusable(const SiftScopeSection *obj, const ScopeChunkReader *old, bool hot,
							   uint32 *ref_i, uint16 *chunk_k, const bool *selected,
							   uint64 cursor, uint64 limit, bool skip_empty,
							   uint16 *k_out, uint64 *len_out, uint64 *dst_out)
{
	const SiftScopePool *p = obj->arg;
	const uint64 *start = hot ? old->hot_start : old->cold_start;
	const uint64 base = hot ? old->cold_end : 0;

	while (*ref_i < p->nrefs)
	{
		const SiftScopePoolRef *ref = &p->refs[*ref_i];

		if (*chunk_k == UINT16_MAX)
			*chunk_k = sift_u64_lower_bound(start, old->hdr.nchunks, Max(ref->source.off, base) - base);
		while (*chunk_k < old->hdr.nchunks && base + start[*chunk_k + 1] <= ref->source.off + ref->len)
		{
			const uint16 k = (*chunk_k)++;
			const ScopeKeyRangeChunk *was = &old->chunks[k];
			const uint64 src = base + start[k];
			const uint64 len = start[k + 1] - start[k];
			const uint64 dst = ref->off + (src - ref->source.off) - obj->off;
			const uint64 packed = hot ? was->hot_off : was->cold_off;
			const uint32 packed_len = hot ? was->hot_len : was->cold_len;

			if (selected[k] || (skip_empty && len == 0) || dst < cursor || dst + len > limit)
				continue;
			if ((packed & SIFT_SCOPE_EXTENT_BIT) == 0 &&
				!(old->cow != NULL && packed_len > 0 &&
				  sift_scope_cow_has_range(old->cow, packed, packed_len, SEC_SCOPE_COW_CHUNK)))
				continue;
			*k_out = k;
			*len_out = len;
			*dst_out = dst;
			return true;
		}
		(*ref_i)++;
		*chunk_k = UINT16_MAX;
	}
	return false;
}

uint32
sift_scope_opt_prepare_sub(SiftScopeWrite *out, uint64 base_off, ScopeOptSubEntry *ent,
						   const SiftScopeSection *raw_obj, uint64 raw_off,
						   char **raw_buf, Size *raw_cap)
{
	const uint32 rlen = ent->raw_len;
	uint32		crc;

	if (rlen > *raw_cap)
	{
		*raw_cap = rlen;
		*raw_buf = *raw_buf == NULL ? palloc(*raw_cap) : repalloc(*raw_buf, *raw_cap);
	}
	sift_scope_chunk_raw_read(raw_obj, raw_off, rlen, *raw_buf);
	crc = sift_crc32c(*raw_buf, rlen);
	ent->crc = crc;
	ent->blob_off = out->len - base_off;
	return crc;
}

ScopeOptSubEntry *
sift_scope_opt_read_old_ents(ScopeChunkReader *old_ctree, uint64 old_blob_off,
							 uint64 old_blob_len, uint32 *old_cnt_out)
{
	uint32		om = 0, oc = 0;

	*old_cnt_out = 0;
	if (old_ctree == NULL || old_blob_len < 2 * sizeof(uint32))
		return NULL;
	sift_scope_ctree_packed_read(old_ctree, old_blob_off, sizeof(om), &om);
	if (om != SIFT_SCOPE_OPT_VAR_BIT)
		return NULL;
	sift_scope_ctree_packed_read(old_ctree, old_blob_off + old_blob_len - sizeof(oc), sizeof(oc), &oc);
	if (oc == 0 || (uint64) oc * sizeof(ScopeOptSubEntry) + 2 * sizeof(uint32) > old_blob_len)
		return NULL;
	{
		const uint64 oidx = old_blob_off + old_blob_len - sizeof(uint32) - (uint64) oc * sizeof(ScopeOptSubEntry);
		ScopeOptSubEntry *old_ents = palloc((Size) oc * sizeof(ScopeOptSubEntry));

		sift_scope_ctree_packed_read(old_ctree, oidx, (uint64) oc * sizeof(ScopeOptSubEntry), old_ents);
		*old_cnt_out = oc;
		return old_ents;
	}
}

void
sift_scope_opt_compress_sub(SiftScopeWrite *out, ScopeOptSubEntry *ent,
							const char *raw_buf, uint32 rlen, int level,
							char **comp_buf, Size *comp_cap)
{
	const Size	bound = Max(sift_colz_bound(SIFT_CC_ALG_ZSTD, rlen), (Size) rlen);
	Size		clen;

	if (bound > *comp_cap)
	{
		*comp_cap = bound;
		*comp_buf = *comp_buf == NULL ? palloc(*comp_cap) : repalloc(*comp_buf, *comp_cap);
	}
	clen = sift_colz_compress(SIFT_CC_ALG_ZSTD, level, raw_buf, rlen, *comp_buf, bound);
	if (clen > 0 && clen < (Size) rlen)
	{
		sift_scope_write(out, *comp_buf, clen);
		ent->comp_len = (uint32) clen;
	}
	else
	{
		sift_scope_write(out, raw_buf, rlen);
		ent->comp_len = rlen | SIFT_SCOPE_OPT_RAW_BIT;
	}
}

uint16
sift_scope_preserve_stream_direct(const SiftScopeSection *obj, const ScopeChunkReader *old, bool hot,
								  uint64 stream_start, uint64 stream_end, ScopeStreamSeg *segs)
{
	const SiftScopePool *p = obj->arg;
	const uint64 *start = hot ? old->hot_start : old->cold_start;
	bool		selected[SIFT_SCOPE_CTREE_MAX_CHUNKS] = {0};
	uint64		cursor = stream_start,
				reused_bytes = 0;
	uint16		n = 0;

	if (stream_end <= stream_start || old == NULL || start == NULL ||
		obj->read != sift_scpool_read || p->borrow_source != old)
		return 0;
	uint32		ref_i = 0;
	uint16		chunk_k = UINT16_MAX, k;
	uint64		len, dst;

	while (sift_scope_chunk_next_reusable(obj, old, hot, &ref_i, &chunk_k, selected,
										  cursor, stream_end, true, &k, &len, &dst))
	{
		const ScopeKeyRangeChunk *was = &old->chunks[k];
			while (cursor < dst)
			{
				const uint64 take = Min(dst - cursor, (uint64) SIFT_SCOPE_CHUNK_BYTES);

				if (n >= SIFT_SCOPE_CTREE_MAX_CHUNKS)
					return 0;
				segs[n++] = (ScopeStreamSeg) {.off = cursor, .len = take};
				cursor += take;
			}
			if (n >= SIFT_SCOPE_CTREE_MAX_CHUNKS)
				return 0;
			segs[n++] = (ScopeStreamSeg) {.off = dst, .len = len, .reused = k + 1,
				.k0 = was->key_first, .k1 = was->key_first + was->key_count, .has_keys = was->key_count > 0};
			selected[k] = true;
			reused_bytes += len;
			cursor = dst + len;
	}
	while (cursor < stream_end)
	{
		const uint64 take = Min(stream_end - cursor, (uint64) SIFT_SCOPE_CHUNK_BYTES);

		if (n >= SIFT_SCOPE_CTREE_MAX_CHUNKS)
			return 0;
		segs[n++] = (ScopeStreamSeg) {.off = cursor, .len = take};
		cursor += take;
	}
	if (reused_bytes == 0 || reused_bytes * 4 < (stream_end - stream_start) * 3)
		return 0;
	return n;
}

void
sift_scope_fill_chunk_keys(const SiftScopeSection *raw_obj, const ScopeKeyLayout *kl,
						   const ScopeChunkReader *old_ctree, bool stable_cow, bool direct,
						   const ScopeStreamSeg *hot_segs, uint16 nhot_segs,
						   const ScopeStreamSeg *cold_segs, uint16 ncold_segs,
						   ScopeKeyRangeChunk *chunks, uint16 nchunks)
{
	uint32		min_k = 0;

	if (kl->l2_roots_base == 0)
		return;
	for (uint16 c = 0; c < nchunks; c++)
	{
		const bool	use_hot = c < nhot_segs && hot_segs[c].has_keys;
		const ScopeStreamSeg *arr = use_hot ? hot_segs : cold_segs;
		const uint16 narr = use_hot ? nhot_segs : ncold_segs;
		const ScopeStreamSeg *ks = use_hot ? &hot_segs[c] :
			(c < ncold_segs && cold_segs[c].has_keys) ? &cold_segs[c] : NULL;
		SiftScopeL2Root r0, r1;
		uint32		k0, k1;

		if (ks == NULL)
			continue;
		if (ks->reused > 0 && direct && old_ctree != NULL)
		{
			const ScopeKeyRangeChunk *was = &old_ctree->chunks[ks->reused - 1];

			if (was->key_count > 0 && was->key_first + was->key_count <= kl->nkeys)
			{
				chunks[c].key_first = was->key_first;
				chunks[c].key_count = was->key_count;
				chunks[c].key_lo = was->key_lo;
				chunks[c].key_hi = was->key_hi;
				chunks[c].l1_first = was->l1_first;
				chunks[c].l1_count = was->l1_count;
				min_k = Max(min_k, was->key_first + was->key_count);
				continue;
			}
		}
		k0 = ks->k0;
		k1 = ks->k1;
		if (ks->reused > 0)
		{
			const ScopeKeyRangeChunk *was = &old_ctree->chunks[ks->reused - 1];

			k0 = sift_scope_chunk_key_bound(kl, was->key_lo, false);
			k1 = sift_scope_chunk_key_bound(kl, was->key_hi, true);
		}
		else if (stable_cow && old_ctree != NULL)
		{
			if (k0 < min_k)
				k0 = min_k;
			for (uint16 nc = c + 1; nc < narr; nc++)
				if (arr[nc].reused > 0 && arr[nc].has_keys)
				{
					const ScopeKeyRangeChunk *nxt = &old_ctree->chunks[arr[nc].reused - 1];
					const uint32 upper = sift_scope_chunk_key_bound(kl, nxt->key_lo, false);

					if (k1 > upper)
						k1 = upper;
					break;
				}
		}
		if (k0 >= k1)
			continue;
		min_k = Max(min_k, k1);
		chunks[c].key_first = k0;
		chunks[c].key_count = k1 - k0;
		sift_scope_chunk_raw_read(raw_obj, kl->l2_roots_base + (uint64) k0 * sizeof(r0), sizeof(r0), &r0);
		sift_scope_chunk_raw_read(raw_obj, kl->l2_roots_base + (uint64) (k1 - 1) * sizeof(r1), sizeof(r1), &r1);
		chunks[c].key_lo = r0.scope_key;
		chunks[c].key_hi = r1.scope_key;
		chunks[c].l1_first = r0.l1_first;
		chunks[c].l1_count = r1.l1_first + r1.l1_count >= r0.l1_first ? (r1.l1_first + r1.l1_count) - r0.l1_first : 0;
	}
}

static void
route_blocks_add(ScopeOptSubEntry **arr, uint32 *cnt, uint32 *cap, uint64 off, uint64 end)
{
	while (off < end)
	{
		const uint32 step = (uint32) Min((uint64) SIFT_SCOPE_CHUNK_BYTES, end - off);

		if (*cnt == *cap)
		{
			*cap = *cap == 0 ? 16 : *cap * 2;
			/* check-memory: allow bounded by route section sub-chunks */
			*arr = *arr == NULL ? palloc(*cap * sizeof(**arr)) : repalloc(*arr, *cap * sizeof(**arr));
		}
		(*arr)[(*cnt)++] = (ScopeOptSubEntry) {.raw_off = off, .raw_len = step};
		off += step;
	}
}

uint64
sift_scope_pack_route_subs(const SiftScopeSection *raw_obj, const SiftScopeSecEntry *dir, uint32 nsec,
						   uint64 route_start, uint64 route_raw_len, int level, SiftScopeWrite *out,
						   ScopeChunkReader *old_ctree, uint64 *out_off)
{
	const uint64 route_end = route_start + route_raw_len;
	SiftScopeSecEntry secs[SIFT_SCOPE_SECTIONS_CAP];
	uint32		ns = 0, cnt = 0, cap = 0, old_cnt = 0;
	const uint32 marker = SIFT_SCOPE_OPT_VAR_BIT;
	ScopeOptSubEntry *ents = NULL, *old_ents = NULL;
	uint64		pos = 0, base_off;
	uint64		old_blob_off = old_ctree != NULL ? old_ctree->hdr.reserved[0] : 0;
	uint64		old_blob_len = old_ctree != NULL ? old_ctree->hdr.reserved[1] : 0;
	char	   *raw_buf = NULL, *comp_buf = NULL;
	Size		raw_cap = 0, comp_cap = 0;

	*out_off = out->len;
	if (route_raw_len == 0)
		return 0;
	for (uint32 i = 0; i < nsec && ns < SIFT_SCOPE_SECTIONS_CAP; i++)
		if (dir[i].len > 0 && dir[i].off >= route_start && dir[i].off < route_end)
			secs[ns++] = dir[i];
	for (uint32 i = 1; i < ns; i++)
	{
		SiftScopeSecEntry cur = secs[i];
		uint32		j = i;

		while (j > 0 && secs[j - 1].off > cur.off)
		{
			secs[j] = secs[j - 1];
			j--;
		}
		secs[j] = cur;
	}
	for (uint32 i = 0; i < ns; i++)
	{
		const uint64 lo = secs[i].off - route_start;
		const uint64 hi = Min(route_raw_len, lo + secs[i].len);

		if (lo > pos)
			route_blocks_add(&ents, &cnt, &cap, pos, lo);
		if (hi > lo)
			route_blocks_add(&ents, &cnt, &cap, lo, hi);
		pos = Max(pos, hi);
	}
	if (pos < route_raw_len)
		route_blocks_add(&ents, &cnt, &cap, pos, route_raw_len);
	old_ents = sift_scope_opt_read_old_ents(old_ctree, old_blob_off, old_blob_len, &old_cnt);
	base_off = out->len;
	sift_scope_write(out, &marker, sizeof(marker));
	for (uint32 i = 0; i < cnt; i++)
	{
		const uint32 rlen = ents[i].raw_len;
		bool		reused = false;
		uint32		crc;

		CHECK_FOR_INTERRUPTS();
		if (out->mark_reused != NULL && old_ctree != NULL && old_ctree->cow != NULL && old_ents != NULL)
		{
			for (uint32 j = 0; j < old_cnt; j++)
			{
				const uint32 clen = old_ents[j].comp_len & ~SIFT_SCOPE_OPT_RAW_BIT;

				if (old_ents[j].raw_len == rlen && clen > 0 && old_ents[j].blob_off + clen <= old_blob_len &&
					sift_scpool_same_source(raw_obj, route_start + ents[i].raw_off, rlen,
											old_ctree, old_ctree->route_start + old_ents[j].raw_off) &&
					out->mark_reused(out->arg, old_blob_off + old_ents[j].blob_off, clen, SEC_SCOPE_COW_CHUNK))
				{
					ents[i].crc = old_ents[j].crc;
					ents[i].blob_off = out->len - base_off;
					ents[i].comp_len = old_ents[j].comp_len;
					out->len += clen;
					reused = true;
					break;
				}
			}
		}
		if (reused)
			continue;
		crc = sift_scope_opt_prepare_sub(out, base_off, &ents[i], raw_obj, route_start + ents[i].raw_off, &raw_buf, &raw_cap);
		if (old_ents != NULL && out->mark_reused != NULL)
		{
			for (uint32 j = 0; j < old_cnt; j++)
			{
				const uint32 clen = old_ents[j].comp_len & ~SIFT_SCOPE_OPT_RAW_BIT;

				if (old_ents[j].raw_len == rlen && old_ents[j].crc == crc && clen > 0 &&
					old_ents[j].blob_off + clen <= old_blob_len &&
					out->mark_reused(out->arg, old_blob_off + old_ents[j].blob_off, clen, SEC_SCOPE_COW_CHUNK))
				{
					ents[i].comp_len = old_ents[j].comp_len;
					out->len += clen;
					reused = true;
					break;
				}
			}
		}
		if (!reused)
		{
			sift_scope_opt_compress_sub(out, &ents[i], raw_buf, rlen, level, &comp_buf, &comp_cap);
			if (out->mark != NULL && out->len > base_off + ents[i].blob_off)
				out->mark(out->arg, base_off + ents[i].blob_off,
						  out->len - (base_off + ents[i].blob_off), SEC_SCOPE_COW_CHUNK);
		}
	}
	sift_scope_write(out, ents, (uint64) cnt * sizeof(ScopeOptSubEntry));
	sift_scope_write(out, &cnt, sizeof(cnt));
	if (raw_buf != NULL) pfree(raw_buf);
	if (comp_buf != NULL) pfree(comp_buf);
	if (old_ents != NULL) pfree(old_ents);
	pfree(ents);
	return out->len - base_off;
}

uint64
sift_scope_pack_opt_dir(const SiftScopeSection *raw_obj, uint64 start, uint64 raw_len,
						SiftScopeWrite *out, ScopeChunkReader *old_ctree, uint64 *new_blob_off)
{
	const uint32 nblk = (uint32) ((raw_len + SIFT_SCOPE_OPT_DIR_BLK - 1) / SIFT_SCOPE_OPT_DIR_BLK);
	const uint32 marker = SIFT_SCOPE_OPT_VAR_BIT;
	const uint64 old_blob_off = old_ctree != NULL ? old_ctree->opt_dir.blob_off : 0;
	const uint64 old_blob_len = old_ctree != NULL ? old_ctree->opt_dir.blob_len : 0;
	uint32		old_cnt = 0;
	ScopeOptSubEntry *old_ents;
	ScopeOptSubEntry *ents;
	char	   *raw_buf;
	char	   *comp_buf;
	Size		comp_cap;
	uint64		base_off;

	*new_blob_off = out->len;
	if (raw_len == 0)
		return 0;
	old_ents = sift_scope_opt_read_old_ents(old_ctree, old_blob_off, old_blob_len, &old_cnt);
	ents = palloc0((Size) nblk * sizeof(*ents));
	raw_buf = palloc(SIFT_SCOPE_OPT_DIR_BLK);
	comp_cap = sift_colz_available(SIFT_CC_ALG_LZ4) ? sift_colz_bound(SIFT_CC_ALG_LZ4, SIFT_SCOPE_OPT_DIR_BLK) : SIFT_SCOPE_OPT_DIR_BLK;
	comp_buf = palloc(Max(comp_cap, (Size) SIFT_SCOPE_OPT_DIR_BLK));
	base_off = out->len;
	sift_scope_write(out, &marker, sizeof(marker));
	for (uint32 i = 0; i < nblk; i++)
	{
		const uint64 roff = (uint64) i * SIFT_SCOPE_OPT_DIR_BLK;
		const uint32 rlen = (uint32) Min((uint64) SIFT_SCOPE_OPT_DIR_BLK, raw_len - roff);
		uint32		crc;
		bool		reused = false;

		CHECK_FOR_INTERRUPTS();
		sift_scope_chunk_raw_read(raw_obj, start + roff, rlen, raw_buf);
		crc = sift_crc32c(raw_buf, rlen);
		ents[i].raw_off = roff;
		ents[i].raw_len = rlen;
		ents[i].crc = crc;
		ents[i].blob_off = out->len - base_off;
		if (i < old_cnt && old_ents[i].raw_len == rlen && old_ents[i].crc == crc)
		{
			const uint32 clen = old_ents[i].comp_len & ~SIFT_SCOPE_OPT_RAW_BIT;

			if (out->mark_reused != NULL && clen > 0 && old_ents[i].blob_off + clen <= old_blob_len &&
				out->mark_reused(out->arg, old_blob_off + old_ents[i].blob_off, clen, SEC_SCOPE_COW_CHUNK))
			{
				ents[i].comp_len = old_ents[i].comp_len;
				out->len += clen;
				continue;
			}
			if (clen > 0 && old_ents[i].blob_off + clen <= old_blob_len)
			{
				if (clen > comp_cap)
				{
					comp_cap = clen;
					comp_buf = repalloc(comp_buf, comp_cap);
				}
				sift_scope_ctree_packed_read(old_ctree, old_blob_off + old_ents[i].blob_off, clen, comp_buf);
				sift_scope_write(out, comp_buf, clen);
				ents[i].comp_len = old_ents[i].comp_len;
				reused = true;
			}
		}
		if (!reused)
		{
			Size		clen = sift_colz_available(SIFT_CC_ALG_LZ4)
				? sift_colz_compress(SIFT_CC_ALG_LZ4, 0, raw_buf, rlen, comp_buf, comp_cap) : 0;

			if (clen > 0 && clen < rlen)
			{
				sift_scope_write(out, comp_buf, (uint64) clen);
				ents[i].comp_len = (uint32) clen;
			}
			else
			{
				sift_scope_write(out, raw_buf, rlen);
				ents[i].comp_len = rlen | SIFT_SCOPE_OPT_RAW_BIT;
			}
		}
		if (out->mark != NULL && out->len > base_off + ents[i].blob_off)
			out->mark(out->arg, base_off + ents[i].blob_off,
					  out->len - (base_off + ents[i].blob_off), SEC_SCOPE_COW_CHUNK);
	}
	sift_scope_write(out, ents, (uint64) nblk * sizeof(*ents));
	sift_scope_write(out, &nblk, sizeof(nblk));
	pfree(raw_buf);
	pfree(comp_buf);
	if (old_ents != NULL) pfree(old_ents);
	pfree(ents);
	return out->len - base_off;
}
