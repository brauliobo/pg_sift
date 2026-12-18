#include "col/f2/preagg/merge.h"

#include "lib/binaryheap.h"

#include "agg/stats.h"

#include "col/f2/derived/derived.h"
#include "col/f2/part/format.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/contrib_tree.h"
#include "col/f2/preagg/delta.h"
#include "col/f2/preagg/distinct.h"
#include "col/f2/preagg/engine.h"
#include "col/f2/preagg/measure.h"
#include "col/f2/preagg/sketch.h"
#include "col/f2/preagg/stats_test.h"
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

bool
sift_preagg_union_part_dicts(Relation index, int leaf, const SiftPart *const *parts, int n,
							 bool image, SiftDictEnc **out, const uint32 **part_codes)
{
	const SiftPartDict **source = palloc_array(const SiftPartDict *, n);
	const SiftPartDict empty = {0};
	int			at = 0;

	for (int p = 0; p < n; p++)
	{
		source[p] = sift_part_dict_load(index, parts[p], leaf, SIFT_DICT_KIND_STR);
		if (source[p] == NULL)
		{
			if (!image)
				return false;
			source[p] = &empty;
		}
	}
	if (!sift_preagg_merge_dictionary(source, n, out))
		return false;
	if (*out != NULL)
	{
		sift_stat_add(SIFT_STAT_PREAGG_DICT_MERGE_VALUES, (*out)->nrows);
		for (int p = 0; p < n; p++)
		{
			part_codes[p] = (*out)->row_codes + at;
			at += source[p]->n;
		}
	}
	return true;
}

static bool
subtract_measure_i64(SiftPreaggMeasure *pm, const SiftPreaggMeasure *rm)
{
	const uint64 plo = (uint64) pm->u.i.sum_lo;
	const uint64 rlo = (uint64) rm->u.i.sum_lo;
	const int64 borrow = plo < rlo ? 1 : 0;

	if (pm->count_nonnull < rm->count_nonnull ||
		(pm->flags & SIFT_PM_SUM_OVERFLOW) || (rm->flags & SIFT_PM_SUM_OVERFLOW))
		return false;
	pm->count_nonnull -= rm->count_nonnull;
	pm->u.i.sum_lo = (int64) (plo - rlo);
	pm->u.i.sum_hi = pm->u.i.sum_hi - rm->u.i.sum_hi - borrow;
	if (pm->count_nonnull == 0)
	{
		pm->u.i.min_i = 0;
		pm->u.i.max_i = 0;
		pm->flags &= ~SIFT_PM_EXTREMA_MASK;
		return true;
	}
	if (rm->count_nonnull == 0)
		return true;
	if (rm->u.i.min_i < pm->u.i.min_i || rm->u.i.max_i > pm->u.i.max_i)
		return false;
	if (rm->u.i.min_i == pm->u.i.min_i)
	{
		const uint32 pmin = sift_preagg_extreme_count(pm, SIFT_PM_COUNT_SHIFT_MIN);
		const uint32 rmin = sift_preagg_extreme_count(rm, SIFT_PM_COUNT_SHIFT_MIN);

		if (pmin == 0 || rmin == 0 || pmin == SIFT_PM_COUNT_MASK || pmin <= rmin)
			return false;
		sift_preagg_set_extreme_count(pm, SIFT_PM_COUNT_SHIFT_MIN, pmin - rmin);
	}
	if (rm->u.i.max_i == pm->u.i.max_i)
	{
		const uint32 pmax = sift_preagg_extreme_count(pm, SIFT_PM_COUNT_SHIFT_MAX);
		const uint32 rmax = sift_preagg_extreme_count(rm, SIFT_PM_COUNT_SHIFT_MAX);

		if (pmax == 0 || rmax == 0 || pmax == SIFT_PM_COUNT_MASK || pmax <= rmax)
			return false;
		sift_preagg_set_extreme_count(pm, SIFT_PM_COUNT_SHIFT_MAX, pmax - rmax);
	}
	return true;
}

static bool
combine_u64(uint64 *dst, uint64 src, bool subtract)
{
	if (subtract)
	{
		if (*dst < src)
			return false;
		*dst -= src;
		return true;
	}
	if (PG_UINT64_MAX - *dst < src)
		return false;
	*dst += src;
	return true;
}

static bool
combine_u32(uint32 *dst, uint32 src, bool subtract)
{
	if (subtract)
	{
		if (*dst < src)
			return false;
		*dst -= src;
		return true;
	}
	return add_u32(dst, src);
}

static bool
combine_bins(SiftPreaggBins *out, const SiftPreaggBins *in, bool subtract)
{
	for (int b = 0; b < SIFT_PAG_NBINS; b++)
		if (!combine_u32(&out->n[b], in->n[b], subtract))
			return false;
	return true;
}

static bool
combine_enum(const SiftPreaggCubeDesc *cd, SiftPreaggGroupHdr *out, const SiftPreaggGroupHdr *in, bool subtract)
{
	SiftPreaggElemEnum *dst = (SiftPreaggElemEnum *) sift_pag_fact_enum(cd, out);
	const SiftPreaggElemEnum *src = sift_pag_fact_enum(cd, in);
	uint32	   *nn = (uint32 *) sift_pag_fact_enum_nn(cd, out);
	const uint32 *src_nn = sift_pag_fact_enum_nn(cd, in);

	for (int i = 0; i < SIFT_PAG_ENUM_SLOTS; i++)
		if (src->hash[i] != 0)
		{
			int			slot = 0;

			while (slot < SIFT_PAG_ENUM_SLOTS &&
				   (subtract ? dst->hash[slot] != src->hash[i] :
					(dst->hash[slot] != 0 && dst->hash[slot] != src->hash[i])))
				slot++;
			if (slot == SIFT_PAG_ENUM_SLOTS || !combine_u32(&dst->cnt[slot], src->cnt[i], subtract) ||
				((cd->flags & SIFT_PCUBE_ELEM_ENUM_NN) && !combine_u32(&nn[slot], src_nn[i], subtract)))
				return false;
			dst->hash[slot] = (subtract && dst->cnt[slot] == 0) ? 0 : src->hash[i];
		}
	return true;
}

static bool
combine_meas_and_bins(const SiftPreaggCubeDesc *cd, SiftPreaggGroupHdr *out, const SiftPreaggGroupHdr *in,
					  bool per_fact, bool subtract)
{
	for (int m = 0; m < cd->nmeasures; m++)
	{
		SiftPreaggMeasure *dm = (SiftPreaggMeasure *) (per_fact ? sift_pag_fact_meas(cd, out, m) : sift_pag_measure(cd, out, m));
		const SiftPreaggMeasure *sm = per_fact ? sift_pag_fact_meas(cd, in, m) : sift_pag_measure(cd, in, m);

		if (subtract ? !subtract_measure_i64(dm, sm) : !sift_preagg_measure_merge(dm, sm, cd->meas_kind[m] == SIFT_PMEAS_F4))
			return false;
	}
	if (cd->bin_meas)
	{
		SiftPreaggBins *db = (SiftPreaggBins *) (per_fact ? sift_pag_fact_bins(cd, out) : sift_pag_bins(cd, out));
		const SiftPreaggBins *sb = per_fact ? sift_pag_fact_bins(cd, in) : sift_pag_bins(cd, in);

		if (!combine_bins(db, sb, subtract))
			return false;
	}
	return true;
}

static bool
combine_cell(const SiftPreaggCubeDesc *cd, SiftPreaggGroupHdr *out, const SiftPreaggGroupHdr *in, bool subtract)
{
	if (!combine_u64(&out->row_count, in->row_count, subtract) ||
		!combine_meas_and_bins(cd, out, in, false, subtract))
		return false;
	if (cd->flags & SIFT_PCUBE_PER_FACT)
	{
		if (!combine_u64((uint64 *) sift_pag_fact_count(cd, out), *sift_pag_fact_count(cd, in), subtract) ||
			!combine_meas_and_bins(cd, out, in, true, subtract))
			return false;
		if ((cd->flags & SIFT_PCUBE_ELEM_ENUM) && !combine_enum(cd, out, in, subtract))
			return false;
	}
	return true;
}

bool
sift_preagg_cell_merge(const SiftPreaggCubeDesc *cd, SiftPreaggGroupHdr *out, const SiftPreaggGroupHdr *in)
{
	return combine_cell(cd, out, in, false);
}

bool
sift_preagg_cell_subtract(const SiftPreaggCubeDesc *cd, SiftPreaggGroupHdr *out, const SiftPreaggGroupHdr *in)
{
	return combine_cell(cd, out, in, true);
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
	if ((!sift_pag_dist_integer(mode) && mode != SIFT_PDIST_DICT_BM && mode != SIFT_PDIST_U32_LIST && mode != SIFT_PDIST_INLINE_U32) ||
		(dict == NULL) != sift_pag_dist_integer(mode) ||
		(ref->len == 0 && !sift_pag_dist_inline(mode)) ||
		(mode == SIFT_PDIST_U32_LIST && ref->len % sizeof(uint32) != 0))
		return false;
	if (mode == SIFT_PDIST_INLINE_U32)
	{
		sift_preagg_distinct_add(set, map_code(part, leaf, ref->off), dict, 1);
		return true;
	}
	bytes = ref->len > 0 ? sift_preagg_gran_dist_read(part->rel, gran, ref) : NULL;
	if (sift_pag_dist_integer(mode))
	{
		SiftPreaggDistIter it;
		int64		value;
		uint32		mult;

		if (!sift_preagg_dist_iter_init(&it, ref, bytes))
			SIFT_SEG_CORRUPT(part->rel, part->part->part->hdr.part_gen, "Invalid packed set of distinct values.");
		while (sift_preagg_dist_iter_next(&it, &value, &mult))
			if (mult != 0)
				sift_preagg_distinct_add(set, value, NULL, mult);
		if (it.bad)
			SIFT_SEG_CORRUPT(part->rel, part->part->part->hdr.part_gen, "Invalid packed set of distinct values.");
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
	if (bytes != NULL && (ref->mode & SIFT_PDIST_PATCHED) == 0)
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
		(id < n && !sift_preagg_cell_merge(cd, (SiftPreaggGroupHdr *) sift_pag_group(cd, groups->cells.data, (uint32) id), in)))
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
emit_groups(MergeGroups *groups, SiftPartBuf *cells, SiftPartBuf *dist)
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
	return true;
}

SiftPreaggPart *
sift_preagg_section_open(const SiftPreaggSectionOpener *opener, const void *data, uint64 len, uint64 rows, uint32 ngranules)
{
	SiftSecInput sec[1] = {{.tag = SEC_PREAGG, .data = data, .len = len}};
	SiftPartIn	in = {.part_id = SIFT_DERIVED_PART_ID, .level = opener->level, .ncols = opener->ncols,
		.nrows = rows, .ngranules = ngranules, .granule_rows = opener->granule_rows,
		.sections = sec, .nsections = 1, .inline_extent_cap = -1};
	SiftPartDesc desc;

	return sift_preagg_part_open(opener->index, sift_part_in_memory(opener->index, &in, &desc));
}

void *
sift_preagg_merge_inputs(SiftPreaggMergeRead read, const void *arg, int n, uint64 ng, uint32 flags,
						 SiftPreaggGranularity granularity, const SiftPreaggMergeDicts *dicts, uint64 *len)
{
	const bool	by_granule = granularity == SIFT_PREAGG_GRANULE;
	SiftPreaggCubeDesc cube[SIFT_PREAGG_MAX_CUBES];
	SiftPreaggSketchSpec sketches[SIFT_PREAGG_MAX_CUBES][SIFT_PREAGG_MAX_SKETCHES];
	int			ncubes = 1;
	MemoryContext outer = CurrentMemoryContext;
	MemoryContext cx, gcx, input_cx;
	SiftPartBuf cells[SIFT_PREAGG_MAX_CUBES] = {{0}};
	SiftPartBuf dist = {0};
	uint32	   *first[SIFT_PREAGG_MAX_CUBES] = {0};
	void	   *result = NULL;

	*len = 0;
	if (n <= 0 || (ng + 1) * sizeof(uint32) > SIFT_PAG_AGG_CAP)
		return NULL;
	cx = sift_mem_allocset_create(outer, "sift merge preagg parts");
	gcx = sift_mem_allocset_create(cx, "sift merge preagg groups");
	input_cx = sift_mem_allocset_create(cx, "sift merge preagg input");
	MemoryContextSwitchTo(cx);
	for (int k = 0; k < ncubes; k++)
	{
		uint32		gout = 0;
		MergeGroups groups;

		first[k] = palloc0_array(uint32, ng + 1);
		MemoryContextReset(gcx);
		groups = (MergeGroups) {.cube = &cube[k], .dicts = dicts, .sketches = sketches[k], .engine = {.cx = gcx},
			.packed = (flags & SIFT_PAG_HAS_PACKED_DIST) != 0};
		for (int p = 0; p < n; p++)
		{
			MemoryContextSwitchTo(input_cx);
			const SiftPreaggMergePart in = read(arg, p);
			const SiftPreaggPart *src = in.part;
			SiftPreaggCubeDesc shape;

			if (src == NULL || in.cube < 0 || in.cube >= src->hdr.ncubes)
				goto done;
			if (k == 0 && p == 0)
			{
				ncubes = src->hdr.ncubes;
				if (ncubes < 1 || ncubes > SIFT_PREAGG_MAX_CUBES)
					goto done;
			}
			else if (src->hdr.ncubes != ncubes)
				goto done;
			shape = src->cube[k];
			if (p == 0)
			{
				cube[k] = shape;
				memcpy(sketches[k], src->sketches[k], sizeof(sketches[k]));
			}
			shape.max_groups_per_gran = cube[k].max_groups_per_gran;
			if (!sift_preagg_same_cube(&cube[k], &shape) ||
				memcmp(sketches[k], src->sketches[k], cube[k].nsketches * sizeof(SiftPreaggSketchSpec)) != 0)
				goto done;
			cube[k].flags |= shape.flags & SIFT_PCUBE_NULL_GROUPS;
			MemoryContextSwitchTo(cx);
			const uint32 g0 = in.first_gran;
			const uint32 gn = in.ngrans > 0 ? in.ngrans : src->hdr.ngranules;

			if ((uint64) g0 + gn > src->hdr.ngranules)
				goto done;
			for (uint32 g = g0; g < g0 + gn; g++)
			{
				SiftPreaggGran gran;

				CHECK_FOR_INTERRUPTS();
				sift_preagg_gran_read(in.rel, src, k, g, &gran);
				if (gran.ncells == 0)
				{
					pfree(gran.cells);
					if (by_granule)
					{
						first[k][gout + 1] = first[k][gout];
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
					uint64		nc;

					if (!emit_groups(&groups, &cells[k], &dist))
						goto done;
					nc = cells[k].len / sift_pag_cell_size(&cube[k]);
					if (!sift_preagg_v2_cells_fit(k + 1, cube, (uint32) ng, cells, &dist, nc))
						goto done;
					first[k][++gout] = (uint32) nc;
					MemoryContextReset(gcx);
					groups = (MergeGroups) {.cube = &cube[k], .dicts = dicts, .sketches = sketches[k],
						.engine = {.cx = gcx}, .packed = (flags & SIFT_PAG_HAS_PACKED_DIST) != 0};
				}
			}
			MemoryContextReset(input_cx);
		}
		if (!by_granule)
		{
			if (!emit_groups(&groups, &cells[k], &dist) ||
				!sift_preagg_v2_cells_fit(k + 1, cube, 1, cells, &dist, groups.engine.ngroups))
				goto done;
			first[k][1] = (uint32) groups.engine.ngroups;
			cube[k].max_groups_per_gran = first[k][1];
		}
	}
	MemoryContextSwitchTo(outer);
	result = sift_preagg_v2_assemble(ncubes, cube, sketches, (uint32) ng, flags, first, cells, &dist, len);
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

const SiftPart *
sift_preagg_global_subtract_ledger(Relation index, const SiftDerivedLedger *previous,
								   const SiftDerivedLedger *current, const SiftDerivedRecord *prior,
								   int nret, int ncols, uint64 total_nrows, bool write_direct,
								   SiftDerivedRecord *out_record, SiftPartDesc *out_desc)
{
	const SiftPart **retired = palloc_array(const SiftPart *, nret);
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
			retired[nr++] = sift_part_open_desc(index, &r->part, SIFT_DERIVED_PART_ID);
	}
	if (nr != nret)
		return NULL;
	sub = sift_preagg_contrib_patch_parts(index, pp, retired, nr, NULL, 0, &sub_len);
	if (sub == NULL)
		return NULL;
	{
		SiftSecInput sec[2] = {{.tag = SEC_PREAGG, .data = sub, .len = sub_len}};
		SiftPartIn	in = {.part_id = SIFT_DERIVED_PART_ID, .level = 1, .ncols = ncols,
			.nrows = total_nrows, .ngranules = 1, .sections = sec, .nsections = 1, .inline_extent_cap = -1};

		if (sift_part_section(pp, SEC_DICTS) != NULL)
		{
			uint64		dlen = 0;
			void	   *ddata = sift_part_read_section(index, pp, SEC_DICTS, &dlen);

			if (ddata != NULL && dlen > 0)
			{
				Assert(in.nsections < lengthof(sec));
				sec[in.nsections++] = (SiftSecInput) {.tag = SEC_DICTS, .data = ddata, .len = dlen};
			}
		}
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

static bool
cube_keeps_fact_lists(const SiftPreaggCubeDesc *cd)
{
	return (cd->flags & (SIFT_PCUBE_PER_FACT | SIFT_PCUBE_ELEM_ENUM | SIFT_PCUBE_ELEM_ENUM_NN)) != 0;
}

bool
sift_preagg_plan_keeps_fact_lists(const SiftPreaggPlan *plan)
{
	for (int k = 0; k < plan->ncubes; k++)
		if (cube_keeps_fact_lists(&plan->cube[k]))
			return true;
	return false;
}

bool
sift_preagg_dv_subtract_section(Relation index, Relation base_rel, const SiftPreaggIndexSpec *spec,
								const SiftDerivedRecord *target, const SiftPreaggDvPart *deltas, int ndeltas,
								SiftSecInput sec[2], int *nsections)
{
	MemoryContext outer = CurrentMemoryContext;
	MemoryContext work_cx = sift_mem_allocset_create(outer, "sift preagg dv subtract");
	MemoryContext gran_cx = sift_mem_allocset_create(work_cx, "sift preagg dv granule");
	SiftPart   *target_part;
	SiftPreaggPart *pp;
	SiftPreaggCubeDesc *cd;
	const SiftPartDict **cell_dicts;
	SiftPreaggGran *grans;
	SiftPreaggReads *reads;
	SiftPartBuf *cells_buf, dist_buf = {0};
	uint32	   *first_data, **first_ptrs, max_live = 0;
	int			ncubes;
	bool		result = false;

	MemoryContextSwitchTo(work_cx);
	target_part = sift_part_open_desc(index, &target->part, SIFT_DERIVED_PART_ID);
	pp = sift_preagg_part_open(index, target_part);
	if (pp == NULL || pp->hdr.ncubes < 1 || pp->hdr.ncubes > SIFT_PREAGG_MAX_CUBES || pp->hdr.ngranules != 1)
		goto cleanup;
	ncubes = pp->hdr.ncubes;
	cd = palloc_array(SiftPreaggCubeDesc, ncubes);
	cell_dicts = palloc0_array(const SiftPartDict *, (Size) ncubes * SIFT_PREAGG_MAX_DIMS);
	grans = palloc0_array(SiftPreaggGran, ncubes);
	reads = palloc0_array(SiftPreaggReads, ncubes);
	cells_buf = palloc0_array(SiftPartBuf, ncubes);
	first_data = palloc0_array(uint32, (Size) ncubes * 2);
	first_ptrs = palloc_array(uint32 *, ncubes);
	for (int k = 0; k < ncubes; k++)
	{
		const SiftPartDict **dicts = cell_dicts + (Size) k * SIFT_PREAGG_MAX_DIMS;

		cd[k] = pp->cube[k];
		first_ptrs[k] = first_data + (Size) k * 2;
		if (cd[k].nsketches != 0 || cube_keeps_fact_lists(&cd[k]))
			goto cleanup;
		for (int d = 0; d < cd[k].ndims; d++)
		{
			if (cd[k].dim_kind[d] == SIFT_PDIM_IMAGE32)
				goto cleanup;
			if (cd[k].dim_kind[d] == SIFT_PDIM_DICT32 &&
				(dicts[d] = sift_part_dict_load(index, target_part, cd[k].dim_leaf[d], SIFT_DICT_KIND_STR)) == NULL)
				goto cleanup;
		}
		sift_preagg_gran_read(index, pp, k, 0, &grans[k]);
		if (grans[k].ncells == 0)
			goto cleanup;
		reads[k] = (SiftPreaggReads) {
			.meas = cd[k].nmeasures >= 32 ? ~UINT32_C(0) : (UINT32_C(1) << cd[k].nmeasures) - 1,
			.minmax = cd[k].nmeasures >= 32 ? ~UINT32_C(0) : (UINT32_C(1) << cd[k].nmeasures) - 1,
			.dist = cd[k].ndistinct >= 32 ? ~UINT32_C(0) : (UINT32_C(1) << cd[k].ndistinct) - 1,
			.cell_dict = dicts
		};
		for (int m = 0; m < cd[k].nmeasures; m++)
			if (cd[k].meas_kind[m] >= SIFT_PMEAS_F4)
				reads[k].float_sum |= UINT32_C(1) << m;
	}
	for (int i = 0; i < ndeltas; i++)
	{
		SiftPart   *bpart = sift_part_open_desc(base_rel, &deltas[i].desc, deltas[i].part_id);
		const SiftGranuleDesc *bdir = sift_part_granule_dir(base_rel, bpart);
		bool	   *want = palloc0_array(bool, bpart->hdr.ncols);

		for (int k = 0; k < ncubes; k++)
		{
			sift_preagg_v2_subtract_cols(&cd[k], &reads[k], want);
			if ((cd[k].flags & SIFT_PCUBE_ELEMENTS) && spec->group_leaf >= 0 && spec->group_leaf < bpart->hdr.ncols)
				want[spec->group_leaf] = true;
		}
		for (int gi = 0; gi < deltas[i].ngrans; gi++)
		{
			const uint32 g = deltas[i].grans[gi].granule;
			const uint16 nrows = deltas[i].grans[gi].nrows;
			char	   *bytes;
			SiftGranuleView v;
			bool		ok = true;

			if (nrows == 0)
				continue;
			MemoryContextSwitchTo(gran_cx);
			/* check-memory: allow bounded to one base granule */
			bytes = MemoryContextAllocHuge(CurrentMemoryContext, bdir[g].data_len);
			sift_part_read_granule_into(base_rel, bpart, g, want, &bdir[g], bytes);
			SIFT_PREAGG_STAT_ADD(base_granules_decoded, 1);
			v = sift_granule_open_part(base_rel, bpart, bytes, bdir[g].data_len, &bdir[g]);
			for (int k = 0; ok && k < ncubes; k++)
				ok = sift_preagg_v2_subtract(&cd[k], &grans[k], &v, deltas[i].grans[gi].rows, nrows, &reads[k]);
			MemoryContextSwitchTo(work_cx);
			MemoryContextReset(gran_cx);
			if (!ok)
				goto cleanup;
		}
	}
	for (int k = 0; k < ncubes; k++)
	{
		const uint32 csize = sift_pag_cell_size(&cd[k]);
		const uint32 nd = sift_pag_cell_ndist(&cd[k]);
		uint32		nlive = 0;

		cd[k].flags &= ~SIFT_PCUBE_NULL_GROUPS;
		for (uint32 c = 0; c < grans[k].ncells; c++)
		{
			const SiftPreaggGroupHdr *grp = sift_pag_group(&cd[k], grans[k].cells, c);
			SiftPreaggGroupHdr *dst_grp;

			if (grp->row_count == 0)
				continue;
			if (grp->dim_null_mask != 0)
				cd[k].flags |= SIFT_PCUBE_NULL_GROUPS;
			sift_part_buf_append(&cells_buf[k], grp, csize);
			dst_grp = (SiftPreaggGroupHdr *) (cells_buf[k].data + cells_buf[k].len - csize);
			dst_grp->flags &= ~SIFT_PGRP_DIST_OVERFLOW;
			for (uint32 d = 0; d < nd; d++)
			{
				SiftPreaggDistRef *ref = (SiftPreaggDistRef *) sift_pag_dist(&cd[k], dst_grp, (int) d);
				const uint8 mode = ref->mode & SIFT_PDIST_MODE_MASK;

				if ((ref->mode & SIFT_PDIST_SAT_TOUCHED) != 0)
					goto cleanup;
				if (sift_pag_dist_inline(mode))
					ref->mode = mode;
				else if (mode == SIFT_PDIST_EMPTY || mode == SIFT_PDIST_OVERFLOW || ref->len == 0)
				{
					ref->off = (uint32) dist_buf.len;
					ref->len = 0;
					ref->mode = mode;
					if (mode == SIFT_PDIST_OVERFLOW)
						dst_grp->flags |= SIFT_PGRP_DIST_OVERFLOW;
				}
				else
				{
					uint8	   *dbytes = sift_preagg_gran_dist_read(index, &grans[k], ref);
					const uint32 off = (uint32) dist_buf.len;

					sift_part_buf_append(&dist_buf, dbytes, ref->len);
					if ((ref->mode & SIFT_PDIST_PATCHED) == 0)
						pfree(dbytes);
					ref->off = off;
					ref->mode = mode;
				}
			}
			nlive++;
		}
		first_data[(Size) k * 2 + 1] = nlive;
		cd[k].max_groups_per_gran = nlive;
		if (nlive > max_live)
			max_live = nlive;
	}
	if (!sift_preagg_v2_cells_fit(ncubes, cd, 1, cells_buf, &dist_buf, max_live))
		goto cleanup;
	MemoryContextSwitchTo(outer);
	sec[0] = (SiftSecInput) {.tag = SEC_PREAGG};
	sec[0].data = sift_preagg_v2_assemble(ncubes, cd, NULL, 1, pp->hdr.flags, first_ptrs, cells_buf, &dist_buf, &sec[0].len);
	*nsections = 1;
	if (sift_part_section(target_part, SEC_DICTS) != NULL)
	{
		uint64		dlen = 0;
		void	   *ddata = sift_part_read_section(index, target_part, SEC_DICTS, &dlen);

		if (ddata != NULL && dlen > 0)
		{
			sec[1] = (SiftSecInput) {.tag = SEC_DICTS, .data = ddata, .len = dlen};
			*nsections = 2;
		}
	}
	result = true;
cleanup:
	MemoryContextSwitchTo(outer);
	MemoryContextDelete(work_cx);
	return result;
}
