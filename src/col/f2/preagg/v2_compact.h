/*
 * col/f2/preagg/v2_compact.h - PAG2 v5..v7 compact variable-width cell wire codec (included by v2.h).
 *
 * In PAG2 v5..v7, gran_dir[ngranules + 1] stores byte offsets from cd->cells_off.
 * Each non-empty granule [pf[g], pf[g + 1]) encodes:
 *   varint32(ncells) + ncells compact cell records.
 * Each cell persists only cd->ndims non-null keys, omits empty measure/bin/per-fact/sketch/distinct
 * state (sentinel groups shrink to header + keys), encodes counts/bins/measures with bounded varints,
 * presence-masks nonempty distinct slots, and stores int32/u32 singletons inline without dist bytes.
 */
#ifndef SIFT_PREAGG_V2_COMPACT_H
#define SIFT_PREAGG_V2_COMPACT_H

#include "core/span.h"
#include "core/varint.h"

#define SIFT_WCELL_SENTINEL		(UINT8_C(1) << 0)
#define SIFT_WCELL_HAS_NULL		(UINT8_C(1) << 1)
#define SIFT_WCELL_DIST_OVER	(UINT8_C(1) << 2)
#define SIFT_WCELL_HAS_MEAS		(UINT8_C(1) << 3)
#define SIFT_WCELL_HAS_BINS		(UINT8_C(1) << 4)
#define SIFT_WCELL_HAS_FACT		(UINT8_C(1) << 5)
#define SIFT_WCELL_HAS_SKETCH	(UINT8_C(1) << 6)
#define SIFT_WCELL_HAS_DIST		(UINT8_C(1) << 7)

#define SIFT_WFACT_HAS_MEAS		(UINT8_C(1) << 0)
#define SIFT_WFACT_HAS_BINS		(UINT8_C(1) << 1)
#define SIFT_WFACT_HAS_ENUM		(UINT8_C(1) << 2)

#define SIFT_PDIST_C_ALL_ONE	UINT8_C(0x01)
#define SIFT_PDIST_C_FIXED		UINT8_C(0x02)

static inline void
sift_pag_put_varint(SiftPartBuf *out, uint64 v)
{
	uint8	   *at;

	sift_part_buf_reserve(out, 10);
	at = (uint8 *) out->data + out->len;
	out->len += (uint64) (sift_put_varint(at, v) - at);
}

static inline void
sift_pag_put_u8(SiftPartBuf *out, uint8 v)
{
	sift_part_buf_append(out, &v, 1);
}

static inline bool
sift_pag_dim_unsigned(SiftPreaggDimKind kind)
{
	return kind == SIFT_PDIM_DICT32 || kind == SIFT_PDIM_IMAGE32 || kind == SIFT_PDIM_NULLFLAG;
}

static inline uint32
sift_pag_default_meas_flags(uint8 mkind)
{
	return mkind >= SIFT_PMEAS_F4 ? SIFT_PM_IS_FLOAT :
		(mkind == SIFT_PMEAS_NUM64 ? SIFT_PM_IS_NUM64 : 0);
}

static inline bool
sift_pag_col_dim_value(const SiftColIn *c, SiftPreaggDimKind kind, int r, int64 *v)
{
	if (kind == SIFT_PDIM_NULLFLAG)
	{
		*v = c->isnull == NULL || !c->isnull[r];
		return true;
	}
	if (c->isnull != NULL && c->isnull[r])
		return false;
	if (kind == SIFT_PDIM_MONTH)
	{
		*v = sift_pag_date_month((int32) c->i[r]);
		return true;
	}
	*v = c->kind == SIFT_CELL_STR ? (int64) c->dcode[r] : c->i[r];
	if (sift_preagg_trunc_stride(kind) != 0)
		return sift_preagg_trunc_value(kind, *v, v);
	return true;
}

static inline bool
sift_pag_meas_is_default(const SiftPreaggMeasure *pm, uint8 mkind)
{
	return pm->count_nonnull == 0 && pm->flags == sift_pag_default_meas_flags(mkind) && pm->scale == 0;
}

static inline bool
sift_pag_bins_nonzero(const SiftPreaggBins *b)
{
	for (int i = 0; i < SIFT_PAG_NBINS; i++)
		if (b->n[i] != 0)
			return true;
	return false;
}

static inline void
sift_pag_pack_bins(SiftPartBuf *out, const SiftPreaggBins *b)
{
	uint8		mask = 0;

	for (int i = 0; i < SIFT_PAG_NBINS; i++)
		if (b->n[i] != 0)
			mask |= (uint8) (1u << i);
	sift_pag_put_u8(out, mask);
	for (int i = 0; i < SIFT_PAG_NBINS; i++)
		if (mask & (1u << i))
			sift_pag_put_varint(out, b->n[i]);
}

static inline bool
sift_pag_unpack_bins(SiftSpan *sp, SiftPreaggBins *b)
{
	uint8		mask;

	if (!sift_span_try_read_u8(sp, &mask) || (mask >> SIFT_PAG_NBINS) != 0)
		return false;
	for (int i = 0; i < SIFT_PAG_NBINS; i++)
		if (mask & (1u << i))
		{
			if (!sift_span_try_read_varint32(sp, &b->n[i]))
				return false;
		}
	return true;
}

static inline void
sift_pag_pack_meas(SiftPartBuf *out, const SiftPreaggMeasure *pm, bool is_float)
{
	sift_pag_put_varint(out, pm->count_nonnull);
	sift_pag_put_varint(out, pm->flags);
	if (is_float || (pm->flags & SIFT_PM_IS_FLOAT))
	{
		sift_pag_put_varint(out, pm->special);
		if (pm->count_nonnull > 0 || (pm->flags & (SIFT_PM_HAS_NAN | SIFT_PM_HAS_PINF | SIFT_PM_HAS_NINF | SIFT_PM_HAS_NONNAN)))
			sift_part_buf_append(out, &pm->u.f, sizeof(pm->u.f));
		return;
	}
	if (pm->flags & SIFT_PM_IS_NUM64)
		sift_pag_put_varint(out, pm->scale);
	if (pm->count_nonnull > 0)
	{
		const bool	wide = pm->u.i.sum_hi != (pm->u.i.sum_lo < 0 ? -1 : 0);

		sift_pag_put_varint(out, sift_zigzag(pm->u.i.min_i));
		sift_pag_put_varint(out, (uint64) pm->u.i.max_i - (uint64) pm->u.i.min_i);
		sift_pag_put_u8(out, wide ? 1 : 0);
		sift_pag_put_varint(out, sift_zigzag(pm->u.i.sum_lo));
		if (wide)
			sift_pag_put_varint(out, sift_zigzag(pm->u.i.sum_hi));
	}
}

static inline bool
sift_pag_unpack_meas(SiftSpan *sp, SiftPreaggMeasure *pm, bool is_float)
{
	uint64		v;
	uint32		u32;

	if (!sift_span_try_read_varint(sp, &pm->count_nonnull) ||
		!sift_span_try_read_varint32(sp, &pm->flags))
		return false;
	if (is_float || (pm->flags & SIFT_PM_IS_FLOAT))
	{
		if (!sift_span_try_read_varint32(sp, &pm->special))
			return false;
		if (pm->count_nonnull > 0 || (pm->flags & (SIFT_PM_HAS_NAN | SIFT_PM_HAS_PINF | SIFT_PM_HAS_NINF | SIFT_PM_HAS_NONNAN)))
			return sift_span_try_read_bytes(sp, &pm->u.f, sizeof(pm->u.f));
		return true;
	}
	if (pm->flags & SIFT_PM_IS_NUM64)
	{
		if (!sift_span_try_read_varint32(sp, &u32))
			return false;
		pm->scale = u32;
	}
	if (pm->count_nonnull > 0)
	{
		uint8		wide;
		uint64		delta;

		if (!sift_span_try_read_varint(sp, &v))
			return false;
		pm->u.i.min_i = sift_unzigzag(v);
		if (!sift_span_try_read_varint(sp, &delta))
			return false;
		pm->u.i.max_i = (int64) ((uint64) pm->u.i.min_i + delta);
		if (!sift_span_try_read_u8(sp, &wide) || wide > 1)
			return false;
		if (!sift_span_try_read_varint(sp, &v))
			return false;
		pm->u.i.sum_lo = sift_unzigzag(v);
		if (wide)
		{
			if (!sift_span_try_read_varint(sp, &v))
				return false;
			pm->u.i.sum_hi = sift_unzigzag(v);
		}
		else
			pm->u.i.sum_hi = pm->u.i.sum_lo < 0 ? -1 : 0;
	}
	return true;
}

static inline uint8
sift_pag_fact_flags(const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp,
					uint32 *fm_mask_out, uint8 *emask_out)
{
	uint32		fm_mask = 0;
	uint8		fflags = 0;
	uint8		emask = 0;

	for (int m = 0; m < cd->nmeasures; m++)
		if (!sift_pag_meas_is_default(sift_pag_fact_meas(cd, grp, m), SIFT_PMEAS_F8))
			fm_mask |= (uint32) (1u << m);
	if (fm_mask != 0)
		fflags |= SIFT_WFACT_HAS_MEAS;
	if (cd->bin_meas != 0 && sift_pag_bins_nonzero(sift_pag_fact_bins(cd, grp)))
		fflags |= SIFT_WFACT_HAS_BINS;
	if (cd->flags & SIFT_PCUBE_ELEM_ENUM)
	{
		const SiftPreaggElemEnum *ee = sift_pag_fact_enum(cd, grp);
		const uint32 *nn = (cd->flags & SIFT_PCUBE_ELEM_ENUM_NN) ? sift_pag_fact_enum_nn(cd, grp) : NULL;

		for (int s = 0; s < SIFT_PAG_ENUM_SLOTS; s++)
			if (ee->hash[s] != 0 || ee->cnt[s] != 0 || (nn != NULL && nn[s] != 0))
				emask |= (uint8) (1u << s);
		if (emask != 0)
			fflags |= SIFT_WFACT_HAS_ENUM;
	}
	*fm_mask_out = fm_mask;
	*emask_out = emask;
	return fflags;
}

static inline void
sift_pag_pack_fact_body(const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp,
						uint8 fflags, uint32 fm_mask, uint8 emask, SiftPartBuf *out)
{
	sift_pag_put_varint(out, *sift_pag_fact_count(cd, grp));
	sift_pag_put_u8(out, fflags);
	if (fflags & SIFT_WFACT_HAS_MEAS)
	{
		sift_pag_put_varint(out, fm_mask);
		for (int m = 0; m < cd->nmeasures; m++)
			if (fm_mask & (1u << m))
				sift_pag_pack_meas(out, sift_pag_fact_meas(cd, grp, m), true);
	}
	if (fflags & SIFT_WFACT_HAS_BINS)
		sift_pag_pack_bins(out, sift_pag_fact_bins(cd, grp));
	if (fflags & SIFT_WFACT_HAS_ENUM)
	{
		const SiftPreaggElemEnum *ee = sift_pag_fact_enum(cd, grp);
		const uint32 *nn = (cd->flags & SIFT_PCUBE_ELEM_ENUM_NN) ? sift_pag_fact_enum_nn(cd, grp) : NULL;

		sift_pag_put_u8(out, emask);
		for (int s = 0; s < SIFT_PAG_ENUM_SLOTS; s++)
			if (emask & (1u << s))
			{
				sift_part_buf_append(out, &ee->hash[s], sizeof(uint64));
				sift_pag_put_varint(out, ee->cnt[s]);
				if (nn != NULL)
					sift_pag_put_varint(out, nn[s]);
			}
	}
}

static inline bool
sift_pag_unpack_meas_list(SiftSpan *sp, const SiftPreaggCubeDesc *cd,
						  SiftPreaggGroupHdr *grp, bool per_fact)
{
	uint32		mmask;

	if (!sift_span_try_read_varint32(sp, &mmask) || (mmask >> cd->nmeasures) != 0)
		return false;
	for (int m = 0; m < cd->nmeasures; m++)
		if (mmask & (1u << m))
		{
			SiftPreaggMeasure *dst = (SiftPreaggMeasure *) (per_fact ?
				sift_pag_fact_meas(cd, grp, m) : sift_pag_measure(cd, grp, m));

			if (!sift_pag_unpack_meas(sp, dst, per_fact || cd->meas_kind[m] >= SIFT_PMEAS_F4))
				return false;
		}
	return true;
}

static inline bool
sift_pag_unpack_fact_body(SiftSpan *sp, const SiftPreaggCubeDesc *cd, SiftPreaggGroupHdr *grp)
{
	uint8		fflags;

	if (!sift_span_try_read_varint(sp, (uint64 *) sift_pag_fact_count(cd, grp)) ||
		!sift_span_try_read_u8(sp, &fflags) || (fflags & ~7u) != 0)
		return false;
	if ((fflags & SIFT_WFACT_HAS_MEAS) && !sift_pag_unpack_meas_list(sp, cd, grp, true))
		return false;
	if ((fflags & SIFT_WFACT_HAS_BINS) &&
		(cd->bin_meas == 0 || !sift_pag_unpack_bins(sp, (SiftPreaggBins *) sift_pag_fact_bins(cd, grp))))
		return false;
	if (fflags & SIFT_WFACT_HAS_ENUM)
	{
		uint8		emask;
		SiftPreaggElemEnum *ee;
		uint32	   *nn;

		if (!(cd->flags & SIFT_PCUBE_ELEM_ENUM) ||
			!sift_span_try_read_u8(sp, &emask) || (emask >> SIFT_PAG_ENUM_SLOTS) != 0)
			return false;
		ee = (SiftPreaggElemEnum *) sift_pag_fact_enum(cd, grp);
		nn = (cd->flags & SIFT_PCUBE_ELEM_ENUM_NN) ? (uint32 *) sift_pag_fact_enum_nn(cd, grp) : NULL;
		for (int s = 0; s < SIFT_PAG_ENUM_SLOTS; s++)
			if (emask & (1u << s))
				if (!sift_span_try_read_u64le(sp, &ee->hash[s]) ||
					!sift_span_try_read_varint32(sp, &ee->cnt[s]) ||
					(nn != NULL && !sift_span_try_read_varint32(sp, &nn[s])))
					return false;
	}
	return true;
}

static inline bool
sift_pag_unpack_sketch_body(SiftSpan *sp, const SiftPreaggCubeDesc *cd, SiftPreaggGroupHdr *grp)
{
	uint32		smask;

	if (!sift_span_try_read_varint32(sp, &smask) || (smask >> cd->nsketches) != 0)
		return false;
	for (int s = 0; s < cd->nsketches; s++)
		if (smask & (1u << s))
		{
			SiftPreaggSketchRef *sr = (SiftPreaggSketchRef *) sift_pag_sketch(cd, grp, s);

			if (!sift_span_try_read_varint32(sp, &sr->off) || !sift_span_try_read_varint32(sp, &sr->len))
				return false;
		}
	return true;
}

static inline void
sift_preagg_cell_pack(const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, SiftPartBuf *out)
{
	const uint32 nd = sift_pag_cell_ndist(cd);
	uint8		cflags = 0;
	uint32		meas_mask = 0;
	bool		has_bins = cd->bin_meas != 0 && sift_pag_bins_nonzero(sift_pag_bins(cd, grp));
	uint8		fflags = 0;
	uint32		fm_mask = 0;
	uint8		emask = 0;
	uint32		smask = 0;
	uint64		dmask = 0;

	if (grp->dim_null_mask != 0)
		cflags |= SIFT_WCELL_HAS_NULL;
	if (grp->flags & SIFT_PGRP_DIST_OVERFLOW)
		cflags |= SIFT_WCELL_DIST_OVER;
	for (int m = 0; m < cd->nmeasures; m++)
		if (!sift_pag_meas_is_default(sift_pag_measure(cd, grp, m), cd->meas_kind[m]))
			meas_mask |= (uint32) (1u << m);
	if (meas_mask != 0)
		cflags |= SIFT_WCELL_HAS_MEAS;
	if (has_bins)
		cflags |= SIFT_WCELL_HAS_BINS;
	if (cd->flags & SIFT_PCUBE_PER_FACT)
	{
		fflags = sift_pag_fact_flags(cd, grp, &fm_mask, &emask);
		if (*sift_pag_fact_count(cd, grp) != 0 || fflags != 0)
			cflags |= SIFT_WCELL_HAS_FACT;
	}
	for (int s = 0; s < cd->nsketches; s++)
		if (sift_pag_sketch(cd, grp, s)->len != 0)
			smask |= (uint32) (1u << s);
	if (smask != 0)
		cflags |= SIFT_WCELL_HAS_SKETCH;
	for (uint32 d = 0; d < nd; d++)
		if ((sift_pag_dist(cd, grp, (int) d)->mode & SIFT_PDIST_MODE_MASK) != SIFT_PDIST_EMPTY)
			dmask |= UINT64_C(1) << d;
	if (dmask != 0)
		cflags |= SIFT_WCELL_HAS_DIST;
	if ((cflags & (SIFT_WCELL_HAS_MEAS | SIFT_WCELL_HAS_BINS | SIFT_WCELL_HAS_FACT |
				   SIFT_WCELL_HAS_SKETCH | SIFT_WCELL_HAS_DIST)) == 0)
		cflags |= SIFT_WCELL_SENTINEL;

	sift_pag_put_u8(out, cflags);
	sift_pag_put_varint(out, grp->row_count);
	if (cflags & SIFT_WCELL_HAS_NULL)
		sift_pag_put_varint(out, grp->dim_null_mask);
	for (int d = 0; d < cd->ndims; d++)
	{
		if (grp->dim_null_mask & (1u << d))
			continue;
		if (sift_pag_dim_unsigned(cd->dim_kind[d]))
			sift_pag_put_varint(out, (uint64) grp->keys[d]);
		else
			sift_pag_put_varint(out, sift_zigzag(grp->keys[d]));
	}
	if (cflags & SIFT_WCELL_SENTINEL)
		return;
	if (cflags & SIFT_WCELL_HAS_MEAS)
	{
		sift_pag_put_varint(out, meas_mask);
		for (int m = 0; m < cd->nmeasures; m++)
			if (meas_mask & (1u << m))
				sift_pag_pack_meas(out, sift_pag_measure(cd, grp, m), cd->meas_kind[m] >= SIFT_PMEAS_F4);
	}
	if (cflags & SIFT_WCELL_HAS_BINS)
		sift_pag_pack_bins(out, sift_pag_bins(cd, grp));
	if (cflags & SIFT_WCELL_HAS_FACT)
		sift_pag_pack_fact_body(cd, grp, fflags, fm_mask, emask, out);
	if (cflags & SIFT_WCELL_HAS_SKETCH)
	{
		sift_pag_put_varint(out, smask);
		for (int s = 0; s < cd->nsketches; s++)
			if (smask & (1u << s))
			{
				const SiftPreaggSketchRef *sr = sift_pag_sketch(cd, grp, s);

				sift_pag_put_varint(out, sr->off);
				sift_pag_put_varint(out, sr->len);
			}
	}
	if (cflags & SIFT_WCELL_HAS_DIST)
	{
		sift_pag_put_varint(out, dmask);
		for (uint32 d = 0; d < nd; d++)
			if (dmask & (UINT64_C(1) << d))
			{
				const SiftPreaggDistRef *dr = sift_pag_dist(cd, grp, (int) d);
				const uint8 mode = dr->mode & SIFT_PDIST_MODE_MASK;

				if (mode == SIFT_PDIST_INLINE_I64)
				{
					sift_pag_put_u8(out, (uint8) (mode | ((dr->count & 3u) << 4)));
					sift_pag_put_varint(out, sift_zigzag((int64) (int32) dr->off));
				}
				else if (mode == SIFT_PDIST_INLINE_U32)
				{
					sift_pag_put_u8(out, mode);
					sift_pag_put_varint(out, dr->off);
				}
				else if (mode == SIFT_PDIST_OVERFLOW)
					sift_pag_put_u8(out, mode);
				else
				{
					sift_pag_put_u8(out, mode);
					sift_pag_put_varint(out, dr->off);
					sift_pag_put_varint(out, dr->len);
					if (mode == SIFT_PDIST_I64_LIST || mode == SIFT_PDIST_I64_DELTA_C || mode == SIFT_PDIST_I64_COUNTED)
						sift_pag_put_u8(out, dr->count);
				}
			}
	}
}

static inline bool
sift_preagg_cell_unpack_compact(const SiftPreaggCubeDesc *cd, SiftSpan *sp, void *dst)
{
	const uint32 csize = sift_pag_cell_size(cd);
	const uint32 nd = sift_pag_cell_ndist(cd);
	SiftPreaggGroupHdr *grp = (SiftPreaggGroupHdr *) dst;
	uint8		cflags;
	uint64		v;

	memset(dst, 0, csize);
	for (int m = 0; m < cd->nmeasures; m++)
		((SiftPreaggMeasure *) sift_pag_measure(cd, grp, m))->flags = sift_pag_default_meas_flags(cd->meas_kind[m]);
	if (cd->flags & SIFT_PCUBE_PER_FACT)
		for (int m = 0; m < cd->nmeasures; m++)
			((SiftPreaggMeasure *) sift_pag_fact_meas(cd, grp, m))->flags = SIFT_PM_IS_FLOAT;
	if (!sift_span_try_read_u8(sp, &cflags) || !sift_span_try_read_varint(sp, &grp->row_count))
		return false;
	if (cflags & SIFT_WCELL_DIST_OVER)
		grp->flags |= SIFT_PGRP_DIST_OVERFLOW;
	if (cflags & SIFT_WCELL_HAS_NULL)
	{
		if (!sift_span_try_read_varint(sp, &v) || (v >> cd->ndims) != 0)
			return false;
		grp->dim_null_mask = (uint16) v;
	}
	for (int d = 0; d < cd->ndims; d++)
	{
		if (grp->dim_null_mask & (1u << d))
			continue;
		if (!sift_span_try_read_varint(sp, &v))
			return false;
		grp->keys[d] = sift_pag_dim_unsigned(cd->dim_kind[d]) ? (int64) v : sift_unzigzag(v);
	}
	if (cflags & SIFT_WCELL_SENTINEL)
		return (cflags & (SIFT_WCELL_HAS_MEAS | SIFT_WCELL_HAS_BINS | SIFT_WCELL_HAS_FACT |
						  SIFT_WCELL_HAS_SKETCH | SIFT_WCELL_HAS_DIST)) == 0;
	if ((cflags & SIFT_WCELL_HAS_MEAS) && !sift_pag_unpack_meas_list(sp, cd, grp, false))
		return false;
	if (cflags & SIFT_WCELL_HAS_BINS)
	{
		if (cd->bin_meas == 0 || !sift_pag_unpack_bins(sp, (SiftPreaggBins *) sift_pag_bins(cd, grp)))
			return false;
	}
	if (cflags & SIFT_WCELL_HAS_FACT)
	{
		if (!(cd->flags & SIFT_PCUBE_PER_FACT) || !sift_pag_unpack_fact_body(sp, cd, grp))
			return false;
	}
	if ((cflags & SIFT_WCELL_HAS_SKETCH) && !sift_pag_unpack_sketch_body(sp, cd, grp))
		return false;
	if (cflags & SIFT_WCELL_HAS_DIST)
	{
		uint64		dmask;

		if (!sift_span_try_read_varint(sp, &dmask) || (nd < 64 && (dmask >> nd) != 0))
			return false;
		for (uint32 d = 0; d < nd; d++)
			if (dmask & (UINT64_C(1) << d))
			{
				SiftPreaggDistRef *dr = (SiftPreaggDistRef *) sift_pag_dist(cd, grp, (int) d);
				uint8		tag, mode;
				uint32		len32;

				if (!sift_span_try_read_u8(sp, &tag))
					return false;
				mode = tag & SIFT_PDIST_MODE_MASK;
				dr->mode = mode;
				if (mode == SIFT_PDIST_INLINE_I64)
				{
					int64		iv;

					dr->count = (tag >> 4) & 3u;
					if (dr->count == 0 || !sift_span_try_read_varint(sp, &v))
						return false;
					iv = sift_unzigzag(v);
					if (iv < INT32_MIN || iv > INT32_MAX)
						return false;
					dr->off = (uint32) (int32) iv;
					dr->len = 0;
				}
				else if (mode == SIFT_PDIST_INLINE_U32)
				{
					if (!sift_span_try_read_varint32(sp, &dr->off))
						return false;
					dr->len = 0;
					dr->count = 1;
				}
				else if (mode == SIFT_PDIST_OVERFLOW)
				{
					dr->off = 0;
					dr->len = 0;
					dr->count = 0;
				}
				else
				{
					if (!sift_span_try_read_varint32(sp, &dr->off) ||
						!sift_span_try_read_varint32(sp, &len32) || len32 > UINT16_MAX)
						return false;
					dr->len = (uint16) len32;
					if (mode == SIFT_PDIST_I64_LIST || mode == SIFT_PDIST_I64_DELTA_C || mode == SIFT_PDIST_I64_COUNTED)
					{
						if (!sift_span_try_read_u8(sp, &dr->count))
							return false;
					}
				}
			}
	}
	return true;
}

static inline void
sift_preagg_gran_pack(const SiftPreaggCubeDesc *cd, const void *cells, uint32 ncells, SiftPartBuf *out)
{
	const uint32 csize = sift_pag_cell_size(cd);

	if (ncells == 0)
		return;
	sift_pag_put_varint(out, ncells);
	for (uint32 i = 0; i < ncells; i++)
		sift_preagg_cell_pack(cd, (const SiftPreaggGroupHdr *) ((const char *) cells + (uint64) i * csize), out);
}

static inline bool
sift_preagg_gran_unpack_into(const SiftPreaggCubeDesc *cd, const void *wire, uint64 wlen,
							 SiftPartBuf *cells_buf, uint32 *ncells_out)
{
	const uint32 csize = sift_pag_cell_size(cd);
	SiftSpan	sp = sift_span_make(wire, (size_t) wlen);
	uint32		ncells;
	uint64		base;

	if (wlen == 0)
	{
		*ncells_out = 0;
		return true;
	}
	if (!sift_span_try_read_varint32(&sp, &ncells) || ncells == 0 ||
		(uint64) ncells > wlen || !AllocSizeIsValid((uint64) ncells * csize))
		return false;
	base = cells_buf->len;
	sift_part_buf_reserve(cells_buf, base + (uint64) ncells * csize);
	for (uint32 i = 0; i < ncells; i++)
		if (!sift_preagg_cell_unpack_compact(cd, &sp, cells_buf->data + base + (uint64) i * csize))
			return false;
	if (!sift_span_empty(sp))
		return false;
	cells_buf->len = base + (uint64) ncells * csize;
	*ncells_out = ncells;
	return true;
}

static inline bool
sift_preagg_gran_unpack(const SiftPreaggCubeDesc *cd, const void *wire, uint64 wlen,
						void **cells_out, uint32 *ncells_out)
{
	const uint32 csize = sift_pag_cell_size(cd);
	SiftSpan	sp = sift_span_make(wire, (size_t) wlen);
	uint32		ncells;
	char	   *cells;

	if (wlen == 0)
	{
		*cells_out = NULL;
		*ncells_out = 0;
		return true;
	}
	if (!sift_span_try_read_varint32(&sp, &ncells) || ncells == 0 ||
		(uint64) ncells > wlen || !AllocSizeIsValid((uint64) ncells * csize))
		return false;
	cells = palloc((Size) ncells * csize);
	for (uint32 i = 0; i < ncells; i++)
		if (!sift_preagg_cell_unpack_compact(cd, &sp, cells + (uint64) i * csize))
		{
			pfree(cells);
			return false;
		}
	if (!sift_span_empty(sp))
	{
		pfree(cells);
		return false;
	}
	*cells_out = cells;
	*ncells_out = ncells;
	return true;
}

typedef void (*SiftPagGranPackFn) (const SiftPreaggCubeDesc *cd, const void *cells, uint32 ncells, SiftPartBuf *out);

static inline void
sift_pag_pack_cube_granules(const SiftPreaggCubeDesc *cd, uint32 ng, const uint32 *first,
							const SiftPartBuf *cells, uint32 *wdir, SiftPartBuf *packed,
							SiftPagGranPackFn gran_pack)
{
	const uint32 csize = sift_pag_cell_size(cd);

	wdir[0] = 0;
	for (uint32 g = 0; g < ng; g++)
	{
		const uint32 n = first[g + 1] - first[g];

		if (n > 0)
			gran_pack(cd, cells->data + (uint64) first[g] * csize, n, packed);
		SIFT_INVARIANT(packed->len <= PG_UINT32_MAX, "packed preagg cube fits 32 bits");
		wdir[g + 1] = (uint32) packed->len;
	}
}

static inline void
sift_preagg_cube_pack(const SiftPreaggCubeDesc *cd, uint32 ng, const uint32 *first,
					  const SiftPartBuf *cells, uint32 *wdir, SiftPartBuf *packed)
{
	sift_pag_pack_cube_granules(cd, ng, first, cells, wdir, packed, sift_preagg_gran_pack);
}

#endif							/* SIFT_PREAGG_V2_COMPACT_H */
