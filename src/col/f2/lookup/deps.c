#include "postgres.h"
#include "core/bounds.h"

#include "common/hashfn.h"
#include "utils/memutils.h"

#include "col/f2/journal.h"
#include "col/f2/meta.h"
#include "col/f2/lookup/cache.h"
#include "col/f2/lookup/deps.h"
#include "col/f2/preagg/stats_test.h"
#include "col/f2/part/format.h"
#include "col/f2/part/tags.h"
#include "col/granule/granule.h"
#include "core/cmp.h"
#include "core/span.h"
#include "core/steps.h"

uint32
sift_lookup_spec_sig(AttrNumber lk_attr, AttrNumber key0, AttrNumber key1)
{
	int16		atts[3] = {lk_attr, key0, key1};
	uint32		sig = DatumGetUInt32(hash_bytes((const unsigned char *) atts, sizeof(atts))) & SIFT_KJ_SPEC_MASK;

	if (sig == 0 || sig == SIFT_KJ_MULTI_SPEC)
		sig = 1;
	return sig;
}

uint64
sift_map_key_hash(uint32 spec_sig,
				  const char *p0, uint32 len0,
				  const char *p1, uint32 len1,
				  const char *p2, uint32 len2)
{
	sift_phase_visit(sift_resource_id(col_lookup_deps, map_key_hash_visits, count));
	uint64		h = hash_bytes_extended((const unsigned char *) &spec_sig, sizeof(spec_sig),
										UINT64CONST(0x9e3779b97f4a7c15));
	const char *ps[3] = {p0, p1, p2};
	const uint32 lens[3] = {len0, len1, len2};

	for (int i = 0; i < 3; i++)
	{
		uint32		tag = ps[i] != NULL ? lens[i] : PG_UINT32_MAX;

		h = hash_bytes_extended((const unsigned char *) &tag, sizeof(tag), h);
		if (ps[i] != NULL && lens[i] > 0)
			h = hash_bytes_extended((const unsigned char *) ps[i], lens[i], h);
	}
	return h;
}

uint64
sift_lookup_bloom_mask(uint64 val)
{
	uint64		h1 = val ^ (val >> 33);
	uint64		h2;

	h1 *= UINT64CONST(0xff51afd7ed558ccd);
	h1 ^= h1 >> 33;
	h2 = h1 * UINT64CONST(0xc4ceb9fe1a85ec53);
	h2 ^= h2 >> 33;
	return (UINT64_C(1) << (h1 & 63)) | (UINT64_C(1) << (h2 & 63));
}

static bool
range_overlaps_sorted(const SiftConnKeys *keys, int64 lo, int64 hi)
{
	sift_phase_visit(sift_resource_id(col_lookup_deps, range_overlaps_sorted_visits, count));
	uint32		l = 0;
	uint32		r = keys->n;

	if (keys->n == 0 || lo > hi)
		return false;
	if (keys->keys[keys->n - 1] < lo || keys->keys[0] > hi)
		return false;
	while (l < r)
	{
		uint32		m = l + (r - l) / 2;

		if (keys->keys[m] < lo)
			l = m + 1;
		else
			r = m;
	}
	return l < keys->n && keys->keys[l] <= hi;
}

bool
sift_i64_sets_intersect(const uint8 *a, uint32 na, const SiftConnKeys *b)
{
	sift_phase_visit(sift_resource_id(col_lookup_deps, i64_sets_intersect_visits, count));
	return sift_i64_sets_intersect_impl(a, 0, 0, false, na, b);
}

static bool
bloom_may_match(uint64 bloom, const SiftConnKeys *keys, uint64 union_mask)
{
	sift_phase_visit(sift_resource_id(col_lookup_deps, bloom_may_match_visits, count));
	if (bloom == 0 || keys->n == 0)
		return false;
	if (union_mask != 0 && (bloom & union_mask) == 0)
		return false;
	/* A 64-bit 2-bit bloom filter saturates past ~32 keys; avoid O(keys->n) probing. */
	if (keys->n > 32)
		return true;
	for (uint32 i = 0; i < keys->n; i++)
	{
		uint64		mask = sift_lookup_bloom_mask((uint64) keys->keys[i]);

		if ((bloom & mask) == mask)
			return true;
	}
	return false;
}

static inline bool
deps_codec_valid(uint16 codec, uint16 version, bool is_fk)
{
	return codec == SIFT_LDEP_CODEC_NONE || codec == SIFT_LDEP_CODEC_FIXED64 || codec == SIFT_LDEP_CODEC_BLOOM_ONLY ||
		(is_fk && version == SIFT_LOOKUP_DEPS_VERSION_V2 && codec == SIFT_LDEP_CODEC_PACKED_OFF);
}

static inline bool
deps_spec_valid(uint64 spec)
{ return (spec >> 48) == SIFT_KJ_SPEC_ENC_TAG && ((spec >> 32) & 0xFFFFU) != 0 && ((spec >> 16) & 0xFFFFU) != 0; }

static inline bool
deps_range_ok(uint32 off, uint64 bytes, uint64 dir_end, uint64 len)
{
	return bytes == 0 || (off >= dir_end && sift_range_within(off, bytes, len));
}

const char *
sift_deps_pool_parse(const void *sec, uint64 dir_end, uint64 data_bytes,
					 bool check_monotonic, uint64 *pool_off_out,
					 uint32 *nstrings_out, const uint32 **offs_out,
					 const char **bytes_out)
{
	const char *base = (const char *) sec;
	SiftLookupDepsPoolTrailer tr;
	uint64		trailer_off;
	uint32		nstrings;
	uint64		hdr_bytes;
	uint64		str_bytes;
	const uint32 *offs;

	sift_phase_visit(sift_resource_id(col_lookup_deps_v2, deps_pool_parse_visits, count));
	if (data_bytes < sizeof(tr))
		return "the lookup dependencies string pool trailer is truncated";
	trailer_off = dir_end + data_bytes - sizeof(tr);
	memcpy(&tr, base + trailer_off, sizeof(tr));
	if (tr.pool_off < dir_end || (tr.pool_off & 3) != 0 ||
		tr.pool_len < sizeof(uint32) * 2 ||
		!sift_range_within(tr.pool_off, tr.pool_len, trailer_off) ||
		tr.pool_off + tr.pool_len != trailer_off)
		return "the lookup dependencies string pool bounds are invalid";
	memcpy(&nstrings, base + tr.pool_off, sizeof(nstrings));
	if ((uint64) nstrings > (tr.pool_len - sizeof(uint32)) / sizeof(uint32) - 1)
		return "the lookup dependencies string pool offset table is truncated";
	hdr_bytes = sizeof(uint32) + ((uint64) nstrings + 1) * sizeof(uint32);
	str_bytes = tr.pool_len - hdr_bytes;
	offs = (const uint32 *) (base + tr.pool_off + sizeof(uint32));
	if (offs[0] != 0 || (uint64) offs[nstrings] != str_bytes)
		return "the lookup dependencies string pool offsets are inconsistent";
	if (check_monotonic)
	{
		for (uint32 i = 0; i < nstrings; i++)
			if (offs[i] > offs[i + 1])
				return "the lookup dependencies string pool offsets are not monotonic";
	}
	if (pool_off_out != NULL)
		*pool_off_out = tr.pool_off;
	if (nstrings_out != NULL)
		*nstrings_out = nstrings;
	if (offs_out != NULL)
		*offs_out = offs;
	if (bytes_out != NULL)
		*bytes_out = base + tr.pool_off + hdr_bytes;
	return NULL;
}

static bool
deps_pool_lookup(uint64 code, uint32 nstrings, const uint32 *offs, const char *bytes,
				 const char **p_out, uint32 *len_out)
{
	if (code == 0)
	{
		*p_out = NULL;
		*len_out = PG_UINT32_MAX;
		return true;
	}
	if (code - 1 >= nstrings)
		return false;
	{
		const uint32 id = (uint32) (code - 1);
		const uint32 start = offs[id];
		const uint32 end = offs[id + 1];

		if (end < start)
			return false;
		*p_out = bytes + start;
		*len_out = end - start;
		return true;
	}
}

void
sift_deps_ref_iter_init(SiftDepsRefIter *it, const char *refs_ptr, uint32 refs_len,
						bool pooled, uint16 n_out, uint32 pool_nstrings,
						const uint32 *pool_offs, const char *pool_bytes)
{
	*it = (SiftDepsRefIter) {
		.ptr = (const uint8 *) refs_ptr,
		.end = (const uint8 *) refs_ptr + refs_len,
		.pooled = pooled,
		.n_out = n_out,
		.prev_fk = 0,
		.pool_nstrings = pool_nstrings,
		.pool_offs = pool_offs,
		.pool_bytes = pool_bytes
	};
}

bool
sift_deps_ref_iter_next(SiftDepsRefIter *it, SiftDepsRefRec *rec, bool *corrupt)
{
	sift_phase_visit(sift_resource_id(col_lookup_deps_v2, deps_ref_iter_next_visits, count));
	*corrupt = false;
	if (it->ptr >= it->end)
		return false;
	*rec = (SiftDepsRefRec) {
		.key_len = {PG_UINT32_MAX, PG_UINT32_MAX},
		.out_len = {PG_UINT32_MAX, PG_UINT32_MAX}
	};
	if (it->pooled)
	{
		int64		delta;
		uint64		codes[4];

		if (!ldep_get_svarint(&it->ptr, it->end, &delta))
			goto damaged;
		rec->fk = (int64) ((uint64) it->prev_fk + (uint64) delta);
		it->prev_fk = rec->fk;
		for (int i = 0; i < 4; i++)
			if (!ldep_get_uvarint(&it->ptr, it->end, &codes[i]))
				goto damaged;
		for (int i = 0; i < 2; i++)
			if (!deps_pool_lookup(codes[i], it->pool_nstrings, it->pool_offs, it->pool_bytes,
								  &rec->key[i], &rec->key_len[i]))
				goto damaged;
		for (int i = 0; i < 2; i++)
			if (!deps_pool_lookup(codes[2 + i], it->pool_nstrings, it->pool_offs, it->pool_bytes,
								  &rec->out[i], &rec->out_len[i]))
				goto damaged;
		return true;
	}
	else
	{
		SiftDerivedListRef ref;

		if ((uint64) (it->end - it->ptr) < sizeof(ref))
			goto damaged;
		memcpy(&ref, it->ptr, sizeof(ref));
		it->ptr += sizeof(ref);
		rec->fk = ref.fk;
		for (int i = 0; i < 2; i++)
		{
			if (ref.key_len[i] != PG_UINT32_MAX)
			{
				if ((uint64) (it->end - it->ptr) < ref.key_len[i])
					goto damaged;
				rec->key[i] = (const char *) it->ptr;
				rec->key_len[i] = ref.key_len[i];
				it->ptr += ref.key_len[i];
			}
		}
		for (int i = 0; i < it->n_out && i < 2; i++)
		{
			if (ref.out_len[i] != PG_UINT32_MAX)
			{
				if ((uint64) (it->end - it->ptr) < ref.out_len[i])
					goto damaged;
				rec->out[i] = (const char *) it->ptr;
				rec->out_len[i] = ref.out_len[i];
				it->ptr += ref.out_len[i];
			}
		}
		return true;
	}
damaged:
	*corrupt = true;
	return false;
}

static const char *
deps_pooled_refs_validate(const char *refs_ptr, uint32 refs_len, uint32 pool_nstrings)
{
	const uint8 *p = (const uint8 *) refs_ptr;
	const uint8 *end = p + refs_len;

	sift_phase_visit(sift_resource_id(col_lookup_deps_v2, deps_pooled_refs_validate_visits, count));
	while (p < end)
	{
		int64		delta;
		uint64		code;

		if (!ldep_get_svarint(&p, end, &delta))
			return "a pooled lookup dependencies ref record is truncated";
		for (int i = 0; i < 4; i++)
		{
			if (!ldep_get_uvarint(&p, end, &code))
				return "a pooled lookup dependencies ref record is truncated";
			if (code > pool_nstrings)
				return "a pooled lookup dependencies ref string id is out of range";
		}
	}
	return NULL;
}

static const char *
deps_slot_validate(const void *sec, const SiftLookupDepsSlot *s, uint16 version, uint16 hdr_flags, uint64 dir_end, uint64 len)
{
	const uint32 valid_slot_flags = SIFT_LDEP_SLOT_BYPASS | SIFT_LDEP_SLOT_FK_COMPLETE |
		SIFT_LDEP_SLOT_MAP_COMPLETE | SIFT_LDEP_SLOT_HAS_REFS | SIFT_LDEP_SLOT_CANDIDATE_ONLY;

	if ((s->flags & ~valid_slot_flags) != 0 ||
		!deps_codec_valid(s->fk_codec, version, true) || !deps_codec_valid(s->map_codec, version, false))
		return "a lookup dependencies slot has invalid flags or codec";
	if ((hdr_flags & SIFT_LDEP_HDR_BYPASS_ONLY) != 0 && !(s->flags & SIFT_LDEP_SLOT_BYPASS))
		return "a bypass-only lookup dependencies section has a non-bypass slot";
	if (s->flags & SIFT_LDEP_SLOT_BYPASS)
	{
		if (s->flags != SIFT_LDEP_SLOT_BYPASS ||
			s->fk_codec != SIFT_LDEP_CODEC_NONE || s->map_codec != SIFT_LDEP_CODEC_NONE ||
			s->nfks != 0 || s->nmaps != 0 || s->fk_off != 0 || s->map_off != 0 ||
			s->refs_off != 0 || s->refs_len != 0 || s->fk_bloom != 0 || s->map_bloom != 0)
			return "a bypass lookup dependencies slot carries non-bypass fields";
		return NULL;
	}
	if (!(hdr_flags & SIFT_LDEP_HDR_HAS_REFS) &&
		((s->flags & SIFT_LDEP_SLOT_HAS_REFS) != 0 || s->refs_len != 0 || s->refs_off != 0))
		return "a lookup dependencies slot has unexpected ref data";
	if (((s->flags & SIFT_LDEP_SLOT_HAS_REFS) != 0) != (s->refs_len != 0))
		return "a lookup dependencies slot ref flag disagrees with ref length";
	if (s->refs_len == 0 && s->refs_off != 0)
		return "a lookup dependencies slot has a non-zero offset for empty refs";
	if (s->fk_codec == SIFT_LDEP_CODEC_NONE && (s->nfks != 0 || s->fk_off != 0))
		return "a lookup dependencies slot has entity metadata without a codec";
	if (s->map_codec == SIFT_LDEP_CODEC_NONE && (s->nmaps != 0 || s->map_off != 0))
		return "a lookup dependencies slot has map metadata without a codec";
	if (s->fk_codec == SIFT_LDEP_CODEC_BLOOM_ONLY && s->fk_off != 0)
		return "a bloom-only entity slot has a non-zero list offset";
	if (s->map_codec == SIFT_LDEP_CODEC_BLOOM_ONLY && s->map_off != 0)
		return "a bloom-only map slot has a non-zero list offset";
	if (s->fk_codec == SIFT_LDEP_CODEC_FIXED64 &&
		(s->nfks == 0 || !deps_range_ok(s->fk_off, (uint64) s->nfks * sizeof(int64), dir_end, len)))
		return "a lookup dependencies entity list lies outside the section";
	if (s->fk_codec == SIFT_LDEP_CODEC_PACKED_OFF)
	{
		uint8		bw;

		if (s->nfks == 0 || s->fk_off < dir_end || (uint64) s->fk_off >= len)
			return "a lookup dependencies packed entity list lies outside the section";
		bw = ((const uint8 *) sec)[s->fk_off];
		if (bw > 63 || (bw == 0 && s->fk_min != s->fk_max) ||
			!deps_range_ok(s->fk_off, ldep_packed_bytes(s->nfks, bw), dir_end, len))
			return "a lookup dependencies packed entity list is invalid";
	}
	if (s->map_codec == SIFT_LDEP_CODEC_FIXED64 &&
		(s->nmaps == 0 || !deps_range_ok(s->map_off, (uint64) s->nmaps * sizeof(int64), dir_end, len)))
		return "a lookup dependencies map list lies outside the section";
	if (s->nfks > 0 && s->fk_min > s->fk_max)
		return "a lookup dependencies slot has inverted entity bounds";
	if (!deps_range_ok(s->refs_off, s->refs_len, dir_end, len))
		return "a lookup dependencies ref span lies outside the section";
	return NULL;
}

bool
sift_lookup_deps_pruned(const SiftDerivedListPart *dlp, uint32 g,
						const SiftLookupDirtyView *dirty,
						uint64 *refs_off, bool *corrupt)
{
	SiftDerivedGranDeps deps;
	SiftSpan	span;
	SiftSpan	hdr_bytes;
	SiftSpan	fk_bytes;
	SiftSpan	map_bytes;
	uint64		fks_size;
	uint64		maps_size;
	bool		entity_hit = false;
	bool		map_hit = false;

	*refs_off = 0;
	*corrupt = false;
	if (dlp->deps_v2_hdr != NULL && (dlp->deps_v2_hdr->flags & SIFT_LDEP_HDR_BYPASS_ONLY))
		return true;
	if (dlp->deps_v2_slots != NULL)
	{
		const SiftLookupDepsHdr *dh = dlp->deps_v2_hdr;
		const uint64 expected_spec = sift_kj_make_spec(dlp->hdr.lk_attr_attnum,
													   dlp->hdr.lk_key_attnum[0],
													   dlp->hdr.lk_key_attnum[1]);
		const SiftLookupDepsSlot *s;
		uint64		dir_end;

		if (dh == NULL || dh->magic != SIFT_LOOKUP_DEPS_MAGIC ||
			(dh->version != SIFT_LOOKUP_DEPS_VERSION && dh->version != SIFT_LOOKUP_DEPS_VERSION_V2) ||
			(dh->flags & ~(SIFT_LDEP_HDR_BYPASS_ONLY | SIFT_LDEP_HDR_HAS_REFS | SIFT_LDEP_HDR_HAS_RDEP | SIFT_LDEP_HDR_REFS_POOLED)) != 0 ||
			dh->directory_off != sizeof(*dh) || g >= dh->ngranules ||
			!deps_spec_valid(dh->spec) || dh->spec != expected_spec)
		{
			*corrupt = true;
			return false;
		}
		dir_end = (uint64) dh->directory_off + (uint64) dh->ngranules * sizeof(SiftLookupDepsSlot);
		if (dir_end > dlp->deps_v2_len ||
			((dh->flags & SIFT_LDEP_HDR_HAS_RDEP) ? (dh->data_bytes > dlp->deps_v2_len - dir_end) :
			 (dh->data_bytes != dlp->deps_v2_len - dir_end)))
		{
			*corrupt = true;
			return false;
		}
		{
			uint64		payload_end = dir_end + dh->data_bytes;

			if ((dh->flags & SIFT_LDEP_HDR_REFS_POOLED) != 0)
			{
				if (dh->version < SIFT_LOOKUP_DEPS_VERSION_V2 ||
					(dh->flags & SIFT_LDEP_HDR_HAS_REFS) == 0 ||
					sift_deps_pool_parse(dlp->deps_v2_data, dir_end, dh->data_bytes, false,
										 &payload_end, NULL, NULL, NULL) != NULL)
				{
					*corrupt = true;
					return false;
				}
			}
			s = &dlp->deps_v2_slots[g];
			if (deps_slot_validate(dlp->deps_v2_data, s, dh->version, dh->flags, dir_end, payload_end) != NULL)
			{
				*corrupt = true;
				return false;
			}
		}
		if ((s->flags & SIFT_LDEP_SLOT_BYPASS) != 0)
		{
			if (dlp->dependent != NULL && ((dlp->dependent[g / 8] >> (g % 8)) & 1) != 0)
			{
				*corrupt = true;
				return false;
			}
			return true;
		}
		if (dirty == NULL)
			return false;
		if (!dirty->entity_unchanged)
		{
			if (!dirty->entity_exact || dirty->entity_unkeyed_add || !(s->flags & SIFT_LDEP_SLOT_FK_COMPLETE))
				return false;
			if (s->nfks > 0 &&
				range_overlaps_sorted(&dirty->entity_ids, s->fk_min, s->fk_max) &&
				bloom_may_match(s->fk_bloom, &dirty->entity_ids, dirty->entity_bloom_union))
			{
				if (s->fk_codec == SIFT_LDEP_CODEC_FIXED64)
					entity_hit = sift_i64_sets_intersect((const uint8 *) (dlp->deps_v2_data + s->fk_off),
														 s->nfks, &dirty->entity_ids);
				else if (s->fk_codec == SIFT_LDEP_CODEC_PACKED_OFF)
					entity_hit = sift_i64_packed_sets_intersect((const uint8 *) (dlp->deps_v2_data + s->fk_off),
																s->fk_min, s->nfks, &dirty->entity_ids);
				else
					entity_hit = true;
			}
		}
		if (!dirty->lookup_unchanged)
		{
			if (!dirty->lookup_exact || !(s->flags & SIFT_LDEP_SLOT_MAP_COMPLETE))
				return false;
			if (s->nmaps > 0 && bloom_may_match(s->map_bloom, &dirty->map_hashes, dirty->map_bloom_union))
			{
				if (s->map_codec == SIFT_LDEP_CODEC_FIXED64)
					map_hit = sift_i64_sets_intersect((const uint8 *) (dlp->deps_v2_data + s->map_off),
													  s->nmaps, &dirty->map_hashes);
				else
					map_hit = true;
			}
		}
		return !entity_hit && !map_hit;
	}
	if (!(dlp->hdr.flags & SIFT_DERIVED_LIST_DEPS))
		return false;
	span = sift_span_make(dlp->ref_data + dlp->refs[g].off, dlp->refs[g].len);
	if (!sift_span_try_take(&span, sizeof(deps), &hdr_bytes))
	{
		*corrupt = true;
		return false;
	}
	memcpy(&deps, sift_span_ptr(hdr_bytes), sizeof(deps));
	if ((uint64) deps.n_fks > dlp->refs[g].len / sizeof(int64) ||
		(uint64) deps.n_maps > dlp->refs[g].len / sizeof(uint64))
	{
		*corrupt = true;
		return false;
	}
	fks_size = (uint64) deps.n_fks * sizeof(int64);
	maps_size = (uint64) deps.n_maps * sizeof(uint64);
	if (!sift_span_try_take(&span, fks_size, &fk_bytes) ||
		!sift_span_try_take(&span, maps_size, &map_bytes))
	{
		*corrupt = true;
		return false;
	}
	*refs_off = sizeof(deps) + fks_size + maps_size;
	if (dirty == NULL)
		return false;
	if (!dirty->entity_unchanged)
	{
		if (!dirty->entity_exact || dirty->entity_unkeyed_add)
			return false;
		if (deps.n_fks > 0 &&
			range_overlaps_sorted(&dirty->entity_ids, deps.fk_min, deps.fk_max) &&
			bloom_may_match(deps.fk_bloom, &dirty->entity_ids, dirty->entity_bloom_union))
		{
			entity_hit = sift_i64_sets_intersect(sift_span_ptr(fk_bytes), deps.n_fks, &dirty->entity_ids);
		}
	}
	if (!dirty->lookup_unchanged)
	{
		if (!dirty->lookup_exact)
			return false;
		if (deps.n_maps > 0 && bloom_may_match(deps.map_bloom, &dirty->map_hashes, dirty->map_bloom_union))
		{
			map_hit = sift_i64_sets_intersect(sift_span_ptr(map_bytes), deps.n_maps, &dirty->map_hashes);
		}
	}
	return !entity_hit && !map_hit;
}

static void
deps_vec_push(int64 **arr, uint32 *n, uint32 *cap, int64 val)
{
	sift_phase_visit(sift_resource_id(col_lookup_deps, deps_vec_push_visits, count));
	if (*n == *cap)
	{
		uint32		next = *cap == 0 ? 16 : *cap * 2;

		*arr = *arr == NULL ? palloc_array(int64, next) : repalloc_array(*arr, int64, next);
		*cap = next;
	}
	(*arr)[(*n)++] = val;
}

void
sift_gran_deps_add_fk(SiftGranDepsBuf *buf, int64 fk)
{
	deps_vec_push(&buf->fks, &buf->n_fks, &buf->cap_fks, fk);
}

void
sift_gran_deps_add_map(SiftGranDepsBuf *buf, int64 map_hash)
{
	deps_vec_push(&buf->maps, &buf->n_maps, &buf->cap_maps, map_hash);
}

static uint32
sort_unique_i64(int64 *v, uint32 n)
{
	sift_phase_visit(sift_resource_id(col_lookup_deps, sort_unique_i64_visits, count));
	uint32		w = 0;

	if (n <= 1)
		return n;
	sift_sort_i64(v, n);
	for (uint32 i = 0; i < n; i++)
		if (i == 0 || v[i] != v[i - 1])
			v[w++] = v[i];
	return w;
}

uint64
sift_gran_deps_finish(SiftGranDepsBuf *buf, SiftDerivedGranDeps *hdr)
{
	sift_phase_visit(sift_resource_id(col_lookup_deps, gran_deps_finish_visits, count));
	*hdr = (SiftDerivedGranDeps) {0};
	buf->n_fks = sort_unique_i64(buf->fks, buf->n_fks);
	buf->n_maps = sort_unique_i64(buf->maps, buf->n_maps);
	hdr->n_fks = buf->n_fks;
	hdr->n_maps = buf->n_maps;
	if (buf->n_fks > 0)
	{
		hdr->fk_min = buf->fks[0];
		hdr->fk_max = buf->fks[buf->n_fks - 1];
		for (uint32 i = 0; i < buf->n_fks; i++)
			hdr->fk_bloom |= sift_lookup_bloom_mask((uint64) buf->fks[i]);
	}
	for (uint32 i = 0; i < buf->n_maps; i++)
		hdr->map_bloom |= sift_lookup_bloom_mask((uint64) buf->maps[i]);
	return sizeof(*hdr) + (uint64) buf->n_fks * sizeof(int64) + (uint64) buf->n_maps * sizeof(int64);
}

bool
sift_deps_base_part_pruned(Relation base_rel, const SiftPart *base_part,
						   int fk_phys_leaf, const SiftLookupDirtyView *dirty)
{
	sift_phase_visit(sift_resource_id(col_lookup_deps, deps_base_part_pruned_visits, count));
	const SiftSecDirEntry *zs;
	uint32		ng;
	SiftZone   *zones;
	bool		overlap = false;

	if (dirty == NULL || !dirty->lookup_unchanged || !dirty->entity_exact || dirty->entity_unkeyed_add)
		return false;
	if (dirty->entity_ids.n == 0)
		return true;
	if (base_rel == NULL || base_part == NULL || fk_phys_leaf < 0 || fk_phys_leaf >= base_part->hdr.ncols)
		return false;
	zs = sift_part_section(base_part, SEC_ZONES);
	ng = base_part->hdr.ngranules;
	if (zs == NULL || ng == 0 || zs->len != (uint64) base_part->hdr.ncols * ng * sizeof(SiftZone))
		return false;
	zones = palloc_array(SiftZone, ng);
	sift_part_read_section_bytes(base_rel, base_part, zs,
								 (uint64) fk_phys_leaf * ng * sizeof(SiftZone),
								 (uint64) ng * sizeof(SiftZone), zones);
	for (uint32 g = 0; g < ng; g++)
	{
		if (zones[g].flags & (SIFT_ZONE_NONE | SIFT_ZONE_FLOAT))
		{
			overlap = true;
			break;
		}
		if (range_overlaps_sorted(&dirty->entity_ids, zones[g].min, zones[g].max))
		{
			overlap = true;
			break;
		}
	}
	pfree(zones);
	return !overlap;
}

static bool
sorted_i64_contains(const uint8 *a, uint32 n, int64 target)
{
	sift_phase_visit(sift_resource_id(col_lookup_deps_v2, sorted_i64_contains_visits, count));
	uint32		l = 0;
	uint32		r = n;

	while (l < r)
	{
		uint32		m = l + (r - l) / 2;
		int64		v = ldep_load_i64_elem(a, 0, 0, false, m);

		if (v < target)
			l = m + 1;
		else
			r = m;
	}
	return l < n && ldep_load_i64_elem(a, 0, 0, false, l) == target;
}

bool
sift_lookup_deps_has_map(const SiftDerivedListPart *dlp, uint32 g, int64 map_hash)
{
	if (dlp->deps_v2_slots != NULL)
	{
		const SiftLookupDepsSlot *s = &dlp->deps_v2_slots[g];

		if (s->nmaps == 0 || s->map_codec != SIFT_LDEP_CODEC_FIXED64)
			return false;
		return sorted_i64_contains((const uint8 *) (dlp->deps_v2_data + s->map_off), s->nmaps, map_hash);
	}
	if ((dlp->hdr.flags & SIFT_DERIVED_LIST_DEPS) && dlp->refs != NULL && dlp->refs[g].len >= sizeof(SiftDerivedGranDeps))
	{
		SiftDerivedGranDeps deps;
		uint64		fks_size;
		uint64		maps_size;

		memcpy(&deps, dlp->ref_data + dlp->refs[g].off, sizeof(deps));
		if (deps.n_maps == 0)
			return false;
		fks_size = (uint64) deps.n_fks * sizeof(int64);
		maps_size = (uint64) deps.n_maps * sizeof(int64);
		if (sizeof(deps) + fks_size + maps_size > dlp->refs[g].len)
			return false;
		return sorted_i64_contains((const uint8 *) (dlp->ref_data + dlp->refs[g].off + sizeof(deps) + fks_size),
								   deps.n_maps, map_hash);
	}
	return false;
}

static const char *
deps_sec_validate_hdr_impl(const void *sec, uint64 len, uint32 ngranules, uint64 expected_spec,
						   bool check_pool_monotonic,
						   SiftLookupDepsHdr *h_out, uint64 *dir_end_out, uint64 *payload_end_out,
						   uint32 *pool_nstrings_out, bool *bypass_only_out)
{
	SiftLookupDepsHdr h;
	uint64		dir_bytes;
	uint64		dir_end;
	uint64		payload_end;

	*bypass_only_out = false;
	if (payload_end_out != NULL)
		*payload_end_out = 0;
	if (pool_nstrings_out != NULL)
		*pool_nstrings_out = 0;
	if (len < sizeof(h))
		return "the lookup dependencies header is truncated";
	memcpy(&h, sec, sizeof(h));
	if (h.magic != SIFT_LOOKUP_DEPS_MAGIC ||
		(h.version != SIFT_LOOKUP_DEPS_VERSION && h.version != SIFT_LOOKUP_DEPS_VERSION_V2) ||
		(h.flags & ~(SIFT_LDEP_HDR_BYPASS_ONLY | SIFT_LDEP_HDR_HAS_REFS | SIFT_LDEP_HDR_HAS_RDEP | SIFT_LDEP_HDR_REFS_POOLED)) != 0 ||
		h.ngranules != ngranules || !deps_spec_valid(h.spec))
		return "the lookup dependencies header has invalid fields";
	if (expected_spec != 0 && h.spec != expected_spec)
		return "the lookup dependencies spec does not match the derived list";
	if (h.version == SIFT_LOOKUP_DEPS_VERSION_V2 &&
		(h.flags & SIFT_LDEP_HDR_BYPASS_ONLY) != 0 && h.directory_off == 0)
	{
		if ((h.flags & (SIFT_LDEP_HDR_HAS_REFS | SIFT_LDEP_HDR_HAS_RDEP | SIFT_LDEP_HDR_REFS_POOLED)) != 0 ||
			h.data_bytes != 0 || len != sizeof(h))
			return "the all-bypass lookup dependencies header is inconsistent";
		*h_out = h;
		*dir_end_out = sizeof(h);
		if (payload_end_out != NULL)
			*payload_end_out = sizeof(h);
		*bypass_only_out = true;
		return NULL;
	}
	if (h.directory_off != sizeof(h))
		return "the lookup dependencies header has invalid fields";
	dir_bytes = (uint64) ngranules * sizeof(SiftLookupDepsSlot);
	dir_end = (uint64) h.directory_off + dir_bytes;
	if (dir_end > len || h.data_bytes > len - dir_end)
		return "the lookup dependencies directory lies outside the section";
	if (!(h.flags & SIFT_LDEP_HDR_HAS_RDEP) && h.data_bytes != len - dir_end)
		return "the lookup dependencies directory lies outside the section";
	payload_end = dir_end + h.data_bytes;
	if ((h.flags & SIFT_LDEP_HDR_REFS_POOLED) != 0)
	{
		const char *perr;

		if (h.version < SIFT_LOOKUP_DEPS_VERSION_V2 ||
			(h.flags & SIFT_LDEP_HDR_HAS_REFS) == 0 ||
			(h.flags & SIFT_LDEP_HDR_BYPASS_ONLY) != 0)
			return "the lookup dependencies pooled refs flag is invalid";
		perr = sift_deps_pool_parse(sec, dir_end, h.data_bytes, check_pool_monotonic,
									&payload_end, pool_nstrings_out, NULL, NULL);
		if (perr != NULL)
			return perr;
	}
	*h_out = h;
	*dir_end_out = dir_end;
	if (payload_end_out != NULL)
		*payload_end_out = payload_end;
	return NULL;
}

const char *
sift_deps_sec_validate_header(const void *sec, uint64 len, uint32 ngranules, uint64 expected_spec)
{
	SiftLookupDepsHdr h;
	uint64		dir_end;
	bool		bypass_only;
	const char *err;

	SIFT_PREAGG_STAT_ADD(deps_sec_validations, 1);
	err = deps_sec_validate_hdr_impl(sec, len, ngranules, expected_spec, false,
									 &h, &dir_end, NULL, NULL, &bypass_only);
	if (err != NULL || bypass_only)
		return err;
	if (h.flags & SIFT_LDEP_HDR_HAS_RDEP)
	{
		uint64		rdep_off = MAXALIGN(dir_end + h.data_bytes);

		if (rdep_off > len)
			return "the reverse dependency directory lies outside the section";
		return sift_rdep_validate_header((const char *) sec + rdep_off, len - rdep_off);
	}
	return NULL;
}

const char *
sift_deps_sec_validate(const void *sec, uint64 len, uint32 ngranules)
{
	SiftLookupDepsHdr h;
	uint64		dir_end;
	uint64		payload_end;
	uint32		pool_nstrings;
	bool		bypass_only;
	const SiftLookupDepsSlot *slots;
	const char *err;

	sift_phase_visit(sift_resource_id(col_lookup_deps_v2, deps_sec_validate_visits, count));
	SIFT_PREAGG_STAT_ADD(deps_sec_validations, 1);
	err = deps_sec_validate_hdr_impl(sec, len, ngranules, 0, true,
									 &h, &dir_end, &payload_end, &pool_nstrings, &bypass_only);
	if (err != NULL || bypass_only)
		return err;
	if (h.flags & SIFT_LDEP_HDR_HAS_RDEP)
	{
		uint64		rdep_off = MAXALIGN(dir_end + h.data_bytes);
		const char *rerr;

		if (rdep_off > len)
			return "the reverse dependency directory lies outside the section";
		rerr = sift_rdep_validate((const char *) sec + rdep_off, len - rdep_off);
		if (rerr != NULL)
			return rerr;
	}
	slots = (const SiftLookupDepsSlot *) ((const char *) sec + h.directory_off);
	for (uint32 g = 0; g < ngranules; g++)
	{
		err = deps_slot_validate(sec, &slots[g], h.version, h.flags, dir_end, payload_end);
		if (err != NULL)
			return err;
		if ((h.flags & SIFT_LDEP_HDR_REFS_POOLED) != 0 && slots[g].refs_len > 0)
		{
			err = deps_pooled_refs_validate((const char *) sec + slots[g].refs_off,
											slots[g].refs_len, pool_nstrings);
			if (err != NULL)
				return err;
		}
	}
	return NULL;
}

const char *
sift_deps_sec_validate_spec(const void *sec, uint64 len, uint32 ngranules, uint64 expected_spec)
{
	const char *err = sift_deps_sec_validate(sec, len, ngranules);
	SiftLookupDepsHdr h;

	if (err != NULL)
		return err;
	if (expected_spec != 0)
	{
		memcpy(&h, sec, sizeof(h));
		if (h.spec != expected_spec)
			return "the lookup dependencies spec does not match the derived list";
	}
	return NULL;
}

static bool
ldep_use_packed_fk(const SiftDerivedGranDeps *gd, uint16 version, uint8 *bw_out, uint64 *bytes_out)
{
	uint8		bw;
	uint64		packed;

	if (version < SIFT_LOOKUP_DEPS_VERSION_V2 || gd->n_fks == 0 || gd->fk_max < gd->fk_min)
		return false;
	bw = ldep_fk_bit_width(gd->fk_min, gd->fk_max);
	if (bw > 63)
		return false;
	packed = ldep_packed_bytes(gd->n_fks, bw);
	if (packed >= (uint64) gd->n_fks * sizeof(int64))
		return false;
	if (bw_out != NULL)
		*bw_out = bw;
	if (bytes_out != NULL)
		*bytes_out = packed;
	return true;
}

static void *
deps_sec_serialize_impl(const SiftDerivedListHdr *h, const uint8 *dependent,
						const SiftDerivedListRefSpan *ref_spans, const char *ref_data,
						uint32 ng, uint16 version, SiftRdepBuilder *rdep,
						uint64 *len_out, bool *has_refs_out)
{
	uint64		dir_end = sizeof(SiftLookupDepsHdr) + (uint64) ng * sizeof(SiftLookupDepsSlot);
	uint64		payload = 0;
	bool		any_dep = false;
	bool		any_refs = false;
	char	   *buf;
	SiftLookupDepsHdr *dh;
	SiftLookupDepsSlot *slots;
	uint64		off;
	void	   *rdep_buf = NULL;
	uint64		rdep_len = 0;
	uint64		total_len;

	*len_out = 0;
	if (has_refs_out != NULL)
		*has_refs_out = false;
	if (ng == 0)
		return NULL;
	for (uint32 g = 0; g < ng; g++)
	{
		const bool	dep = dependent == NULL ? !(h->flags & SIFT_DERIVED_LIST_BYPASS_ONLY) :
			(((dependent[g / 8] >> (g % 8)) & 1) != 0);

		any_dep |= dep;
		if (!dep)
			continue;
		if (ref_spans == NULL || ref_spans[g].len < sizeof(SiftDerivedGranDeps))
		{
			if (rdep != NULL)
				sift_rdep_add_i64(rdep, SIFT_RDEP_DOMAIN_CANDIDATE_ONLY, 0, 0, g);
			continue;
		}
		SiftDerivedGranDeps gd;
		uint64		fks_raw_sz, fks_enc_sz, maps_sz, refs_sz;

		memcpy(&gd, ref_data + ref_spans[g].off, sizeof(gd));
		fks_raw_sz = (uint64) gd.n_fks * sizeof(int64);
		if (!ldep_use_packed_fk(&gd, version, NULL, &fks_enc_sz))
			fks_enc_sz = fks_raw_sz;
		maps_sz = (uint64) gd.n_maps * sizeof(int64);
		refs_sz = ref_spans[g].len - sizeof(gd) - fks_raw_sz - maps_sz;
		payload += fks_enc_sz + maps_sz + refs_sz;
		if (refs_sz > 0)
			any_refs = true;
	}
	if (!any_dep && version >= SIFT_LOOKUP_DEPS_VERSION_V2 && rdep == NULL)
	{
		buf = palloc0(sizeof(SiftLookupDepsHdr));
		dh = (SiftLookupDepsHdr *) buf;
		*dh = (SiftLookupDepsHdr) {
			.magic = SIFT_LOOKUP_DEPS_MAGIC,
			.version = SIFT_LOOKUP_DEPS_VERSION_V2,
			.flags = SIFT_LDEP_HDR_BYPASS_ONLY,
			.ngranules = ng,
			.directory_off = 0,
			.spec = sift_kj_make_spec(h->lk_attr_attnum, h->lk_key_attnum[0], h->lk_key_attnum[1]),
			.data_bytes = 0
		};
		*len_out = sizeof(SiftLookupDepsHdr);
		return buf;
	}
	if (rdep != NULL)
		rdep_buf = sift_rdep_builder_finish(rdep, ng, &rdep_len);
	if (rdep_buf != NULL)
		SIFT_PREAGG_STAT_ADD(rdep_parts_written, 1);
	total_len = rdep_buf != NULL ? MAXALIGN(dir_end + payload) + rdep_len : dir_end + payload;
	buf = palloc0(total_len);
	dh = (SiftLookupDepsHdr *) buf;
	*dh = (SiftLookupDepsHdr) {
		.magic = SIFT_LOOKUP_DEPS_MAGIC,
		.version = version,
		.flags = (!any_dep ? SIFT_LDEP_HDR_BYPASS_ONLY : 0) |
			(any_refs ? SIFT_LDEP_HDR_HAS_REFS : 0) |
			(rdep_buf != NULL ? SIFT_LDEP_HDR_HAS_RDEP : 0),
		.ngranules = ng,
		.directory_off = sizeof(SiftLookupDepsHdr),
		.spec = sift_kj_make_spec(h->lk_attr_attnum, h->lk_key_attnum[0], h->lk_key_attnum[1]),
		.data_bytes = payload
	};
	slots = (SiftLookupDepsSlot *) (buf + sizeof(SiftLookupDepsHdr));
	off = dir_end;
	for (uint32 g = 0; g < ng; g++)
	{
		const bool	dep = dependent == NULL ? !(h->flags & SIFT_DERIVED_LIST_BYPASS_ONLY) :
			(((dependent[g / 8] >> (g % 8)) & 1) != 0);

		if (!dep)
		{
			slots[g].flags = SIFT_LDEP_SLOT_BYPASS;
			continue;
		}
		if (ref_spans == NULL || ref_spans[g].len < sizeof(SiftDerivedGranDeps))
		{
			slots[g].flags = SIFT_LDEP_SLOT_CANDIDATE_ONLY;
			continue;
		}
		const char *src_p = ref_data + ref_spans[g].off;
		SiftDerivedGranDeps gd;
		uint64		fks_raw_sz, fks_enc_sz, maps_sz, refs_sz;
		uint8		bw = 0;
		bool		packed_fk;

		memcpy(&gd, src_p, sizeof(gd));
		fks_raw_sz = (uint64) gd.n_fks * sizeof(int64);
		packed_fk = ldep_use_packed_fk(&gd, version, &bw, &fks_enc_sz);
		if (!packed_fk)
			fks_enc_sz = fks_raw_sz;
		maps_sz = (uint64) gd.n_maps * sizeof(int64);
		refs_sz = ref_spans[g].len - sizeof(gd) - fks_raw_sz - maps_sz;
		slots[g] = (SiftLookupDepsSlot) {
			.fk_min = gd.fk_min,
			.fk_max = gd.fk_max,
			.fk_bloom = gd.fk_bloom,
			.map_bloom = gd.map_bloom,
			.nfks = gd.n_fks,
			.nmaps = gd.n_maps,
			.fk_codec = gd.n_fks == 0 ? SIFT_LDEP_CODEC_NONE :
				(packed_fk ? SIFT_LDEP_CODEC_PACKED_OFF : SIFT_LDEP_CODEC_FIXED64),
			.map_codec = gd.n_maps > 0 ? SIFT_LDEP_CODEC_FIXED64 : SIFT_LDEP_CODEC_NONE,
			.flags = SIFT_LDEP_SLOT_FK_COMPLETE | SIFT_LDEP_SLOT_MAP_COMPLETE |
				(refs_sz > 0 ? SIFT_LDEP_SLOT_HAS_REFS : 0)
		};
		if (fks_enc_sz > 0)
		{
			slots[g].fk_off = (uint32) off;
			if (packed_fk)
			{
				uint8	   *dst = (uint8 *) (buf + off);

				dst[0] = bw;
				if (bw > 0)
				{
					const uint8 *fk_src = (const uint8 *) (src_p + sizeof(gd));

					for (uint32 k = 0; k < gd.n_fks; k++)
						ldep_pack_bits(dst + 1, (uint64) k * bw, bw,
									   (uint64) ldep_load_i64_elem(fk_src, 0, 0, false, k) - (uint64) gd.fk_min);
				}
			}
			else
				memcpy(buf + off, src_p + sizeof(gd), fks_raw_sz);
			off += fks_enc_sz;
		}
		if (maps_sz > 0)
		{
			slots[g].map_off = (uint32) off;
			memcpy(buf + off, src_p + sizeof(gd) + fks_raw_sz, maps_sz);
			off += maps_sz;
		}
		if (refs_sz > 0)
		{
			slots[g].refs_off = (uint32) off;
			slots[g].refs_len = (uint32) refs_sz;
			memcpy(buf + off, src_p + sizeof(gd) + fks_raw_sz + maps_sz, refs_sz);
			off += refs_sz;
		}
	}
	if (rdep_buf != NULL)
	{
		memcpy(buf + MAXALIGN(dir_end + payload), rdep_buf, rdep_len);
		pfree(rdep_buf);
	}
	*len_out = total_len;
	if (has_refs_out != NULL)
		*has_refs_out = any_refs;
	return buf;
}

void *
sift_deps_sec_serialize_ver(const SiftDerivedListHdr *h, const uint8 *dependent,
							const SiftDerivedListRefSpan *ref_spans, const char *ref_data,
							uint32 ng, uint16 version, uint64 *len_out, bool *has_refs_out)
{
	return deps_sec_serialize_impl(h, dependent, ref_spans, ref_data, ng, version, NULL, len_out, has_refs_out);
}

void *
sift_deps_sec_serialize(const SiftDerivedListHdr *h, const uint8 *dependent,
						const SiftDerivedListRefSpan *ref_spans, const char *ref_data,
						uint32 ng, SiftRdepBuilder *rdep, uint64 *len_out, bool *has_refs_out)
{
	const uint16 ver = sift_format_version >= SIFT_F2_FMT_2_4 ? SIFT_LOOKUP_DEPS_VERSION_V2 : SIFT_LOOKUP_DEPS_VERSION;

	return deps_sec_serialize_impl(h, dependent, ref_spans, ref_data, ng, ver, rdep, len_out, has_refs_out);
}

bool
sift_deps_replay_refs(const SiftDerivedListPart *src, const char *refs_ptr, uint32 refs_len,
					  SiftDerivedListCache *cache, uint32 spec_sig,
					  SiftRdepBuilder *rdep, uint32 dst_slot, SiftGranDepsBuf *gbuf)
{
	const bool	pooled = src->deps_v2_hdr != NULL &&
		(src->deps_v2_hdr->flags & SIFT_LDEP_HDR_REFS_POOLED) != 0;
	const uint64 spec64 = rdep != NULL ? sift_kj_make_spec(src->hdr.lk_attr_attnum, src->hdr.lk_key_attnum[0], src->hdr.lk_key_attnum[1]) : 0;
	SiftDepsRefIter it;
	SiftDepsRefRec rec;
	bool		corrupt = false;

	sift_phase_visit(sift_resource_id(col_lookup_deps_v2, deps_replay_refs_visits, count));
	sift_deps_ref_iter_init(&it, refs_ptr, refs_len, pooled, src->hdr.n_out,
							src->deps_pool_nstrings, src->deps_pool_offs, src->deps_pool_bytes);
	while (sift_deps_ref_iter_next(&it, &rec, &corrupt))
	{
		const SiftDerivedStr *attr = NULL;

		sift_gran_deps_add_fk(gbuf, rec.fk);
		if (rdep != NULL)
			sift_rdep_add_i64(rdep, SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, spec64, rec.fk, dst_slot);
		if (cache != NULL && sift_derived_cache_entity(cache, rec.fk, &attr) && attr != NULL)
		{
			const uint32 kl0 = rec.key[0] != NULL ? rec.key_len[0] : 0;
			const uint32 kl1 = rec.key[1] != NULL ? rec.key_len[1] : 0;
			uint64		mh = sift_map_key_hash(spec_sig, attr->data, attr->len,
											   rec.key[0], kl0, rec.key[1], kl1);

			sift_gran_deps_add_map(gbuf, (int64) mh);
			if (rdep != NULL)
				sift_rdep_add_composite(rdep, SIFT_RDEP_DOMAIN_LOOKUP_MAP, spec64, mh,
										attr->data, attr->len, rec.key[0], kl0, rec.key[1], kl1, dst_slot);
		}
	}
	return !corrupt;
}

bool
sift_lookup_deps_has_slot_refs(const SiftDerivedListPart *dlp, uint32 g)
{
	if (dlp->deps_v2_slots != NULL)
		return dlp->deps_v2_slots[g].refs_len != 0;
	return dlp->refs != NULL && dlp->refs[g].len != 0;
}

void
sift_lookup_deps_note_written(Relation index, bool has_rdep)
{
	if (index == NULL || !sift_meta_is_f2(index))
		return;
	const bool	v2 = sift_format_version >= SIFT_F2_FMT_2_4;
	const uint64 want = SIFT_F23_LOOKUP_DEPS_V2 | (v2 ? SIFT_F24_LDEP_V2 : 0) |
		(has_rdep ? SIFT_F24_REVERSE_DEP_POSTINGS : 0);
	const uint16 minor = (v2 || has_rdep) ? SIFT_F2_FMT_2_4 : SIFT_F2_FMT_2_3;
	const SiftColMetaPageData m = sift_col_meta_read(index);

	if (m.common.format_minor < minor || (m.common.compat_flags & want) != want)
		sift_col_meta_upgrade_minor(index, minor, want);
}
