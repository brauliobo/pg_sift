/*
 * col/f2/agg/map_preagg.c - Sift Aggregate answering granules of a map or an array from the cubes of its elements (col/f2/agg/map_preagg.h).
 */
/* check-memory: allow-allocs every array here follows the aggregates of one statement or the keys of one granule, not the rows of the table */
#include "postgres.h"

#include "utils/memutils.h"

#include "agg/filter/pg.h"
#include "agg/group/int.h"
#include "agg/stats.h"
#include "agg/unnest/cells.h"
#include "agg/vexpr/str.h"
#include "col/f2/f2.h"
#include "col/f2/agg/colstat.h"
#include "col/f2/agg/map_preagg.h"
#include "col/f2/agg/preagg.h"
#include "col/f2/agg/unnest/int.h"
#include "col/f2/preagg/delta.h"
#include "core/cmp.h"

#define MAP_ROWS_ONLY	(-1)
#define MAP_DIST_ONLY	(-100)	/* COUNT(DISTINCT): folded separately via SiftPreaggDistRef */
#define MAP_DIM_COUNT(d)	(-2 - (d))	/* the count of the elements whose dimension d is not NULL */
#define MAP_BIN_COUNT	SIFT_PREAGG_MAX_MEAS	/* the count of the elements whose value of the bin measure is not NULL */

/* What the statement makes of the cubes of one part: the cube of the elements and where each dimension and aggregate is in it */
typedef struct MapBind
{
	uint64		gen;
	bool		bound;
	bool		usable;
	bool		has_dist;
	const SiftPreaggPart *pp;
	int			cube;
	int			cdim[SIFT_AGG_XELEM_COLS];	/* of each element column the statement reads as a dimension, the dimension of the cube */
	int		   *meas;			/* of each aggregate the measure of the cube it reads, MAP_ROWS_ONLY, MAP_DIST_ONLY, MAP_DIM_COUNT or MAP_BIN_COUNT */
	int		   *dist;			/* of each COUNT(DISTINCT) aggregate the distinct column of the cube, -1: none */
	bool	   *dist_str;		/* whether dist[j] holds dictionary-coded strings */
	int			bcol;			/* the element column only FILTER clauses read that is the bin measure of the cube: each cell goes on as one cell a bin, -1: none */
	SiftKeyDict dict[SIFT_PREAGG_MAX_DIMS];	/* of each dimension of strings */
	SiftKeyDict ddict[SIFT_PREAGG_MAX_DIST];	/* of each distinct column of strings */
} MapBind;

struct SiftAggMapPreagg
{
	UnRun	   *u;
	const SiftAggSpec *spec;
	uint64		dims;			/* bit c: element column c is a dimension the statement reads */
	uint64		fonly;			/* bit c: element column c is read by FILTER clauses alone (sift_agg_elem_filter_only) */
	SiftVec		ev[SIFT_AGG_XELEM_COLS];	/* the element columns of a batch of cells */
	SiftVec		dv;				/* the values of one COUNT(DISTINCT) aggregate of a batch of cells */
	int64	   *dvals;
	uint32		dvals_cap;
	uint64		keep[SIFT_VEC_WORDS + 1];
	AggAcc	   *acc;
	MemoryContext pcx;			/* what the part in hand is bound to */
	MemoryContext gcx;			/* what a granule reads */
	MapBind		pb;
	Oid			relid;
	struct
	{
		const char *slug;
		bool		fixable;
		int64		units;
	}			misses[8];
	int			nmisses;
};

static void
note_miss(SiftAggMapPreagg *m, Relation rel, const char *slug, bool fixable)
{
	if (!OidIsValid(m->relid) && rel != NULL)
		m->relid = RelationGetRelid(rel);
	for (int i = 0; i < m->nmisses; i++)
		if (m->misses[i].fixable == fixable && strcmp(m->misses[i].slug, slug) == 0)
		{
			m->misses[i].units++;
			return;
		}
	if (m->nmisses < lengthof(m->misses))
	{
		m->misses[m->nmisses].slug = slug;
		m->misses[m->nmisses].fixable = fixable;
		m->misses[m->nmisses].units = 1;
		m->nmisses++;
	}
}

/* The function takes apart a map (the cube of its members) or an array of objects or strings (a cube of SIFT_PCUBE_LIST) */
static bool
elem_fn_map(SiftAggElemFn fn)
{
	return fn >= SAGG_E_EACH;
}

static bool
fn_ok(SiftAggElemFn fn)
{
	return elem_fn_map(fn) || fn == SAGG_E_RECORDSET || fn == SAGG_E_ELEMS_TEXT || fn == SAGG_E_MEMBERS;
}

/* every value of the IN predicate is a key of the dimension: a row it passes joins it */
static bool
in_dim_keys(const SiftColPred *in, const SiftStarDim *dim)
{
	const SiftStarPush push = sift_star_push(dim, 0);

	if (push.kind != SSP_EXACT || push.nkeys == 0 || in->nvals == 0)
		return false;
	for (int i = 0; i < in->nvals; i++)
		if (!sift_set_meets_i64(push.keys, push.nkeys, in->vals[i].v.i, in->vals[i].v.i))
			return false;
	return true;
}

/*
 * The pull has an IN list on the fact column of the one key of dimension d whose values are all keys of d: a granule its zones say passes the predicates of the rows (rows_pass) holds only rows that
 * join d. An IN list of the statement, or of another dimension, proves it as well as the keys of d itself
 */
static bool
dim_keys_pulled(const UnRun *u, int d)
{
	const SiftAggPipe *p = u->pipe;
	const SiftStarDim *dim = p->dim[d];
	const int	slot = p->fslot[d][0];

	if (dim == NULL || p->found[d] != NULL || p->nparts[d] > 1 || dim->shape.nkeys != 1 || dim->shape.kcls[0] != SSC_INT || slot < 0 || slot >= u->ncols || u->cols[slot].mask > 0 ||
		u->cols[slot].member || u->cols[slot].json || u->cols[slot].month || !(dim->unique_keys || dim->shape.mode == SAGG_J_SEMI_EQUI))
		return false;
	for (int k = 0; k < u->ps.npred; k++)
		if (u->ps.pred[k].col == u->cols[slot].leaf && u->ps.pred[k].op == SIFT_COLOP_IN && in_dim_keys(&u->ps.pred[k], dim))
			return true;
	return false;
}

/* Every fact row a granule of rows_pass holds joins each dimension once: one row of unique keys, or a semi join */
static bool
joins_once(const UnRun *u)
{
	if (u->x->ndims > 0 && !u->where_preds)
		return false;
	for (int d = 0; d < u->x->ndims; d++)
		if (!dim_keys_pulled(u, d))
			return false;
	return true;
}

SiftAggMapPreagg *
sift_agg_map_preagg_begin(UnRun *u)
{
	const SiftAggSpec *spec = u->spec;
	SiftAggMapPreagg *m;
	uint64		dims;

	if (u->x->elem.image != 0 || !sift_agg_elem_cells_ok(spec, u->eev, &dims) || !fn_ok(u->x->elem.fn) || (u->x->where != NIL && !u->where_preds) || !joins_once(u))
		return NULL;
	m = palloc0(sizeof(SiftAggMapPreagg));
	*m = (SiftAggMapPreagg) {.u = u,.spec = spec,.dims = dims,.fonly = sift_agg_elem_filter_only(spec, u->eev)};
	for (int c = 0; c < u->nel; c++)
		m->ev[c] = (SiftVec) {.data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * Max(sizeof(SiftStrView), sizeof(int64)) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0),
		.valid = palloc0((SIFT_VEC_WORDS + 1) * sizeof(uint64)),.dense = true,.type = u->st[0].etype[c]};
	m->dv = (SiftVec) {.data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * Max(sizeof(SiftStrView), sizeof(int64)) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0),
		.all_valid = true,.dense = true};
	m->acc = palloc(SIFT_VEC_LEN * spec->naggs * sizeof(AggAcc));
	m->pcx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg map preagg part");
	m->gcx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg map preagg granule");
	return m;
}

void
sift_agg_map_preagg_end(SiftAggMapPreagg *m)
{
	int64		total_miss = 0;

	for (int i = 0; i < m->nmisses; i++)
	{
		sift_stats_rollup_miss(m->relid, m->misses[i].slug, m->misses[i].fixable, 1, m->misses[i].units);
		total_miss += m->misses[i].units;
	}
	if (total_miss > 0)
		sift_stat_add(SIFT_STAT_UNITS_NO_ROLLUP, total_miss);
	MemoryContextDelete(m->pcx);
	MemoryContextDelete(m->gcx);
}

/* ---- the cube of a part ---- */

static int
find_meas(const SiftPreaggCubeDesc *cd, int leaf)
{
	for (int i = 0; i < cd->nmeasures; i++)
		if (cd->meas_leaf[i] == leaf)
			return i;
	return -1;
}

/* The dimension of the cube that element column c is (in a part of a sift_table, the column the store maps its leaf to), -1: none */
static int
col_dim(const SiftAggMapPreagg *m, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, int c)
{
	const int	leaf = sift_f2_offer_leaf(o, m->spec->ext->elem.col_leaf[c]);

	for (int d = 0; d < cd->ndims; d++)
		if (cd->dim_leaf[d] == leaf)
			return d;
	return -1;
}

static int
find_dist(const SiftPreaggCubeDesc *cd, int leaf)
{
	for (int i = 0; i < cd->ndistinct; i++)
		if (cd->dist_leaf[i] == leaf)
			return i;
	return -1;
}

/* Where each aggregate is in the cube; false when one reads what the cube does not keep */
static bool
bind_aggs(const SiftAggMapPreagg *m, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, MapBind *pb)
{
	const SiftAggXElem *e = &m->spec->ext->elem;

	pb->has_dist = false;
	for (int j = 0; j < m->spec->naggs; j++)
	{
		const SiftAggCall *a = &m->spec->agg[j];
		const int	d = a->kind == SAGG_COUNT ? col_dim(m, o, cd, a->arg.slot) : -1;
		int			i;

		pb->dist[j] = -1;
		pb->dist_str[j] = false;
		if (a->kind == SAGG_COUNT_STAR)
			pb->meas[j] = MAP_ROWS_ONLY;
		else if (a->kind == SAGG_COUNT_DISTINCT)
		{
			const bool	is_str = sift_agg_class(a->arg.typid) == SAGG_C_TEXT;
			int			leaf;
			const SiftPartDict *pd;

			if (a->arg.src == SAGG_SRC_ELEM)
				leaf = sift_f2_offer_leaf(o, e->col_leaf[a->arg.slot]);
			else
			{
				const int	slot = m->u->pipe->arg_slot[j];

				if (slot < 0 || slot >= m->u->ncols)
					return false;
				leaf = sift_f2_offer_leaf(o, m->u->cols[slot].leaf);
			}
			if ((i = find_dist(cd, leaf)) < 0)
				return false;
			pd = sift_part_dict_load(o->rel, o->part, leaf, SIFT_DICT_KIND_STR);
			if (is_str != (pd != NULL))
				return false;
			if (is_str)
				pb->ddict[i] = (SiftKeyDict) {.d = {.n = pd->n,.off = pd->off,.bytes = pd->bytes,.part = true},.gen = sift_agg_dict_gen(o->rel, o->desc->part_gen)};
			pb->meas[j] = MAP_DIST_ONLY;
			pb->dist[j] = i;
			pb->dist_str[j] = is_str;
			pb->has_dist = true;
		}
		else if (d >= 0)
			pb->meas[j] = MAP_DIM_COUNT(d);
		else if ((i = find_meas(cd, sift_f2_offer_leaf(o, e->col_leaf[a->arg.slot]))) < 0 ||
				 (a->kind != SAGG_COUNT && (cd->meas_kind[i] >= SIFT_PMEAS_F4) != (sift_agg_class(a->arg.typid) == SAGG_C_F64)))
			return false;
		else
			pb->meas[j] = i;
	}
	return true;
}

/* Every element column the statement reads as a dimension is one of the cube, as the statement reads it: a string a dimension of codes, an integer one of integers */
static bool
bind_dims(const SiftAggMapPreagg *m, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, MapBind *pb)
{
	const uint8 kind = elem_fn_map(m->spec->ext->elem.fn) ? SIFT_PCUBE_ELEMENTS : SIFT_PCUBE_KIND;

	if ((cd->flags & SIFT_PCUBE_KIND) != kind || (kind == SIFT_PCUBE_ELEMENTS && cd->ndims != 1))
		return false;
	for (int c = 0; c < m->u->nel; c++)
		if ((m->dims >> c) & 1)
		{
			const SiftPreaggDimKind want = m->ev[c].type == SVEC_STRVIEW ? SIFT_PDIM_DICT32 : SIFT_PDIM_INT64;

			if ((pb->cdim[c] = col_dim(m, o, cd, c)) < 0 && ((m->fonly >> c) & 1))
				continue;
			if (pb->cdim[c] < 0 || cd->dim_kind[pb->cdim[c]] != want || (m->ev[c].type != SVEC_STRVIEW && m->ev[c].type != SVEC_I64))
				return false;
		}
	return true;
}

/* The bins of the cube tell apart the values a predicate of a FILTER clause tells apart: it compares the bin measure with a cut, or tests it for NULL */
static bool
bin_pred(const SiftPreaggCubeDesc *cd, const SiftPred *p)
{
	const bool	f8 = p->kind == SPK_F64;

	if (p->op == SPO_IS_NULL || p->op == SPO_NOT_NULL)
		return true;
	if (p->op > SPO_GE || f8 != (cd->meas_kind[cd->bin_meas - 1] >= SIFT_PMEAS_F4) || (!f8 && p->kind != SPK_INT))
		return false;
	return f8 ? p->f == cd->bin_cut[0] || p->f == cd->bin_cut[1] : p->i == (int64) cd->bin_cut[0] || p->i == (int64) cd->bin_cut[1];
}

/* Every predicate of the FILTER clauses on element column c is one the bins answer; *read, bit f: clause f reads c */
static bool
bin_filters(const SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, int c, uint64 *read)
{
	const SiftAggSpec *spec = m->spec;
	SiftClause	cl;

	*read = 0;
	for (int f = 0; f < spec->nfilters; f++)
	{
		const bool	bound = sift_agg_clause_bind(CurrentMemoryContext, list_nth(spec->filter, f), spec, &cl);

		SIFT_INVARIANT(bound, "the FILTER clause %d of the aggregate scan of relation %u is not compiled", f, spec->relid);
		for (int p = 0; p < cl.npred; p++)
		{
			const SiftAggCol *col = &spec->fcol[cl.pred[p].vec];

			if (col->src != SAGG_SRC_ELEM || col->derive > 0 || col->slot != c)
				continue;
			if (!bin_pred(cd, &cl.pred[p]))
				return false;
			*read |= UINT64CONST(1) << f;
		}
	}
	return true;
}

/* An aggregate whose FILTER clause reads the bin column counts: the elements, a dimension, or the values of the bin measure */
static bool
bin_aggs(const SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, uint64 read, int *meas)
{
	for (int j = 0; j < m->spec->naggs; j++)
	{
		const SiftAggCall *a = &m->spec->agg[j];

		if (a->kind == SAGG_COUNT && meas[j] == cd->bin_meas - 1)
			meas[j] = MAP_BIN_COUNT;
		if (a->fclause > 0 && ((read >> (a->fclause - 1)) & 1) && meas[j] >= 0 && meas[j] != MAP_BIN_COUNT)
			return false;
	}
	return true;
}

/* The midpoint of the cuts is between them, so that it stands for the values that are */
static bool
cuts_apart(const SiftPreaggCubeDesc *cd)
{
	const double mid = sift_pag_bin_mid(cd->bin_cut);

	return cd->meas_kind[cd->bin_meas - 1] != SIFT_PMEAS_F8 || (cd->bin_cut[0] < mid && mid < cd->bin_cut[1]);
}

/* The element column bind_dims left to the bins, when the cube counts its values in bins that the FILTER clauses and the aggregates that read it can be answered from */
static bool
bind_bins(const SiftAggMapPreagg *m, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, MapBind *pb)
{
	uint64		read;

	pb->bcol = -1;
	for (int c = 0; c < m->u->nel; c++)
		if (((m->dims >> c) & 1) && pb->cdim[c] < 0)
		{
			const SiftVecType want = cd->bin_meas != 0 && cd->meas_kind[cd->bin_meas - 1] == SIFT_PMEAS_F8 ? SVEC_F64 : SVEC_I64;

			if (pb->bcol >= 0 || cd->bin_meas == 0 || cd->meas_leaf[cd->bin_meas - 1] != sift_f2_offer_leaf(o, m->spec->ext->elem.col_leaf[c]) || m->ev[c].type != want)
				return false;
			pb->bcol = c;
		}
	return pb->bcol < 0 || (cuts_apart(cd) && bin_filters(m, cd, pb->bcol, &read) && bin_aggs(m, cd, read, pb->meas));
}

/* The dictionaries of the dimensions of strings of the cube; false when the part keeps none of one */
static bool
bind_dicts(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, MapBind *pb)
{
	for (int d = 0; d < cd->ndims; d++)
	{
		const SiftPartDict *pd = cd->dim_kind[d] == SIFT_PDIM_DICT32 ? sift_part_dict_load(o->rel, o->part, cd->dim_leaf[d], SIFT_DICT_KIND_STR) : NULL;

		if (cd->dim_kind[d] == SIFT_PDIM_DICT32 && pd == NULL)
			return false;
		if (pd != NULL)
			pb->dict[d] = (SiftKeyDict) {.d = {.n = pd->n,.off = pd->off,.bytes = pd->bytes,.part = true},.gen = sift_agg_dict_gen(o->rel, o->desc->part_gen)};
	}
	return true;
}

/* The cube of the part that holds the statement with the fewest dimensions */
static void
bind_part(SiftAggMapPreagg *m, const SiftF2GranOffer *o)
{
	MapBind    *pb = &m->pb;
	MapBind		try;
	int			best = SIFT_PREAGG_MAX_DIMS + 1;
	MemoryContext old;

	MemoryContextReset(m->pcx);
	old = MemoryContextSwitchTo(m->pcx);
	*pb = (MapBind) {.gen = o->desc->part_gen,.bound = true};
	try.meas = palloc(m->spec->naggs * sizeof(int));
	try.dist = palloc(m->spec->naggs * sizeof(int));
	try.dist_str = palloc(m->spec->naggs * sizeof(bool));
	pb->meas = palloc(m->spec->naggs * sizeof(int));
	pb->dist = palloc(m->spec->naggs * sizeof(int));
	pb->dist_str = palloc(m->spec->naggs * sizeof(bool));
	pb->pp = sift_preagg_part_open(o->rel, o->part);
	for (int k = 0; pb->pp != NULL && k < pb->pp->hdr.ncubes; k++)
	{
		const SiftPreaggCubeDesc *cd = &pb->pp->cube[k];

		if (cd->ndims < best && bind_dims(m, o, cd, &try) && bind_aggs(m, o, cd, &try) && bind_bins(m, o, cd, &try) && bind_dicts(o, cd, &try))
		{
			best = cd->ndims;
			pb->bcol = try.bcol;
			pb->has_dist = try.has_dist;
			memcpy(pb->cdim, try.cdim, sizeof(pb->cdim));
			memcpy(pb->dict, try.dict, sizeof(pb->dict));
			memcpy(pb->ddict, try.ddict, sizeof(pb->ddict));
			memcpy(pb->meas, try.meas, m->spec->naggs * sizeof(int));
			memcpy(pb->dist, try.dist, m->spec->naggs * sizeof(int));
			memcpy(pb->dist_str, try.dist_str, m->spec->naggs * sizeof(bool));
			pb->cube = k;
			pb->usable = true;
		}
	}
	MemoryContextSwitchTo(old);
}

/* ---- the cells of a granule ---- */

/* The values of the dimensions of cell grp as row n of the element columns */
static void
cell_dims(SiftAggMapPreagg *m, const SiftPreaggGroupHdr *grp, uint32 n)
{
	const MapBind *pb = &m->pb;

	for (int c = 0; c < m->u->nel; c++)
		if (((m->dims >> c) & 1) && pb->cdim[c] >= 0)
		{
			const int	d = pb->cdim[c];
			const bool	null = (grp->dim_null_mask >> d) & 1;

			if (null)
				continue;
			if (m->ev[c].type == SVEC_STRVIEW)
			{
				const SiftKeyDict *dict = &pb->dict[d];
				const uint32 code = (uint32) grp->keys[d];

				((SiftStrView *) m->ev[c].data)[n] = sift_vstr_make(dict->d.bytes + dict->d.off[code], dict->d.off[code + 1] - dict->d.off[code]);
			}
			else
				((int64 *) m->ev[c].data)[n] = grp->keys[d];
			m->ev[c].valid[n >> 6] |= UINT64CONST(1) << (n & 63);
		}
}

/* The state of aggregate j from n elements of cell grp, nv of them with a value of the bin measure; whole: the measures of the whole cell go with them */
static void
cell_acc(const SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, int j, uint64 n, uint64 nv, bool whole, AggAcc *out)
{
	const int	meas = m->pb.meas[j];

	*out = (AggAcc) {0};
	if (meas == MAP_DIST_ONLY)
		return;
	if (meas == MAP_ROWS_ONLY)
		out->n = n;
	else if (meas == MAP_BIN_COUNT)
		out->n = nv;
	else if (meas < MAP_ROWS_ONLY)
		out->n = ((grp->dim_null_mask >> (MAP_DIM_COUNT(0) - meas)) & 1) ? 0 : n;
	else if (whole)
		sift_agg_preagg_meas_acc(&m->spec->agg[j], sift_pag_measure(cd, grp, meas), out);
}

/* The n cells in the element columns and the states, through the quals of the element, on to the groups */
static void
emit_batch(SiftAggMapPreagg *m, uint32 n)
{
	memset(m->keep, 0, sizeof(m->keep));
	if (m->u->eev != NULL)
		sift_agg_elem_eval(m->u->eev, m->ev, 0, n, NULL, m->keep);
	else
		for (uint32 i = 0; i < n; i++)
			m->keep[i >> 6] |= UINT64CONST(1) << (i & 63);
	for (int c = 0; c < m->u->nel; c++)
		m->ev[c].len = (uint16) n;
	sift_f2_unnest_emit_cells(m->u, m->ev, m->keep, m->acc, n);
}

static void
batch_reset(SiftAggMapPreagg *m)
{
	for (int c = 0; c < m->u->nel; c++)
		memset(m->ev[c].valid, 0, SIFT_VEC_WORDS * sizeof(uint64));
}

/* Row n of the bin column: a value of bin b (SIFT_PAG_NBINS: NULL), which every predicate bin_pred takes compares with the cuts as the values of the bin do */
static void
bin_value(SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, int b, uint32 n)
{
	SiftVec    *v = &m->ev[m->pb.bcol];

	if (b == SIFT_PAG_NBINS)
		return;
	if (v->type == SVEC_F64)
		((double *) v->data)[n] = sift_pag_bin_rep_f8(cd->bin_cut, b);
	else
		((int64 *) v->data)[n] = sift_pag_bin_rep_i64(cd->bin_cut, b);
	v->valid[n >> 6] |= UINT64CONST(1) << (n & 63);
}

/* One more cell in the batch: the batch goes on when it is full */
static uint32
batch_push(SiftAggMapPreagg *m, uint32 n)
{
	if (++n < SIFT_VEC_LEN)
		return n;
	emit_batch(m, n);
	batch_reset(m);
	return 0;
}

/* The cell as one cell of each bin that holds elements, then one of the elements whose value is NULL; the measures of the cell go with the first */
static uint32
push_bins(SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, uint32 n)
{
	const SiftPreaggBins *bins = sift_pag_bins(cd, grp);
	uint64		left = grp->row_count;
	bool		whole = true;

	for (int b = 0; b <= SIFT_PAG_NBINS; b++)
	{
		const uint64 cnt = b < SIFT_PAG_NBINS ? bins->n[b] : left;

		left -= b < SIFT_PAG_NBINS ? cnt : 0;
		if (cnt == 0)
			continue;
		cell_dims(m, grp, n);
		bin_value(m, cd, b, n);
		for (int j = 0; j < m->spec->naggs; j++)
			cell_acc(m, cd, grp, j, cnt, b < SIFT_PAG_NBINS ? cnt : 0, whole, &m->acc[n * m->spec->naggs + j]);
		whole = false;
		n = batch_push(m, n);
	}
	return n;
}

/* Every needed distinct set of the granule is exact (no overflow) and matches the aggregate's type */
static bool
dist_gran_ok(const SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran)
{
	const MapBind *pb = &m->pb;
	const int	nb = cd->bin_meas != 0 ? SIFT_PAG_NBINS + 1 : 1;

	for (int j = 0; j < m->spec->naggs; j++)
	{
		const int	d = pb->dist[j];
		const bool	is_str = pb->dist_str[j];

		if (d < 0)
			continue;
		for (uint32 c = 0; c < gran->ncells; c++)
		{
			const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, c);

			if (grp->row_count == 0)
				continue;
			for (int b = 0; b < nb; b++)
			{
				const SiftPreaggDistRef *ref = cd->bin_meas != 0 ? sift_pag_bin_dist(cd, grp, d, b) : sift_pag_dist(cd, grp, d);
				const uint8 mode = ref->mode & SIFT_PDIST_MODE_MASK;

				if (mode == SIFT_PDIST_EMPTY)
					continue;
				if (mode == SIFT_PDIST_OVERFLOW)
					return false;
				if (is_str ? (mode != SIFT_PDIST_U32_LIST && mode != SIFT_PDIST_DICT_BM) : (mode != SIFT_PDIST_I64_LIST))
					return false;
			}
		}
	}
	return true;
}

static void
emit_dist_batch(SiftAggMapPreagg *m, int agg, uint32 n)
{
	memset(m->keep, 0, sizeof(m->keep));
	if (m->u->eev != NULL)
		sift_agg_elem_eval(m->u->eev, m->ev, 0, n, NULL, m->keep);
	else
		for (uint32 i = 0; i < n; i++)
			m->keep[i >> 6] |= UINT64CONST(1) << (i & 63);
	for (int c = 0; c < m->u->nel; c++)
		m->ev[c].len = (uint16) n;
	m->dv.len = (uint16) n;
	sift_f2_unnest_emit_dist_cells(m->u, agg, m->ev, m->keep, &m->dv, n);
}

static void
fold_dist_cells(SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran)
{
	const MapBind *pb = &m->pb;
	const int	nb = cd->bin_meas != 0 ? SIFT_PAG_NBINS + 1 : 1;

	for (int j = 0; j < m->spec->naggs; j++)
	{
		const int	d = pb->dist[j];
		const bool	is_str = pb->dist_str[j];
		const SiftAggCall *a = &m->spec->agg[j];
		uint32		cap,
					n = 0;

		if (d < 0)
			continue;
		cap = is_str ? Max(pb->ddict[d].d.n, SIFT_PAG_DIST_LIST_MAX) : SIFT_PAG_DIST_LIST_MAX;
		if (cap > m->dvals_cap)
		{
			MemoryContext old = MemoryContextSwitchTo(GetMemoryChunkContext(m));

			m->dvals = m->dvals ? repalloc(m->dvals, cap * sizeof(int64)) : palloc(cap * sizeof(int64));
			m->dvals_cap = cap;
			MemoryContextSwitchTo(old);
		}
		m->dv.type = is_str ? SVEC_STRVIEW : (sift_agg_class(a->arg.typid) == SAGG_C_I32 ? SVEC_I32 : SVEC_I64);
		batch_reset(m);
		for (uint32 c = 0; c < gran->ncells; c++)
		{
			const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, c);

			if (grp->row_count == 0)
				continue;
			for (int b = 0; b < nb; b++)
			{
				const SiftPreaggDistRef *ref = cd->bin_meas != 0 ? sift_pag_bin_dist(cd, grp, d, b) : sift_pag_dist(cd, grp, d);
				uint8	   *bytes;
				uint32		nv;

				if ((ref->mode & SIFT_PDIST_MODE_MASK) == SIFT_PDIST_EMPTY)
					continue;
				bytes = sift_preagg_gran_dist_read(gran->rel, gran, ref);
				nv = Min(sift_preagg_dist_values(ref, bytes, m->dvals, cap), cap);
				for (uint32 v = 0; v < nv; v++)
				{
					cell_dims(m, grp, n);
					if (pb->bcol >= 0)
						bin_value(m, cd, b, n);
					if (is_str)
					{
						const SiftKeyDict *dict = &pb->ddict[d];
						const uint32 code = (uint32) m->dvals[v];

						((SiftStrView *) m->dv.data)[n] = sift_vstr_make(dict->d.bytes + dict->d.off[code], dict->d.off[code + 1] - dict->d.off[code]);
					}
					else if (m->dv.type == SVEC_I32)
						((int32 *) m->dv.data)[n] = (int32) m->dvals[v];
					else
						((int64 *) m->dv.data)[n] = m->dvals[v];
					if (++n == SIFT_VEC_LEN)
					{
						emit_dist_batch(m, j, n);
						batch_reset(m);
						n = 0;
					}
				}
			}
		}
		if (n > 0)
			emit_dist_batch(m, j, n);
	}
}

/* The cells of the granule that hold elements, a batch at a time */
static void
fold_cells(SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran)
{
	const int	naggs = m->spec->naggs;
	uint32		n = 0;

	batch_reset(m);
	for (uint32 c = 0; c < gran->ncells; c++)
	{
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, c);

		if (grp->row_count == 0)
			continue;
		if (m->pb.bcol >= 0)
		{
			n = push_bins(m, cd, grp, n);
			continue;
		}
		cell_dims(m, grp, n);
		for (int j = 0; j < naggs; j++)
			cell_acc(m, cd, grp, j, grp->row_count, 0, true, &m->acc[n * naggs + j]);
		n = batch_push(m, n);
	}
	if (n > 0)
		emit_batch(m, n);
}

bool
sift_agg_map_preagg_try_granule(void *arg, const SiftF2GranOffer *o)
{
	SiftAggMapPreagg *m = arg;
	const MapBind *pb = &m->pb;
	uint16		dead[SIFT_PREAGG_DEAD_MAX];
	MemoryContext old;
	SiftPreaggGran gran;
	bool		done = false;

	if (!sift_agg_group_takes_cells(m->u->pipe->group))
		return false;
	if (!(o->desc->ext_flags & SIFT_PART_EXT_PREAGG) || !(o->gd->flags & SIFT_GDESC_HAS_PREAGG))
	{
		note_miss(m, o->rel, o->desc->level == 0 ? "l0_part" : "no_preagg", true);
		return false;
	}
	if (o->patch != NULL)
	{
		note_miss(m, o->rel, "col_delta_patch", false);
		return false;
	}
	if (m->u->ps.npred > 0 && !o->rows_pass)
	{
		note_miss(m, o->rel, "pred_not_in_cube", true);
		return false;
	}
	if (!pb->bound || pb->gen != o->desc->part_gen)
		bind_part(m, o);
	if (!pb->usable)
	{
		note_miss(m, o->rel, "no_matching_cube", true);
		return false;
	}
	if (!sift_agg_preagg_rows_known(&m->u->vet, &m->u->vis, o))
	{
		note_miss(m, o->rel, "unsettled_visibility", true);
		return false;
	}
	if (sift_preagg_dead_rows(o, dead) != 0)
	{
		note_miss(m, o->rel, "dead_rows_in_granule", true);
		return false;
	}
	MemoryContextReset(m->gcx);
	old = MemoryContextSwitchTo(m->gcx);
	sift_preagg_gran_read(o->rel, pb->pp, pb->cube, o->g, &gran);
	if (gran.ncells > 0)
	{
		const SiftPreaggCubeDesc *cd = &pb->pp->cube[pb->cube];

		if (!pb->has_dist || dist_gran_ok(m, cd, &gran))
		{
			fold_cells(m, cd, &gran);
			if (pb->has_dist)
				fold_dist_cells(m, cd, &gran);
			done = true;
		}
		else
			note_miss(m, o->rel, "dist_overflow", false);
	}
	else
		note_miss(m, o->rel, "granule_skipped", false);
	MemoryContextSwitchTo(old);
	m->u->stats->grans_preagg += done;
	return done;
}
