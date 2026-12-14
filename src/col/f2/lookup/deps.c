#include "postgres.h"
#include "core/bounds.h"

#include "common/hashfn.h"
#include "utils/memutils.h"

#include "col/f2/journal.h"
#include "col/f2/lookup/deps.h"
#include "col/f2/part/format.h"
#include "col/f2/part/tags.h"
#include "col/granule/granule.h"
#include "core/cmp.h"
#include "core/span.h"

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

static inline int64
load_i64(const uint8 *p, uint32 idx)
{
	int64		v;

	memcpy(&v, p + (size_t) idx * sizeof(int64), sizeof(v));
	return v;
}

bool
sift_i64_sets_intersect(const uint8 *a, uint32 na, const SiftConnKeys *b)
{
	sift_phase_visit(sift_resource_id(col_lookup_deps, i64_sets_intersect_visits, count));
	uint32		i = 0;
	uint32		j = 0;

	if (na == 0 || b->n == 0)
		return false;
	if (load_i64(a, na - 1) < b->keys[0] || b->keys[b->n - 1] < load_i64(a, 0))
		return false;
	if (b->n <= 8 && na > 32)
	{
		for (uint32 k = 0; k < b->n; k++)
		{
			int64		target = b->keys[k];
			uint32		l = 0;
			uint32		r = na;

			while (l < r)
			{
				uint32		m = l + (r - l) / 2;

				if (load_i64(a, m) < target)
					l = m + 1;
				else
					r = m;
			}
			if (l < na && load_i64(a, l) == target)
				return true;
		}
		return false;
	}
	while (i < na && j < b->n)
	{
		int64		av = load_i64(a, i);

		if (av == b->keys[j])
			return true;
		if (av < b->keys[j])
			i++;
		else
			j++;
	}
	return false;
}

static bool
bloom_may_match(uint64 bloom, const SiftConnKeys *keys)
{
	sift_phase_visit(sift_resource_id(col_lookup_deps, bloom_may_match_visits, count));
	if (bloom == 0 || keys->n == 0)
		return false;
	for (uint32 i = 0; i < keys->n; i++)
	{
		uint64		mask = sift_lookup_bloom_mask((uint64) keys->keys[i]);

		if ((bloom & mask) == mask)
			return true;
	}
	return false;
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
			bloom_may_match(deps.fk_bloom, &dirty->entity_ids))
		{
			entity_hit = sift_i64_sets_intersect(sift_span_ptr(fk_bytes), deps.n_fks, &dirty->entity_ids);
		}
	}
	if (!dirty->lookup_unchanged)
	{
		if (!dirty->lookup_exact)
			return false;
		if (deps.n_maps > 0 && bloom_may_match(deps.map_bloom, &dirty->map_hashes))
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
