#include "col/f2/preagg/merge.h"

#include "col/f2/part/format.h"
#include "col/f2/preagg/distinct.h"
#include "col/f2/preagg/engine.h"
#include "col/f2/preagg/measure.h"
#include "col/f2/preagg/sketch.h"
#include "col/granule/int.h"
#include "col/hll.h"
#include "core/memtrack.h"
#include "core/page_io.h"

typedef struct DictValue
{
	const char *bytes;
	uint32      len;
	uint32      source_code;
} DictValue;

static int
compare_dict_values(const void *a, const void *b)
{
	const DictValue *x = a;
	const DictValue *y = b;
	int         cmp = memcmp(x->bytes, y->bytes, Min(x->len, y->len));

	return cmp != 0 ? cmp : (x->len > y->len) - (x->len < y->len);
}

bool
sift_preagg_merge_dictionary(const SiftPartDict *const *source, int n, SiftDictEnc **out)
{
	uint64      total = 0;
	DictValue  *values;
	SiftDictEnc *dict;
	uint32      at = 0;
	uint32      cap;

	for (int p = 0; p < n; p++)
		total += source[p]->n;
	*out = NULL;
	if (total == 0)
		return true;
	if (total > SIFT_PAG_AGG_CAP / (sizeof(*values) + sizeof(uint32) + sizeof(char *) + sizeof(uint32)))
		return false;
	cap = Min(total, SIFT_DICT_PART_MAX);
	/* check-memory: allow the union arrays are bounded by the aggregate byte cap */
	values = palloc(total * sizeof(*values));
	for (int p = 0; p < n; p++)
		for (uint32 c = 0; c < source[p]->n; c++)
		{
			const uint32 off = source[p]->off[c];

			values[at] = (DictValue) {source[p]->bytes + off, source[p]->off[c + 1] - off, at};
			at++;
		}
	qsort(values, total, sizeof(*values), compare_dict_values);
	dict = palloc(sizeof(*dict));
	*dict = (SiftDictEnc) {.p = palloc((Size) cap * sizeof(*dict->p)),.len = palloc((Size) cap * sizeof(*dict->len)),
		/* check-memory: allow the remap is bounded by the aggregate byte cap */
		.row_codes = palloc(total * sizeof(*dict->row_codes)),.nrows = (int) total};
	for (uint32 i = 0; i < total; i++)
	{
		const DictValue *v = &values[i];

		if (i == 0 || compare_dict_values(v - 1, v) != 0)
		{
			if (dict->n == cap)
				return false;
			dict->p[dict->n] = v->bytes;
			dict->len[dict->n++] = v->len;
		}
		dict->row_codes[v->source_code] = dict->n - 1;
	}
	pfree(values);
	*out = dict;
	return true;
}

typedef struct MergeGroups
{
	const SiftPreaggCubeDesc *cube;
	const SiftPreaggMergeDicts *dicts;
	const SiftPreaggSketchSpec *sketches;
	SiftPreaggEngine engine;
	bool		packed;
	SiftPartBuf cells;
	SiftPartBuf distinct;
	SiftPartBuf sketch_states;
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
	sift_part_buf_zero(&p->groups->sketch_states, cd->nsketches * sizeof(SiftPreaggSketch));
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
	if (mode == SIFT_PDIST_OVERFLOW)
		set->over = true;
	if (set->over)
		return true;
	if ((!sift_pag_dist_integer(mode) && mode != SIFT_PDIST_DICT_BM && mode != SIFT_PDIST_U32_LIST) ||
		(dict == NULL) != sift_pag_dist_integer(mode) || ref->len == 0 ||
		(mode == SIFT_PDIST_U32_LIST && ref->len % sizeof(uint32) != 0))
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
	else if (sift_pag_dist_integer(mode))
	{
		const uint32 cap = Min(ref->len, SIFT_PAG_DIST_PACKED_MAX);
		int64 *values = palloc_array(int64, cap);
		uint8 *mult = palloc_array(uint8, cap);
		const uint32 n = sift_preagg_distinct_unpack(ref, bytes, values, mult, cap);

		if (n > cap)
			SIFT_SEG_CORRUPT(part->rel, part->part->part->hdr.part_gen, "Invalid packed set of distinct values.");
		for (uint32 i = 0; i < n; i++)
			sift_preagg_distinct_add(set, values[i], NULL, mult[i]);
		pfree(values);
		pfree(mult);
	}
	else if (mode == SIFT_PDIST_DICT_BM)
	{
		for (uint32 i = 0; i < ref->len; i++)
			for (uint32 bits = bytes[i]; bits != 0; bits &= bits - 1)
				sift_preagg_distinct_add(set, map_code(part, leaf, 8 * i + __builtin_ctz(bits)), dict, 1);
	}
	else
		for (uint32 i = 0; i < ref->len / sizeof(uint32); i++)
		{
			uint32		code;

			memcpy(&code, bytes + i * sizeof(code), sizeof(code));
			sift_preagg_distinct_add(set, map_code(part, leaf, code), dict, 1);
		}
	if ((ref->mode & SIFT_PDIST_PATCHED) == 0)
		pfree(bytes);
	return true;
}

static const SiftDictEnc *
merge_dict(const MergeGroups *groups, uint16 leaf)
{
	const SiftPreaggMergeDicts *d = groups->dicts;

	if (d == NULL)
		return NULL;
	if (leaf >= SIFT_DERIVED_LEAF_BASE)
		return d->derived != NULL && leaf - SIFT_DERIVED_LEAF_BASE < d->nderived ? d->derived[leaf - SIFT_DERIVED_LEAF_BASE] : NULL;
	return d->base != NULL && leaf < d->ncols ? d->base[leaf] : NULL;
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

	for (int d = 0; d < SIFT_PREAGG_MAX_DIMS; d++)
		if (d >= cd->ndims || (key.dim_null_mask & (1U << d)) != 0)
			key.keys[d] = 0;
		else if (sift_preagg_dict_dim(cd->dim_kind[d]))
		{
			const SiftDictEnc *dict = merge_dict(groups, cd->dim_leaf[d]);

			key.keys[d] = map_code(part, cd->dim_leaf[d], (uint32) key.keys[d]);
			if (dict == NULL || (uint64) key.keys[d] >= dict->n)
				return false;
		}
	id = sift_preagg_engine_group(&groups->engine, sift_preagg_key_hash(key.dim_null_mask, key.keys, cd->ndims),
								 &(MergeKey) {groups, &key, in}, merge_key_equal, merge_group_init, SIFT_PAG_AGG_CAP / size);
	if (id == PG_UINT64_MAX || MemoryContextMemAllocated(groups->engine.cx, false) > SIFT_PAG_AGG_CAP ||
		(id < n && !merge_cell(cd, (SiftPreaggGroupHdr *) sift_pag_group(cd, groups->cells.data, (uint32) id), in)))
		return false;
	for (int s = 0; s < cd->nsketches; s++)
	{
		const SiftPreaggSketchRef *ref = sift_pag_sketch(cd, in, s);
		const SiftPreaggSketchSpec *spec = &groups->sketches[s];
		const uint32 max_len = spec->kind < SIFT_PSK_KLL ? SIFT_HLL_HDR + SIFT_HLL_M * 6 / 8 : SIFT_KLL_WIRE_MAX;
		SiftPreaggSketch *sk = (SiftPreaggSketch *) groups->sketch_states.data + id * cd->nsketches + s;
		uint8	   *blob;
		bool		ok;

		if (ref->len == 0)
			continue;
		if (ref->len > max_len)
			return false;
		blob = sift_preagg_dist_span_read(gran->rel, gran->pp, ref->off, ref->len);
		ok = sift_preagg_sketch_merge(sk, spec, blob, ref->len, groups->engine.cx);
		pfree(blob);
		if (!ok || MemoryContextMemAllocated(groups->engine.cx, false) > SIFT_PAG_AGG_CAP)
			return false;
	}
	distinct = nd > 0 ? (SiftPreaggDistinct *) groups->distinct.data + id * nd : NULL;
	for (uint32 d = 0; d < nd; d++)
	{
		const uint16 leaf = cd->dist_leaf[cd->bin_meas ? d / (SIFT_PAG_NBINS + 1) : d];

		distinct[d].packed = groups->packed;
		if (!merge_distinct(&distinct[d], part, gran, sift_pag_dist(cd, in, d), leaf, merge_dict(groups, leaf)) ||
			MemoryContextMemAllocated(groups->engine.cx, false) > SIFT_PAG_AGG_CAP)
			return false;
	}
	return true;
}

static int
packed_group_cmp(const void *a, const void *b)
{
	const SiftPreaggGroupHdr *x = a,
			   *y = b;

	return sift_preagg_key_cmp(x->dim_null_mask, x->keys, y->dim_null_mask, y->keys, SIFT_PREAGG_MAX_DIMS);
}

static bool
emit_groups(MergeGroups *groups, SiftPartBuf *cells, SiftPartBuf *dist, uint32 ng)
{
	const SiftPreaggCubeDesc *cd = groups->cube;
	const uint32 nd = sift_pag_cell_ndist(cd);

	for (uint32 i = 0; (nd > 0 || cd->nsketches > 0) && i < groups->engine.ngroups; i++)
	{
		SiftPreaggGroupHdr *g = (SiftPreaggGroupHdr *) sift_pag_group(cd, groups->cells.data, i);
		SiftPreaggDistinct *sets = nd > 0 ? (SiftPreaggDistinct *) groups->distinct.data + i * nd : NULL;

		for (int s = 0; s < cd->nsketches; s++)
		{
			const SiftPreaggSketch *sk = (const SiftPreaggSketch *) groups->sketch_states.data + i * cd->nsketches + s;

			*(SiftPreaggSketchRef *) sift_pag_sketch(cd, g, s) = sift_preagg_sketch_write(sk, &groups->sketches[s], dist);
			if (dist->len + cells->len + groups->cells.len > SIFT_PAG_AGG_CAP)
				return false;
		}

		g->flags &= ~SIFT_PGRP_DIST_OVERFLOW;
		for (uint32 d = 0; d < nd; d++)
		{
			const uint16 leaf = cd->dist_leaf[cd->bin_meas ? d / (SIFT_PAG_NBINS + 1) : d];
			const SiftPreaggDistRef ref = sift_preagg_distinct_write(dist, &sets[d], merge_dict(groups, leaf));

			*(SiftPreaggDistRef *) sift_pag_dist(cd, g, d) = ref;
			if (ref.mode == SIFT_PDIST_OVERFLOW)
				g->flags |= SIFT_PGRP_DIST_OVERFLOW;
			if (dist->len + cells->len + groups->cells.len > SIFT_PAG_AGG_CAP)
				return false;
		}
	}
	if (groups->engine.ngroups > 1)
		qsort(groups->cells.data, groups->engine.ngroups, sift_pag_cell_size(cd), packed_group_cmp);
	sift_part_buf_append(cells, groups->cells.data, groups->cells.len);
	return sift_preagg_v2_cells_fit(1, cd, ng, cells, dist, cells->len / sift_pag_cell_size(cd));
}

void *
sift_preagg_merge_inputs(SiftPreaggMergeRead read, const void *arg, int n, uint64 ng, uint32 flags,
						 SiftPreaggGranularity granularity, const SiftPreaggMergeDicts *dicts, uint64 *len)
{
	const bool by_granule = granularity == SIFT_PREAGG_GRANULE;
	SiftPreaggCubeDesc cube;
	SiftPreaggSketchSpec sketches[1][SIFT_PREAGG_MAX_SKETCHES];
	uint32 gout = 0;
	MemoryContext outer = CurrentMemoryContext;
	MemoryContext cx, gcx, input_cx;
	SiftPartBuf cells = {0}, dist = {0};
	uint32 *first;
	void *result = NULL;
	MergeGroups groups;

	*len = 0;
	if (n <= 0 || (ng + 1) * sizeof(uint32) > SIFT_PAG_AGG_CAP)
		return NULL;
	cx = sift_mem_allocset_create(outer, "sift merge preagg parts");
	gcx = sift_mem_allocset_create(cx, "sift merge preagg groups");
	input_cx = sift_mem_allocset_create(cx, "sift merge preagg input");
	MemoryContextSwitchTo(cx);
	first = palloc0_array(uint32, ng + 1);
	groups = (MergeGroups) {.cube = &cube,.dicts = dicts,.sketches = *sketches,.engine = {.cx = gcx},
				.packed = (flags & SIFT_PAG_HAS_PACKED_DIST) != 0};
	for (int p = 0; p < n; p++)
	{
		MemoryContextSwitchTo(input_cx);
		const SiftPreaggMergePart in = read(arg, p);
		const SiftPreaggPart *src = in.part;
		SiftPreaggCubeDesc shape;

		if (src == NULL || in.cube < 0 || in.cube >= src->hdr.ncubes)
			goto done;
		shape = src->cube[in.cube];
		if (p == 0)
		{
			cube = shape;
			memcpy(*sketches, src->sketches[in.cube], sizeof(*sketches));
		}
		shape.max_groups_per_gran = cube.max_groups_per_gran;
		if (!sift_preagg_same_cube(&cube, &shape) ||
			memcmp(*sketches, src->sketches[in.cube], cube.nsketches * sizeof(SiftPreaggSketchSpec)) != 0)
			goto done;
		cube.flags |= shape.flags & SIFT_PCUBE_NULL_GROUPS;
		MemoryContextSwitchTo(cx);
		for (uint32 g = 0; g < src->hdr.ngranules; g++)
		{
			SiftPreaggGran gran;

			CHECK_FOR_INTERRUPTS();
			sift_preagg_gran_read(in.rel, src, in.cube, g, &gran);
			if (gran.ncells == 0)
			{
				pfree(gran.cells);
				if (by_granule)
				{
					first[gout + 1] = first[gout];
					gout++;
				}
				continue;
			}
			MemoryContextSwitchTo(gcx);
			for (uint32 i = 0; i < gran.ncells; i++)
				if (!merge_group(&groups, &in, &gran, i))
					goto done;
			MemoryContextSwitchTo(cx);
			pfree(gran.cells);
			if (by_granule)
			{
				if (!emit_groups(&groups, &cells, &dist, (uint32) ng))
					goto done;
				first[++gout] = (uint32) (cells.len / sift_pag_cell_size(&cube));
				MemoryContextReset(gcx);
				groups = (MergeGroups) {.cube = &cube,.dicts = dicts,.sketches = *sketches,.engine = {.cx = gcx},
			.packed = (flags & SIFT_PAG_HAS_PACKED_DIST) != 0};
			}
		}
		MemoryContextReset(input_cx);
	}
	if (!by_granule)
	{
		if (!emit_groups(&groups, &cells, &dist, 1))
			goto done;
		first[1] = (uint32) groups.engine.ngroups;
		cube.max_groups_per_gran = first[1];
	}
	MemoryContextSwitchTo(outer);
	result = sift_preagg_v2_assemble(1, &cube, sketches, (uint32) ng, flags, &first, &cells, &dist, len);
done:
	MemoryContextSwitchTo(outer);
	MemoryContextDelete(cx);
	return result;
}

static SiftPreaggMergePart
read_part(const void *arg, int at)
{
	return ((const SiftPreaggMergePart *) arg)[at];
}

void *
sift_preagg_merge_parts(const SiftPreaggMergePart *parts, int n, SiftPreaggGranularity granularity,
						const SiftPreaggMergeDicts *dicts, uint64 *len)
{
	const bool by_granule = granularity == SIFT_PREAGG_GRANULE;
	uint64 ng = by_granule ? 0 : 1;
	uint32 flags = 0;

	*len = 0;
	for (int p = 0; p < n; p++)
	{
		const SiftPreaggPart *src = parts[p].part;

		if (src == NULL)
			return NULL;
		flags |= src->hdr.flags;
		if (by_granule)
			ng += src->hdr.ngranules;
	}
	return sift_preagg_merge_inputs(read_part, parts, n, ng, flags, granularity, dicts, len);
}
