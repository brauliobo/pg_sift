#include "col/f2/preagg/merge.h"

#include "lib/binaryheap.h"

#include "agg/stats.h"

#include "col/f2/derived/derived.h"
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

static DictValue
dict_value(const SiftPartDict *dict, uint32 code, uint32 source_code)
{
	const uint32 off = dict->off[code];

	return (DictValue) {dict->bytes + off, dict->off[code + 1] - off, source_code};
}

static SiftDictEnc *
dict_union(uint64 total)
{
	SiftDictEnc *dict = palloc(sizeof(*dict));
	const uint32 cap = Min(total, SIFT_DICT_PART_MAX);

	*dict = (SiftDictEnc) {.p = palloc_array(const char *, cap),.len = palloc_array(uint32, cap),
		/* check-memory: allow the remap uses the checked aggregate byte cap */
		.row_codes = palloc_array(uint32, total),.nrows = (int) total};
	return dict;
}

static bool
dict_emit(SiftDictEnc *dict, DictValue value)
{
	const uint32 n = dict->n;
	const DictValue last = n > 0 ? (DictValue) {dict->p[n - 1], dict->len[n - 1], 0} : (DictValue) {0};
	const int cmp = n > 0 ? compare_dict_values(&last, &value) : -1;

	if (cmp < 0)
	{
		if (n == SIFT_DICT_PART_MAX)
			return false;
		dict->p[n] = value.bytes;
		dict->len[n] = value.len;
		dict->n++;
	}
	else if (cmp > 0)
		return false;
	dict->row_codes[value.source_code] = dict->n - 1;
	return true;
}

bool
sift_preagg_sort_dictionary(const SiftPartDict *source, SiftDictEnc **out)
{
	DictValue  *values;
	SiftDictEnc *dict;

	*out = NULL;
	if (source->n == 0)
		return true;
	if (source->n > SIFT_PAG_AGG_CAP / (sizeof(*values) + sizeof(uint32) + sizeof(char *) + sizeof(uint32)))
		return false;
	/* check-memory: allow the sort array is bounded by the aggregate byte cap */
	values = palloc_array(DictValue, source->n);
	for (uint32 c = 0; c < source->n; c++)
		values[c] = dict_value(source, c, c);
	qsort(values, source->n, sizeof(*values), compare_dict_values);
	sift_stat_add(SIFT_STAT_PREAGG_DICT_SORT_VALUES, source->n);
	dict = dict_union(source->n);
	for (uint32 c = 0; c < source->n; c++)
		if (!dict_emit(dict, values[c]))
			return false;
	pfree(values);
	*out = dict;
	return true;
}

typedef struct DictCursor
{
	const SiftPartDict *dict;
	uint32      code;
	uint32      base;
	DictValue   value;
} DictCursor;

static int
dict_cursor_cmp(Datum a, Datum b, void *arg)
{
	const DictCursor *x = (const DictCursor *) DatumGetPointer(a);
	const DictCursor *y = (const DictCursor *) DatumGetPointer(b);

	return compare_dict_values(&y->value, &x->value);
}

bool
sift_preagg_merge_dictionary(const SiftPartDict *const *source, int n, SiftDictEnc **out)
{
	uint64      total = 0;
	uint32      base = 0;
	SiftDictEnc *dict;
	binaryheap *heap;
	DictCursor *cursors;

	*out = NULL;
	for (int p = 0; p < n; p++)
		total += source[p]->n;
	if (total == 0)
		return true;
	if (total * sizeof(uint32) + Min(total, SIFT_DICT_PART_MAX) * (sizeof(char *) + sizeof(uint32)) +
		(uint64) n * (sizeof(*cursors) + sizeof(Datum)) > SIFT_PAG_AGG_CAP)
		return false;
	heap = binaryheap_allocate(n, dict_cursor_cmp, NULL);
	cursors = palloc_array(DictCursor, n);
	for (int p = 0; p < n; p++)
	{
		if (source[p]->n != 0)
		{
			cursors[p] = (DictCursor) {source[p], 0, base, dict_value(source[p], 0, base)};
			binaryheap_add_unordered(heap, PointerGetDatum(&cursors[p]));
		}
		base += source[p]->n;
	}
	binaryheap_build(heap);
	dict = dict_union(total);
	while (!binaryheap_empty(heap))
	{
		const Datum top = binaryheap_first(heap);
		DictCursor *cursor = (DictCursor *) DatumGetPointer(top);

		if (!dict_emit(dict, cursor->value))
			return false;
		if (++cursor->code == cursor->dict->n)
			(void) binaryheap_remove_first(heap);
		else
		{
			cursor->value = dict_value(cursor->dict, cursor->code, cursor->base + cursor->code);
			binaryheap_replace_first(heap, top);
		}
	}
	binaryheap_free(heap);
	pfree(cursors);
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
		if (!sift_preagg_measure_merge((SiftPreaggMeasure *) sift_pag_measure(cd, out, m), sift_pag_measure(cd, in, m), cd->meas_kind[m] == SIFT_PMEAS_F4))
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
			if (!sift_preagg_measure_merge((SiftPreaggMeasure *) sift_pag_fact_meas(cd, out, m), sift_pag_fact_meas(cd, in, m), cd->meas_kind[m] == SIFT_PMEAS_F4))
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
		{
			const uint32 g0 = in.first_gran;
			const uint32 gn = in.ngrans > 0 ? in.ngrans : src->hdr.ngranules;

			if ((uint64) g0 + gn > src->hdr.ngranules)
				goto done;
			for (uint32 g = g0; g < g0 + gn; g++)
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

		if (src == NULL || (uint64) parts[p].first_gran + parts[p].ngrans > src->hdr.ngranules)
			return NULL;
		flags |= src->hdr.flags;
		if (by_granule)
			ng += parts[p].ngrans > 0 ? parts[p].ngrans : src->hdr.ngranules;
	}
	return sift_preagg_merge_inputs(read_part, parts, n, ng, flags, granularity, dicts, len);
}

static int
find_sorted_cell(const SiftPreaggCubeDesc *cd, const void *cells, uint32 ncells, const SiftPreaggGroupHdr *key)
{
	uint32		lo = 0,
				hi = ncells;

	while (lo < hi)
	{
		const uint32 mid = lo + (hi - lo) / 2;
		const SiftPreaggGroupHdr *cand = sift_pag_group(cd, cells, mid);
		const int	c = sift_preagg_key_cmp(cand->dim_null_mask, cand->keys, key->dim_null_mask, key->keys, cd->ndims);

		if (c == 0)
			return (int) mid;
		if (c < 0)
			lo = mid + 1;
		else
			hi = mid;
	}
	return -1;
}

void *
sift_preagg_global_subtract_parts(Relation rel, const SiftPreaggPart *prior,
								  const SiftPreaggPart *const *retired, int nretired, uint64 *len)
{
	SiftPreaggCubeDesc cd;
	SiftPreaggSketchSpec sketches[1][SIFT_PREAGG_MAX_SKETCHES] = {{{0}}};
	MemoryContext outer = CurrentMemoryContext;
	MemoryContext cx;
	SiftPreaggGran base = {0};
	uint32		csize;
	uint32		first[2] = {0, 0};
	uint32	   *first_ptr = first;
	SiftPartBuf cells = {0};
	SiftPartBuf dist = {0};
	void	   *result = NULL;

	*len = 0;
	if (prior == NULL || prior->hdr.ncubes != 1 || prior->hdr.ngranules != 1 || nretired <= 0)
		return NULL;
	cd = prior->cube[0];
	if (cd.ndistinct != 0 || cd.nsketches != 0 || cd.bin_meas != 0 ||
		(cd.flags & (SIFT_PCUBE_ELEMENTS | SIFT_PCUBE_PER_FACT)) != 0)
		return NULL;
	for (int d = 0; d < cd.ndims; d++)
		if (sift_preagg_dict_dim(cd.dim_kind[d]))
			return NULL;
	for (int m = 0; m < cd.nmeasures; m++)
		if (cd.meas_kind[m] != SIFT_PMEAS_INT64 && cd.meas_kind[m] != SIFT_PMEAS_NUM64)
			return NULL;
	cx = sift_mem_allocset_create(outer, "sift preagg global subtract");
	MemoryContextSwitchTo(cx);
	sift_preagg_gran_read(rel, prior, 0, 0, &base);
	csize = sift_pag_cell_size(&cd);
	for (int r = 0; r < nretired; r++)
	{
		SiftPreaggGran rem = {0};

		if (retired[r] == NULL || retired[r]->hdr.ncubes != 1 || retired[r]->hdr.ngranules != 1)
			goto done;
		sift_preagg_gran_read(rel, retired[r], 0, 0, &rem);
		for (uint32 i = 0; i < rem.ncells; i++)
		{
			const SiftPreaggGroupHdr *rc = sift_pag_group(&cd, rem.cells, i);
			const int	at = find_sorted_cell(&cd, base.cells, base.ncells, rc);
			SiftPreaggGroupHdr *pc;

			if (at < 0)
				goto done;
			pc = (SiftPreaggGroupHdr *) sift_pag_group(&cd, base.cells, (uint32) at);
			if (pc->row_count < rc->row_count)
				goto done;
			pc->row_count -= rc->row_count;
			for (int m = 0; m < cd.nmeasures; m++)
			{
				SiftPreaggMeasure *pm = (SiftPreaggMeasure *) sift_pag_measure(&cd, pc, m);
				const SiftPreaggMeasure *rm = sift_pag_measure(&cd, rc, m);
				uint64		plo = (uint64) pm->u.i.sum_lo;
				uint64		rlo = (uint64) rm->u.i.sum_lo;
				int64		borrow = plo < rlo ? 1 : 0;

				if (pm->count_nonnull < rm->count_nonnull ||
					(pm->flags & SIFT_PM_SUM_OVERFLOW) || (rm->flags & SIFT_PM_SUM_OVERFLOW))
					goto done;
				pm->count_nonnull -= rm->count_nonnull;
				pm->u.i.sum_lo = (int64) (plo - rlo);
				pm->u.i.sum_hi = pm->u.i.sum_hi - rm->u.i.sum_hi - borrow;
			}
		}
	}
	for (uint32 i = 0; i < base.ncells; i++)
	{
		const SiftPreaggGroupHdr *pc = sift_pag_group(&cd, base.cells, i);

		if (pc->row_count > 0)
		{
			sift_part_buf_append(&cells, pc, csize);
			first[1]++;
		}
	}
	cd.max_groups_per_gran = first[1];
	MemoryContextSwitchTo(outer);
	result = sift_preagg_v2_assemble(1, &cd, sketches, 1, prior->hdr.flags, &first_ptr, &cells, &dist, len);
done:
	MemoryContextSwitchTo(outer);
	MemoryContextDelete(cx);
	return result;
}

const SiftPart *
sift_preagg_global_subtract_ledger(Relation index, const SiftDerivedLedger *previous,
								   const SiftDerivedLedger *current, const SiftDerivedRecord *prior,
								   int nret, int ncols, uint64 total_nrows, bool write_direct,
								   SiftDerivedRecord *out_record, SiftPartDesc *out_desc)
{
	const SiftPreaggPart **retired = palloc_array(const SiftPreaggPart *, nret);
	SiftDerivedRecord item;
	int			nr = 0;
	const SiftPart *pp = sift_part_open_desc(index, &prior->part, SIFT_DERIVED_PART_ID);
	void	   *sub;
	uint64		sub_len = 0;

	for (int i = 0; i < previous->n && nr < nret; i++)
	{
		const SiftDerivedRecord *r = sift_derived_get(previous, i, &item);
		const SiftDerivedRecord *cur = (r->link.flags & SIFT_DERIVED_GLOBAL_MEMBER) ?
			sift_derived_record(current, r->link.src_gen) : NULL;

		if ((r->link.flags & SIFT_DERIVED_GLOBAL_MEMBER) &&
			(cur == NULL || cur->link.derived_gen != r->link.derived_gen))
			retired[nr++] = sift_preagg_part_open(index, sift_part_open_desc(index, &r->part, SIFT_DERIVED_PART_ID));
	}
	if (nr != nret)
		return NULL;
	sub = sift_preagg_global_subtract_parts(index, sift_preagg_part_open(index, pp), retired, nr, &sub_len);
	if (sub == NULL)
		return NULL;
	{
		SiftSecInput sec = {.tag = SEC_PREAGG,.data = sub,.len = sub_len};
		SiftPartIn	in = {.part_id = SIFT_DERIVED_PART_ID,.level = 1,.ncols = ncols,
			.nrows = total_nrows,.ngranules = 1,.sections = &sec,.nsections = 1,.inline_extent_cap = -1};

		if (write_direct)
		{
			in.part_gen = out_record->link.derived_gen = sift_manifest_new_gen(index, 1);
			in.compress_sections = true;
			out_record->part = sift_part_write(index, &in);
			return pp;
		}
		return sift_part_in_memory(index, &in, out_desc);
	}
}
