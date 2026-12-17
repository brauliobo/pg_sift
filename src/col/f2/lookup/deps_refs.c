/*
 * col/f2/lookup/deps_refs.c - The granule ref records of SEC_LOOKUP_DEPS: verbatim records and records whose strings
 * point into the per-part string pool (pool parse, iteration, validation and replay into new dependencies).
 */
#include "postgres.h"
#include "core/bounds.h"

#include "col/f2/journal.h"
#include "col/f2/lookup/cache.h"
#include "col/f2/lookup/deps.h"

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

const char *
sift_deps_pooled_refs_validate(const char *refs_ptr, uint32 refs_len, uint32 pool_nstrings)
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
