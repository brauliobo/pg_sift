/*
 * col/f2/preagg/cond_stream_io.c - Format 2.4 sparse conditional state stream
 * builder, serializer, and reader (SEC_PREAGG_COND_STREAMS).
 */
#include "postgres.h"

#include <stdlib.h>

#include "col/f2/part/format.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/build_read.h"
#include "col/f2/preagg/cond_stream.h"
#include "col/f2/preagg/v2_compact.h"
#include "col/f2/preagg/v2_soa.h"
#include "col/f2/preagg/measure.h"
#include "col/f2/store/schema.h"
#include "core/hash.h"
#include "core/memtrack.h"
#include "core/simd_kern.h"

/* ---- Sparse conditional stream builder ---- */

struct SiftPreaggCondBuild
{
	MemoryContext cx;
	uint16		ncubes;
	uint16		nstreams;
	uint32		ngranules;
	SiftPreaggCondStreamDesc streams[SIFT_PREAGG_COND_MAX_STREAMS];
	SiftPreaggCondEntry *entries;
	uint32		nentries;
	uint32		cap;
};

SiftPreaggCondBuild *
sift_preagg_cond_build_begin(const SiftPreaggPlan *plan,
							 const SiftPreaggCondStreamDesc *streams,
							 int nstreams, uint32 ngranules)
{
	SiftPreaggCondBuild *cb = palloc0(sizeof(*cb));

	cb->cx = CurrentMemoryContext;
	cb->ncubes = (uint16) plan->ncubes;
	cb->nstreams = (uint16) nstreams;
	cb->ngranules = ngranules;
	if (nstreams > 0)
		memcpy(cb->streams, streams, (Size) nstreams * sizeof(*streams));
	return cb;
}

static bool
row_dim_key(const SiftColIn *c, SiftPreaggDimKind kind, int r, int64 *v)
{
	return sift_pag_col_dim_value(c, kind, r, v);
}

static uint64
cell_key_hash(uint16 nullmask, const int64 *keys, int ndims)
{
	uint64		h = sift_fmix64((uint64) nullmask + 0x517CC1B727220A95ULL);

	for (int d = 0; d < ndims; d++)
		h = sift_fold64(h, (uint64) keys[d]);
	return sift_fmix64(h);
}

static void
cond_entry_add_row(SiftPreaggCondEntry *e, const SiftPreaggCondStreamDesc *sd,
				   const SiftColIn *cols, int row)
{
	e->row_count++;
	if (sd->meas_leaf == SIFT_PREAGG_COND_COUNT_STAR)
		return;
	{
		const SiftColIn *mc = &cols[sd->meas_leaf];

		if (mc->isnull != NULL && mc->isnull[row])
			return;
		if (sd->meas_kind == SIFT_PMEAS_INT64 || sd->meas_kind == SIFT_PMEAS_NUM64)
		{
			if (sd->meas_kind == SIFT_PMEAS_NUM64)
			{
				e->meas.flags |= SIFT_PM_IS_NUM64;
				e->meas.scale = mc->scale;
			}
			sift_preagg_add_i64(&e->meas, mc->i[row]);
		}
		else if (sd->meas_kind == SIFT_PMEAS_F4)
			sift_preagg_add_f8(&e->meas, mc->f[row], true, true);
		else if (sd->meas_kind == SIFT_PMEAS_F8)
			sift_preagg_add_f8(&e->meas, mc->f[row], true, false);
	}
}

static void
cond_build_push(SiftPreaggCondBuild *cb, const SiftPreaggCondEntry *e)
{
	MemoryContext old = MemoryContextSwitchTo(cb->cx);

	if (cb->nentries == cb->cap)
	{
		const uint32 max_cap = (uint32) (MaxAllocSize / sizeof(SiftPreaggCondEntry));

		cb->cap = cb->cap == 0 ? 64 : Min(cb->cap * 2, max_cap);
		cb->entries = cb->entries == NULL ?
			palloc_array(SiftPreaggCondEntry, cb->cap) :
			repalloc_array(cb->entries, SiftPreaggCondEntry, cb->cap);
	}
	cb->entries[cb->nentries++] = *e;
	MemoryContextSwitchTo(old);
}

void
sift_preagg_cond_build_add_granule(SiftPreaggCondBuild *cb, uint32 g,
								   const SiftPreaggCubeDesc *cubes, int ncubes,
								   const SiftColIn *cols, int nrows,
								   const SiftDictEnc *const *dicts,
								   const bool *selected,
								   const void *const *gran_cells,
								   const uint32 *gran_ncells)
{
	uint32		nwords;
	uint64	   *stream_bits;
	uint64	   *any_bits;
	uint32		nmatch;
	uint32	   *match_rows;

	if (cb == NULL || cb->nstreams == 0 || nrows <= 0)
		return;
	nwords = (uint32) SIFT_COL_NWORDS(nrows);
	stream_bits = palloc_array(uint64, (Size) cb->nstreams * nwords);
	any_bits = palloc0_array(uint64, nwords);
	for (uint16 s = 0; s < cb->nstreams; s++)
	{
		uint64	   *sb = stream_bits + (Size) s * nwords;

		sift_preagg_cond_eval_batch(&cb->streams[s].pred, cols, dicts, nrows, selected, sb);
		sift_colk->bits_or(any_bits, sb, nwords);
	}
	nmatch = (uint32) sift_colk->bits_count(any_bits, nwords);
	if (nmatch == 0)
	{
		pfree(any_bits);
		pfree(stream_bits);
		return;
	}
	match_rows = palloc_array(uint32, (Size) nmatch + SIFT_COL_IDXPAD);
	nmatch = sift_colk->bits_to_idx(any_bits, nwords, 0, match_rows);
	pfree(any_bits);
	for (int k = 0; k < ncubes; k++)
	{
		const SiftPreaggCubeDesc *cd = &cubes[k];
		const uint32 nc = gran_ncells[k];
		uint32		ht_cap = 16;
		uint32	   *ht;
		SiftPreaggCondEntry *acc;

		if (nc == 0 || gran_cells[k] == NULL)
			continue;
		while (ht_cap < nc * 2)
			ht_cap <<= 1;
		ht = palloc_array(uint32, ht_cap);
		memset(ht, 0xFF, ht_cap * sizeof(uint32));
		for (uint32 c = 0; c < nc; c++)
		{
			const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran_cells[k], c);
			uint32		slot = (uint32) cell_key_hash(grp->dim_null_mask, grp->keys, cd->ndims) & (ht_cap - 1);

			while (ht[slot] != UINT32_MAX)
				slot = (slot + 1) & (ht_cap - 1);
			ht[slot] = c;
		}
		acc = palloc0_array(SiftPreaggCondEntry, (Size) nc * cb->nstreams);
		for (uint32 m = 0; m < nmatch; m++)
		{
			const int	r = (int) match_rows[m];
			uint16		nullmask = 0;
			int64		keys[SIFT_PREAGG_MAX_DIMS];
			uint32		cell_idx = UINT32_MAX;
			uint32		slot;

			memset(keys, 0, sizeof(keys));
			for (int d = 0; d < cd->ndims; d++)
				if (!row_dim_key(&cols[cd->dim_leaf[d]], cd->dim_kind[d], r, &keys[d]))
					nullmask |= (uint16) (UINT16_C(1) << d);
			slot = (uint32) cell_key_hash(nullmask, keys, cd->ndims) & (ht_cap - 1);
			while (ht[slot] != UINT32_MAX)
			{
				const uint32 cand = ht[slot];
				const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran_cells[k], cand);

				if (grp->dim_null_mask == nullmask &&
					(cd->ndims == 0 || memcmp(grp->keys, keys, (Size) cd->ndims * sizeof(int64)) == 0))
				{
					cell_idx = cand;
					break;
				}
				slot = (slot + 1) & (ht_cap - 1);
			}
			if (cell_idx == UINT32_MAX)
				continue;
			for (uint16 s = 0; s < cb->nstreams; s++)
				if (sift_col_bit_test(stream_bits + (Size) s * nwords, (uint32) r))
					cond_entry_add_row(&acc[(Size) cell_idx * cb->nstreams + s], &cb->streams[s], cols, r);
		}
		for (uint32 c = 0; c < nc; c++)
			for (uint16 s = 0; s < cb->nstreams; s++)
			{
				SiftPreaggCondEntry *e = &acc[(Size) c * cb->nstreams + s];

				if (e->row_count > 0)
				{
					e->cube_idx = (uint16) k;
					e->stream_idx = s;
					e->granule = g;
					e->cell_idx = c;
					cond_build_push(cb, e);
				}
			}
		pfree(acc);
		pfree(ht);
	}
	pfree(match_rows);
	pfree(stream_bits);
}

static int
cmp_cond_entry(const void *a, const void *b)
{
	const SiftPreaggCondEntry *ea = (const SiftPreaggCondEntry *) a;
	const SiftPreaggCondEntry *eb = (const SiftPreaggCondEntry *) b;
	const uint32 ka[4] = {ea->cube_idx, ea->granule, ea->cell_idx, ea->stream_idx};
	const uint32 kb[4] = {eb->cube_idx, eb->granule, eb->cell_idx, eb->stream_idx};

	for (int i = 0; i < 4; i++)
		if (ka[i] != kb[i])
			return ka[i] < kb[i] ? -1 : 1;
	return 0;
}

static void
cond_entry_merge(SiftPreaggCondEntry *dst, const SiftPreaggCondEntry *src, const SiftPreaggCondStreamDesc *sd)
{
	dst->row_count += src->row_count;
	if (sd->meas_leaf == SIFT_PREAGG_COND_COUNT_STAR || src->meas.count_nonnull == 0)
		return;
	if (dst->meas.count_nonnull == 0)
	{
		dst->meas = src->meas;
		return;
	}
	if (sd->meas_kind == SIFT_PMEAS_INT64 || sd->meas_kind == SIFT_PMEAS_NUM64)
	{
		const bool	new_min = src->meas.u.i.min_i < dst->meas.u.i.min_i;
		const bool	same_min = src->meas.u.i.min_i == dst->meas.u.i.min_i;
		const bool	new_max = src->meas.u.i.max_i > dst->meas.u.i.max_i;
		const bool	same_max = src->meas.u.i.max_i == dst->meas.u.i.max_i;

		sift_preagg_merge_extreme_count(&dst->meas, SIFT_PM_COUNT_SHIFT_MIN,
										sift_preagg_extreme_count(&src->meas, SIFT_PM_COUNT_SHIFT_MIN),
										new_min, same_min);
		sift_preagg_merge_extreme_count(&dst->meas, SIFT_PM_COUNT_SHIFT_MAX,
										sift_preagg_extreme_count(&src->meas, SIFT_PM_COUNT_SHIFT_MAX),
										new_max, same_max);
		if (new_min)
			dst->meas.u.i.min_i = src->meas.u.i.min_i;
		if (new_max)
			dst->meas.u.i.max_i = src->meas.u.i.max_i;
		sift_preagg_sum_words(&dst->meas, (uint64) src->meas.u.i.sum_lo, src->meas.u.i.sum_hi);
		dst->meas.count_nonnull += src->meas.count_nonnull;
	}
	else if (sd->meas_kind == SIFT_PMEAS_F4 || sd->meas_kind == SIFT_PMEAS_F8)
	{
		const bool	f4 = sd->meas_kind == SIFT_PMEAS_F4;

		dst->meas.count_nonnull += src->meas.count_nonnull;
		dst->meas.special += src->meas.special;
		sift_preagg_merge_sum_f8(&dst->meas, &src->meas, f4);
		if (src->meas.flags & SIFT_PM_HAS_NONNAN)
			sift_preagg_extend_f8(&dst->meas, src->meas.u.f.min_f, src->meas.u.f.max_f,
								  sift_preagg_extreme_count(&src->meas, SIFT_PM_COUNT_SHIFT_MIN),
								  sift_preagg_extreme_count(&src->meas, SIFT_PM_COUNT_SHIFT_MAX));
	}
}

void *
sift_preagg_cond_build_finish(SiftPreaggCondBuild *cb, uint64 *len_out)
{
	SiftPreaggCondSecHdr hdr;
	uint64		total;
	char	   *buf;
	uint64		off = 0;

	*len_out = 0;
	if (cb == NULL || cb->nstreams == 0)
		return NULL;
	if (cb->nentries > 1)
	{
		uint32		out_n = 0;

		qsort(cb->entries, cb->nentries, sizeof(SiftPreaggCondEntry), cmp_cond_entry);
		for (uint32 i = 0; i < cb->nentries; i++)
		{
			if (out_n > 0 && cmp_cond_entry(&cb->entries[out_n - 1], &cb->entries[i]) == 0)
				cond_entry_merge(&cb->entries[out_n - 1], &cb->entries[i],
								 &cb->streams[cb->entries[i].stream_idx]);
			else
				cb->entries[out_n++] = cb->entries[i];
		}
		cb->nentries = out_n;
	}
	hdr = (SiftPreaggCondSecHdr) {
		.magic = SIFT_PAG_COND_MAGIC,
		.version = SIFT_PAG_COND_VERSION,
		.ncubes = cb->ncubes,
		.nstreams = cb->nstreams,
		.ngranules = cb->ngranules,
		.nentries = cb->nentries
	};
	total = sizeof(hdr) +
		(uint64) cb->nstreams * sizeof(SiftPreaggCondStreamDesc) +
		(uint64) cb->nentries * sizeof(SiftPreaggCondEntry);
	buf = palloc(total);
	memcpy(buf + off, &hdr, sizeof(hdr));
	off += sizeof(hdr);
	memcpy(buf + off, cb->streams, (Size) cb->nstreams * sizeof(SiftPreaggCondStreamDesc));
	off += (uint64) cb->nstreams * sizeof(SiftPreaggCondStreamDesc);
	if (cb->nentries > 0)
		memcpy(buf + off, cb->entries, (Size) cb->nentries * sizeof(SiftPreaggCondEntry));
	*len_out = total;
	return buf;
}

void *
sift_preagg_cond_build_from_sec(const SiftPreaggIndexSpec *spec,
								const SiftPreaggPartInput *input,
								const SiftDictEnc *const *dicts,
								const SiftGranuleDesc *dir,
								const void *pag_sec, uint64 pag_len,
								uint32 first_gran, uint32 ng, bool by_granule,
								uint64 *len_out)
{
	const char *raw = (const char *) pag_sec;
	SiftPreaggSecHdr hdr;
	SiftPreaggCubeDesc cubes[SIFT_PREAGG_MAX_CUBES];
	SiftPreaggWireLayout layout;
	uint32		ncubes;
	SiftPreaggCondBuild *cb;
	bool	   *want;
	bool	   *phys_want;
	SiftColIn  *cols;
	MemoryContext gran_cx;
	MemoryContext outer = CurrentMemoryContext;
	void	   *out_buf;

	*len_out = 0;
	if (spec == NULL || spec->ncond_streams == 0 || pag_sec == NULL || pag_len < sizeof(hdr))
		return NULL;
	memcpy(&hdr, raw, sizeof(hdr));
	if (hdr.magic != SIFT_PREAGG_MAGIC || !sift_preagg_version_ok(hdr.version) ||
		sift_preagg_version_is_legacy(hdr.version) ||
		hdr.ncubes < 1 || hdr.ncubes > SIFT_PREAGG_MAX_CUBES)
		return NULL;
	ncubes = hdr.ncubes;
	layout = sift_preagg_wire_layout_buf(raw, pag_len);
	for (uint32 k = 0; k < ncubes; k++)
		sift_preagg_cube_desc_unpack(hdr.version, raw + hdr.cubes_off + (uint64) k * sizeof(SiftPreaggCubeDesc), &cubes[k]);

	cb = sift_preagg_cond_build_begin(&spec->plan, spec->cond_streams, spec->ncond_streams,
									  by_granule ? ng : 1);
	want = palloc0_array(bool, spec->plan.ncols);
	for (int leaf = -1; (leaf = bms_next_member(spec->input_leaves, leaf)) >= 0;)
		want[leaf] = true;
	phys_want = sift_preagg_physical_columns(input, want);
	cols = palloc0_array(SiftColIn, spec->plan.ncols);
	gran_cx = sift_mem_allocset_create(outer, "sift preagg cond build");

	for (uint32 slot = 0; slot < ng; slot++)
	{
		const uint32 g = first_gran + slot;
		const uint32 tgt_g = by_granule ? slot : 0;
		const void *gran_cells[SIFT_PREAGG_MAX_CUBES] = {0};
		uint32		gran_ncells[SIFT_PREAGG_MAX_CUBES] = {0};
		const bool *selected = NULL;
		int			nrows = 0;

		if (tgt_g >= hdr.ngranules)
			continue;
		MemoryContextSwitchTo(gran_cx);
		for (uint32 k = 0; k < ncubes; k++)
		{
			SiftPartBuf kcells = {0};
			uint32		nc = 0;

			if (sift_preagg_sec_gran_cells(raw, pag_len, layout, cubes, (int) k, tgt_g, &kcells, &nc) && nc > 0)
			{
				gran_cells[k] = kcells.data;
				gran_ncells[k] = nc;
			}
		}
		if (sift_preagg_read_granule(input, spec, g, &dir[g], want, phys_want, NULL, NULL,
									 dicts, NULL, cols, &selected, &nrows) && nrows > 0)
			sift_preagg_cond_build_add_granule(cb, tgt_g, cubes, (int) ncubes,
											   cols, nrows, dicts, selected,
											   gran_cells, gran_ncells);
		MemoryContextSwitchTo(outer);
		MemoryContextReset(gran_cx);
	}
	MemoryContextDelete(gran_cx);
	out_buf = sift_preagg_cond_build_finish(cb, len_out);
	pfree(cols);
	pfree(phys_want);
	pfree(want);
	return out_buf;
}

/* ---- Sparse conditional stream reader ---- */

SiftPreaggCondPart *
sift_preagg_cond_open(Relation rel, const SiftPart *part)
{
	uint64		len = 0;
	char	   *raw;
	SiftPreaggCondSecHdr hdr;
	uint64		need;
	SiftPreaggCondPart *cp;

	if (part == NULL || sift_part_section(part, SEC_PREAGG_COND_STREAMS) == NULL)
		return NULL;
	raw = sift_part_read_section(rel, part, SEC_PREAGG_COND_STREAMS, &len);
	if (raw == NULL || len < sizeof(SiftPreaggCondSecHdr))
	{
		if (raw != NULL)
			pfree(raw);
		return NULL;
	}
	memcpy(&hdr, raw, sizeof(hdr));
	if (hdr.magic != SIFT_PAG_COND_MAGIC || hdr.version != SIFT_PAG_COND_VERSION ||
		hdr.nstreams > SIFT_PREAGG_COND_MAX_STREAMS)
	{
		pfree(raw);
		return NULL;
	}
	need = sizeof(hdr) +
		(uint64) hdr.nstreams * sizeof(SiftPreaggCondStreamDesc) +
		(uint64) hdr.nentries * sizeof(SiftPreaggCondEntry);
	if (len < need)
	{
		pfree(raw);
		return NULL;
	}
	cp = palloc0(sizeof(*cp));
	cp->hdr = hdr;
	if (hdr.nstreams > 0)
	{
		cp->streams = palloc_array(SiftPreaggCondStreamDesc, hdr.nstreams);
		memcpy(cp->streams, raw + sizeof(hdr), (Size) hdr.nstreams * sizeof(SiftPreaggCondStreamDesc));
	}
	if (hdr.nentries > 0)
	{
		/* check-memory: allow bounded by loaded SEC_PREAGG_COND section length */
		cp->entries = palloc_array(SiftPreaggCondEntry, hdr.nentries);
		memcpy(cp->entries,
			   raw + sizeof(hdr) + (Size) hdr.nstreams * sizeof(SiftPreaggCondStreamDesc),
			   (Size) hdr.nentries * sizeof(SiftPreaggCondEntry));
	}
	pfree(raw);
	return cp;
}

int
sift_preagg_cond_find_stream(const SiftPreaggCondStreamDesc *streams, int nstreams,
							 const SiftPreaggCondPred *pred, int meas_leaf,
							 bool is_count_star)
{
	const uint16 want_leaf = is_count_star ? SIFT_PREAGG_COND_COUNT_STAR : (uint16) meas_leaf;

	for (int s = 0; s < nstreams; s++)
		if (streams[s].meas_leaf == want_leaf &&
			sift_preagg_cond_pred_equal(&streams[s].pred, pred))
			return s;
	return -1;
}

const SiftPreaggCondEntry *
sift_preagg_cond_lookup(const SiftPreaggCondPart *cp,
						uint16 cube_idx, uint32 granule,
						uint32 cell_idx, uint16 stream_idx)
{
	const SiftPreaggCondEntry key = {
		.cube_idx = cube_idx,
		.stream_idx = stream_idx,
		.granule = granule,
		.cell_idx = cell_idx
	};
	uint32		lo = 0,
				hi;

	if (cp == NULL || cp->hdr.nentries == 0)
		return NULL;
	hi = cp->hdr.nentries;
	while (lo < hi)
	{
		const uint32 mid = lo + ((hi - lo) >> 1);
		const int	c = cmp_cond_entry(&cp->entries[mid], &key);

		if (c == 0)
			return &cp->entries[mid];
		if (c < 0)
			lo = mid + 1;
		else
			hi = mid;
	}
	return NULL;
}
