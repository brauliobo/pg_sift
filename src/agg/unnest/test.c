/*
 * agg/unnest/test.c - the quals of an element and the tests of the elements of a row on the element columns of a granule (agg/unnest/test.h).
 */
/* check-memory: allow-allocs every array here follows the columns of one statement, and the elements of one granule */
#include "postgres.h"

#include "access/transam.h"
#include "catalog/pg_operator_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "utils/lsyscache.h"

#include "agg/agg.h"
#include "agg/datum.h"
#include "agg/kern/kern.h"
#include "agg/filter/pg.h"
#include "agg/gather.h"
#include "agg/expr/pg.h"
#include "agg/pg_exec.h"
#include "agg/star/run.h"
#include "agg/unnest/unnest.h"
#include "agg/unnest/jsonb.h"
#include "agg/unnest/test.h"
#include "col/am/preds.h"
#include "core/errctx.h"

/* a qual of the element: a clause the scan decides on the vectors (pg NULL), or one PostgreSQL's evaluator decides on the elements still kept */
typedef struct ElemStep
{
	SiftClause	clause;
	int			ecol[SIFT_AGG_MAX_FCOLS];	/* the column of the element each vector of the clause is */
	int			nvec;
	SiftAggPgExpr *pg;
	int			pcol[SIFT_AGG_MAX_COLS];		/* the column of the element each input of pg is */
} ElemStep;

struct SiftAggElemEval
{
	MemoryContext cx;
	int			nsteps;
	ElemStep   *step;
	bool		has_pg;
	SiftVec		in[SIFT_AGG_MAX_FCOLS];
	SiftVec    *inp[SIFT_AGG_MAX_FCOLS];
	uint64	   *active;			/* the elements of the rows that take part, when a step is PostgreSQL's */
	uint32		cap;
};

static void
open_native(MemoryContext cx, Expr *qual, ParamListInfo params, EState *estate, ElemStep *st)
{
	const bool	bound = sift_agg_unnest_elem_clause_exec(cx, list_make1(qual), params, estate, false, &st->clause, st->ecol, &st->nvec);

	SIFT_INVARIANT(bound, "the clause of the element of the aggregate scan of an unnest compiled when it was planned");
}

static void
open_pg(MemoryContext cx, const List *step, ElemStep *st)
{
	const List *ints = lsecond(step);
	SiftAggPgIn	in[SIFT_AGG_MAX_COLS];
	const int	nin = list_length(ints) / 2;

	for (int i = 0; i < nin; i++)
	{
		st->pcol[i] = list_nth_int(ints, 2 * i);
		in[i] = (SiftAggPgIn) {.typid = (Oid) list_nth_int(ints, 2 * i + 1)};
	}
	st->pg = sift_agg_pgexpr_open(cx, NULL, linitial(step), nin, in);
}

static SiftAggElemEval *
elem_eval_open_exec(MemoryContext cx, const List *quals, ParamListInfo params, EState *estate)
{
	SiftAggElemEval *ee = MemoryContextAllocZero(cx, sizeof(SiftAggElemEval));
	int			k = 0,
				nvec = 0;

	ee->cx = cx;
	ee->nsteps = list_length(quals);
	ee->step = MemoryContextAllocZero(cx, Max(ee->nsteps, 1) * sizeof(ElemStep));
	foreach_ptr(Node, q, quals)
	{
		if (IsA(q, List))
			open_pg(cx, (const List *) q, &ee->step[k]);
		else
			open_native(cx, (Expr *) q, params, estate, &ee->step[k]);
		ee->has_pg |= ee->step[k].pg != NULL;
		nvec = Max(nvec, ee->step[k].nvec);
		k++;
	}
	for (int v = 0; v < nvec; v++)
		ee->inp[v] = &ee->in[v];
	return ee;
}

SiftAggElemEval *
sift_agg_elem_eval_open(MemoryContext cx, const List *quals)
{
	return elem_eval_open_exec(cx, quals, NULL, NULL);
}

bool
sift_agg_elem_eval_pg(const SiftAggElemEval *ee)
{
	return ee->has_pg;
}

uint64
sift_agg_elem_eval_cols(const SiftAggElemEval *ee)
{
	uint64		cols = 0;

	for (int k = 0; k < ee->nsteps; k++)
	{
		const ElemStep *st = &ee->step[k];

		for (int v = 0; st->pg == NULL && v < st->nvec; v++)
			cols |= UINT64CONST(1) << st->ecol[v];
		for (int i = 0; st->pg != NULL && i < st->pg->nin; i++)
			cols |= UINT64CONST(1) << st->pcol[i];
	}
	return cols;
}

/* chunk &= the elements of the cnt at at that the native clause of st keeps */
static void
eval_native(SiftAggElemEval *ee, const ElemStep *st, const SiftVec *ev, uint32 at, uint32 cnt, uint64 *chunk)
{
	const uint32 words = (cnt + 63) / 64;
	uint64		bits[SIFT_VEC_WORDS];

	for (int v = 0; v < st->nvec; v++)
	{
		const SiftVec *e = &ev[st->ecol[v]];
		const size_t w = sift_gather_width(e->type);

		ee->in[v] = *e;
		ee->in[v].data = (char *) e->data + (size_t) at * w;
		ee->in[v].valid = e->valid == NULL ? NULL : e->valid + at / 64;
		ee->in[v].len = (uint16) cnt;
	}
	sift_clause_eval(&st->clause, ee->inp, cnt, NULL, bits);
	for (uint32 i = 0; i < words; i++)
		chunk[i] &= bits[i];
}

/* chunk &= the elements of chunk the clause of st is true of, evaluated by PostgreSQL on those alone */
static void
eval_pg(const ElemStep *st, const SiftVec *ev, uint32 at, uint32 cnt, uint64 *chunk)
{
	SiftBatchSel bs = {.n_raw = (uint16) cnt};
	SiftVec		in[SIFT_AGG_MAX_COLS];
	const SiftVec *inp[SIFT_AGG_MAX_COLS] = {0};

	memcpy(bs.mask, chunk, ((cnt + 63) / 64) * sizeof(uint64));
	for (int i = 0; i < st->pg->nin; i++)
	{
		const SiftVec *e = &ev[st->pcol[i]];

		in[i] = (SiftVec) {.data = (char *) e->data + (size_t) at * sift_gather_width(e->type),.valid = e->valid + at / 64,.len = (uint16) cnt,.all_valid = false,.dense = true,.type = e->type};
		inp[i] = &in[i];
	}
	sift_agg_pgexpr_eval(st->pg, inp, &bs);
	for (uint32 w = 0; w < (cnt + 63) / 64; w++)
		for (uint64 bits = bs.mask[w]; bits != 0; bits &= bits - 1)
		{
			const uint32 r = w * 64 + (uint32) __builtin_ctzll(bits);

			if (st->pg->isnull[r] || !DatumGetBool(st->pg->vals[r]))
				chunk[w] &= ~(UINT64CONST(1) << (r & 63));
		}
}

/* the elements of [lo, hi) of the rows that take part; NULL: all of them */
static const uint64 *
active_elems(SiftAggElemEval *ee, const SiftUnnestIn *rows, uint32 hi)
{
	SiftUnnestIn in;
	uint32		first,
				last;

	if (!ee->has_pg || rows == NULL)
		return NULL;
	if (hi / 64 + 1 > ee->cap)
	{
		ee->cap = Max(hi / 64 + 1, 2 * ee->cap);
		ee->active = ee->active == NULL ? MemoryContextAlloc(ee->cx, ee->cap * sizeof(uint64)) : repalloc(ee->active, ee->cap * sizeof(uint64));
	}
	in = *rows;
	in.elem_mask = NULL;
	(void) sift_unnest_elem_mask(&in, ee->active, &first, &last);
	return ee->active;
}

void
sift_agg_elem_eval(SiftAggElemEval *ee, const SiftVec *ev, uint32 lo, uint32 hi, const SiftUnnestIn *rows, uint64 *keep)
{
	const uint64 *active;

	if (rows != NULL)
	{
		lo = Max(lo, rows->lay->offsets[0]);
		hi = Min(hi, rows->lay->offsets[rows->lay->n_parents]);
	}
	if (lo >= hi)
		return;
	active = active_elems(ee, rows, rows != NULL ? rows->lay->offsets[rows->lay->n_parents] : hi);
	for (uint64 at = lo - lo % 64; at < hi; at += SIFT_VEC_LEN)
	{
		const uint32 cnt = Min(SIFT_VEC_LEN, hi - at);
		const uint32 words = (cnt + 63) / 64;
		uint64		chunk[SIFT_VEC_WORDS];

		for (uint32 w = 0; w < words; w++)
			chunk[w] = active != NULL ? active[at / 64 + w] : ~UINT64CONST(0);
		if (at < lo)
			chunk[0] &= ~UINT64CONST(0) << (lo - at);
		if (cnt & 63)
			chunk[words - 1] &= (UINT64CONST(1) << (cnt & 63)) - 1;
		for (int k = 0; k < ee->nsteps; k++)
			if (ee->step[k].pg != NULL)
				eval_pg(&ee->step[k], ev, at, cnt, chunk);
			else
				eval_native(ee, &ee->step[k], ev, at, cnt, chunk);
		memcpy(keep + at / 64, chunk, words * sizeof(uint64));
	}
}

Expr *
sift_agg_unnest_or_arms(List *arms)
{
	return list_length(arms) == 1 ? linitial(arms) : makeBoolExpr(OR_EXPR, arms, -1);
}

typedef struct DimTestLookup
{
	int			key_attr_slot[SIFT_STAR_MAX_KEYS];
	void	   *gdata[SIFT_STAR_MAX_KEYS];
	uint64		gvalid[SIFT_STAR_MAX_KEYS][SIFT_VEC_WORDS];
	uint32	   *match;
	SiftAggPgExpr *kpg[SIFT_STAR_MAX_KEYS];
	SiftVxOut	kout[SIFT_STAR_MAX_KEYS];
	int			krcol[SIFT_STAR_MAX_KEYS][SIFT_AGG_MAX_COLS];
	void	   *k_gdata[SIFT_STAR_MAX_KEYS][SIFT_AGG_MAX_COLS];
	uint64	   *k_gvalid[SIFT_STAR_MAX_KEYS][SIFT_AGG_MAX_COLS];
	void	   *k_pdata[SIFT_STAR_MAX_KEYS][SIFT_AGG_MAX_COLS];
	uint64	   *k_pvalid[SIFT_STAR_MAX_KEYS][SIFT_AGG_MAX_COLS];
	SiftVecType k_ptype[SIFT_STAR_MAX_KEYS][SIFT_AGG_MAX_COLS];
	int16		k_typlen[SIFT_STAR_MAX_KEYS][SIFT_AGG_MAX_COLS];
	bool		k_typbyval[SIFT_STAR_MAX_KEYS][SIFT_AGG_MAX_COLS];
	void	   *key_pdata[SIFT_STAR_MAX_KEYS];
	uint64	   *key_pvalid[SIFT_STAR_MAX_KEYS];
	SiftVecType key_ptype[SIFT_STAR_MAX_KEYS];
	int16		key_typlen[SIFT_STAR_MAX_KEYS];
	bool		key_typbyval[SIFT_STAR_MAX_KEYS];
} DimTestLookup;

typedef struct DimTestRes
{
	const SiftAggExt *x;
	int			xt_dim, nlookups;
	DimTestLookup *lookups;
	SiftAggPgExpr *pg;
	SiftAggCol	col[SIFT_AGG_MAX_COLS];
	int			res_attr_slot[SIFT_AGG_MAX_COLS];
	void	   *gdata[SIFT_AGG_MAX_COLS];
	uint64		gvalid[SIFT_AGG_MAX_COLS][SIFT_VEC_WORDS];
	void	   *pdata[SIFT_AGG_MAX_COLS];
	uint64		pvalid[SIFT_AGG_MAX_COLS][SIFT_VEC_WORDS];
	int16		typlen[SIFT_AGG_MAX_COLS];
	bool		typbyval[SIFT_AGG_MAX_COLS];
	SiftVecType ptype[SIFT_AGG_MAX_COLS];
	uint32		need_main_dim;
	uint32	   *m_match[SIFT_STAR_MAX_DIMS];
	void	   *m_gdata[SIFT_STAR_MAX_DIMS][SIFT_STAR_MAX_KEYS];
	uint64	   *m_gvalid[SIFT_STAR_MAX_DIMS][SIFT_STAR_MAX_KEYS];
} DimTestRes;

struct SiftAggRowTests
{
	MemoryContext cx;
	const SiftAggExt *x;
	const SiftAggStarRun *star;
	int			rcol_slot[SIFT_AGG_RESID_COLS];
	int			main_key_slot[SIFT_STAR_MAX_DIMS][SIFT_STAR_MAX_KEYS];
	int			nparts[SIFT_AGG_XTESTS];
	SiftAggElemEval *ee[SIFT_AGG_XTESTS][SIFT_AGG_XPARTS];	/* the quals of each part of a test (NULL: none, every element passes) */
	List	   *ors[SIFT_AGG_XTESTS];	/* of each disjunction of test k: the evaluator of its arms over the element columns (NULL: it has none) */
	DimTestRes *dim_res[SIFT_AGG_XTESTS];	/* test_dim residual evaluator for test k (NULL if none) */
	uint64		prior[SIFT_VEC_WORDS];	/* the rows every part before the one tested holds of */
	uint64		scratch[SIFT_VEC_WORDS];
	uint64	   *keep;
	uint64	   *any;			/* the elements a disjunction keeps */
	uint64	   *arm;			/* those one arm of it keeps */
	uint32	   *par;			/* the row of the batch each element of the granule belongs to */
	uint32		cap;			/* the elements keep and par have room for */
	uint32		zero[SIFT_VEC_LEN];
	uint32		row_idx[SIFT_VEC_LEN];
	void	   *gdata;
	uint64		gvalid[SIFT_VEC_WORDS];
};

static SiftVecType
dim_pay_vec_type(Oid typid)
{
	const SiftAggClass cls = sift_agg_class(typid);

	return !sift_agg_type_native(typid) ? SVEC_DATUM : cls == SAGG_C_F64 ? SVEC_F64 : cls == SAGG_C_TEXT ? SVEC_STRVIEW : SVEC_I64;
}

static void
alloc_dim_pay(MemoryContext cx, Oid typid, SiftVecType *ptype, void **pdata, uint64 **pvalid, int16 *typlen, bool *typbyval)
{
	*ptype = dim_pay_vec_type(typid);
	*pdata = MemoryContextAllocAligned(cx, SIFT_VEC_LEN * sift_gather_width(*ptype) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
	if (pvalid != NULL)
		*pvalid = MemoryContextAllocZero(cx, SIFT_VEC_WORDS * sizeof(uint64));
	if (*ptype == SVEC_DATUM)
		get_typlenbyval(typid, typlen, typbyval);
}

static DimTestRes *
dim_res_open(MemoryContext cx, const SiftAggExt *x, int xt_dim, int nlookups, const List *res, EState *estate)
{
	DimTestRes *dr = MemoryContextAllocZero(cx, sizeof(DimTestRes));
	const Const *ccols = lsecond(res);
	const bytea *b = DatumGetByteaPP(ccols->constvalue);
	const int	nin = (int) (VARSIZE_ANY_EXHDR(b) / sizeof(SiftAggCol));
	SiftAggPgIn pin[SIFT_AGG_MAX_COLS];

	dr->x = x;
	dr->xt_dim = xt_dim;
	dr->nlookups = xt_dim >= 0 ? Max(nlookups, 1) : 0;
	if (dr->nlookups > 0)
		dr->lookups = MemoryContextAllocZero(cx, (Size) dr->nlookups * sizeof(DimTestLookup));
	for (int i = 0; i < nin; i++)
	{
		memcpy(&dr->col[i], VARDATA_ANY(b) + (Size) i * sizeof(SiftAggCol), sizeof(SiftAggCol));
		dr->res_attr_slot[i] = -1;
		pin[i] = (SiftAggPgIn) {.typid = dr->col[i].typid,.scale = dr->col[i].scale};
		if (dr->col[i].src == SAGG_SRC_ATTR)
			dr->gdata[i] = MemoryContextAllocAligned(cx, SIFT_VEC_LEN * sizeof(SiftStrView) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
		else if (dr->col[i].src == SAGG_SRC_DIM)
		{
			if (dr->col[i].dim < x->nmain)
				dr->need_main_dim |= UINT32_C(1) << dr->col[i].dim;
			alloc_dim_pay(cx, dr->col[i].typid, &dr->ptype[i], &dr->pdata[i], NULL, &dr->typlen[i], &dr->typbyval[i]);
		}
	}
	for (int li = 0; li < dr->nlookups; li++)
	{
		DimTestLookup *lk = &dr->lookups[li];
		const SiftAggXDim *xd = &x->dim[xt_dim + li];

		for (int c = 0; c < SIFT_STAR_MAX_KEYS; c++)
			lk->key_attr_slot[c] = -1;
		for (int c = 0; c < xd->nkeys; c++)
		{
			if (xd->kx[c] > 0)
			{
				Expr	   *ke = list_nth(x->kexpr, xd->kx[c] - 1);
				List	   *vars = NIL;
				SiftAggPgIn kpin[SIFT_AGG_MAX_COLS];
				int			knin;

				sift_agg_pgexpr_vars(ke, 1, 0, &vars);
				knin = list_length(vars);
				for (int j = 0; j < knin; j++)
				{
					const int	ri = ((const Var *) list_nth(vars, j))->varattno - 1;
					const SiftAggCol *rc = &x->rcol[ri];

					lk->krcol[c][j] = ri;
					kpin[j] = (SiftAggPgIn) {.typid = rc->typid,.scale = rc->scale};
					if (rc->src == SAGG_SRC_ATTR)
					{
						lk->k_gdata[c][j] = MemoryContextAllocAligned(cx, SIFT_VEC_LEN * sizeof(SiftStrView) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
						lk->k_gvalid[c][j] = MemoryContextAllocZero(cx, SIFT_VEC_WORDS * sizeof(uint64));
					}
					else if (rc->src == SAGG_SRC_DIM)
					{
						if (rc->dim < x->nmain)
							dr->need_main_dim |= UINT32_C(1) << rc->dim;
						alloc_dim_pay(cx, rc->typid, &lk->k_ptype[c][j], &lk->k_pdata[c][j], &lk->k_pvalid[c][j],
									  &lk->k_typlen[c][j], &lk->k_typbyval[c][j]);
					}
				}
				lk->kpg[c] = sift_agg_pgexpr_open(cx, NULL, sift_agg_pgexpr_renumber(ke, 1, 0, vars), knin, kpin);
				lk->kpg[c]->restype = getBaseType(exprType((Node *) ke));
				sift_vx_out_init(&lk->kout[c], cx);
			}
			else if (xd->fsrc[c] == SAGG_SRC_DIM)
			{
				if (xd->fdim[c] < x->nmain)
					dr->need_main_dim |= UINT32_C(1) << xd->fdim[c];
				alloc_dim_pay(cx, xd->ftype[c], &lk->key_ptype[c], &lk->key_pdata[c], &lk->key_pvalid[c],
							  &lk->key_typlen[c], &lk->key_typbyval[c]);
			}
		}
		lk->match = MemoryContextAllocZero(cx, SIFT_VEC_LEN * sizeof(uint32));
	}
	for (int md = 0; md < x->nmain; md++)
		if ((dr->need_main_dim >> md) & 1)
		{
			dr->m_match[md] = MemoryContextAllocZero(cx, SIFT_VEC_LEN * sizeof(uint32));
			for (int mk = 0; mk < x->dim[md].nkeys; mk++)
			{
				dr->m_gdata[md][mk] = MemoryContextAllocAligned(cx, SIFT_VEC_LEN * sizeof(SiftStrView) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
				dr->m_gvalid[md][mk] = MemoryContextAllocZero(cx, SIFT_VEC_WORDS * sizeof(uint64));
			}
		}
	dr->pg = sift_agg_pgexpr_open(cx, NULL, linitial(res), nin, pin);
	return dr;
}

static SiftAggRowTests *
row_tests_open_exec(MemoryContext cx, const SiftAggExt *x, ParamListInfo params, EState *estate)
{
	SiftAggRowTests *t = MemoryContextAllocZero(cx, sizeof(SiftAggRowTests));
	int			k = 0;

	t->cx = cx;
	t->x = x;
	t->gdata = MemoryContextAllocAligned(cx, SIFT_VEC_LEN * sizeof(int64) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
	foreach_ptr(List, tq, x->test_quals)
	{
		foreach_ptr(List, quals, (List *) linitial(tq))
			t->ee[k][t->nparts[k]++] = quals != NIL ? elem_eval_open_exec(cx, quals, params, estate) : NULL;
		foreach_ptr(List, arms, lthird(tq))
			t->ors[k] = lappend(t->ors[k], arms != NIL ? elem_eval_open_exec(cx, list_make1(sift_agg_unnest_or_arms(arms)), params, estate) : NULL);
		if (list_length(tq) > 3 && lfourth(tq) != NIL)
			t->dim_res[k] = dim_res_open(cx, x, x->test[k].dim, x->test[k].ndims, (List *) lfourth(tq), estate);
		k++;
	}
	return t;
}

static int
dim_key_slot(const SiftAggXDim *dim, int key, SiftAggTestColumnSlot slot, void *arg)
{
	if (sift_agg_xdim_key_is_col(dim, key) && dim->fsrc[key] == SAGG_SRC_ATTR)
	{
		const SiftAggCol col = sift_agg_xdim_key_col(dim, key);

		return slot(arg, &col);
	}
	return -1;
}

void
sift_agg_row_tests_bind_dims(SiftAggRowTests *t, const struct SiftAggStarRun *star, SiftAggTestColumnSlot slot, void *arg)
{
	t->star = star;
	for (int k = 0; k < t->x->ntests; k++)
	{
		DimTestRes *dr = t->dim_res[k];
		const int	d = t->x->test[k].dim;

		if (dr == NULL || d < 0)
			continue;
		for (int li = 0; li < dr->nlookups; li++)
		{
			DimTestLookup *lk = &dr->lookups[li];
			const SiftAggXDim *xd = &t->x->dim[d + li];

			for (int c = 0; c < xd->nkeys; c++)
			{
				lk->key_attr_slot[c] = dim_key_slot(xd, c, slot, arg);
				if (lk->key_attr_slot[c] >= 0)
					lk->gdata[c] = MemoryContextAllocAligned(t->cx, SIFT_VEC_LEN * sizeof(SiftStrView) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
				for (int j = 0; lk->kpg[c] != NULL && j < lk->kpg[c]->nin; j++)
				{
					const int	ri = lk->krcol[c][j];

					if (t->x->rcol[ri].src == SAGG_SRC_ATTR)
						t->rcol_slot[ri] = slot(arg, &t->x->rcol[ri]);
				}
			}
		}
		for (int i = 0; i < dr->pg->nin; i++)
			if (dr->col[i].src == SAGG_SRC_ATTR)
				dr->res_attr_slot[i] = slot(arg, &dr->col[i]);
		for (int md = 0; md < t->x->nmain; md++)
			if ((dr->need_main_dim >> md) & 1)
				for (int c = 0; c < t->x->dim[md].nkeys; c++)
					t->main_key_slot[md][c] = dim_key_slot(&t->x->dim[md], c, slot, arg);
	}
}

SiftAggRowTests *
sift_agg_row_tests_open_exec(MemoryContext cx, const SiftAggSpec *spec)
{
	EState	   *estate = spec->exec != NULL && spec->exec->ps != NULL ? spec->exec->ps->state : NULL;
	ParamListInfo params = estate != NULL ? estate->es_param_list_info : NULL;

	return row_tests_open_exec(cx, spec->ext, params, estate);
}

static void
reserve(SiftAggRowTests *t, uint32 n)
{
	if (n <= t->cap)
		return;
	t->cap = Max(n, 2 * t->cap);
	t->keep = t->keep == NULL ? MemoryContextAllocZero(t->cx, ((Size) t->cap / 64 + 2) * sizeof(uint64)) : repalloc(t->keep, ((Size) t->cap / 64 + 2) * sizeof(uint64));
	t->any = t->any == NULL ? MemoryContextAllocZero(t->cx, ((Size) t->cap / 64 + 2) * sizeof(uint64)) : repalloc(t->any, ((Size) t->cap / 64 + 2) * sizeof(uint64));
	t->arm = t->arm == NULL ? MemoryContextAllocZero(t->cx, ((Size) t->cap / 64 + 2) * sizeof(uint64)) : repalloc(t->arm, ((Size) t->cap / 64 + 2) * sizeof(uint64));
	t->par = t->par == NULL ? MemoryContextAllocZero(t->cx, (Size) t->cap * sizeof(uint32)) : repalloc(t->par, (Size) t->cap * sizeof(uint32));
}

/* the elements [lo, hi) that pass the quals of part i of test k (all of them for a part with none) */
static void
keep_quals(SiftAggRowTests *t, int k, int i, const SiftVec *ev, uint32 lo, uint32 hi)
{
	if (t->ee[k][i] != NULL)
		sift_agg_elem_eval(t->ee[k][i], ev, lo, hi, NULL, t->keep);
	else
		memset(t->keep + lo / 64, 0xff, ((hi + 63) / 64 - lo / 64) * sizeof(uint64));
}

/* out = the elements of [lo, hi) whose value compares as cmp says with outer, the value of its row (idx: the row of each element; NULL: the one value) */
static void
cmp_rows(SiftAggRowTests *t, const SiftAggXCmp *cmp, const SiftVec *e, const SiftVec *outer, const uint32 *idx, uint32 lo, uint32 hi, uint64 *out)
{
	for (uint64 at = lo - lo % 64; at < hi; at += SIFT_VEC_LEN)
	{
		const uint32 cnt = Min(SIFT_VEC_LEN, hi - at);
		const void *a = (const char *) e->data + (size_t) at * sizeof(int64);
		SiftVec		g;
		uint64		bits[SIFT_VEC_WORDS];

		sift_vec_gather(&g, t->gvalid, t->gdata, outer, idx != NULL ? idx + at : t->zero, cnt);
		if (e->type == SVEC_F64)
			sift_aggk->cmp2_f64(bits, a, g.data, (uint16) cnt, (SiftCmpOp) cmp->op);
		else
			sift_aggk->cmp2_i64(bits, a, g.data, (uint16) cnt, (SiftCmpOp) cmp->op);
		for (uint32 w = 0; w < (cnt + 63) / 64; w++)
			out[at / 64 + w] = bits[w] & t->gvalid[w] & e->valid[at / 64 + w];
	}
}

static void
and_rows(uint64 *dst, const uint64 *src, uint32 lo, uint32 hi)
{
	for (uint32 w = lo / 64; w < (hi + 63) / 64; w++)
		dst[w] &= src[w];
}

static void
or_rows(uint64 *dst, const uint64 *src, uint32 lo, uint32 hi)
{
	for (uint32 w = lo / 64; w < (hi + 63) / 64; w++)
		dst[w] |= src[w];
}

/*
 * keep &= the elements of [lo, hi) that pass the comparisons of test k with the columns of their row, outer[c] the column of comparison c (idx: the row of each element; NULL: one value): each
 * conjunct, and of each disjunction one arm, a comparison of its group or a qual of its element
 */
static void
keep_cmps(SiftAggRowTests *t, int k, const SiftVec *ev, const SiftVec *const *outer, const uint32 *idx, uint32 lo, uint32 hi)
{
	const SiftAggXTest *xt = &t->x->test[k];
	int			g = 0;

	for (int c = 0; c < xt->ncmps; c++)
		if (xt->cmp[c].group == 0)
		{
			cmp_rows(t, &xt->cmp[c], &ev[xt->cmp[c].elem], outer[c], idx, lo, hi, t->arm);
			and_rows(t->keep, t->arm, lo, hi);
		}
	foreach_ptr(SiftAggElemEval, arms, t->ors[k])
	{
		g++;
		memset(t->any + lo / 64, 0, ((hi + 63) / 64 - lo / 64) * sizeof(uint64));
		if (arms != NULL)
			sift_agg_elem_eval(arms, ev, lo, hi, NULL, t->any);
		for (int c = 0; c < xt->ncmps; c++)
			if (xt->cmp[c].group == g)
			{
				cmp_rows(t, &xt->cmp[c], &ev[xt->cmp[c].elem], outer[c], idx, lo, hi, t->arm);
				or_rows(t->any, t->arm, lo, hi);
			}
		and_rows(t->keep, t->any, lo, hi);
	}
}

/* the row of the batch each element of the layout belongs to */
static void
parents_of(SiftAggRowTests *t, const SiftArrayLayout *lay)
{
	memset(t->par, 0, lay->offsets[0] * sizeof(uint32));
	for (uint32 p = 0; p < lay->n_parents; p++)
		for (uint32 e = lay->offsets[p]; e < lay->offsets[p + 1]; e++)
			t->par[e] = p;
}

static void
slice_vec(SiftVec *dst, const SiftVec *src, uint32 at, uint32 cnt)
{
	*dst = *src;
	if (dst->data != NULL)
		dst->data = (char *) dst->data + (Size) at * sift_gather_width(dst->type);
	if (dst->valid != NULL)
		dst->valid += at / 64;
	dst->len = (uint16) cnt;
}

static void
gather_star_col(const SiftStarDim *dim, int slot, const uint32 *match, uint32 cnt, SiftVecType ptype, Oid typid, int16 typlen, bool typbyval, void *pdata, uint64 *pvalid, SiftVec *out)
{
	*out = (SiftVec) {.data = pdata,.valid = pvalid,.len = (uint16) cnt,.all_valid = false,.dense = true,.type = ptype,.typid = typid,.typlen = typlen,.typbyval = typbyval};
	if (dim == NULL || (dim->nrows == 0 && dim->lazy == NULL) || match == NULL)
	{
		memset(pvalid, 0, SIFT_VEC_WORDS * sizeof(uint64));
		return;
	}
	if (ptype == SVEC_STRVIEW)
		sift_star_gather_str(dim, slot, match, (uint16) cnt, (SiftStrView *) pdata, pvalid);
	else if (ptype == SVEC_DATUM && dim->shape.pcls[slot] == SSC_STR)
		sift_star_gather_datum(dim, slot, match, (uint16) cnt, (uint64 *) pdata, pvalid);
	else
		sift_star_gather_bits(dim, slot, match, (uint16) cnt, (uint64 *) pdata, pvalid);
}

static void
probe_main_dims(SiftAggRowTests *t, DimTestRes *dr, const SiftVec *col, const uint32 *idx, uint32 cnt, const uint64 *mask, const SiftStarDim *mdims[])
{
	for (int md = 0; md < t->x->nmain; md++)
	{
		const SiftAggXDim *mxd = &t->x->dim[md];
		SiftStarProbe mpr = {.n = (uint16) cnt,.active = mask};
		SiftVec		mkv[SIFT_STAR_MAX_KEYS];

		mdims[md] = NULL;
		if (!((dr->need_main_dim >> md) & 1))
			continue;
		mdims[md] = sift_agg_star_dim(t->star, md);
		if (mdims[md] == NULL || (mdims[md]->nrows == 0 && mdims[md]->lazy == NULL))
			continue;
		for (int mk = 0; mk < mxd->nkeys; mk++)
		{
			SIFT_INVARIANT(t->main_key_slot[md][mk] >= 0, "main dim key slot is bound for test_dim probe");
			sift_vec_gather(&mkv[mk], dr->m_gvalid[md][mk], dr->m_gdata[md][mk], &col[t->main_key_slot[md][mk]], idx, cnt);
			mpr.key[mk] = &mkv[mk];
		}
		sift_star_probe(mdims[md], &mpr, dr->m_match[md]);
	}
}

static void
eval_dim_resid(SiftAggRowTests *t, int k, const SiftVec *ev, const SiftVec *col, const uint32 *par, uint32 row, uint32 lo, uint32 hi)
{
	DimTestRes *dr = t->dim_res[k];
	const SiftAggXTest *xt = &t->x->test[k];

	if (dr == NULL || xt->dim < 0)
		return;
	if (par == NULL)
		for (uint32 i = 0; i < Min(hi - lo, SIFT_VEC_LEN); i++)
			t->row_idx[i] = row;
	for (uint32 at = lo - lo % 64; at < hi; at += SIFT_VEC_LEN)
	{
		const uint32 cnt = Min(SIFT_VEC_LEN, hi - at);
		const uint32 words = (cnt + 63) / 64;
		const uint32 *idx = par != NULL ? par + at : t->row_idx;
		SiftBatchSel bs = {.n_raw = (uint16) cnt};
		SiftVec		kv[SIFT_STAR_MAX_KEYS];
		SiftVec		iv[SIFT_AGG_MAX_COLS];
		const SiftVec *in[SIFT_AGG_MAX_COLS];
		const SiftStarDim *mdims[SIFT_STAR_MAX_DIMS];
		uint64		any = 0, pass;

		for (uint32 w = 0; w < words; w++)
			bs.mask[w] = t->keep[at / 64 + w];
		if (at < lo)
			bs.mask[0] &= ~UINT64CONST(0) << (lo - at);
		if (cnt & 63)
			bs.mask[words - 1] &= (UINT64CONST(1) << (cnt & 63)) - 1;
		for (uint32 w = 0; w < words; w++)
			any |= bs.mask[w];
		if (any == 0)
			continue;
		if (dr->need_main_dim != 0)
			probe_main_dims(t, dr, col, idx, cnt, bs.mask, mdims);
		for (int li = 0; li < dr->nlookups; li++)
		{
			DimTestLookup *lk = &dr->lookups[li];
			const int	dim_idx = dr->xt_dim + li;
			const SiftAggXDim *xd = &t->x->dim[dim_idx];
			const SiftStarDim *dim = sift_agg_star_dim(t->star, dim_idx);

			if (dim != NULL && dim->nrows > 0)
			{
				SiftStarProbe pr = {.n = (uint16) cnt,.active = bs.mask};

				for (int c = 0; c < xd->nkeys; c++)
				{
					if (xd->kx[c] > 0)
					{
						SiftVec		kin_v[SIFT_AGG_MAX_COLS];
						const SiftVec *kin[SIFT_AGG_MAX_COLS];

						for (int j = 0; j < lk->kpg[c]->nin; j++)
						{
							const int	ri = lk->krcol[c][j];
							const SiftAggCol *rc = &t->x->rcol[ri];

							if (rc->src == SAGG_SRC_DIM)
							{
								const SiftStarDim *sd = rc->dim < t->x->nmain ? mdims[rc->dim] : sift_agg_star_dim(t->star, rc->dim);
								const uint32 *sm = rc->dim < t->x->nmain ? dr->m_match[rc->dim] : dr->lookups[rc->dim - dr->xt_dim].match;

								gather_star_col(sd, rc->slot, sm, cnt, lk->k_ptype[c][j],
												rc->typid, lk->k_typlen[c][j], lk->k_typbyval[c][j], lk->k_pdata[c][j], lk->k_pvalid[c][j], &kin_v[j]);
							}
							else if (rc->src == SAGG_SRC_ELEM)
								slice_vec(&kin_v[j], &ev[rc->slot], at, cnt);
							else
							{
								SIFT_INVARIANT(t->rcol_slot[ri] >= 0, "test_dim kexpr attribute slot is bound");
								sift_vec_gather(&kin_v[j], lk->k_gvalid[c][j], lk->k_gdata[c][j], &col[t->rcol_slot[ri]], idx, cnt);
							}
							kin[j] = &kin_v[j];
						}
						sift_agg_pgexpr_derive(lk->kpg[c], kin, &bs, &lk->kout[c]);
						pr.key[c] = &lk->kout[c].vec;
						continue;
					}
					if (xd->fsrc[c] == SAGG_SRC_ELEM)
						slice_vec(&kv[c], &ev[xd->fslot[c]], at, cnt);
					else if (xd->fsrc[c] == SAGG_SRC_DIM)
					{
						const int	fd = xd->fdim[c];
						const SiftStarDim *sd = fd < t->x->nmain ? mdims[fd] : sift_agg_star_dim(t->star, fd);
						const uint32 *sm = fd < t->x->nmain ? dr->m_match[fd] : dr->lookups[fd - dr->xt_dim].match;

						gather_star_col(sd, xd->fslot[c], sm, cnt, lk->key_ptype[c],
										xd->ftype[c], lk->key_typlen[c], lk->key_typbyval[c], lk->key_pdata[c], lk->key_pvalid[c], &kv[c]);
					}
					else
					{
						SIFT_INVARIANT(lk->key_attr_slot[c] >= 0 && lk->gdata[c] != NULL, "test_dim key attribute slot is bound");
						sift_vec_gather(&kv[c], lk->gvalid[c], lk->gdata[c], &col[lk->key_attr_slot[c]], idx, cnt);
					}
					pr.key[c] = &kv[c];
				}
				sift_star_probe(dim, &pr, lk->match);
				if (xd->mode == SAGG_J_INNER_EQUI)
				{
					any = 0;
					sift_star_apply(dim, lk->match, NULL, (uint16) cnt, bs.mask);
					for (uint32 w = 0; w < words; w++)
					{
						any |= bs.mask[w];
						t->keep[at / 64 + w] &= bs.mask[w];
					}
					if (any == 0)
						break;
				}
			}
			else if (xd->mode == SAGG_J_INNER_EQUI)
			{
				for (uint32 w = 0; w < words; w++)
					t->keep[at / 64 + w] &= ~bs.mask[w];
				any = 0;
				break;
			}
			else
				memset(lk->match, 0, cnt * sizeof(uint32));
		}
		if (any == 0)
			continue;
		for (int i = 0; i < dr->pg->nin; i++)
		{
			const SiftAggCol *c = &dr->col[i];

			if (c->src == SAGG_SRC_ELEM)
				slice_vec(&iv[i], &ev[c->slot], at, cnt);
			else if (c->src == SAGG_SRC_ATTR)
				sift_vec_gather(&iv[i], dr->gvalid[i], dr->gdata[i],
								&col[dr->res_attr_slot[i]], idx, cnt);
			else
			{
				const SiftStarDim *sd = c->dim < t->x->nmain ? mdims[c->dim] : sift_agg_star_dim(t->star, c->dim);
				const uint32 *sm = c->dim < t->x->nmain ? dr->m_match[c->dim] : dr->lookups[c->dim - dr->xt_dim].match;

				gather_star_col(sd, c->slot, sm, cnt, dr->ptype[i], c->typid, dr->typlen[i], dr->typbyval[i],
								dr->pdata[i], dr->pvalid[i], &iv[i]);
			}
			in[i] = &iv[i];
		}
		sift_agg_pgexpr_eval(dr->pg, in, &bs);
		for (uint32 w = 0; w < words; w++)
		{
			pass = 0;
			for (uint64 bits = bs.mask[w]; bits != 0; bits &= bits - 1)
			{
				const uint32 bit = (uint32) __builtin_ctzll(bits);
				const uint32 r = w * 64 + bit;

				if (!dr->pg->isnull[r] && DatumGetBool(dr->pg->vals[r]))
					pass |= UINT64CONST(1) << bit;
			}
			t->keep[at / 64 + w] &= ~bs.mask[w] | pass;
		}
	}
}

void
sift_agg_row_tests_eval_mask(SiftAggRowTests *t, const SiftAggStreamIn *in, const SiftVec *col, const int *outer, const uint64 *rows, uint32 test_mask,
							 uint64 yes[][SIFT_VEC_WORDS], uint64 known[][SIFT_VEC_WORDS])
{
	int			par_of = -1;

	for (int k = 0; k < t->x->ntests; k++)
	{
		const SiftAggXTest *xt;
		const SiftAggStreamIn *st;
		uint32		base;
		uint32		offsets[SIFT_VEC_LEN + 1];
		SiftArrayLayout lay;
		SiftVec		ev[SIFT_AGG_XELEM_COLS];
		const SiftVec *cols[SIFT_AGG_XCMPS];
		uint32		lo,
					hi;

		if (!((test_mask >> k) & 1))
			continue;
		xt = &t->x->test[k];
		st = &in[xt->stream];
		base = st->lay->offsets[0] & ~(uint32) 63;
		lay = *st->lay;

		for (uint32 p = 0; p <= lay.n_parents; p++)
			offsets[p] = lay.offsets[p] - base;
		lay.offsets = offsets;
		lo = offsets[0];
		hi = offsets[lay.n_parents];
		if (lo == hi)
		{
			sift_unnest_any(&lay, NULL, rows, st->doc_valid, yes[k], known[k]);
			continue;
		}
		reserve(t, hi);
		for (int e = 0; e < sift_agg_ext_stream(t->x, xt->stream)->ncols; e++)
		{
			ev[e] = st->ev[e];
			if (ev[e].data != NULL)
				ev[e].data = (char *) ev[e].data + (Size) base * sift_gather_width(ev[e].type);
			if (ev[e].valid != NULL)
				ev[e].valid += base / 64;
		}
		if ((xt->ncmps > 0 || xt->dim >= 0) && par_of != xt->stream)
			parents_of(t, &lay);
		if (xt->ncmps > 0 || xt->dim >= 0)
			par_of = xt->stream;
		for (int c = 0; c < xt->ncmps; c++)
			cols[c] = &col[outer[k * SIFT_AGG_XCMPS + c]];
		for (int i = 0; i < t->nparts[k]; i++)
		{
			keep_quals(t, k, i, ev, lo, hi);
			keep_cmps(t, k, ev, cols, t->par, lo, hi);
			eval_dim_resid(t, k, ev, col, t->par, 0, lo, hi);
			sift_unnest_any(&lay, t->keep, i == 0 ? rows : t->prior, st->doc_valid, yes[k], i == 0 ? known[k] : t->scratch);
			memcpy(t->prior, yes[k], sizeof(t->prior));
		}
	}
}

void
sift_agg_row_tests_eval(SiftAggRowTests *t, const SiftAggStreamIn *in, const SiftVec *col, const int *outer, const uint64 *rows, uint64 yes[][SIFT_VEC_WORDS], uint64 known[][SIFT_VEC_WORDS])
{
	sift_agg_row_tests_eval_mask(t, in, col, outer, rows, ~UINT32_C(0), yes, known);
}

bool
sift_agg_row_test_one(SiftAggRowTests *t, int k, const SiftVec *ev, uint32 nel, const SiftVec *outer, const SiftVec *col, uint32 row, ErrorData *const *late, ErrorData **err)
{
	const SiftAggXTest *xt = &t->x->test[k];

	const SiftVec *cols[SIFT_AGG_XCMPS];

	reserve(t, nel);
	for (int c = 0; c < xt->ncmps; c++)
		cols[c] = &outer[c];
	for (int i = 0; i < t->nparts[k]; i++)
	{
		bool		found = false;

		keep_quals(t, k, i, ev, 0, nel);
		keep_cmps(t, k, ev, cols, NULL, 0, nel);
		eval_dim_resid(t, k, ev, col, NULL, row, 0, nel);
		for (uint32 e = 0; !found && e < nel; e++)
		{
			found = (t->keep[e / 64] >> (e % 64)) & 1;
			if (!found && late != NULL && late[e] != NULL)
			{
				if (err != NULL)
					return (*err = late[e]), false;
				sift_error_throw(late[e]);
			}
		}
		if (!found)
			return false;
	}
	return true;
}

/* conjunct q of the WHERE keeps the rows test k is true of: flag = true */
static bool
flag_required(const Node *q, int k)
{
	const OpExpr *o = (const OpExpr *) q;
	const Var  *v;
	const Const *c;

	if (!IsA(q, OpExpr) || o->opno != BooleanEqualOperator)
		return false;
	v = linitial(o->args);
	c = lsecond(o->args);
	return IsA(v, Var) && v->varattno == SIFT_AGG_XFLAG_VATT + k && IsA(c, Const) && !c->constisnull && DatumGetBool(c->constvalue);
}

/* every row the statement keeps passes test k */
static bool
test_required(const SiftAggExt *x, int k)
{
	if (x->test[k].need == 1)
		return true;
	foreach_ptr(Node, q, x->where)
		if (flag_required(q, k))
			return true;
	return false;
}

/* q is `element column = constant` the scan decides */
static bool
elem_equality(const Node *q)
{
	const OpExpr *o = (const OpExpr *) q;
	const Var  *v;
	const Const *c;

	if (!IsA(q, OpExpr) || list_length(o->args) != 2)
		return false;
	v = linitial(o->args);
	c = lsecond(o->args);
	return IsA(v, Var) && v->varattno >= SIFT_AGG_ELEM_VATT && v->varattno < SIFT_AGG_ELEM_VATT + SIFT_AGG_XELEM_COLS && IsA(c, Const) && !c->constisnull &&
		o->opno < FirstNormalObjectId && op_mergejoinable(o->opno, v->vartype);
}

/* the equalities that lead the quals of a part, before any PostgreSQL evaluates: those decide an element before an error of a later qual can be raised */
static List *
part_equalities(const List *quals, List *eqs)
{
	foreach_ptr(Node, q, quals)
	{
		if (IsA(q, List))
			break;
		if (elem_equality(q))
			eqs = lappend(eqs, q);
	}
	return eqs;
}

List *
sift_agg_ext_required_elems(const SiftAggExt *x, int s, bool *calls)
{
	List	   *eqs = NIL;
	int			k = 0;

	*calls = false;
	if (s == 0 && !x->elem.left && x->elem_where != NIL)
	{
		eqs = part_equalities(x->elem_where, eqs);
		*calls = eqs != NIL;
	}
	foreach_ptr(List, tq, x->test_quals)
	{
		const int	n = list_length(eqs);

		if (x->test[k].stream == s && test_required(x, k))
			foreach_ptr(List, quals, (List *) linitial(tq))
				eqs = part_equalities(quals, eqs);
		*calls |= list_length(eqs) > n && lsecond(tq) == NIL;
		k++;
	}
	return eqs;
}

bool
sift_agg_elem_leaf_pred(const SiftAggXElem *el, const OpExpr *eq, SiftColPred *p, SiftColValue *v)
{
	const int	c = ((const Var *) linitial(eq->args))->varattno - SIFT_AGG_ELEM_VATT;

	return el->image == 0 && !el->col_kind[c] && el->col_leaf[c] >= 0 && sift_col_eq_pred(el->col_leaf[c], eq, p, v);
}
