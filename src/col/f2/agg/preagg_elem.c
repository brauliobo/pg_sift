/*
 * col/f2/agg/preagg_elem.c - what the row cubes (preagg.c), the cubes of element maps (map_preagg.c) and of two-level aggregates (two_preagg.c) share: where a leaf is in a cube, and the
 * dictionaries of the part that name the strings of its codes.
 */
#include "postgres.h"

#include "port/pg_bitutils.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/fmgrprotos.h"
#include "utils/memutils.h"

#include "agg/distinct/pg.h"
#include "agg/group/fast.h"
#include "agg/pipe.h"
#include "agg/star/star.h"
#include "agg/vexpr/str.h"
#include "col/f2/f2.h"
#include "col/f2/agg/preagg_dist.h"
#include "col/f2/agg/preagg_elem.h"
#include "col/f2/agg/preagg_internal.h"
#include "col/f2/lookup/sec.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/pred/pred.h"
#include "col/granule/granule.h"
#include "core/hash.h"
#include "core/memtrack.h"
#include "core/popcount.h"
#include "core/zoneoff.h"

bool
sift_agg_preagg_fn_map(SiftAggElemFn fn)
{
	return fn >= SAGG_E_EACH;
}

bool
sift_agg_preagg_fn_ok(SiftAggElemFn fn)
{
	return sift_agg_preagg_fn_map(fn) || fn == SAGG_E_RECORDSET || fn == SAGG_E_ELEMS_TEXT || fn == SAGG_E_MEMBERS;
}

int
sift_agg_preagg_find_dim(const SiftPreaggCubeDesc *cd, int leaf)
{
	for (int d = 0; d < cd->ndims; d++)
		if (cd->dim_leaf[d] == leaf)
			return d;
	return -1;
}

int
sift_agg_preagg_find_meas(const SiftPreaggCubeDesc *cd, int leaf)
{
	for (int i = 0; i < cd->nmeasures; i++)
		if (cd->meas_leaf[i] == leaf)
			return i;
	return -1;
}

int
sift_agg_preagg_find_dist(const SiftPreaggCubeDesc *cd, int leaf)
{
	for (int i = 0; i < cd->ndistinct; i++)
		if (cd->dist_leaf[i] == leaf)
			return i;
	return -1;
}

static SiftKeyDict
key_dict(const SiftF2GranOffer *o, const SiftPartDict *pd)
{
	return (SiftKeyDict) {.d = {.n = pd->n,.off = pd->off,.bytes = pd->bytes,.part = true},.gen = sift_agg_dict_gen(o->rel, o->desc->part_gen)};
}

static SiftKeyDict
list_dict(const SiftDerivedListPart *derived, int leaf)
{
	const SiftPartDict *pd = sift_derived_list_dict(derived, leaf - SIFT_DERIVED_LEAF_BASE);

	return (SiftKeyDict) {.d = {.n = pd->n,.off = pd->off,.bytes = pd->bytes,.part = true}};
}

void
sift_agg_preagg_rebind_list_dicts(const SiftPreaggCubeDesc *cd, SiftKeyDict *dict, const SiftDerivedListPart *derived)
{
	for (int d = 0; d < cd->ndims; d++)
		if (cd->dim_leaf[d] >= SIFT_DERIVED_LEAF_BASE)
			dict[d] = list_dict(derived, cd->dim_leaf[d]);
}

bool
sift_agg_preagg_dim_dicts(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, SiftKeyDict *dict, const SiftDerivedListPart *derived)
{
	for (int d = 0; d < cd->ndims; d++)
	{
		const int leaf = cd->dim_leaf[d];
		const SiftPartDict *pd;

		if (!sift_preagg_dict_dim(cd->dim_kind[d]))
			continue;
		if (derived != NULL && leaf >= SIFT_DERIVED_LEAF_BASE)
		{
			dict[d] = list_dict(derived, leaf);
			continue;
		}
		pd = sift_part_dict_load(o->rel, o->part, leaf, SIFT_DICT_KIND_STR);
		if (pd == NULL && cd->dim_kind[d] == SIFT_PDIM_DICT32)
			return false;
		dict[d] = pd != NULL ? key_dict(o, pd) : (SiftKeyDict) {0};
	}
	return true;
}

bool
sift_agg_preagg_dist_dict(const SiftF2GranOffer *o, int leaf, SiftPreaggDimKind kind, SiftKeyDict *out)
{
	const SiftPartDict *pd = sift_part_dict_load(o->rel, o->part, leaf, SIFT_DICT_KIND_STR);

	if (kind != SIFT_PDIM_IMAGE32 && (kind == SIFT_PDIM_DICT32) != (pd != NULL))
		return false;
	if (pd != NULL)
		*out = key_dict(o, pd);
	return true;
}

void
sift_agg_preagg_dict_str_vec(SiftVec *v, const SiftKeyDict *dict, int64 code_key, uint32 n)
{
	if (v->type == SVEC_STRVIEW)
	{
		const uint32 code = sift_granule_dict_code(code_key, &dict->d);

		((SiftStrView *) v->data)[n] = sift_vstr_make(dict->d.bytes + dict->d.off[code], dict->d.off[code + 1] - dict->d.off[code]);
	}
	else if (v->type == SVEC_I32)
		((int32 *) v->data)[n] = (int32) code_key;
	else
		((int64 *) v->data)[n] = code_key;
}

bool
sift_agg_preagg_dist_cells_ok(const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran, const uint32 *cells, uint32 ncells,
							  int naggs, const int *dist, const bool *dist_str, const uint8 *bin_mask)
{
	const int	nb = cd->bin_meas != 0 ? SIFT_PAG_NBINS + 1 : 1;
	const uint32 csize = sift_pag_cell_size(cd);
	const char *base = (const char *) gran->cells;
	const uint32 n = cells != NULL ? ncells : gran->ncells;
	int			ud_s[SIFT_PREAGG_MAX_DIST];
	bool		us_s[SIFT_PREAGG_MAX_DIST];
	uint8		ub_s[SIFT_PREAGG_MAX_DIST];
	uint32		slot_off[SIFT_PREAGG_MAX_DIST * (SIFT_PAG_NBINS + 1)];
	bool		slot_str[SIFT_PREAGG_MAX_DIST * (SIFT_PAG_NBINS + 1)];
	int			nu = 0;
	int			nslots = 0;

	if (n == 0 || naggs <= 0)
		return true;
	for (int j = 0; j < naggs; j++)
	{
		const int	d = dist[j];
		const bool	is_str = dist_str[j];
		const uint8 bm = bin_mask != NULL && cd->bin_meas != 0 ? bin_mask[j] : 0xFF;
		bool		dup = false;

		if (d < 0)
			continue;
		for (int k = 0; k < nu; k++)
			if (ud_s[k] == d && us_s[k] == is_str)
			{
				ub_s[k] |= bm;
				dup = true;
				break;
			}
		if (!dup && nu < SIFT_PREAGG_MAX_DIST)
		{
			ud_s[nu] = d;
			us_s[nu] = is_str;
			ub_s[nu] = bm;
			nu++;
		}
	}
	if (nu == 0)
		return true;
	for (int j = 0; j < nu; j++)
		for (int b = 0; b < nb; b++)
		{
			const SiftPreaggGroupHdr *g0 = (const SiftPreaggGroupHdr *) base;
			const SiftPreaggDistRef *ref;

			if (bin_mask != NULL && cd->bin_meas != 0 && !((ub_s[j] >> b) & 1))
				continue;
			ref = cd->bin_meas != 0 ? sift_pag_bin_dist(cd, g0, ud_s[j], b) : sift_pag_dist(cd, g0, ud_s[j]);
			slot_off[nslots] = (uint32) ((const char *) ref - base);
			slot_str[nslots] = us_s[j];
			nslots++;
		}
	if (nslots == 0)
		return true;
	for (uint32 i = 0; i < n; i++)
	{
		const uint32 c = cells != NULL ? cells[i] : i;
		const SiftPreaggGroupHdr *grp = (const SiftPreaggGroupHdr *) (base + (uint64) c * csize);

		if (grp->row_count == 0)
			continue;
		for (int s = 0; s < nslots; s++)
		{
			const SiftPreaggDistRef *ref = (const SiftPreaggDistRef *) ((const char *) grp + slot_off[s]);
			const uint8 mode = ref->mode & SIFT_PDIST_MODE_MASK;

			if (mode == SIFT_PDIST_EMPTY)
				continue;
			if (mode == SIFT_PDIST_OVERFLOW ||
				!(slot_str[s] ? (mode == SIFT_PDIST_U32_LIST || mode == SIFT_PDIST_DICT_BM) : sift_pag_dist_integer(mode)))
				return false;
		}
	}
	return true;
}

static bool
is_nullflag_pred(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, int nf_dim, const SiftColPred *p)
{
	const SiftColDef *d = &o->schema->cols[p->col];

	return (p->op == SIFT_COLOP_ISNULL || p->op == SIFT_COLOP_NOTNULL) &&
		!sift_col_def_is_wide(d) && d->parent < 0 && d->lane == 0 &&
		cd->dim_leaf[nf_dim] == sift_f2_offer_leaf(o, p->col);
}

void
sift_agg_preagg_bind_nullflag_preds(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, const SiftColPred *preds, int npred,
									int nf_dim, SiftPreaggPredBind *pb, int *nf_covered)
{
	*nf_covered = 0;
	pb->nf_dim = nf_dim;
	pb->nf_want = 2;
	for (int k = 0; k < npred; k++)
	{
		pb->pred_nf_dim[k] = -1;
		pb->pred_nf_want[k] = 2;
		if (nf_dim >= 0 && !bms_is_member(k, pb->implied) && is_nullflag_pred(o, cd, nf_dim, &preds[k]))
		{
			const uint8 want = preds[k].op == SIFT_COLOP_NOTNULL ? 1 : 0;

			pb->pred_nf_dim[k] = nf_dim;
			pb->pred_nf_want[k] = want;
			pb->nf_want = pb->nf_want == 2 ? want : (pb->nf_want == want ? want : 3);
			(*nf_covered)++;
		}
	}
}

static bool
trunc_boundary_aligned(SiftPreaggDimKind kind, SiftColOp op, int64 b)
{
	const bool	is_date = kind == SIFT_PDIM_MONTH || sift_preagg_trunc_is_date(kind);
	const SiftPreaggDimKind tk = kind == SIFT_PDIM_MONTH ? SIFT_PDIM_DATE_MONTH : kind;

	if (is_date ? (b == PG_INT32_MIN || b == PG_INT32_MAX) : (b == PG_INT64_MIN || b == PG_INT64_MAX))
		return false;
	if (op == SIFT_COLOP_LE || op == SIFT_COLOP_GT)
	{
		if (is_date ? (b == PG_INT32_MAX - 1) : (b == PG_INT64_MAX - 1))
			return false;
		b++;
	}
	else if (op != SIFT_COLOP_LT && op != SIFT_COLOP_GE)
		return false;
	return sift_preagg_trunc_aligned(tk, b);
}

bool
sift_agg_preagg_pred_on_dim(const SiftColDef *d, const SiftColPred *p, SiftPreaggDimKind kind)
{
	if (!sift_agg_preagg_row_dim(d) || d->lane != 0 || sift_col_def_is_wide(d))
		return false;
	if (kind == SIFT_PDIM_IMAGE32 || kind == SIFT_PDIM_NULLFLAG)
		return p->op == SIFT_COLOP_ISNULL || p->op == SIFT_COLOP_NOTNULL;
	if (kind != SIFT_PDIM_DICT32 && d->store != SIFT_COLS_INT)
		return false;
	if (kind == SIFT_PDIM_DICT32 && (d->store != SIFT_COLS_STR || d->type != SIFT_COLT_TEXT))
		return false;
	if (kind == SIFT_PDIM_MONTH || sift_preagg_trunc_stride(kind) != 0)
	{
		const bool	is_date = kind == SIFT_PDIM_MONTH || sift_preagg_trunc_is_date(kind);

		if (sift_col_def_has_kinds(d) ||
			(is_date ? d->type != SIFT_COLT_DATE : (d->type != SIFT_COLT_TIMESTAMP && d->type != SIFT_COLT_TIMESTAMPTZ)))
			return false;
		if (p->op == SIFT_COLOP_ISNULL || p->op == SIFT_COLOP_NOTNULL)
			return true;
		if (kind == SIFT_PDIM_DATE_DAY &&
			(p->op == SIFT_COLOP_EQ || p->op == SIFT_COLOP_NE || p->op == SIFT_COLOP_IN || p->op == SIFT_COLOP_NOTIN))
		{
			for (int j = 0; j < p->nvals; j++)
				if (p->vals[j].isnull || p->vals[j].overflow)
					return false;
			return true;
		}
		return p->nvals == 1 && !p->vals[0].isnull && !p->vals[0].overflow &&
			trunc_boundary_aligned(kind, p->op, p->vals[0].v.i);
	}
	for (int j = 0; j < p->nvals; j++)
		if (p->vals[j].isnull || p->vals[j].overflow)
			return false;
	switch (p->op)
	{
		case SIFT_COLOP_ISNULL:
		case SIFT_COLOP_NOTNULL:
			return true;
		case SIFT_COLOP_EQ:
		case SIFT_COLOP_NE:
		case SIFT_COLOP_IN:
		case SIFT_COLOP_NOTIN:
			return kind == SIFT_PDIM_INT64 || !sift_f2_collation_undecided(p);
		case SIFT_COLOP_LT:
		case SIFT_COLOP_LE:
		case SIFT_COLOP_GT:
		case SIFT_COLOP_GE:
			return kind == SIFT_PDIM_INT64;
		case SIFT_COLOP_PREFIX:
		case SIFT_COLOP_CONTAINS:
		case SIFT_COLOP_NOTCONTAINS:
		case SIFT_COLOP_SUFFIX:
			return kind == SIFT_PDIM_DICT32 && p->nvals == 1;
		default:
			return false;
	}
}

static bool
int_dim_pred(SiftPredSet *ps, const SiftColPred *p, int64 x)
{
	switch (p->op)
	{
		case SIFT_COLOP_EQ:
			return x == p->vals[0].v.i;
		case SIFT_COLOP_NE:
			return x != p->vals[0].v.i;
		case SIFT_COLOP_LT:
			return x < p->vals[0].v.i;
		case SIFT_COLOP_LE:
			return x <= p->vals[0].v.i;
		case SIFT_COLOP_GT:
			return x > p->vals[0].v.i;
		case SIFT_COLOP_GE:
			return x >= p->vals[0].v.i;
		default:
			return sift_f2_in_i64(ps, p, x) == (p->op == SIFT_COLOP_IN);
	}
}

bool
sift_agg_preagg_dim_passes(const SiftPreaggCubeDesc *cd, const SiftKeyDict *dicts,
						   const SiftPreaggGroupHdr *grp, int d,
						   const SiftColPred *p, SiftPredSet *ps)
{
	const bool	null = cd->dim_kind[d] == SIFT_PDIM_NULLFLAG ? grp->keys[d] == 0 : (grp->dim_null_mask >> d) & 1;

	if (p->op == SIFT_COLOP_ISNULL || p->op == SIFT_COLOP_NOTNULL)
		return null == (p->op == SIFT_COLOP_ISNULL);
	if (cd->dim_kind[d] == SIFT_PDIM_NULLFLAG)
		return false;
	if (null)
		return p->op == SIFT_COLOP_NOTIN && p->nvals == 0;
	if (cd->dim_kind[d] == SIFT_PDIM_INT64 ||
		(sift_preagg_trunc_stride(cd->dim_kind[d]) != 0 && !sift_preagg_trunc_is_date(cd->dim_kind[d])))
		return int_dim_pred(ps, p, grp->keys[d]);
	if (sift_preagg_trunc_is_date(cd->dim_kind[d]))
	{
		const int64 key = grp->keys[d];
		const int64 day = !sift_ts_finite(key) ? (key < 0 ? PG_INT32_MIN : PG_INT32_MAX) :
			sift_pag_floor_div(key, SIFT_DATEBIN_DAY);

		return int_dim_pred(ps, p, day);
	}
	if (cd->dim_kind[d] == SIFT_PDIM_MONTH)
		return sift_agg_preagg_month_pred_verdict(p, sift_agg_preagg_cell_month(cd, grp, d)) == Z_ALL;
	if (cd->dim_kind[d] == SIFT_PDIM_DICT32)
	{
		const SiftGranuleDict *dict = &dicts[d].d;
		const uint32 code = sift_granule_dict_code(grp->keys[d], dict);
		const uint32 off = dict->off[code];

		return sift_f2_str_pred_in(ps, p, dict->bytes + off, dict->off[code + 1] - off);
	}
	return false;
}

static bool
pred_dim_exc_ok(const SiftF2GranOffer *o, const SiftColDef *d, int phys, SiftPreaggDimKind kind, const SiftGranuleHeader **hdr, void **rec)
{
	if (o->gd == NULL || !(d->flags & SIFT_COLD_ASTEXT) || !sift_col_def_has_kinds(d) || kind != SIFT_PDIM_DICT32)
		return false;
	if (*hdr == NULL)
	{
		SiftLazyGranule lg;

		sift_lazy_granule_open_desc(o->rel, o->part, o->g, o->gd, &lg);
		*rec = lg.rec;
		*hdr = sift_granule_open_part(o->rel, o->part, lg.rec, lg.gd.data_len, &lg.gd).hdr;
	}
	return !((*hdr)->chunks[phys + 1].flags & SIFT_CHUNK_HAS_OVERFLOW);
}

static SiftPreaggPredClass
classify_pred(const SiftF2GranOffer *o, MemoryContext pcx, const SiftColPred *p, int k,
			  SiftPredSet *ps, int pdim, const SiftPreaggCubeDesc *cd, SiftPreaggPredBind *pb,
			  const SiftGranuleHeader **hdr, void **rec)
{
	const int	phys = sift_f2_offer_leaf(o, p->col);
	bool		exc = false;

	if (bms_is_member(k, pb->implied))
		return SIFT_PPRED_IMPLIED;
	if (phys >= 0)
	{
		if (o->gd != NULL)
			exc = sift_f2_exc_has(pb->exc, pb->nexc, o->g, phys);
		else
			for (uint32 g = 0; !exc && g < o->desc->ngranules; g++)
				exc = sift_f2_exc_has(pb->exc, pb->nexc, g, phys);
	}
	if (pb->pred_nf_dim[k] >= 0 && !exc)
		return SIFT_PPRED_CELL;
	if (pdim >= 0)
	{
		const SiftColDef *d = &o->schema->cols[p->col];

		if ((!exc || (cd != NULL && pred_dim_exc_ok(o, d, phys, cd->dim_kind[pdim], hdr, rec))) &&
			(cd == NULL || sift_agg_preagg_pred_on_dim(d, p, cd->dim_kind[pdim])))
			return SIFT_PPRED_CELL;
	}
	if (o->gd == NULL)
		return SIFT_PPRED_UNRESOLVED;
	if (o->preds == p - k && k < o->npreds)
	{
		if (o->decided != NULL && o->decided[k])
			return SIFT_PPRED_ZONE;
		if (o->zones != NULL)
		{
			const bool	zexc = o->exceptions != NULL ? o->exceptions[k] : exc;

			if (o->zones[k] != NULL &&
				sift_f2_zone_verdict(&o->schema->cols[p->col], p, o->zones[k], o->gd->nrows, zexc, ps) == Z_ALL)
				return SIFT_PPRED_ZONE;
			return SIFT_PPRED_UNRESOLVED;
		}
	}
	if (!pb->pred_zones_done[k])
	{
		pb->pred_zones[k] = sift_agg_preagg_read_zones(o, pcx, phys);
		pb->pred_zones_done[k] = true;
	}
	if (pb->pred_zones[k] != NULL &&
		sift_f2_zone_verdict(&o->schema->cols[p->col], p, &pb->pred_zones[k][o->g], o->gd->nrows, exc, ps) == Z_ALL)
		return SIFT_PPRED_ZONE;
	return SIFT_PPRED_UNRESOLVED;
}

bool
sift_agg_preagg_pred_partial_month_dim(const SiftColDef *d, const SiftColPred *p, SiftPreaggDimKind kind)
{
	if (!sift_agg_preagg_row_dim(d) || d->lane != 0 || sift_col_def_is_wide(d) ||
		sift_col_def_has_kinds(d) || d->store != SIFT_COLS_INT || d->type != SIFT_COLT_DATE ||
		!sift_agg_preagg_month_dim(kind))
		return false;
	if (p->op != SIFT_COLOP_LT && p->op != SIFT_COLOP_LE &&
		p->op != SIFT_COLOP_GT && p->op != SIFT_COLOP_GE)
		return false;
	return p->nvals == 1 && !p->vals[0].isnull && !p->vals[0].overflow &&
		p->vals[0].v.i >= SIFT_PAG_MONTH_DAY_MIN && p->vals[0].v.i <= SIFT_PAG_MONTH_DAY_MAX;
}

static int
find_partial_month_dim(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
					   const SiftColPred *p, const SiftPreaggPredBind *pb)
{
	const int	phys = sift_f2_offer_leaf(o, p->col);

	if (cd == NULL || phys < 0)
		return -1;
	if (o->gd != NULL)
	{
		if (sift_f2_exc_has(pb->exc, pb->nexc, o->g, phys))
			return -1;
	}
	else
		for (uint32 g = 0; g < o->desc->ngranules; g++)
			if (sift_f2_exc_has(pb->exc, pb->nexc, g, phys))
				return -1;
	for (int d = 0; d < cd->ndims; d++)
		if (cd->dim_leaf[d] == phys &&
			sift_agg_preagg_pred_partial_month_dim(&o->schema->cols[p->col], p, cd->dim_kind[d]))
			return d;
	return -1;
}

SiftPreaggPredPass
sift_agg_preagg_preds_pass_or_partial(const SiftF2GranOffer *o, MemoryContext pcx, const SiftColPred *preds, int npred,
									  SiftPredSet *psets, const int *pred_dim, const SiftPreaggCubeDesc *cd,
									  SiftPreaggPredBind *pb, bool allow_partial, int *month_dim_out, int *date_leaf_out)
{
	const SiftGranuleHeader *hdr = NULL;
	void	   *rec = NULL;
	SiftPreaggPredPass res = SIFT_PPASS_FULL;
	int			mdim = -1,
				dleaf = -1;

	if (month_dim_out != NULL)
		*month_dim_out = -1;
	if (date_leaf_out != NULL)
		*date_leaf_out = -1;
	if (npred == 0 || o->rows_pass)
		return SIFT_PPASS_FULL;
	if (pb->pred_class == NULL)
		pb->pred_class = MemoryContextAllocZero(pcx, Max(npred, 1));
	for (int k = 0; k < npred; k++)
	{
		const SiftPreaggPredClass cls = classify_pred(o, pcx, &preds[k], k, &psets[k],
													  pred_dim != NULL ? pred_dim[k] : -1, cd, pb, &hdr, &rec);

		pb->pred_class[k] = (uint8) cls;
		if (cls == SIFT_PPRED_UNRESOLVED)
		{
			const int	d = allow_partial ? find_partial_month_dim(o, cd, &preds[k], pb) : -1;

			if (d < 0 || (dleaf >= 0 && dleaf != preds[k].col))
			{
				res = SIFT_PPASS_NONE;
				break;
			}
			mdim = d;
			dleaf = preds[k].col;
			res = SIFT_PPASS_PARTIAL_MONTH;
		}
	}
	if (rec != NULL)
		pfree(rec);
	if (res == SIFT_PPASS_PARTIAL_MONTH)
	{
		if (month_dim_out != NULL)
			*month_dim_out = mdim;
		if (date_leaf_out != NULL)
			*date_leaf_out = dleaf;
	}
	return res;
}

bool
sift_agg_preagg_preds_pass_dims(const SiftF2GranOffer *o, MemoryContext pcx, const SiftColPred *preds, int npred,
								SiftPredSet *psets, const int *pred_dim, const SiftPreaggCubeDesc *cd, SiftPreaggPredBind *pb)
{
	return sift_agg_preagg_preds_pass_or_partial(o, pcx, preds, npred, psets, pred_dim, cd, pb, false, NULL, NULL) == SIFT_PPASS_FULL;
}

bool
sift_agg_preagg_preds_unusable_in_part_ex(const SiftF2GranOffer *o, MemoryContext pcx,
										  const SiftColPred *preds, int npred,
										  SiftPredSet *psets, const int *pred_dim,
										  const SiftPreaggCubeDesc *cd, SiftPreaggPredBind *pb,
										  bool allow_partial)
{
	const SiftGranuleDesc *dir = NULL;
	const SiftGranuleHeader *hdr = NULL;
	void	   *rec = NULL;
	bool		unusable = false;

	if (o->gd == NULL || o->phys != NULL || o->rows_pass || npred == 0 || pb->pred_class == NULL)
		return false;
	for (int k = 0; k < npred; k++)
	{
		const SiftColPred *p = &preds[k];
		const int	phys = sift_f2_offer_leaf(o, p->col);
		SiftPreaggPredClass cls = pb->pred_zones_done != NULL && pb->pred_zones_done[k]
			? (SiftPreaggPredClass) pb->pred_class[k]
			: classify_pred(o, pcx, p, k, &psets[k], pred_dim != NULL ? pred_dim[k] : -1, cd, pb, &hdr, &rec);
		bool		any_all = false,
					any_maybe = false;

		if (cls != SIFT_PPRED_UNRESOLVED)
			continue;
		if (allow_partial && find_partial_month_dim(o, cd, p, pb) >= 0)
			continue;
		if (pb->pred_zones != NULL && pb->pred_zones[k] == NULL &&
			pb->pred_zones_done != NULL && !pb->pred_zones_done[k])
		{
			pb->pred_zones[k] = sift_agg_preagg_read_zones(o, pcx, phys);
			pb->pred_zones_done[k] = true;
		}
		if (pb->pred_zones == NULL || pb->pred_zones[k] == NULL)
		{
			unusable = true;
			break;
		}
		if (dir == NULL)
			dir = sift_part_granule_dir(o->rel, o->part);
		for (uint32 g = 0; g < o->desc->ngranules; g++)
		{
			const bool	exc = phys >= 0 && sift_f2_exc_has(pb->exc, pb->nexc, g, phys);
			const ZoneVerdict v = sift_f2_zone_verdict(&o->schema->cols[p->col], p,
													   &pb->pred_zones[k][g], dir[g].nrows, exc, &psets[k]);

			if (v == Z_ALL)
			{
				any_all = true;
				break;
			}
			if (v == Z_MAYBE)
				any_maybe = true;
		}
		if (!any_all && any_maybe)
		{
			unusable = true;
			break;
		}
	}
	if (rec != NULL)
		pfree(rec);
	return unusable;
}

bool
sift_agg_preagg_preds_unusable_in_part(const SiftF2GranOffer *o, MemoryContext pcx,
									   const SiftColPred *preds, int npred,
									   SiftPredSet *psets, const int *pred_dim,
									   const SiftPreaggCubeDesc *cd, SiftPreaggPredBind *pb)
{
	return sift_agg_preagg_preds_unusable_in_part_ex(o, pcx, preds, npred, psets, pred_dim, cd, pb, false);
}

bool
sift_agg_preagg_cell_preds_pass(const SiftF2GranOffer *o, const SiftColPred *preds, int npred,
								const SiftPreaggCubeDesc *cd, const SiftKeyDict *dicts,
								const SiftPreaggGroupHdr *grp, const int *pred_dim, SiftPredSet *psets)
{
	if (o->rows_pass)
		return true;
	for (int k = 0; k < npred; k++)
		if (pred_dim[k] >= 0 &&
			!sift_agg_preagg_dim_passes(cd, dicts, grp, pred_dim[k], &preds[k], psets != NULL ? &psets[k] : NULL))
			return false;
	return true;
}

static bool
range_rows_distinct_ok(const SiftStarDim *dim, const int *rpay, int nkeys, const uint32 *rows, uint32 nmatch)
{
	for (uint32 a = 0; a < nmatch; a++)
		for (uint32 b = a + 1; b < nmatch; b++)
		{
			bool		same = true;

			for (int i = 0; i < nkeys && same; i++)
			{
				const int	pay = rpay[i];
				uint32		ra = rows[a] + 1,
							rb = rows[b] + 1;
				uint64		va = 0,
							vb = 0,
							nna[SIFT_VEC_WORDS],
							nnb[SIFT_VEC_WORDS];

				if (pay < 0)
					continue;
				if (dim->shape.pcls[pay] == SSC_STR)
				{
					SiftStrView sa = {0},
								sb = {0};

					sift_star_gather_str(dim, pay, &ra, 1, &sa, nna);
					sift_star_gather_str(dim, pay, &rb, 1, &sb, nnb);
					same = (nna[0] & 1) == (nnb[0] & 1) && (!(nna[0] & 1) || (sa.len == sb.len && memcmp(sift_vstr_bytes(&sa), sift_vstr_bytes(&sb), sa.len) == 0));
				}
				else
				{
					sift_star_gather_bits(dim, pay, &ra, 1, &va, nna);
					sift_star_gather_bits(dim, pay, &rb, 1, &vb, nnb);
					if ((nna[0] & 1) != (nnb[0] & 1))
						same = false;
					else if ((nna[0] & 1) && dim->shape.pcls[pay] == SSC_F64)
					{
						double		fa,
									fb;

						memcpy(&fa, &va, sizeof(fa));
						memcpy(&fb, &vb, sizeof(fb));
						same = sift_distinct_f64_bits(fa) == sift_distinct_f64_bits(fb);
					}
					else if (nna[0] & 1)
						same = va == vb;
				}
			}
			if (same)
				return false;
		}
	return true;
}

static bool
span_cell_matches(const SiftStarDim *dim, int64 m_lo, int64 m_hi, bool distinct_pay,
				  const int *rpay, int nkeys, uint32 *match_rows, uint32 *nmatch)
{
	*nmatch = 0;
	for (uint32 r = 0; r < dim->nrng; r++)
	{
		int64		lo,
					hi;

		if (!sift_star_dim_range(dim, r, &lo, &hi) || m_hi < lo || m_lo > hi)
			continue;
		if (lo <= m_lo && m_hi <= hi)
			match_rows[(*nmatch)++] = dim->rng_ord[r];
		else
			return false;
	}
	if (*nmatch > 1 && distinct_pay && !range_rows_distinct_ok(dim, rpay, nkeys, match_rows, *nmatch))
		return false;
	return true;
}

bool
sift_agg_preagg_month_cell_matches(const SiftStarDim *dim, int32 month_id, bool distinct_pay,
								   const int *rpay, int nkeys, uint32 *match_rows, uint32 *nmatch)
{
	return span_cell_matches(dim, sift_pag_month_first_day(month_id),
							 (int64) sift_pag_month_first_day(month_id + 1) - 1,
							 distinct_pay, rpay, nkeys, match_rows, nmatch);
}

bool
sift_agg_preagg_cell_range_matches(const SiftStarDim *dim, const SiftPreaggCubeDesc *cd,
								   const SiftPreaggGroupHdr *grp, int range_dim, bool distinct_pay,
								   const int *rpay, int nkeys, uint32 *match_rows, uint32 *nmatch)
{
	if (sift_agg_preagg_date_day_dim(cd->dim_kind[range_dim]))
	{
		const int64 day = sift_agg_preagg_cell_day(cd, grp, range_dim);

		return span_cell_matches(dim, day, day, distinct_pay, rpay, nkeys, match_rows, nmatch);
	}
	return sift_agg_preagg_month_cell_matches(dim, sift_agg_preagg_cell_month(cd, grp, range_dim),
											  distinct_pay, rpay, nkeys, match_rows, nmatch);
}

bool
sift_agg_preagg_range_month_aligned(const SiftStarDim *dim)
{
	if (dim == NULL)
		return true;
	for (uint32 r = 0; r < dim->nrng; r++)
	{
		int64		lo,
					hi;

		if (!sift_star_dim_range(dim, r, &lo, &hi))
			return false;
		if (!trunc_boundary_aligned(SIFT_PDIM_DATE_MONTH, SIFT_COLOP_GE, lo) ||
			!trunc_boundary_aligned(SIFT_PDIM_DATE_MONTH, SIFT_COLOP_LE, hi))
			return false;
	}
	return true;
}

bool
sift_agg_preagg_range_match_month(const SiftF2GranOffer *o, MemoryContext pcx, const struct SiftStarDim *dim, int range_leaf,
								  const SiftPreaggCubeDesc *cd, int month_dim, SiftPreaggPredBind *pb, bool distinct_pay,
								  const int *rpay, int nkeys, bool *use_month_cells, uint32 **match_rows, uint32 *match_cap, uint32 *nmatch)
{
	const int	phys = sift_f2_offer_leaf(o, range_leaf);
	const SiftColDef *def = &o->schema->cols[range_leaf];
	const SiftZone *z;
	SiftZone	part_z = {0};
	bool		straddle = false;

	*nmatch = 0;
	if (use_month_cells != NULL)
		*use_month_cells = false;
	if (phys < 0 || sift_col_def_is_wide(def) || def->parent >= 0 || def->lane != 0 ||
		def->store != SIFT_COLS_INT || sift_col_def_has_kinds(def))
		return false;
	if (dim->nrng == 0)
		return true;
	if (!pb->range_zones_done)
	{
		pb->range_zones = sift_agg_preagg_read_zones(o, pcx, phys);
		pb->range_zones_done = true;
	}
	if (pb->range_zones == NULL)
		return false;
	if (o->gd == NULL)
	{
		bool		any = false;

		for (uint32 g = 0; g < o->desc->ngranules; g++)
		{
			const SiftZone *gz = &pb->range_zones[g];

			if (sift_f2_exc_has(pb->exc, pb->nexc, g, phys))
				return false;
			if (gz->flags & SIFT_ZONE_NONE)
				continue;
			if (!sift_zone_has_int_range(gz))
				return false;
			if (!any)
			{
				part_z = *gz;
				any = true;
			}
			else
			{
				if (gz->min < part_z.min)
					part_z.min = gz->min;
				if (gz->max > part_z.max)
					part_z.max = gz->max;
				part_z.nnull |= gz->nnull;
			}
		}
		if (!any)
			return true;
		z = &part_z;
	}
	else
	{
		if (sift_f2_exc_has(pb->exc, pb->nexc, o->g, phys))
			return false;
		z = &pb->range_zones[o->g];
		if (z->flags & SIFT_ZONE_NONE)
			return true;
	}
	if (dim->nrng > *match_cap)
	{
		MemoryContext old = MemoryContextSwitchTo(pcx);

		*match_rows = *match_rows ? repalloc(*match_rows, dim->nrng * sizeof(uint32)) : palloc(dim->nrng * sizeof(uint32));
		*match_cap = dim->nrng;
		MemoryContextSwitchTo(old);
	}
	for (uint32 r = 0; r < dim->nrng; r++)
	{
		int64		lo,
					hi;

		if (!sift_star_dim_range(dim, r, &lo, &hi) || z->max < lo || z->min > hi)
			continue;
		if (lo <= z->min && z->max <= hi && z->nnull == 0)
			(*match_rows)[(*nmatch)++] = dim->rng_ord[r];
		else
			straddle = true;
	}
	if (!straddle)
	{
		if (*nmatch > 1 && distinct_pay && !range_rows_distinct_ok(dim, rpay, nkeys, *match_rows, *nmatch))
			return false;
		return true;
	}
	if (cd == NULL || month_dim < 0 ||
		(!sift_agg_preagg_month_dim(cd->dim_kind[month_dim]) && !sift_agg_preagg_date_day_dim(cd->dim_kind[month_dim])) ||
		cd->dim_leaf[month_dim] != phys || def->type != SIFT_COLT_DATE ||
		z->min < SIFT_PAG_MONTH_DAY_MIN || z->max > SIFT_PAG_MONTH_DAY_MAX)
		return false;
	if (sift_agg_preagg_date_day_dim(cd->dim_kind[month_dim]))
	{
		if (distinct_pay)
		{
			if (z->max - z->min > 4096)
				return false;
			const int64 ndays = z->max - z->min + 1;

			for (int64 di = 0; di < ndays; di++)
			{
				const int64 d = z->min + di;

				if (!span_cell_matches(dim, d, d, true, rpay, nkeys, *match_rows, nmatch))
					return false;
			}
		}
	}
	else
	{
		const int32 z_mlo = sift_pag_date_month((int32) z->min);
		const int32 z_mhi = sift_pag_date_month((int32) z->max);
		const int64 min_day = sift_pag_month_first_day(z_mlo);
		const int64 max_day = (int64) sift_pag_month_first_day(z_mhi + 1) - 1;

		for (uint32 r = 0; r < dim->nrng; r++)
		{
			int64		lo,
						hi;

			if (!sift_star_dim_range(dim, r, &lo, &hi) || max_day < lo || min_day > hi)
				continue;
			if (lo > min_day && !trunc_boundary_aligned(SIFT_PDIM_DATE_MONTH, SIFT_COLOP_GE, lo))
				return false;
			if (hi < max_day && !trunc_boundary_aligned(SIFT_PDIM_DATE_MONTH, SIFT_COLOP_LE, hi))
				return false;
		}
		if (distinct_pay)
		{
			if ((int64) z_mhi - z_mlo > 4096)
				return false;
			for (int32 m = z_mlo; m <= z_mhi; m++)
				if (!sift_agg_preagg_month_cell_matches(dim, m, true, rpay, nkeys, *match_rows, nmatch))
					return false;
		}
	}
	*nmatch = 0;
	if (use_month_cells != NULL)
		*use_month_cells = true;
	return true;
}

bool
sift_agg_preagg_partial_months(const SiftF2GranOffer *o, MemoryContext pcx,
							   const SiftPreaggCubeDesc *cd, const SiftColPred *preds, int npred,
							   const int *pred_dim, const SiftStarDim *rdim, int range_leaf,
							   bool distinct_pay, const int *rpay, int nkeys,
							   SiftPreaggPredBind *pb, const SiftPreaggElemBind *eb,
							   int month_dim, int date_leaf,
							   uint32 **match_rows, uint32 *match_cap,
							   SiftPreaggMonthPlan *out)
{
	const int	dleaf = date_leaf >= 0 ? date_leaf : range_leaf;
	const int	phys = dleaf >= 0 ? sift_f2_offer_leaf(o, dleaf) : -1;
	const SiftColDef *def;
	const SiftZone *z;
	SiftZone	part_z = {0};
	int32		z_mlo,
				z_mhi;
	int32	   *months = NULL;
	int			nmonths = 0;

	*out = (SiftPreaggMonthPlan) {.month_dim = -1,.date_leaf = -1};
	if (cd == NULL || dleaf < 0 || phys < 0 || month_dim < 0 ||
		!sift_agg_preagg_month_dim(cd->dim_kind[month_dim]) ||
		cd->dim_leaf[month_dim] != phys)
		return false;
	if (rdim != NULL && range_leaf >= 0 && range_leaf != dleaf)
		return false;
	def = &o->schema->cols[dleaf];
	if (sift_col_def_is_wide(def) || def->parent >= 0 || def->lane != 0 ||
		def->store != SIFT_COLS_INT || def->type != SIFT_COLT_DATE || sift_col_def_has_kinds(def))
		return false;
	if (!pb->range_zones_done)
	{
		pb->range_zones = sift_agg_preagg_read_zones(o, pcx, phys);
		pb->range_zones_done = true;
	}
	if (pb->range_zones == NULL)
		return false;
	if (o->gd == NULL)
	{
		bool		any = false;

		for (uint32 g = 0; g < o->desc->ngranules; g++)
		{
			const SiftZone *gz = &pb->range_zones[g];

			if (sift_f2_exc_has(pb->exc, pb->nexc, g, phys))
				return false;
			if (gz->flags & SIFT_ZONE_NONE)
				continue;
			if (!sift_zone_has_int_range(gz))
				return false;
			if (!any)
			{
				part_z = *gz;
				any = true;
			}
			else
			{
				if (gz->min < part_z.min)
					part_z.min = gz->min;
				if (gz->max > part_z.max)
					part_z.max = gz->max;
				part_z.nnull |= gz->nnull;
			}
		}
		if (!any)
			return false;
		z = &part_z;
	}
	else
	{
		if (sift_f2_exc_has(pb->exc, pb->nexc, o->g, phys))
			return false;
		z = &pb->range_zones[o->g];
		if ((z->flags & SIFT_ZONE_NONE) || !sift_zone_has_int_range(z))
			return false;
	}
	if (z->min < SIFT_PAG_MONTH_DAY_MIN || z->max > SIFT_PAG_MONTH_DAY_MAX)
		return false;
	z_mlo = sift_pag_date_month((int32) z->min);
	z_mhi = sift_pag_date_month((int32) z->max);
	if ((int64) z_mhi - z_mlo > 4096)
		return false;
	if (rdim != NULL && rdim->nrng > *match_cap)
	{
		MemoryContext old = MemoryContextSwitchTo(pcx);

		*match_rows = *match_rows ? repalloc(*match_rows, rdim->nrng * sizeof(uint32)) : palloc(rdim->nrng * sizeof(uint32));
		*match_cap = rdim->nrng;
		MemoryContextSwitchTo(old);
	}
	for (int32 m = z_mlo; m <= z_mhi; m++)
	{
		const int64 m_lo = sift_pag_month_first_day(m);
		const int64 m_hi = (int64) sift_pag_month_first_day(m + 1) - 1;
		bool		empty = false,
					boundary = false;

		for (int k = 0; k < npred; k++)
		{
			const SiftPreaggPredClass cls = pb->pred_class != NULL
				? (SiftPreaggPredClass) pb->pred_class[k] : SIFT_PPRED_UNRESOLVED;
			ZoneVerdict v;

			if (cls != SIFT_PPRED_UNRESOLVED || (pred_dim != NULL && pred_dim[k] >= 0))
				continue;
			v = sift_agg_preagg_month_pred_verdict(&preds[k], m);
			if (v == Z_NONE)
			{
				empty = true;
				break;
			}
			if (v != Z_ALL)
				boundary = true;
		}
		if (empty)
			continue;
		if (rdim != NULL)
		{
			uint32		nm = 0;
			bool		straddle = false;

			for (uint32 r = 0; r < rdim->nrng; r++)
			{
				int64		lo,
							hi;

				if (!sift_star_dim_range(rdim, r, &lo, &hi) || m_hi < lo || m_lo > hi)
					continue;
				if (lo <= m_lo && m_hi <= hi)
					(*match_rows)[nm++] = rdim->rng_ord[r];
				else
					straddle = true;
			}
			if (straddle)
				boundary = true;
			else if (nm == 0)
				continue;
			else if (nm > 1 && distinct_pay &&
					 !range_rows_distinct_ok(rdim, rpay, nkeys, *match_rows, nm))
				boundary = true;
		}
		if (!boundary && eb != NULL && eb->vq != NULL && !eb->vq->always_true && !eb->vq_implied)
		{
			const ZoneVerdict vv = sift_agg_preagg_vqual_month(eb->vq, m);

			if (vv == Z_NONE)
				continue;
			if (vv != Z_ALL)
				boundary = true;
		}
		if (boundary)
		{
			out->any_boundary = true;
			continue;
		}
		if (months == NULL)
			months = MemoryContextAlloc(pcx, (Size) (z_mhi - z_mlo + 1) * sizeof(int32));
		months[nmonths++] = m;
	}
	if (nmonths == 0)
		return false;
	out->partial = true;
	out->month_dim = month_dim;
	out->date_leaf = dleaf;
	out->nmonths = nmonths;
	out->months = months;
	return true;
}

int32
sift_agg_preagg_cal_start_date(int32 d0, int64 stride, bool *ok)
{
	int32		d1 = d0;

	if (stride == SIFT_DATEBIN_WEEK)
		d1 = d0 + 6;
	else if (stride == SIFT_DATEBIN_MONTH)
		d1 = sift_pag_month_first_day(sift_pag_date_month(d0) + 1) - 1;
	else if (stride == SIFT_DATEBIN_QUARTER)
		d1 = sift_pag_month_first_day(sift_pag_date_month(d0) + 3) - 1;
	else if (stride == SIFT_DATEBIN_YEAR)
		d1 = sift_pag_month_first_day(sift_pag_date_month(d0) + 12) - 1;
	if (d0 < SIFT_PAG_MONTH_DAY_MIN || d1 > SIFT_PAG_MONTH_DAY_MAX)
	{
		*ok = false;
		return 0;
	}
	if (!zone_is_utc(session_timezone))
	{
		const Datum unit = CStringGetTextDatum(sift_calendar_unit_name(stride));
		const DateADT m0 = DatumGetDateADT(DirectFunctionCall1(timestamptz_date, DirectFunctionCall2(timestamptz_trunc, unit, DirectFunctionCall1(date_timestamptz, DateADTGetDatum(d0)))));
		const DateADT m1 = DatumGetDateADT(DirectFunctionCall1(timestamptz_date, DirectFunctionCall2(timestamptz_trunc, unit, DirectFunctionCall1(date_timestamptz, DateADTGetDatum(d1)))));

		pfree(DatumGetPointer(unit));
		if (m0 != d0 || m1 != d0)
		{
			*ok = false;
			return 0;
		}
	}
	*ok = true;
	return d0;
}

int32
sift_agg_preagg_month_start_date(int32 month_id, bool *ok)
{
	return sift_agg_preagg_cal_start_date(sift_pag_month_first_day(month_id), SIFT_DATEBIN_MONTH, ok);
}

SiftVecType
sift_agg_preagg_star_vec_type(const struct SiftStarDim *dim, int pay)
{
	switch (dim->shape.pcls[pay])
	{
		case SSC_STR:
			return SVEC_STRVIEW;
		case SSC_F64:
			return SVEC_F64;
		default:
			return SVEC_I64;
	}
}

/* Reads payload column pay of dim row dr into row pos of v; returns whether it is not null */
static bool
range_gather(const struct SiftStarDim *dim, int pay, uint32 dr, SiftVec *v, uint32 pos)
{
	uint64		nn[SIFT_VEC_WORDS];

	if (v->type == SVEC_STRVIEW)
	{
		SiftStrView sv = {0};

		sift_star_gather_str(dim, pay, &dr, 1, &sv, nn);
		((SiftStrView *) v->data)[pos] = sv;
	}
	else
	{
		uint64		val = 0;

		sift_star_gather_bits(dim, pay, &dr, 1, &val, nn);
		((uint64 *) v->data)[pos] = val;
	}
	return (nn[0] & 1) != 0;
}

void
sift_agg_preagg_range_set_period(const struct SiftStarDim *dim, uint32 row, const int *rpay, int nkeys, SiftVec *rvec, uint64 **rvalid)
{
	for (int i = 0; i < nkeys; i++)
	{
		bool		valid;

		if (rpay[i] < 0)
			continue;
		valid = range_gather(dim, rpay[i], row + 1, &rvec[i], 0);
		for (uint32 k = 1; k < SIFT_VEC_LEN; k++)
			if (rvec[i].type == SVEC_STRVIEW)
				((SiftStrView *) rvec[i].data)[k] = ((SiftStrView *) rvec[i].data)[0];
			else
				((uint64 *) rvec[i].data)[k] = ((uint64 *) rvec[i].data)[0];
		rvec[i].all_valid = valid;
		memset(rvalid[i], valid ? 0xff : 0x00, SIFT_VEC_WORDS * sizeof(uint64));
	}
}

void
sift_agg_preagg_range_set_period_row(const struct SiftStarDim *dim, uint32 row, const int *rpay, int nkeys,
									 SiftVec *rvec, uint64 **rvalid, uint32 pos)
{
	for (int i = 0; i < nkeys; i++)
		if (rpay[i] >= 0 && range_gather(dim, rpay[i], row + 1, &rvec[i], pos))
			rvalid[i][pos >> 6] |= UINT64CONST(1) << (pos & 63);
}
