#include "col/f2/preagg/merge.h"

#include "col/f2/part/format.h"
#include "col/f2/preagg/distinct.h"
#include "col/f2/preagg/engine.h"
#include "col/f2/preagg/measure.h"
#include "core/memtrack.h"
#include "core/page_io.h"

typedef struct MergeGroups
{
	const SiftPreaggCubeDesc *cube;
	const SiftDictEnc *const *dicts;
	SiftPreaggEngine engine;
	SiftPartBuf cells;
	SiftPartBuf distinct;
} MergeGroups;

typedef struct MergeKey
{
	MergeGroups *groups;
	const SiftPreaggGroupHdr *key;
	const SiftPreaggGroupHdr *cell;
} MergeKey;

static bool
merge_key_equal(const void *probe, uint64 id)
{
	const MergeKey *p = probe;
	const SiftPreaggGroupHdr *g = sift_pag_group(p->groups->cube, p->groups->cells.data, (uint32) id);

	return g->dim_null_mask == p->key->dim_null_mask &&
		memcmp(g->keys, p->key->keys, p->groups->cube->ndims * sizeof(int64)) == 0;
}

static void
merge_group_init(const void *probe, uint64 id)
{
	const MergeKey *p = probe;
	const SiftPreaggCubeDesc *cd = p->groups->cube;
	const uint32 size = sift_pag_cell_size(cd);
	const uint32 nd = sift_pag_cell_ndist(cd);
	SiftPreaggDistinct empty[SIFT_PREAGG_MAX_DIST * (SIFT_PAG_NBINS + 1)] = {0};

	sift_part_buf_append(&p->groups->cells, p->key, sizeof(*p->key));
	sift_part_buf_append(&p->groups->cells, p->cell + 1, size - sizeof(*p->cell));
	sift_part_buf_append(&p->groups->distinct, empty, nd * sizeof(*empty));
}

static bool
add_u32(uint32 *out, uint32 in)
{
	if (PG_UINT32_MAX - *out < in)
		return false;
	*out += in;
	return true;
}

static bool
merge_bins(SiftPreaggBins *out, const SiftPreaggBins *in)
{
	for (int b = 0; b < SIFT_PAG_NBINS; b++)
		if (!add_u32(&out->n[b], in->n[b]))
			return false;
	return true;
}

static bool
merge_enum(const SiftPreaggCubeDesc *cd, SiftPreaggGroupHdr *out, const SiftPreaggGroupHdr *in)
{
	SiftPreaggElemEnum *dst = (SiftPreaggElemEnum *) sift_pag_fact_enum(cd, out);
	const SiftPreaggElemEnum *src = sift_pag_fact_enum(cd, in);
	uint32	   *nn = (uint32 *) sift_pag_fact_enum_nn(cd, out);
	const uint32 *src_nn = sift_pag_fact_enum_nn(cd, in);

	for (int i = 0; i < SIFT_PAG_ENUM_SLOTS; i++)
		if (src->hash[i] != 0)
		{
			int			slot = 0;

			while (slot < SIFT_PAG_ENUM_SLOTS && dst->hash[slot] != 0 && dst->hash[slot] != src->hash[i])
				slot++;
			if (slot == SIFT_PAG_ENUM_SLOTS || !add_u32(&dst->cnt[slot], src->cnt[i]) ||
				((cd->flags & SIFT_PCUBE_ELEM_ENUM_NN) && !add_u32(&nn[slot], src_nn[i])))
				return false;
			dst->hash[slot] = src->hash[i];
		}
	return true;
}

static bool
merge_cell(const SiftPreaggCubeDesc *cd, SiftPreaggGroupHdr *out, const SiftPreaggGroupHdr *in)
{
	if (PG_UINT64_MAX - out->row_count < in->row_count)
		return false;
	out->row_count += in->row_count;
	for (int m = 0; m < cd->nmeasures; m++)
		if (!sift_preagg_measure_merge((SiftPreaggMeasure *) sift_pag_measure(cd, out, m), sift_pag_measure(cd, in, m)))
			return false;
	if (cd->bin_meas && !merge_bins((SiftPreaggBins *) sift_pag_bins(cd, out), sift_pag_bins(cd, in)))
		return false;
	if (cd->flags & SIFT_PCUBE_PER_FACT)
	{
		uint64	   *count = (uint64 *) sift_pag_fact_count(cd, out);
		const uint64 src_count = *sift_pag_fact_count(cd, in);

		if (PG_UINT64_MAX - *count < src_count)
			return false;
		*count += src_count;
		for (int m = 0; m < cd->nmeasures; m++)
			if (!sift_preagg_measure_merge((SiftPreaggMeasure *) sift_pag_fact_meas(cd, out, m), sift_pag_fact_meas(cd, in, m)))
				return false;
		if (cd->bin_meas && !merge_bins((SiftPreaggBins *) sift_pag_fact_bins(cd, out), sift_pag_fact_bins(cd, in)))
			return false;
		if ((cd->flags & SIFT_PCUBE_ELEM_ENUM) && !merge_enum(cd, out, in))
			return false;
	}
	return true;
}

static uint32
map_code(const SiftPreaggMergePart *part, uint16 leaf, uint32 code)
{
	return part->remap == NULL ? code : part->remap(part->remap_arg, leaf, code);
}

static bool
merge_distinct(SiftPreaggDistinct *set, const SiftPreaggMergePart *part, const SiftPreaggGran *gran,
			   const SiftPreaggDistRef *ref, uint16 leaf, const SiftDictEnc *dict)
{
	const uint8 mode = ref->mode & SIFT_PDIST_MODE_MASK;
	uint8	   *bytes;

	if (mode == SIFT_PDIST_EMPTY)
		return true;
	if (mode == SIFT_PDIST_OVERFLOW || (dict == NULL) != (mode == SIFT_PDIST_I64_LIST))
		return false;
	bytes = sift_preagg_gran_dist_read(part->rel, gran, ref);
	if (mode == SIFT_PDIST_I64_LIST)
	{
		const uint32 n = ref->count;

		if (n > SIFT_PAG_DIST_LIST_MAX || n * sizeof(int64) + (n + 3) / 4 > ref->len)
			SIFT_SEG_CORRUPT(part->rel, part->part->part->hdr.part_gen, "A set of distinct values is longer than its bytes.");
		for (uint32 i = 0; i < n; i++)
		{
			const uint8 mult = (bytes[n * sizeof(int64) + i / 4] >> (2 * (i % 4))) & 3;
			int64		value;

			memcpy(&value, bytes + i * sizeof(value), sizeof(value));
			if (mult != 0)
				sift_preagg_distinct_add(set, value, NULL, mult);
		}
	}
	else if (mode == SIFT_PDIST_DICT_BM)
	{
		for (uint32 i = 0; i < ref->len; i++)
			for (uint32 bits = bytes[i]; bits != 0; bits &= bits - 1)
				sift_preagg_distinct_add(set, map_code(part, leaf, 8 * i + __builtin_ctz(bits)), dict, 1);
	}
	else if (mode == SIFT_PDIST_U32_LIST)
		for (uint32 i = 0; i < ref->len / sizeof(uint32); i++)
		{
			uint32		code;

			memcpy(&code, bytes + i * sizeof(code), sizeof(code));
			sift_preagg_distinct_add(set, map_code(part, leaf, code), dict, 1);
		}
	else
		return false;
	if (bytes != NULL && (ref->mode & SIFT_PDIST_PATCHED) == 0)
		pfree(bytes);
	return !set->over;
}

static const SiftDictEnc *
merge_dict(const MergeGroups *groups, uint16 leaf)
{
	return groups->dicts == NULL ? NULL : groups->dicts[leaf];
}

static bool
merge_group(MergeGroups *groups, const SiftPreaggMergePart *part, const SiftPreaggGran *gran, uint32 i)
{
	const SiftPreaggCubeDesc *cd = groups->cube;
	const uint32 size = sift_pag_cell_size(cd);
	const uint32 nd = sift_pag_cell_ndist(cd);
	const SiftPreaggGroupHdr *in = sift_pag_group(cd, gran->cells, i);
	const uint64 n = groups->engine.ngroups;
	SiftPreaggGroupHdr key = *in;
	uint64		id;
	SiftPreaggDistinct *distinct;

	for (int d = 0; d < cd->ndims; d++)
		if (cd->dim_kind[d] == SIFT_PDIM_DICT32 && (key.dim_null_mask & (1U << d)) == 0)
		{
			const SiftDictEnc *dict = merge_dict(groups, cd->dim_leaf[d]);

			key.keys[d] = map_code(part, cd->dim_leaf[d], (uint32) key.keys[d]);
			if (dict == NULL || (uint64) key.keys[d] >= dict->n)
				return false;
		}
	id = sift_preagg_engine_group(&groups->engine, sift_preagg_key_hash(key.dim_null_mask, key.keys, cd->ndims),
								 &(MergeKey) {groups, &key, in}, merge_key_equal, merge_group_init, SIFT_PAG_AGG_CAP / size);
	if (id == PG_UINT64_MAX || (id < n && !merge_cell(cd, (SiftPreaggGroupHdr *) sift_pag_group(cd, groups->cells.data, (uint32) id), in)))
		return false;
	if (nd == 0)
		return true;
	distinct = (SiftPreaggDistinct *) groups->distinct.data + id * nd;
	for (uint32 d = 0; d < nd; d++)
	{
		const uint16 leaf = cd->dist_leaf[cd->bin_meas ? d / (SIFT_PAG_NBINS + 1) : d];

		if (!merge_distinct(&distinct[d], part, gran, sift_pag_dist(cd, in, d), leaf, merge_dict(groups, leaf)))
			return false;
	}
	return true;
}

static bool
emit_groups(MergeGroups *groups, SiftPartBuf *cells, SiftPartBuf *dist, uint32 ng)
{
	const SiftPreaggCubeDesc *cd = groups->cube;
	const uint32 nd = sift_pag_cell_ndist(cd);

	for (uint32 i = 0; nd > 0 && i < groups->engine.ngroups; i++)
	{
		const SiftPreaggGroupHdr *g = sift_pag_group(cd, groups->cells.data, i);
		SiftPreaggDistinct *sets = (SiftPreaggDistinct *) groups->distinct.data + i * nd;

		for (uint32 d = 0; d < nd; d++)
		{
			const uint16 leaf = cd->dist_leaf[cd->bin_meas ? d / (SIFT_PAG_NBINS + 1) : d];

			*(SiftPreaggDistRef *) sift_pag_dist(cd, g, d) = sift_preagg_distinct_write(dist, &sets[d], merge_dict(groups, leaf));
			if (dist->len + cells->len + groups->cells.len > SIFT_PAG_AGG_CAP)
				return false;
		}
	}
	sift_part_buf_append(cells, groups->cells.data, groups->cells.len);
	return sift_preagg_v2_cells_fit(1, ng, cells, dist, cells->len / sift_pag_cell_size(cd));
}

void *
sift_preagg_merge_parts(const SiftPreaggMergePart *parts, int nparts, SiftPreaggGranularity granularity,
						const SiftDictEnc *const *dicts, uint64 *len)
{
	const bool	by_granule = granularity == SIFT_PREAGG_GRANULE;
	SiftPreaggCubeDesc cube;
	uint64		ng = by_granule ? 0 : 1;
	uint32		flags = 0,
				gout = 0;
	MemoryContext cx,
				  gcx,
				  outer;
	SiftPartBuf cells = {0},
				dist = {0};
	uint32	   *first;
	void	   *result = NULL;
	MergeGroups groups;

	*len = 0;
	if (nparts == 0 || parts[0].part == NULL)
		return NULL;
	cube = parts[0].part->cube[parts[0].cube];
	for (int p = 0; p < nparts; p++)
	{
		const SiftPreaggPart *src = parts[p].part;

		SiftPreaggCubeDesc shape;

		if (src == NULL)
			return NULL;
		shape = src->cube[parts[p].cube];
		shape.max_groups_per_gran = cube.max_groups_per_gran;
		if (!sift_preagg_same_cube(&cube, &shape))
			return NULL;
		cube.flags |= src->cube[parts[p].cube].flags & SIFT_PCUBE_NULL_GROUPS;
		flags |= src->hdr.flags;
		if (by_granule)
			ng += src->hdr.ngranules;
	}
	if ((ng + 1) * sizeof(uint32) > SIFT_PAG_AGG_CAP)
		return NULL;
	outer = CurrentMemoryContext;
	cx = sift_mem_allocset_create(outer, "sift merge preagg parts");
	gcx = sift_mem_allocset_create(cx, "sift merge preagg groups");
	MemoryContextSwitchTo(cx);
	first = palloc0_array(uint32, ng + 1);
	groups = (MergeGroups) {.cube = &cube,.dicts = dicts,.engine = {.cx = gcx}};
	for (int p = 0; p < nparts; p++)
		for (uint32 g = 0; g < parts[p].part->hdr.ngranules; g++)
		{
			SiftPreaggGran gran;

			CHECK_FOR_INTERRUPTS();
			sift_preagg_gran_read(parts[p].rel, parts[p].part, parts[p].cube, g, &gran);
			if (gran.ncells == 0)
				goto done;
			MemoryContextSwitchTo(gcx);
			for (uint32 i = 0; i < gran.ncells; i++)
				if (!merge_group(&groups, &parts[p], &gran, i))
					goto done;
			MemoryContextSwitchTo(cx);
			pfree(gran.cells);
			if (by_granule)
			{
				if (!emit_groups(&groups, &cells, &dist, (uint32) ng))
					goto done;
				first[++gout] = (uint32) (cells.len / sift_pag_cell_size(&cube));
				MemoryContextReset(gcx);
				groups = (MergeGroups) {.cube = &cube,.dicts = dicts,.engine = {.cx = gcx}};
			}
		}
	if (!by_granule)
	{
		if (!emit_groups(&groups, &cells, &dist, 1))
			goto done;
		first[1] = (uint32) groups.engine.ngroups;
		cube.max_groups_per_gran = first[1];
	}
	MemoryContextSwitchTo(outer);
	result = sift_preagg_v2_assemble(1, &cube, (uint32) ng, flags, &first, &cells, &dist, len);
done:
	MemoryContextSwitchTo(outer);
	MemoryContextDelete(cx);
	return result;
}
