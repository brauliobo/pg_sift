/*
 * col/source_fold.c - the aggregate scan over the batches of a SiftAggSource: the columns the keys, aggregates, derived values, FILTER clauses and quals of the statement read are asked of the source as
 * vectors of the classes the groups take (an integer of any width as SVEC_I64, a float as SVEC_F64, a text as SVEC_STRVIEW), and each batch is narrowed by the quals no scan key says, derived, binned and
 * folded into the groups (or the pipe of a star join, or the emit of a participant of a parallel run). The rows a batch holds are those the source's own visibility and quals leave.
 */
/* check-memory: allow-allocs every array here follows the columns of one statement, not the rows of the relation */
#include "postgres.h"

#include "access/skey.h"
#include "catalog/pg_opfamily_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "port/pg_bitutils.h"
#include "utils/array.h"
#include "utils/lsyscache.h"

#include "agg/engine.h"
#include "agg/qual/bqual.h"
#include "agg/win/datebin_pg.h"
#include "agg/expr/num.h"
#include "agg/expr/str.h"
#include "agg/filter/eval.h"
#include "agg/filter/pg.h"
#include "agg/fuse/fuse.h"
#include "agg/expr/pg.h"
#include "agg/pipe.h"
#include "agg/scope/scope.h"
#include "agg/star/run.h"
#include "agg/text_qual.h"
#include "agg/vexpr.h"
#include "col/am.h"
#include "col/am/preds.h"
#include "col/source_fold.h"
#include "core/errctx.h"
#include "core/memtrack.h"
#include "core/popcount.h"
#include "nodes/pathnodes.h"

typedef struct FoldCol
{
	int			attno;
	int			jmember;
	SiftAggClass cls;
	bool		nan_ok;			/* a numeric whose every use is the argument of an aggregate that folds a NaN */
	int			slot;			/* of the source's input */
	int			vatt;			/* the attribute the clauses read it by (sift_agg_col_input_attno) */
	uint64		gates;			/* bit f - 1: an aggregate with FILTER clause f takes the column (SiftAggCall.fclause) */
	bool		ungated;		/* something else reads it on every row the batch quals keep: a key, an aggregate with no FILTER, a clause, a derivation */
} FoldCol;

typedef struct FoldBin
{
	int			key;
	bool		month;
	SiftDateBin bin;
	const SiftVec *src;
	int64	   *out;
	SiftVec		vec;
} FoldBin;

typedef struct FoldDerived
{
	const SiftAggDerive *d;
	const SiftVec *src;
	SiftVec    *cond[SIFT_AGG_MAX_CASE];
	const struct FoldDerived *prefix;
	SiftAggPgExpr *pg;
	const SiftVec *pgin[SIFT_AGG_MAX_COLS];
	SiftVxOut	out;
} FoldDerived;

struct SiftSrcFold
{
	SiftSrcFoldArgs a;
	MemoryContext cx;
	SiftAggInput in;
	SiftAggVexpr *quals;
	List	   *residual;		/* the clauses of a.quals the source does not compile: a batch qual of the fold decides them */
	int			nfold;
	FoldCol		col[SIFT_AGG_MAX_COLS];
	SiftVec		vec[SIFT_AGG_MAX_COLS];
	const SiftVec *scope_member;
	SiftVec   **keyvec;
	SiftVec   **argvec;
	SiftVec   **fact;
	int			nbins;
	FoldBin	   *bins;
	int			nderived;
	FoldDerived *derived;
	List	   *clauses;		/* of bq */
	SiftAggBq   *bq;
	SiftAggBq   *bq_uncast;		/* those of them that convert no value of a key that can raise: the rows PostgreSQL keeps before the cast of the others runs (NULL: none) */
	SiftClause *gate_clause;	/* the FILTER clauses of the statement when a column that can raise is read under them only: a row raises when one of its gates keeps it (NULL: none) */
	SiftAggPipe *pipe;
	SiftBatchSel bs;
	const uint64 *tag;			/* the heap addresses of the rows of the batch being folded */
	SiftVec		tidvec;			/* the tags as the last slot of the pipe, which the pairs of a join carry to the best rows (a.rows) */
	SiftAggSource *src;			/* the source of the run: it raises the errors of the rows of its raises */
	SiftAggGranCounts seen;		/* what src counted by the end of its previous run */
	bool		raising;		/* a row raises: raise_tag names the first in the order of the heap, raise_col the column whose cast PostgreSQL meets first in it */
	uint64		raise_tag;
	int			raise_col;
	bool		raise_where;	/* that cast is one of a batch qual */
	bool		count_only;
	SiftAggGroup *into;			/* the group the emit of a parallel morsel folds the batches into (NULL: none) */
};

static FoldCol *
col_gate(FoldCol *c, int gate)
{
	c->gates |= gate > 0 ? UINT64CONST(1) << (gate - 1) : 0;
	c->ungated |= gate == 0;
	return c;
}

/* gate: the FILTER clause (SiftAggCall.fclause) of the aggregate that takes the column, 0 for any other read */
static FoldCol *
col_for(SiftSrcFold *f, SiftAggCol c, bool takes_nan, int gate)
{
	SiftAggClass cls;
	int			attno;

	if (c.derive > 0)
		c = f->a.spec->derive[c.derive - 1].src;
	cls = sift_agg_col_class(&c);
	attno = sift_agg_col_batch_attno(&c);
	SIFT_INVARIANT((c.attno > 0 || c.attno == SIFT_AGG_SCORE_ATTNO || sift_agg_attno_found(c.attno) >= 0) && cls != SAGG_C_NONE, "column %d of relation %s is not one the source fold reads", c.attno, sift_rel_label(f->a.spec->relid));
	for (int i = 0; i < f->nfold; i++)
		if (f->col[i].attno == attno && f->col[i].jmember == c.jmember && f->col[i].cls == cls && f->in.col[f->col[i].slot].jsonb_cast == c.jsonb_cast)
		{
			f->col[i].nan_ok &= takes_nan;
			return col_gate(&f->col[i], gate);
		}
	SIFT_INVARIANT(f->nfold < SIFT_AGG_MAX_COLS, "the aggregate scan of %s reads more columns than a batch holds", sift_rel_label(f->a.spec->relid));
	f->col[f->nfold] = (FoldCol) {.attno = attno,.jmember = c.jmember,.cls = cls,.nan_ok = takes_nan,.slot = f->in.ncols,.vatt = sift_agg_col_input_attno(&c)};
	f->in.col[f->in.ncols++] = (SiftAggInCol) {.attno = attno,.typid = c.typid,.scale = c.scale,.path = c.jmember > 0 ? sift_agg_member_path(f->a.spec, c.jmember) : NIL,
		.type = cls == SAGG_C_F64 ? SVEC_F64 : cls == SAGG_C_TEXT ? SVEC_STRVIEW : cls == SAGG_C_DATUM ? SVEC_DATUM : SVEC_I64,.jsonb_cast = c.jsonb_cast};
	return col_gate(&f->col[f->nfold++], gate);
}

static bool
sourceless(const SiftSrcFold *f, const SiftAggCol *c)
{
	return c->derive > 0 && sift_agg_pgexpr_sourceless(f->a.spec, &f->a.spec->derive[c->derive - 1]);
}

static SiftVec *
vec_for(SiftSrcFold *f, SiftAggCol c, bool takes_nan)
{
	return &f->vec[col_for(f, c, takes_nan, 0)->slot];
}

static int
slot_of(SiftSrcFold *f, const SiftAggCol *c, bool takes_nan)
{
	if (c->derive > 0)
		return f->in.ncols + c->derive - 1;
	return c->src == SAGG_SRC_DIM ? sift_agg_pipe_dim_slot(f->pipe, c->dim, c->slot) : col_for(f, *c, takes_nan, 0)->slot;
}

static void
setup_pipe(SiftSrcFold *f)
{
	const SiftAggSpec *spec = f->a.spec;
	const SiftAggExt *x = spec->ext;
	const int	nbin = f->in.ncols + f->nderived;
	const int	nfact = nbin + f->nbins + (f->a.rows != NULL);
	SiftVecType *type = palloc(Max(nfact, 1) * sizeof(SiftVecType));
	SiftAggCol	flag;

	for (int i = 0; i < f->in.ncols; i++)
		type[i] = f->in.col[i].type;
	for (int k = 0; k < f->nderived; k++)
		type[f->in.ncols + k] = sift_agg_derive_vec_type(spec, f->derived[k].d);
	for (int b = 0; b < f->nbins; b++)
		type[nbin + b] = SVEC_I64;
	if (f->a.rows != NULL)
	{
		type[nfact - 1] = SVEC_I64;
		f->tidvec = (SiftVec) {.type = SVEC_I64,.all_valid = true,.dense = true,
			.data = MemoryContextAllocAligned(f->cx, SIFT_VEC_LEN * sizeof(uint64) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0)};
	}
	f->pipe = sift_agg_pipe_new(f->cx, spec, f->a.group, f->a.rows, nfact, type);
	sift_agg_pipe_take_emit(f->pipe, &f->a.emit, &f->a.emit_arg);
	sift_agg_star_attach(f->a.star, f->pipe);
	for (int d = 0; d < x->ndims; d++)
		for (int k = 0; k < x->dim[d].nkeys; k++)
			if (sift_agg_xdim_key_is_col(&x->dim[d], k))
			{
				const SiftAggCol key = sift_agg_xdim_key_col(&x->dim[d], k);

				f->pipe->fslot[d][k] = slot_of(f, &key, false);
			}
	for (int d = 0; d < x->ndims; d++)
		f->pipe->found_slot[d] = sift_agg_star_found_col(f->a.star, d, &flag) ? slot_of(f, &flag, false) : -1;
	for (int i = 0; i < x->nrcol; i++)
		f->pipe->rslot[i] = slot_of(f, &x->rcol[i], false);
	for (int i = 0; i < spec->nkeys; i++)
		f->pipe->key_slot[i] = slot_of(f, &spec->key[i], sift_agg_key_takes_nan(spec, i));
	for (int b = 0; b < f->nbins; b++)
		f->pipe->key_slot[f->bins[b].key] = nbin + b;
	for (int v = 0; v < sift_agg_spec_nvec(spec); v++)
		f->pipe->arg_slot[v] = sift_agg_vec_col(spec, v) == NULL ? -1 : slot_of(f, sift_agg_vec_col(spec, v), sift_agg_vec_takes_nan(spec, v));
	f->fact = palloc(Max(nfact, 1) * sizeof(SiftVec *));
	for (int i = 0; i < f->in.ncols; i++)
		f->fact[i] = &f->vec[i];
	for (int k = 0; k < f->nderived; k++)
		f->fact[f->in.ncols + k] = &f->derived[k].out.vec;
	for (int b = 0; b < f->nbins; b++)
		f->fact[nbin + b] = &f->bins[b].vec;
	if (f->a.rows != NULL)
		f->fact[nfact - 1] = &f->tidvec;
}

/* the heap addresses of the n rows of the batch, as the slot of the pipe the pairs of a join carry to the best rows */
static void
fill_tids(SiftSrcFold *f, uint16 n)
{
	memcpy(f->tidvec.data, f->tag, n * sizeof(uint64));
	f->tidvec.len = n;
}

static void
setup_derived(SiftSrcFold *f)
{
	const SiftAggSpec *spec = f->a.spec;

	f->derived = palloc0(Max(spec->nderive, 1) * sizeof(FoldDerived));
	for (int k = 0; k < spec->nderive; k++)
	{
		FoldDerived *dv = &f->derived[f->nderived++];

		dv->d = &spec->derive[k];
		for (int j = 0; j < k && dv->prefix == NULL; j++)
			if (sift_vn_prefix_of(&spec->derive[j], dv->d))
				dv->prefix = &f->derived[j];
		if (!sift_agg_pgexpr_sourceless(spec, dv->d))
			dv->src = vec_for(f, dv->d->src, dv->d->kind == SVD_PG_EXPR || sift_vn_carries_nan(dv->d));
		for (int i = 0; i < dv->d->ncond; i++)
			dv->cond[i] = vec_for(f, dv->d->cond[i], sift_vn_carries_nan(dv->d));
		sift_vx_out_init(&dv->out, f->cx);
	}
	for (int i = 0; i < spec->nkeys; i++)
		if (spec->key[i].derive > 0)
			f->keyvec[i] = &f->derived[spec->key[i].derive - 1].out.vec;
	for (int j = 0; j < spec->naggs; j++)
		if (spec->agg[j].arg.derive > 0)
			f->argvec[j] = &f->derived[spec->agg[j].arg.derive - 1].out.vec;
	for (int i = 0; i < spec->nfcols; i++)
		if (spec->fcol[i].derive > 0)
			f->argvec[sift_agg_spec_fvec(spec) + i] = &f->derived[spec->fcol[i].derive - 1].out.vec;
}

static void
setup_bins(SiftSrcFold *f)
{
	const SiftAggSpec *spec = f->a.spec;

	f->bins = palloc0(Max(spec->nbins, 1) * sizeof(FoldBin));
	for (int b = 0; b < spec->nbins; b++)
	{
		FoldBin    *bn = &f->bins[f->nbins++];

		bn->key = spec->bin[b].key;
		bn->month = spec->bin[b].stride_us == SIFT_DATEBIN_MONTH;
		bn->bin = (SiftDateBin) {.stride_us = spec->bin[b].stride_us,.origin = spec->bin[b].origin,.stride_status = spec->bin[b].status};
		bn->src = f->keyvec[bn->key];
		bn->out = MemoryContextAllocAligned(f->cx, SIFT_VEC_LEN * sizeof(int64) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
		f->keyvec[bn->key] = &bn->vec;
	}
}

static const SiftVec *
bq_col(void *arg, const SiftAggInCol *c)
{
	const SiftSrcFold *f = arg;
	const SiftAggCol col = sift_agg_vatt_is_json(c->attno) ? sift_agg_spec_vatt_col(f->a.spec, c->attno, c->typid, c->scale) :
		(SiftAggCol) {.attno = c->attno,.typid = c->typid,.scale = c->scale};

	return vec_for(arg, col, false);
}

/* a column that can raise and that only the aggregates of some FILTER clauses take */
static bool
only_gated(const FoldCol *c)
{
	return c->gates != 0 && !c->ungated && sift_agg_vatt_raises(c->vatt);
}

static void
setup_gates(SiftSrcFold *f)
{
	const SiftAggSpec *spec = f->a.spec;
	bool		any = false;

	for (int i = 0; i < f->nfold; i++)
		any |= only_gated(&f->col[i]);
	if (!any)
		return;
	f->gate_clause = palloc(sizeof(SiftClause) * spec->nfilters);
	for (int g = 0; g < spec->nfilters; g++)
		if (!sift_agg_clause_bind(f->cx, list_nth(spec->filter, g), spec, &f->gate_clause[g]))
			SIFT_INVARIANT(false, "the FILTER clause %d of the aggregate scan of %s is not compiled", g, sift_rel_label(spec->relid));
}

static bool
reads_raising(Node *n, void *context)
{
	return n != NULL && ((IsA(n, Var) && sift_agg_vatt_raises(((const Var *) n)->varattno)) || expression_tree_walker(n, reads_raising, context));
}

static void
setup_bq(SiftSrcFold *f)
{
	SiftAggInput in;
	List	   *uncast = NIL;

	f->clauses = list_concat_copy(f->a.spec->vqual, f->residual);
	if (f->clauses == NIL)
		return;
	if (f->a.is_table)
		sift_agg_input_init_table(&in, f->a.host);
	else
		sift_agg_input_init_rel(&in, f->a.host);
	f->bq = sift_agg_bq_open(f->cx, f->clauses, &in, bq_col, f, f->a.spec->exec);
	foreach_ptr(Node, q, f->clauses)
		if (!reads_raising(q, NULL))
			uncast = lappend(uncast, q);
	if (uncast != NIL && list_length(uncast) < list_length(f->clauses))
		f->bq_uncast = sift_agg_bq_open(f->cx, uncast, &in, bq_col, f, f->a.spec->exec);
}

static void
setup_pgexprs(SiftSrcFold *f)
{
	for (int k = 0; k < f->nderived; k++)
		if (f->derived[k].d->kind == SVD_PG_EXPR)
			f->derived[k].pg = sift_agg_pgexpr_bind(f->cx, f->a.spec, f->derived[k].d, bq_col, f, f->derived[k].pgin);
}

/* Whether the source compiles the clause over the columns of the input: the others are the fold's to decide on the decoded batch */
static bool
source_decides(MemoryContext cx, const SiftSrcFold *f, Node *clause)
{
	SiftAggInput scratch = f->in;
	SiftAggVexpr probe;
	SiftTextQual tq;
	const Var  *col;
	MemoryContext trial = AllocSetContextCreate(cx, "sift source fold trial", ALLOCSET_SMALL_SIZES);
	MemoryContext old = MemoryContextSwitchTo(trial);
	/* Keep simple text quals (=, <>, LIKE, NOT LIKE) on the bqual/text_pass path so Format 1 dictionary lookup and trigram signatures run without parsing the dictionary. */
	const bool	ok = !sift_text_qual_of(clause, 1, &tq, &col) &&
		sift_agg_vexpr_quals(trial, list_make1(clause), 1, f->a.estate != NULL ? f->a.estate->es_param_list_info : NULL, &scratch, &probe);

	MemoryContextSwitchTo(old);
	MemoryContextDelete(trial);
	return ok;
}

/* The ranges of the OR quals the fold tests, and of its equalities of a periodic calendar step: the source leaves unread the units outside all the ranges of one */
static void
setup_ranges(SiftSrcFold *f)
{
	foreach_ptr(Node, clause, f->a.spec->vqual)
	{
		SiftAggRangeSet set;

		if (!sift_agg_ranges_of(f->cx, clause, 1, f->a.estate != NULL ? f->a.estate->es_param_list_info : NULL, &f->in, &set))
			continue;
		if (f->quals == NULL)
			f->quals = palloc0(sizeof(SiftAggVexpr));
		if (f->quals->nsets == SIFT_AGG_MAX_SETS)
			return;
		f->quals->set[f->quals->nsets++] = set;
		f->a.stats->src_filters += set.periodic;
	}
}

static void
setup_quals(SiftSrcFold *f)
{
	List	   *source = NIL;

	if (f->a.is_table)
		sift_agg_input_init_table(&f->in, f->a.host);
	else
		sift_agg_input_init_rel(&f->in, f->a.host);
	if (f->a.estate != NULL)
		sift_agg_input_bind(&f->in, f->a.estate);
	foreach_ptr(Node, clause, f->a.quals)
		if (source_decides(f->cx, f, clause))
			source = lappend(source, clause);
		else
			f->residual = lappend(f->residual, clause);
	if (source != NIL)
	{
		f->quals = palloc0(sizeof(SiftAggVexpr));
		if (!sift_agg_vexpr_quals(f->cx, source, 1, f->a.estate != NULL ? f->a.estate->es_param_list_info : NULL, &f->in, f->quals))
			SIFT_INVARIANT(false, "the quals of the aggregate scan of %s compiled when each was tried alone", sift_rel_label(f->a.spec->relid));
	}
	setup_ranges(f);
}

SiftSrcFold *
sift_srcfold_new(const SiftSrcFoldArgs *a, MemoryContext cx)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftSrcFold *f = sift_palloc0_aligned(SiftSrcFold, 1);
	const SiftAggSpec *spec = a->spec;
	const int	nvec = sift_agg_spec_nvec(spec);
	SiftAggCol	flag;

	f->a = *a;
	f->cx = cx;
	setup_quals(f);
	f->count_only = spec->scope_weights == NULL && a->emit == NULL && spec->rows == false && spec->ext == NULL && spec->vqual == NIL && f->residual == NIL && sift_agg_spec_count_only(spec);
	f->keyvec = palloc0(Max(spec->nkeys, 1) * sizeof(SiftVec *));
	f->argvec = palloc0(Max(nvec, 1) * sizeof(SiftVec *));
	if (!f->count_only)
	{
		for (int i = 0; i < spec->nkeys; i++)
			if (spec->key[i].src != SAGG_SRC_DIM && !sourceless(f, &spec->key[i]))
				f->keyvec[i] = vec_for(f, spec->key[i], sift_agg_key_takes_nan(spec, i));
		for (int v = 0; v < nvec; v++)
		{
			const SiftAggCol *c = sift_agg_vec_col(spec, v);

			if (c != NULL && c->src != SAGG_SRC_DIM && !sourceless(f, c))
				f->argvec[v] = &f->vec[col_for(f, *c, sift_agg_vec_takes_nan(spec, v), sift_agg_vec_fclause(spec, v))->slot];
		}
		for (int d = 0; spec->ext != NULL && d < spec->ext->ndims; d++)
			for (int k = 0; k < spec->ext->dim[d].nkeys; k++)
				if (sift_agg_xdim_key_is_col(&spec->ext->dim[d], k) && spec->ext->dim[d].fsrc[k] == SAGG_SRC_ATTR)
					col_for(f, sift_agg_xdim_key_col(&spec->ext->dim[d], k), false, 0);
		for (int d = 0; spec->ext != NULL && d < spec->ext->ndims; d++)
			if (sift_agg_star_found_col(a->star, d, &flag))
				col_for(f, flag, false, 0);
		for (int i = 0; spec->ext != NULL && i < spec->ext->nrcol; i++)
			if (spec->ext->rcol[i].src == SAGG_SRC_ATTR && spec->ext->rcol[i].derive == 0)
				col_for(f, spec->ext->rcol[i], false, 0);
		if (spec->scope_weights != NULL)
			f->scope_member = vec_for(f, spec->scope_weights->col, false);
		setup_derived(f);
		setup_bq(f);
		setup_pgexprs(f);
		setup_bins(f);
		if (sift_agg_ext_piped(spec->ext))
			setup_pipe(f);
		setup_gates(f);
	}
	for (int i = 0; i < f->in.ncols; i++)
	{
		f->vec[i].type = f->in.col[i].type;
		SIFT_INVARIANT(f->in.col[i].path == NIL || f->residual == NIL, "a member of a document of %s is read for rows a qual of the fold leaves out", sift_rel_label(f->a.spec->relid));
	}
	MemoryContextSwitchTo(old);
	return f;
}

/* A NaN that no aggregate folds (a count of the distinct values, an argument of sift.arg_max) is not left out as a NULL would be: the statement is refused */
static void
refuse_nan(const FoldCol *c, const SiftVec *v, const SiftBatchSel *bs)
{
	if (v->nan == NULL || c->nan_ok)
		return;
	for (int w = 0; w < (bs->n_raw + 63) / 64; w++)
		if ((v->nan[w] & bs->mask[w]) != 0)
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a numeric NaN cannot be used by this aggregate on the stored values"),
							errhint("Run the statement with sift.enable_agg = off.")));
}

static void
batch_rows(SiftSrcFold *f, const SiftAggBatch *b)
{
	SiftBatchSel *bs = &f->bs;
	const int	words = (b->n + 63) / 64;

	memset(bs->mask, 0, sizeof(bs->mask));
	for (int w = 0; w < words; w++)
		bs->mask[w] = b->mask != NULL ? b->mask[w] : ~UINT64CONST(0);
	if (b->n & 63)
		bs->mask[words - 1] &= (UINT64CONST(1) << (b->n & 63)) - 1;
	bs->n_raw = b->n;
	bs->n_active = 0;
	for (int w = 0; w < words; w++)
		bs->n_active += pg_popcount64(bs->mask[w]);
	bs->all_active = bs->n_active == b->n;
	bs->has_sel = false;
}

static void
take_gate(SiftSrcFold *f)
{
	SiftBatchSel *bs = &f->bs;
	uint64		allowed[SIFT_VEC_WORDS];

	sift_clause_eval(f->a.gate, f->argvec + sift_agg_spec_fvec(f->a.spec), bs->n_raw, NULL, allowed);
	bs->n_active = 0;
	for (int w = 0; w < SIFT_VEC_WORDS; w++)
		bs->n_active += pg_popcount64(bs->mask[w] &= allowed[w]);
	bs->all_active = bs->n_active == bs->n_raw;
}

static void
derive_rows(void *arg, int k, const SiftBatchSel *bs)
{
	SiftSrcFold *f = arg;
	const FoldDerived *dv = &f->derived[k];

	if (dv->d->kind == SVD_PG_EXPR)
		sift_agg_pgexpr_derive(dv->pg, dv->pgin, bs, &f->derived[k].out);
	else if (dv->d->kind == SVD_NUM_EXPR)
		sift_vn_derive(dv->d, dv->cond, dv->prefix ? &dv->prefix->out.vec : NULL, dv->prefix ? dv->prefix->d->ncond : 0, bs, &f->derived[k].out);
	else
		sift_vx_derive(dv->d, dv->src, dv->cond, bs, &f->derived[k].out);
}

static void
derive_columns(SiftSrcFold *f)
{
	SiftAggGroup *g = f->pipe != NULL ? NULL : f->a.emit == NULL ? f->a.group : f->into;

	sift_agg_derive_batch(g, f->nderived, &f->bs, f->argvec, derive_rows, f);
	if (f->a.spec->affine)
		sift_vx_affine_check(f->a.spec, f->keyvec[0], &f->bs);
}

static bool
reads_vatt(Node *n, void *vatt)
{
	return n != NULL && ((IsA(n, Var) && ((const Var *) n)->varattno == *(const int *) vatt) || expression_tree_walker(n, reads_vatt, vatt));
}

/* Where PostgreSQL casts the value of a column of the input: the rows it does it for */
typedef enum FoldRaise
{
	FR_WHERE,					/* a batch qual casts it: the rows the quals PostgreSQL tests before it keep */
	FR_READ,					/* a read of the row: the rows every qual keeps */
	FR_GATED					/* a read only aggregates with a FILTER make: the rows one of their clauses keeps */
} FoldRaise;

/* the column of the fold at slot of the input, NULL: one the quals of the source read */
static const FoldCol *
fold_col(const SiftSrcFold *f, int slot)
{
	for (int i = 0; i < f->nfold; i++)
		if (f->col[i].slot == slot)
			return &f->col[i];
	return NULL;
}

static FoldRaise
raise_kind(const SiftSrcFold *f, int slot)
{
	const FoldCol *c = fold_col(f, slot);

	if (c == NULL)
		return FR_READ;
	if (f->bq != NULL && (c->jmember > 0 || !f->in.col[slot].jsonb_cast) && reads_vatt((Node *) f->clauses, (void *) &c->vatt))
		return FR_WHERE;
	return only_gated(c) ? FR_GATED : FR_READ;
}

/* Column slot raises at row r: PostgreSQL's scan of the heap meets the row of the least address first, and in it the cast of a batch qual first */
static void
note_raise(SiftSrcFold *f, int slot, int r, bool where)
{
	const uint64 tag = f->tag[r];

	if (f->raising && (tag > f->raise_tag || (tag == f->raise_tag && (f->raise_where || !where))))
		return;
	f->raising = true;
	f->raise_tag = tag;
	f->raise_col = slot;
	f->raise_where = where;
}

/* the rows of the batch one of the FILTER clauses of gates keeps, in out */
static const uint64 *
gate_rows(SiftSrcFold *f, uint64 gates, uint64 *out)
{
	uint64		bits[SIFT_VEC_WORDS];

	memset(out, 0, sizeof(uint64) * SIFT_VEC_WORDS);
	for (; gates != 0; gates &= gates - 1)
	{
		memset(bits, 0, sizeof(bits));
		sift_clause_eval(&f->gate_clause[pg_rightmost_one_pos64(gates)], f->argvec + sift_agg_spec_fvec(f->a.spec), f->bs.n_raw, NULL, bits);
		for (int w = 0; w < SIFT_VEC_WORDS; w++)
			out[w] |= bits[w] & f->bs.mask[w];
	}
	return out;
}

/*
 * The rows whose value of a column of the kind the cast raises for (SiftAggBatch.raises) among the rows PostgreSQL casts it for (rows; of a gated column, those its FILTER clauses keep).
 * The batches of a source are not in the order of the heap, so the fold raises once every batch is read; until then the rows leave the batch
 */
static void
take_raises(SiftSrcFold *f, const uint64 *const *raises, FoldRaise kind, const uint64 *rows)
{
	SiftBatchSel *bs = &f->bs;
	uint64		hit[SIFT_VEC_WORDS] = {0},
				gated[SIFT_VEC_WORDS];
	uint32		left = 0;

	for (int i = 0; i < f->in.ncols; i++)
	{
		const uint64 *cast;

		if (raises[i] == NULL || raise_kind(f, i) != kind)
			continue;
		cast = kind == FR_GATED ? gate_rows(f, fold_col(f, i)->gates, gated) : rows;
		for (int w = 0; w < (bs->n_raw + 63) / 64; w++)
			for (uint64 bits = cast[w] & raises[i][w]; bits != 0; bits &= bits - 1)
			{
				note_raise(f, i, w * 64 + pg_rightmost_one_pos64(bits), kind == FR_WHERE);
				hit[w] |= bits & -bits;
			}
	}
	for (int w = 0; w < (bs->n_raw + 63) / 64; w++)
		left += sift_pc64(bs->mask[w] &= ~hit[w]);
	bs->all_active &= left == bs->n_active;
	bs->n_active = (uint16) left;
}

/* The casts of the batch quals, for the rows the quals that cast no raising value keep */
static void
take_where_raises(SiftSrcFold *f, const uint64 *const *raises)
{
	SiftBatchSel uncast = f->bs;

	if (f->bq_uncast != NULL)
		sift_agg_bq_filter(f->bq_uncast, &uncast);
	take_raises(f, raises, FR_WHERE, uncast.mask);
}

static void
bin_keys(SiftSrcFold *f)
{
	for (int i = 0; i < f->nbins; i++)
	{
		FoldBin    *b = &f->bins[i];
		uint32		err_row;
		SiftDateBinStatus st = SDB_OK;

		if (b->month)
			sift_datemonth_batch(&f->bs, b->src, b->out);
		else
			st = sift_datebin_batch(&b->bin, &f->bs, b->src, b->out, &err_row);
		if (st != SDB_OK)
			sift_datebin_raise(st);
		b->vec = *b->src;
		b->vec.data = b->out;
	}
}

void
sift_srcfold_batch(SiftSrcFold *f, const SiftAggBatch *b)
{
	SiftBatchSel *bs = &f->bs;

	f->a.stats->batches++;
	f->tag = b->tag;
	batch_rows(f, b);
	if (bs->n_active == 0)
		return;
	if (f->count_only)
	{
		sift_agg_group_add_rows(f->a.group, bs->n_active);
		return;
	}
	for (int i = 0; i < f->nfold; i++)
	{
		SiftVec    *v = &f->vec[f->col[i].slot];

		*v = b->col[f->col[i].slot];
		v->sel = NULL;
		refuse_nan(&f->col[i], v, bs);
	}
	if (b->raises != NULL)
		take_where_raises(f, b->raises);
	if (f->bq != NULL)
		sift_agg_bq_filter(f->bq, bs);
	if (b->raises != NULL)
		take_raises(f, b->raises, FR_READ, bs->mask);
	if (f->a.gate != NULL && bs->n_active > 0)
		take_gate(f);
	if (bs->n_active == 0)
		return;
	derive_columns(f);
	if (b->raises != NULL)
		take_raises(f, b->raises, FR_GATED, NULL);
	bin_keys(f);
	if (f->a.emit != NULL && f->scope_member != NULL)
		sift_agg_scope_emit(f->a.spec->scope_weights, f->scope_member, bs, f->keyvec, f->argvec, f->a.emit, f->a.emit_arg);
	else if (f->a.emit != NULL)
		f->a.emit(f->a.emit_arg, bs, f->keyvec, f->argvec);
	else if (f->pipe != NULL)
	{
		if (f->a.rows != NULL)
			fill_tids(f, b->n);
		sift_agg_pipe_run(f->pipe, f->fact, bs);
	}
	else if (f->scope_member != NULL)
		sift_agg_scope_fold(f->a.spec->scope_weights, f->scope_member, f->a.group, bs, f->keyvec, f->argvec);
	else
		sift_agg_group_update(f->a.group, bs, f->keyvec, f->argvec);
}

const SiftAggInput *
sift_srcfold_input(const SiftSrcFold *f)
{
	return &f->in;
}

const uint64 *
sift_srcfold_tags(const SiftSrcFold *f)
{
	return f->tag;
}

void
sift_srcfold_set_into(SiftSrcFold *f, SiftAggGroup *into)
{
	f->into = into;
}

SiftAggSource *
sift_srcfold_open(SiftSrcFold *f, SiftSrcOpen open, void *open_arg)
{
	f->seen = (SiftAggGranCounts) {0};
	return f->src = open(open_arg, &f->in, f->quals, f->bq);
}

/* The granules a source counts are of every run it served: the statistics take what this run added */
static void
count_grans(SiftSrcFold *f, SiftAggSource *src)
{
	SiftAggGranCounts g = {0};
	const SiftAggGranCounts *was = &f->seen;

	if (src->granules == NULL)
		return;
	src->granules(src, &g);
	f->a.stats->grans += g.read - was->read;
	f->a.stats->grans_pruned_zone += g.pruned_zone - was->pruned_zone;
	f->a.stats->grans_pruned_skip += g.pruned_skip - was->pruned_skip;
	f->a.stats->grans_pruned_search += g.pruned_search - was->pruned_search;
	f->a.stats->bridge_rows += g.bridge_rows - was->bridge_rows;
	f->a.stats->rows += g.rows - was->rows;
	f->a.stats->heap_vet_rows += g.vetted - was->vetted;
	f->a.stats->log_vet_rows += g.log_vetted - was->log_vetted;
	f->a.stats->heap_reread_rows += g.reread - was->reread;
	f->a.stats->point_rows += g.point_rows - was->point_rows;
	f->seen = g;
}

bool
sift_srcfold_joins_none(const SiftSrcFold *f)
{
	return f->pipe != NULL && sift_agg_star_joins_none(f->a.star);
}

void
sift_srcfold_drain(SiftSrcFold *f, SiftAggSource *src)
{
	SiftAggBatch b;
	SiftErrCtx	ctx;

	if (sift_srcfold_joins_none(f))
		return;
	sift_errctx_push(&ctx, RelationGetRelid(f->a.host));
	while (src->next(src, &b))
		sift_srcfold_batch(f, &b);
	if (f->raising)
		src->raise(src, f->raise_col, f->raise_tag);
	sift_errctx_pop(&ctx);
	count_grans(f, src);
}

void
sift_srcfold_run(SiftSrcFold *f, SiftSrcOpen open, void *open_arg)
{
	SiftAggSource *src;

	if (sift_srcfold_joins_none(f))
		return;
	src = sift_srcfold_open(f, open, open_arg);
	sift_srcfold_drain(f, src);
	src->close(src);
}

void
sift_srcfold_finish(SiftSrcFold *f)
{
	if (f->pipe != NULL)
		sift_agg_star_scan_end(f->a.star, f->pipe);
}

void
sift_srcfold_unmatched(SiftSrcFold *f)
{
	sift_agg_pipe_finish(f->pipe);
}

void
sift_srcfold_arms(SiftAggFuseCohort *cohort, const SiftAggScanArm *arms, const SiftSrcFoldArgs *common, SiftSrcOpen open, void *open_arg)
{
	for (int i = 0; i < cohort->narms; i++)
	{
		SiftSrcFoldArgs a = *common;
		SiftSrcFold *f;

		a.spec = arms[i].spec;
		a.group = arms[i].group;
		a.stats = arms[i].stats;
		a.gate = arms[i].gate;
		a.star = arms[i].star;
		f = sift_srcfold_new(&a, sift_mem_allocset_create(CurrentMemoryContext, "sift source fold arm"));
		sift_srcfold_run(f, open, open_arg);
		sift_srcfold_finish(f);
		sift_srcfold_free(f);
	}
}

StaticAssertDecl(SIFT_SRC_MAX_BOUNDS == SIFT_AGG_MAX_BOUNDS + SIFT_AGG_MAX_INSETS, "a source takes the bounds and lists the program gives");
StaticAssertDecl(SIFT_SRC_MAX_SETS == SIFT_AGG_MAX_SETS && SIFT_SRC_MAX_BOUNDS >= SIFT_AGG_MAX_BOUNDS, "a source takes the OR sets and the bounds of a range the program gives");

int
sift_srcfold_bounds(const SiftAggVexpr *quals, SiftSrcBound *out)
{
	for (int i = 0; i < quals->nbounds; i++)
		out[i] = (SiftSrcBound) {.slot = quals->bound[i].slot,.has_lo = quals->bound[i].has_lo,.has_hi = quals->bound[i].has_hi,.lo = quals->bound[i].lo,.hi = quals->bound[i].hi};
	for (int i = 0; i < quals->ninsets; i++)
		out[quals->nbounds + i] = (SiftSrcBound) {.slot = quals->inset[i].slot,.has_lo = true,.lo = quals->inset[i].vmin,.has_hi = true,.hi = quals->inset[i].vmax,
			.nvals = quals->inset[i].n,.vals = quals->inset[i].vals};
	return quals->nbounds + quals->ninsets;
}

int
sift_srcfold_nsets(const SiftAggVexpr *quals)
{
	return quals->nsets;
}

int
sift_srcfold_nranges(const SiftAggVexpr *quals, int set)
{
	return quals->set[set].nranges;
}

int
sift_srcfold_range(const SiftAggVexpr *quals, int set, int range, SiftSrcBound *out)
{
	const SiftAggRange *r = &quals->set[set].range[range];

	for (int i = 0; i < r->nbounds; i++)
		out[i] = (SiftSrcBound) {.slot = r->bound[i].slot,.has_lo = r->bound[i].has_lo,.has_hi = r->bound[i].has_hi,.lo = r->bound[i].lo,.hi = r->bound[i].hi,.isnull = r->bound[i].isnull};
	return r->nbounds;
}

void
sift_srcfold_count_chunk(SiftAggScanStats *stats, const SiftTidBridge *bridge)
{
	stats->chunks++;
	stats->bridge_tids += bridge->ntids;
}

void
sift_srcfold_free(SiftSrcFold *f)
{
	MemoryContextDelete(f->cx);
}

/* ---- the quals an index scan says ---- */

static Var *
heap_var(Relation index, int att)
{
	const AttrNumber heap_att = index->rd_index->indkey.values[att - 1];
	Oid			typid;
	int32		typmod;
	Oid			coll;

	if (heap_att == 0)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a scan key of index \"%s\" is on an expression the stored columns do not give", RelationGetRelationName(index)),
						errhint("Run the statement with sift.enable_agg = off.")));
	get_atttypetypmodcoll(index->rd_index->indrelid, heap_att, &typid, &typmod, &coll);
	return makeVar(1, heap_att, getBaseType(typid), typmod, coll, 0);
}

/* The operator of a key: the class's, or the negator of its = or LIKE for the strategies the aggregate scan makes of <> and NOT LIKE (col/am/preds.h) */
static Oid
key_operator(Relation index, int a, Oid left, Oid right, int strat)
{
	const int	base = strat == COL_STRAT_NE ? BTEqualStrategyNumber : strat == COL_STRAT_NOT_LIKE ? COL_STRAT_LIKE : strat;
	const Oid	opno = get_opfamily_member(index->rd_opfamily[a], left, right, base);

	return base == strat || !OidIsValid(opno) ? opno : get_negator(opno);
}

/* IS [NOT] NULL of a jsonb document reads its "<column>#present" leaf (col/am/preds.c), as the integer the leaf holds */
static Var *
doc_present(Relation index, int att)
{
	const SiftColSchema *sch = sift_col_rel_private(index, CurrentMemoryContext)->schema;

	for (int c = 0; c < sch->ncols; c++)
		if (sch->cols[c].attno == att && sift_col_def_is_present(&sch->cols[c]))
			return makeVar(1, SIFT_AGG_JHELD_VATT + c, INT8OID, -1, InvalidOid, 0);
	ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a scan key of index \"%s\" tests a document that has no presence leaf", RelationGetRelationName(index)),
					errhint("Run the statement with sift.enable_agg = off.")));
}

static Node *
key_clause(Relation index, const ScanKeyData *k)
{
	Var		   *var = heap_var(index, k->sk_attno);
	const int	a = k->sk_attno - 1;
	const Oid	right = OidIsValid(k->sk_subtype) ? k->sk_subtype : var->vartype;
	Oid			opno;
	int16		typlen;
	bool		byval;

	if (k->sk_flags & (SK_SEARCHNULL | SK_SEARCHNOTNULL))
	{
		NullTest   *nt = makeNode(NullTest);

		nt->arg = (Expr *) (var->vartype == JSONBOID ? doc_present(index, k->sk_attno) : var);
		nt->nulltesttype = (k->sk_flags & SK_SEARCHNULL) ? IS_NULL : IS_NOT_NULL;
		return (Node *) nt;
	}
	opno = key_operator(index, a, var->vartype, right, k->sk_strategy);
	if (!OidIsValid(opno))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a scan key of index \"%s\" is not one the stored columns decide", RelationGetRelationName(index)),
						errhint("Run the statement with sift.enable_agg = off.")));
	if (k->sk_flags & SK_SEARCHARRAY)
	{
		ScalarArrayOpExpr *sa = makeNode(ScalarArrayOpExpr);
		const Oid	arr = get_array_type(right);

		get_typlenbyval(arr, &typlen, &byval);
		sa->opno = opno;
		sa->opfuncid = get_opcode(opno);
		sa->useOr = true;
		sa->inputcollid = k->sk_collation;
		sa->args = list_make2(var, makeConst(arr, -1, InvalidOid, typlen, k->sk_argument, (k->sk_flags & SK_ISNULL) != 0, byval));
		return (Node *) sa;
	}
	get_typlenbyval(right, &typlen, &byval);
	return (Node *) make_opclause(opno, BOOLOID, false, (Expr *) var, (Expr *) makeConst(right, -1, k->sk_collation, typlen, k->sk_argument, (k->sk_flags & SK_ISNULL) != 0, byval), InvalidOid, k->sk_collation);
}

List *
sift_srcfold_scankey_quals(Relation index, ScanKey keys, int nkeys)
{
	List	   *quals = NIL;

	for (int i = 0; i < nkeys; i++)
		if (keys[i].sk_strategy != COL_STRAT_JSONB_EXISTS && keys[i].sk_strategy != COL_STRAT_JSONB_TYPE)
			quals = lappend(quals, key_clause(index, &keys[i]));
	return quals;
}

static Node *
heap_vars_mutator(Node *node, Relation host)
{
	if (node == NULL)
		return NULL;
	if (IsA(node, RestrictInfo))
		return heap_vars_mutator((Node *) ((RestrictInfo *) node)->clause, host);
	if (IsA(node, Var) && ((Var *) node)->varno == INDEX_VAR)
	{
		Var		   *v = copyObject((Var *) node);

		v->varno = 1;
		v->varnosyn = 1;
		if (host->rd_index != NULL)
			v->varattno = v->varattnosyn = heap_var(host, v->varattno)->varattno;
		return (Node *) v;
	}
	return expression_tree_mutator(node, heap_vars_mutator, host);
}

List *
sift_srcfold_heap_quals(Relation host, const List *indexqual)
{
	List	   *quals = NIL;

	foreach_ptr(Node, q, indexqual)
		quals = lappend(quals, heap_vars_mutator(q, host));
	return quals;
}
