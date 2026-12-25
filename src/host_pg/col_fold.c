/*
 * src/host_pg/col_fold.c - Thin PG AST/Vexpr/Pipe/Bq/DateBin leaf primitives for SiftSrcFold
 * (lifecycle, batch orchestration, drain, and fused arms live in r3_col_ffi/col_fold_driver.rs).
 */
/* check-memory: allow-allocs every array here follows the columns of one statement, not the rows of the relation */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "agg/datum.h"
#include "agg/engine.h"
#include "agg/expr/num.h"
#include "agg/expr/pg.h"
#include "agg/expr/str.h"
#include "agg/filter/eval.h"
#include "agg/filter/pg.h"
#include "agg/fuse/fuse.h"
#include "agg/pipe.h"
#include "agg/qual/bqual.h"
#include "agg/scope/scope.h"
#include "agg/star/run.h"
#include "agg/text_qual.h"
#include "agg/vexpr.h"
#include "agg/win/datebin_pg.h"
#include "catalog/pg_opfamily_d.h"
#include "col/am/preds.h"
#include "col/source_fold.h"
#include "nodes/pathnodes.h"
typedef SiftStatus (*SiftPgOpCb)(void *ctx, uint32 op, uint64 a, uint64 b, int64 c, uint64 *out, SiftErrBuf *err);
extern SiftStatus sift_rs_srcfold_batch_driver(void *f, const void *b, SiftPgOpCb cb, SiftErrBuf *eb);
typedef struct FoldBin {
	int key;
	SiftDateBin bin;
	const SiftVec *src;
	int64 *out;
	SiftVec vec;
} FoldBin;
struct SiftSrcFold {
	SiftSrcFoldArgs a;
	MemoryContext cx;
	SiftAggInput in;
	SiftAggVexpr *quals;
	List *residual;
	SiftVec vec[SIFT_AGG_MAX_COLS];
	const SiftVec *scope_member;
	SiftVec **keyvec, **argvec, **fact;
	int nbins, nderived;
	FoldBin *bins;
	SiftAggDerived *derived;
	SiftAggBq *bq, *bq_prefix, *bq_uncast;
	SiftClause *gate_clause;
	SiftAggPipe *pipe;
	SiftBatchSel bs;
	const uint64 *tag;
	SiftVec tidvec;
	SiftAggSource *src;
	bool count_only;
	SiftAggGroup *into;
	uint64 gated_scratch[SIFT_VEC_WORDS];
	void *rs;
	SiftRsOwned *own;
};
static bool reads_vatt(Node *n, void *vatt) {
	return n != NULL && ((IsA(n, Var) && ((const Var *)n)->varattno == *(const int *)vatt) || expression_tree_walker(n, reads_vatt, vatt));
}
static int col_for(SiftSrcFold *f, SiftAggCol c, bool takes_nan, int gate) {
	SiftAggClass cls;
	int attno, vatt, slot = 0;
	bool is_new = false;
	if (c.derive > 0)
		c = f->a.spec->derive[c.derive - 1].src;
	cls = sift_agg_col_class(&c);
	attno = sift_agg_col_batch_attno(&c);
	SIFT_INVARIANT((c.attno > 0 || c.attno == SIFT_AGG_SCORE_ATTNO || sift_agg_attno_found(c.attno) >= 0) && cls != SAGG_C_NONE, "column %d of relation %s is not one the source fold reads", c.attno, sift_rel_label(f->a.spec->relid));
	vatt = sift_agg_col_input_attno(&c);
	bool rv = reads_vatt((Node *)f->a.spec->vqual, &vatt);
	SIFT_RS_CALL(NULL, sift_rs_srcfold_add_col(f->rs, attno, c.jmember, (int)cls, takes_nan, gate, vatt, c.jsonb_cast, c.jint, sift_agg_vatt_raises(vatt), rv, f->in.ncols, &slot, &is_new, &_sift_eb));
	if (is_new)
		f->in.col[f->in.ncols++] = (SiftAggInCol){.attno = attno, .typid = c.typid, .scale = c.scale, .path = c.jmember > 0 ? sift_agg_member_path(f->a.spec, c.jmember) : NIL, .numeric_match = c.jmember > 0 ? sift_agg_member_numeric_match(f->a.spec, c.jmember) : NULL, .type = cls == SAGG_C_F64 ? SVEC_F64 : cls == SAGG_C_TEXT ? SVEC_STRVIEW : cls == SAGG_C_DATUM ? SVEC_DATUM : SVEC_I64, .jsonb_cast = c.jsonb_cast, .jint = c.jint};
	return slot;
}
static bool sourceless(const SiftSrcFold *f, const SiftAggCol *c) {
	return c->derive > 0 && sift_agg_pgexpr_sourceless(f->a.spec, &f->a.spec->derive[c->derive - 1]);
}
static SiftVec *vec_for(SiftSrcFold *f, SiftAggCol c, bool takes_nan) {
	return &f->vec[col_for(f, c, takes_nan, 0)];
}
static int slot_of(SiftSrcFold *f, const SiftAggCol *c, bool takes_nan) {
	if (c->derive > 0)
		return f->in.ncols + c->derive - 1;
	return c->src == SAGG_SRC_DIM ? sift_agg_pipe_dim_slot(f->pipe, c->dim, c->slot) : col_for(f, *c, takes_nan, 0);
}
static const SiftVec *bq_col(void *arg, const SiftAggInCol *c) {
	const SiftSrcFold *f = arg;
	const SiftAggCol col = sift_agg_vatt_is_json(c->attno) ? sift_agg_spec_vatt_col(f->a.spec, c->attno, c->typid, c->scale) : (SiftAggCol){.attno = c->attno, .typid = c->typid, .scale = c->scale};
	return vec_for(arg, col, false);
}
static bool source_decides(MemoryContext cx, const SiftSrcFold *f, Node *clause) {
	SiftAggInput scratch = f->in;
	SiftAggVexpr probe;
	SiftTextQual tq;
	const Var *col;
	MemoryContext trial = AllocSetContextCreate(cx, "sift source fold trial", ALLOCSET_SMALL_SIZES);
	MemoryContext old = MemoryContextSwitchTo(trial);
	const bool ok = !sift_text_qual_of(clause, 1, &tq, &col) && sift_agg_vexpr_quals(trial, list_make1(clause), 1, f->a.estate != NULL ? f->a.estate->es_param_list_info : NULL, &scratch, &probe);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(trial);
	return ok;
}
static void setup_quals(SiftSrcFold *f) {
	List *source = NIL;
	if (f->a.is_table)
		sift_agg_input_init_table(&f->in, f->a.host);
	else
		sift_agg_input_init_rel(&f->in, f->a.host);
	if (f->a.estate != NULL)
		sift_agg_input_bind(&f->in, f->a.estate);
	foreach_ptr(Node, clause, f->a.quals) {
		if (source_decides(f->cx, f, clause))
			source = lappend(source, clause);
		else
			f->residual = lappend(f->residual, clause);
	}
	if (source != NIL) {
		f->quals = palloc0(sizeof(SiftAggVexpr));
		if (!sift_agg_vexpr_quals(f->cx, source, 1, f->a.estate != NULL ? f->a.estate->es_param_list_info : NULL, &f->in, f->quals))
			SIFT_INVARIANT(false, "the quals of the aggregate scan of %s compiled when each was tried alone", sift_rel_label(f->a.spec->relid));
	}
	for (int i = 0; i < f->a.spec->vqual_prune_n; i++) {
		SiftAggRangeSet set;
		if (!sift_agg_ranges_of(f->cx, list_nth(f->a.spec->vqual, i), 1, f->a.estate != NULL ? f->a.estate->es_param_list_info : NULL, &f->in, &set))
			continue;
		if (f->quals == NULL)
			f->quals = palloc0(sizeof(SiftAggVexpr));
		if (f->quals->nsets == SIFT_AGG_MAX_SETS)
			return;
		f->quals->set[f->quals->nsets++] = set;
		f->a.stats->src_filters += set.periodic;
	}
}
static void setup_pipe(SiftSrcFold *f) {
	const SiftAggSpec *spec = f->a.spec;
	const SiftAggExt *x = spec->ext;
	const int nbin = f->in.ncols + f->nderived;
	const int nfact = nbin + f->nbins + (f->a.rows != NULL);
	SiftVecType *type = palloc(Max(nfact, 1) * sizeof(SiftVecType));
	SiftAggCol flag;
	for (int i = 0; i < f->in.ncols; i++)
		type[i] = f->in.col[i].type;
	for (int k = 0; k < f->nderived; k++)
		type[f->in.ncols + k] = sift_agg_derive_vec_type(spec, f->derived[k].d);
	for (int b = 0; b < f->nbins; b++)
		type[nbin + b] = SVEC_I64;
	if (f->a.rows != NULL) {
		type[nfact - 1] = SVEC_I64;
		f->tidvec = (SiftVec){.type = SVEC_I64, .all_valid = true, .dense = true, .data = MemoryContextAllocAligned(f->cx, SIFT_VEC_LEN * sizeof(uint64) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0)};
	}
	f->pipe = sift_agg_pipe_new(f->cx, spec, f->a.group, f->a.rows, nfact, type);
	sift_agg_pipe_take_emit(f->pipe, &f->a.emit, &f->a.emit_arg);
	sift_agg_star_attach(f->a.star, f->pipe);
	for (int d = 0; d < x->ndims; d++) {
		for (int k = 0; k < x->dim[d].nkeys; k++)
			if (sift_agg_xdim_key_is_col(&x->dim[d], k)) {
				const SiftAggCol key = sift_agg_xdim_key_col(&x->dim[d], k);
				f->pipe->fslot[d][k] = slot_of(f, &key, key.scale == SIFT_AGG_SCALE_DATUM);
			}
		f->pipe->found_slot[d] = sift_agg_star_found_col(f->a.star, d, &flag) ? slot_of(f, &flag, false) : -1;
	}
	for (int i = 0; i < x->nrcol; i++)
		f->pipe->rslot[i] = slot_of(f, &x->rcol[i], true);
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
static void bind_non_count_cols(SiftSrcFold *f) {
	const SiftAggSpec *spec = f->a.spec;
	const int nvec = sift_agg_spec_nvec(spec);
	SiftAggCol flag;
	for (int i = 0; i < spec->nkeys; i++)
		if (spec->key[i].src != SAGG_SRC_DIM && !sourceless(f, &spec->key[i]))
			f->keyvec[i] = vec_for(f, spec->key[i], sift_agg_key_takes_nan(spec, i));
	for (int v = 0; v < nvec; v++) {
		const SiftAggCol *c = sift_agg_vec_col(spec, v);
		if (c != NULL && c->src != SAGG_SRC_DIM && !sourceless(f, c))
			f->argvec[v] = &f->vec[col_for(f, *c, sift_agg_vec_takes_nan(spec, v), sift_agg_vec_fclause(spec, v))];
	}
	for (int d = 0; spec->ext != NULL && d < spec->ext->ndims; d++) {
		for (int k = 0; k < spec->ext->dim[d].nkeys; k++)
			if (sift_agg_xdim_key_is_col(&spec->ext->dim[d], k) && spec->ext->dim[d].fsrc[k] == SAGG_SRC_ATTR)
				col_for(f, sift_agg_xdim_key_col(&spec->ext->dim[d], k), false, 0);
		if (sift_agg_star_found_col(f->a.star, d, &flag))
			col_for(f, flag, false, 0);
	}
	for (int i = 0; spec->ext != NULL && i < spec->ext->nrcol; i++)
		if (spec->ext->rcol[i].src == SAGG_SRC_ATTR && spec->ext->rcol[i].derive == 0)
			col_for(f, spec->ext->rcol[i], false, 0);
	if (spec->scope_weights != NULL)
		f->scope_member = vec_for(f, spec->scope_weights->col, false);
	f->derived = palloc0(Max(spec->nderive, 1) * sizeof(SiftAggDerived));
	f->nderived = spec->nderive;
	for (int k = 0; k < spec->nderive; k++) {
		SiftAggDerived *dv = &f->derived[k];
		const SiftAggDerive *sd = &spec->derive[k];
		dv->d = sd;
		sift_vx_out_init(&dv->out, f->cx);
		for (int j = 0; j < k; j++)
			if (sift_vn_prefix_of(&spec->derive[j], sd)) {
				dv->prefix = &f->derived[j];
				break;
			}
		if (!sift_agg_pgexpr_sourceless(spec, sd))
			dv->src = vec_for(f, sd->src, sd->kind == SVD_PG_EXPR || sift_vn_carries_nan(sd));
		for (int i = 0; i < sd->ncond; i++)
			dv->cond[i] = vec_for(f, sd->cond[i], sift_vn_carries_nan(sd));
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
	if (spec->vqual != NIL || f->residual != NIL) {
		SiftAggInput in;
		if (f->a.is_table)
			sift_agg_input_init_table(&in, f->a.host);
		else
			sift_agg_input_init_rel(&in, f->a.host);
		if (f->residual != NIL)
			f->bq_prefix = sift_agg_bq_open(f->cx, f->residual, &in, bq_col, f, NULL, false);
		if (spec->vqual != NIL) {
			f->bq = sift_agg_bq_open(f->cx, spec->vqual, &in, bq_col, f, spec->exec, spec->vqual_ordered);
			sift_agg_bq_limit_text_pruning(f->bq, spec->vqual_prune_n, list_length(spec->vqual));
			f->bq_uncast = sift_agg_bq_open_uncast(f->cx, spec->vqual, &in, bq_col, f, spec->exec, spec->vqual_ordered);
		}
	}
	for (int k = 0; k < f->nderived; k++)
		if (f->derived[k].d->kind == SVD_PG_EXPR)
			f->derived[k].pg = sift_agg_pgexpr_bind(f->cx, spec, f->derived[k].d, bq_col, f, f->derived[k].pgin);
	f->bins = palloc0(Max(spec->nbins, 1) * sizeof(FoldBin));
	for (int b = 0; b < spec->nbins; b++) {
		FoldBin *bn = &f->bins[f->nbins++];
		bn->key = spec->bin[b].key;
		bn->bin = sift_agg_datebin(&spec->bin[b]);
		bn->src = f->keyvec[bn->key];
		bn->out = MemoryContextAllocAligned(f->cx, SIFT_VEC_LEN * sizeof(int64) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
		f->keyvec[bn->key] = &bn->vec;
	}
	if (sift_agg_ext_piped(spec->ext))
		setup_pipe(f);
}
static SiftStatus srcfold_cb(void *arg, uint32 op, uint64 a, uint64 b pg_attribute_unused(), int64 c pg_attribute_unused(), uint64 *out pg_attribute_unused(), SiftErrBuf *err) {
	SiftSrcFold *f = (SiftSrcFold *)arg;
	CF_TRY(err,
		if (op == 1)
			sift_clause_union_rows(f->gate_clause, f->argvec + sift_agg_spec_fvec(f->a.spec), f->bs.n_raw, f->bs.mask, a, 0, f->gated_scratch);
		else if (op == 2)
			sift_agg_refuse_nan(&f->vec[(int)a], &f->bs);
	);
}
SiftStatus sift_cpg_fold_op(int32 op, CpgCall *c, SiftErrBuf *eb) {
	CF_TRY(eb,
		switch (op) {
		case 0: {
			const SiftSrcFoldArgs *a = c->p[0];
			MemoryContext cx = c->p[1];
			MemoryContext old = MemoryContextSwitchTo(cx);
			SiftSrcFold *f = sift_palloc0_aligned(SiftSrcFold, 1);
			const SiftAggSpec *spec = a->spec;
			const int nvec = sift_agg_spec_nvec(spec);
			f->a = *a;
			f->cx = cx;
			f->rs = c->p[2];
			f->own = sift_rs_own(cx, f->rs, (void (*)(void *))c->p[3]);
			setup_quals(f);
			f->count_only = a->gate == NULL && spec->scope_weights == NULL && a->emit == NULL && !spec->rows && spec->ext == NULL && spec->vqual == NIL && f->residual == NIL && sift_agg_spec_count_only(spec);
			f->keyvec = palloc0(Max(spec->nkeys, 1) * sizeof(SiftVec *));
			f->argvec = palloc0(Max(nvec, 1) * sizeof(SiftVec *));
			c->p[4] = f;
			c->p[5] = old;
			c->b[0] = f->count_only;
			break;
		}
		case 1: {
			SiftSrcFold *f = c->p[0];
			bind_non_count_cols(f);
			c->b[0] = f->bq != NULL;
			break;
		}
		case 2: {
			SiftSrcFold *f = c->p[0];
			const SiftAggSpec *spec = f->a.spec;
			f->gate_clause = palloc(sizeof(SiftClause) * spec->nfilters);
			for (int g = 0; g < spec->nfilters; g++)
				if (!sift_agg_clause_bind(f->cx, list_nth(spec->filter, g), spec, &f->gate_clause[g]))
					SIFT_INVARIANT(false, "the FILTER clause %d of the aggregate scan of %s is not compiled", g, sift_rel_label(spec->relid));
			break;
		}
		case 3: {
			SiftSrcFold *f = c->p[0];
			for (int i = 0; i < f->in.ncols; i++) {
				f->vec[i].type = f->in.col[i].type;
				SIFT_INVARIANT(f->in.col[i].path == NIL || f->residual == NIL, "a member of a document of %s is read for rows a qual of the fold leaves out", sift_rel_label(f->a.spec->relid));
			}
			MemoryContextSwitchTo(c->p[1]);
			break;
		}
		case 4: {
			SiftSrcFold *f = c->p[0];
			const SiftAggBatch *b = c->p[1];
			f->a.stats->batches++;
			f->tag = b->tag;
			c->p[2] = &f->bs;
			c->p[3] = (void *)b->mask;
			c->p[4] = f->rs;
			c->p[5] = f->vec;
			c->u[0] = b->n;
			c->i[0] = f->in.ncols;
			c->b[0] = f->count_only;
			c->b[1] = f->bq_prefix != NULL;
			c->b[2] = f->bq != NULL;
			c->b[3] = f->a.gate != NULL;
			break;
		}
		case 5: {
			SiftSrcFold *f = c->p[0];
			sift_agg_group_add_rows(f->a.group, (uint16)c->u[0]);
			break;
		}
		case 6: {
			SiftSrcFold *f = c->p[0];
			const SiftAggBatch *b = c->p[1];
			c->p[2] = (void *)b->col;
			c->p[3] = (void *)b->raises;
			c->p[4] = (void *)f->tag;
			c->p[5] = f->gated_scratch;
			c->b[0] = f->bq_uncast != NULL;
			break;
		}
		case 7: {
			SiftSrcFold *f = c->p[0];
			if (c->i[0] == 0)
				sift_agg_bq_filter(f->bq_prefix, &f->bs);
			else if (c->i[0] == 1)
				sift_agg_bq_filter(f->bq_uncast, c->p[1]);
			else
				sift_agg_bq_filter(f->bq, &f->bs);
			break;
		}
		case 8: {
			SiftSrcFold *f = c->p[0];
			sift_clause_eval(f->a.gate, f->argvec + sift_agg_spec_fvec(f->a.spec), f->bs.n_raw, NULL, c->p[1]);
			break;
		}
		case 9: {
			SiftSrcFold *f = c->p[0];
			sift_agg_derive_batch(f->pipe != NULL ? NULL : f->a.emit == NULL ? f->a.group : f->into, f->derived, f->nderived, &f->bs, f->argvec);
			if (f->a.spec->affine)
				sift_vx_affine_check(f->a.spec, f->keyvec[0], &f->bs);
			break;
		}
		case 10: {
			SiftSrcFold *f = c->p[0];
			for (int i = 0; i < f->nbins; i++) {
				FoldBin *bn = &f->bins[i];
				uint32 err_row;
				sift_datebin_raise(sift_datebin_batch(&bn->bin, &f->bs, bn->src, bn->out, &err_row));
				bn->vec = *bn->src;
				bn->vec.data = bn->out;
			}
			if (f->a.emit != NULL && f->scope_member != NULL)
				sift_agg_scope_emit(f->a.spec->scope_weights, f->scope_member, &f->bs, f->keyvec, f->argvec, f->a.emit, f->a.emit_arg);
			else if (f->a.emit != NULL)
				f->a.emit(f->a.emit_arg, &f->bs, f->keyvec, f->argvec);
			else if (f->pipe != NULL) {
				if (f->a.rows != NULL) {
					memcpy(f->tidvec.data, f->tag, (size_t)c->u[0] * sizeof(uint64));
					f->tidvec.len = (uint16)c->u[0];
				}
				sift_agg_pipe_run(f->pipe, f->fact, &f->bs);
			} else if (f->scope_member != NULL)
				sift_agg_scope_fold(f->a.spec->scope_weights, f->scope_member, f->a.group, &f->bs, f->keyvec, f->argvec);
			else
				sift_agg_group_update(f->a.group, &f->bs, f->keyvec, f->argvec);
			break;
		}
		case 11:
			c->p[4] = ((SiftSrcFold *)c->p[0])->rs;
			break;
		case 12: {
			SiftSrcFold *f = c->p[0];
			SiftSrcOpen open_fn = (SiftSrcOpen)c->p[1];
			c->p[3] = f->src = open_fn(c->p[2], &f->in, f->quals, f->bq_prefix != NULL ? f->bq_prefix : f->bq);
			break;
		}
		case 13: {
			SiftSrcFold *f = c->p[0];
			c->b[0] = sift_srcfold_joins_none(f);
			c->p[2] = f->rs;
			break;
		}
		case 14: {
			SiftSrcFold *f = c->p[0];
			SiftAggSource *src = c->p[1];
			if (c->b[0])
				src->raise(src, (int)c->i[0], c->u[0]);
			c->b[1] = src->granules != NULL;
			if (c->b[1]) {
				SiftAggGranCounts g = {0};
				uint64 *st_a = c->p[2];
				uint64 *cur_a = c->p[3];
				SiftAggScanStats *s = f->a.stats;
				src->granules(src, &g);
				st_a[0] = s->grans;
				st_a[1] = s->grans_pruned_zone;
				st_a[2] = s->grans_pruned_skip;
				st_a[3] = s->grans_pruned_search;
				st_a[4] = s->bridge_rows;
				st_a[5] = s->rows;
				st_a[6] = s->heap_vet_rows;
				st_a[7] = s->log_vet_rows;
				st_a[8] = s->heap_reread_rows;
				st_a[9] = s->point_rows;
				cur_a[0] = g.read;
				cur_a[1] = g.pruned_zone;
				cur_a[2] = g.pruned_skip;
				cur_a[3] = g.pruned_search;
				cur_a[4] = g.bridge_rows;
				cur_a[5] = g.rows;
				cur_a[6] = g.vetted;
				cur_a[7] = g.log_vetted;
				cur_a[8] = g.reread;
				cur_a[9] = g.point_rows;
			}
			break;
		}
		case 15: {
			SiftAggScanStats *s = ((SiftSrcFold *)c->p[0])->a.stats;
			const uint64 *st_a = c->p[1];
			s->grans = st_a[0];
			s->grans_pruned_zone = st_a[1];
			s->grans_pruned_skip = st_a[2];
			s->grans_pruned_search = st_a[3];
			s->bridge_rows = st_a[4];
			s->rows = st_a[5];
			s->heap_vet_rows = st_a[6];
			s->log_vet_rows = st_a[7];
			s->heap_reread_rows = st_a[8];
			s->point_rows = st_a[9];
			break;
		}
		case 16:
			MemoryContextSwitchTo(c->p[0]);
			break;
		case 17:
			c->i[0] = ((const SiftAggFuseCohort *)c->p[0])->narms;
			break;
		case 18: {
			const SiftAggScanArm *arms = c->p[0];
			const SiftSrcFoldArgs *common = c->p[1];
			SiftSrcFoldArgs a = *common;
			int i = (int)c->i[0];
			SiftSrcFold *f;
			a.spec = arms[i].spec;
			a.group = arms[i].group;
			a.stats = arms[i].stats;
			a.gate = common->is_table ? NULL : arms[i].gate;
			a.star = arms[i].star;
			if (common->is_table)
				a.quals = sift_srcfold_heap_quals(common->host, arms[i].spec->indexqual);
			f = sift_srcfold_new(&a, sift_mem_allocset_create(CurrentMemoryContext, "sift source fold arm"));
			sift_srcfold_run(f, (SiftSrcOpen)c->p[2], c->p[3]);
			sift_srcfold_finish(f);
			MemoryContextDelete(f->cx);
			break;
		}
		default:
			break;
		}
	);
}
SiftSrcFold *sift_srcfold_new(const SiftSrcFoldArgs *a, MemoryContext cx) {
	CF_RET(NULL, void *, NULL, sift_rs_srcfold_new_driver(a, cx, &_cf_o, &_sift_eb));
}
void sift_srcfold_batch(SiftSrcFold *f, const SiftAggBatch *b) {
	CF_CALL(NULL, sift_rs_srcfold_batch_driver(f, b, srcfold_cb, &_sift_eb));
}
const SiftAggInput *sift_srcfold_input(const SiftSrcFold *f) {
	return &f->in;
}
const uint64 *sift_srcfold_tags(const SiftSrcFold *f) {
	return f->tag;
}
void sift_srcfold_set_into(SiftSrcFold *f, SiftAggGroup *into) {
	f->into = into;
}
SiftAggSource *sift_srcfold_open(SiftSrcFold *f, SiftSrcOpen open, void *open_arg) {
	CF_RET(NULL, void *, NULL, sift_rs_srcfold_open_driver(f, (void *)open, open_arg, &_cf_o, &_sift_eb));
}
bool sift_srcfold_joins_none(const SiftSrcFold *f) {
	return f->pipe != NULL && sift_agg_star_joins_none(f->a.star);
}
void sift_srcfold_drain(SiftSrcFold *f, SiftAggSource *src) {
	SiftAggBatch b;
	SiftErrCtx ctx;
	if (sift_srcfold_joins_none(f))
		return;
	sift_errctx_push(&ctx, RelationGetRelid(f->a.host));
	while (src->next(src, &b))
		sift_srcfold_batch(f, &b);
	sift_errctx_pop(&ctx);
	CF_CALL(NULL, sift_rs_srcfold_drain_driver(f, src, &_sift_eb));
}
void sift_srcfold_run(SiftSrcFold *f, SiftSrcOpen open, void *open_arg) {
	SiftAggSource *src;
	if (sift_srcfold_joins_none(f))
		return;
	src = sift_srcfold_open(f, open, open_arg);
	sift_srcfold_drain(f, src);
	src->close(src);
}
void sift_srcfold_finish(SiftSrcFold *f) {
	if (f->pipe != NULL)
		sift_agg_star_scan_end(f->a.star, f->pipe);
}
void sift_srcfold_unmatched(SiftSrcFold *f) {
	sift_agg_pipe_finish(f->pipe);
}
void sift_srcfold_arms(SiftAggFuseCohort *cohort, const SiftAggScanArm *arms, const SiftSrcFoldArgs *common, SiftSrcOpen open, void *open_arg) {
	CF_CALL(NULL, sift_rs_srcfold_arms_driver(cohort, arms, common, (void *)open, open_arg, &_sift_eb));
}
int sift_srcfold_bounds(const SiftAggVexpr *quals, SiftSrcBound *out) {
	for (int i = 0; i < quals->nbounds; i++)
		out[i] = (SiftSrcBound){.slot = quals->bound[i].slot, .has_lo = quals->bound[i].has_lo, .has_hi = quals->bound[i].has_hi, .lo = quals->bound[i].lo, .hi = quals->bound[i].hi};
	for (int i = 0; i < quals->ninsets; i++)
		out[quals->nbounds + i] = (SiftSrcBound){.slot = quals->inset[i].slot, .has_lo = true, .lo = quals->inset[i].vmin, .has_hi = true, .hi = quals->inset[i].vmax, .nvals = quals->inset[i].n, .vals = quals->inset[i].vals};
	return quals->nbounds + quals->ninsets;
}
int sift_srcfold_nsets(const SiftAggVexpr *quals) {
	return quals->nsets;
}
int sift_srcfold_nranges(const SiftAggVexpr *quals, int set) {
	return quals->set[set].nranges;
}
int sift_srcfold_range(const SiftAggVexpr *quals, int set, int range, SiftSrcBound *out) {
	const SiftAggRange *r = &quals->set[set].range[range];
	for (int i = 0; i < r->nbounds; i++)
		out[i] = (SiftSrcBound){.slot = r->bound[i].slot, .has_lo = r->bound[i].has_lo, .has_hi = r->bound[i].has_hi, .lo = r->bound[i].lo, .hi = r->bound[i].hi, .isnull = r->bound[i].isnull};
	return r->nbounds;
}
void sift_srcfold_count_chunk(SiftAggScanStats *stats, const SiftTidBridge *bridge) {
	stats->chunks++;
	stats->bridge_tids += bridge->ntids;
}
static Var *heap_var(Relation index, int att) {
	const AttrNumber heap_att = index->rd_index->indkey.values[att - 1];
	Oid typid, coll;
	int32 typmod;
	if (heap_att == 0)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a scan key of index \"%s\" is on an expression the stored columns do not give", RelationGetRelationName(index)), errhint("Run the statement with sift.enable_agg = off.")));
	get_atttypetypmodcoll(index->rd_index->indrelid, heap_att, &typid, &typmod, &coll);
	return makeVar(1, heap_att, getBaseType(typid), typmod, coll, 0);
}
static Oid key_operator(Relation index, int a, Oid left, Oid right, int strat) {
	const int base = strat == COL_STRAT_NE ? BTEqualStrategyNumber : strat == COL_STRAT_NOT_LIKE ? COL_STRAT_LIKE : strat;
	Oid opno = get_opfamily_member(index->rd_opfamily[a], left, right, base);
	if (!OidIsValid(opno) && index->rd_opcintype[a] != left)
		opno = get_opfamily_member(index->rd_opfamily[a], index->rd_opcintype[a], right, base);
	return base == strat || !OidIsValid(opno) ? opno : get_negator(opno);
}
static Var *doc_present(Relation index, int att) {
	const SiftColSchema *sch = sift_col_rel_private(index, CurrentMemoryContext)->schema;
	for (int c = 0; c < sch->ncols; c++)
		if (sch->cols[c].attno == att && sift_col_def_is_present(&sch->cols[c]))
			return makeVar(1, SIFT_AGG_JHELD_VATT + c, INT8OID, -1, InvalidOid, 0);
	ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a scan key of index \"%s\" tests a document that has no presence leaf", RelationGetRelationName(index)), errhint("Run the statement with sift.enable_agg = off.")));
}
static Node *key_clause(Relation index, const ScanKeyData *k) {
	Var *var = heap_var(index, k->sk_attno);
	const int a = k->sk_attno - 1;
	const Oid right = OidIsValid(k->sk_subtype) ? k->sk_subtype : var->vartype;
	Oid opno;
	int16 typlen;
	bool byval;
	if (k->sk_flags & (SK_SEARCHNULL | SK_SEARCHNOTNULL)) {
		NullTest *nt = makeNode(NullTest);
		nt->arg = (Expr *)(var->vartype == JSONBOID ? doc_present(index, k->sk_attno) : var);
		nt->nulltesttype = (k->sk_flags & SK_SEARCHNULL) ? IS_NULL : IS_NOT_NULL;
		return (Node *)nt;
	}
	opno = key_operator(index, a, var->vartype, right, k->sk_strategy);
	if (!OidIsValid(opno))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a scan key of index \"%s\" is not one the stored columns decide", RelationGetRelationName(index)), errhint("Run the statement with sift.enable_agg = off.")));
	if (k->sk_flags & SK_SEARCHARRAY) {
		ScalarArrayOpExpr *sa = makeNode(ScalarArrayOpExpr);
		const Oid arr = get_array_type(right);
		get_typlenbyval(arr, &typlen, &byval);
		sa->opno = opno;
		sa->opfuncid = get_opcode(opno);
		sa->useOr = true;
		sa->inputcollid = k->sk_collation;
		sa->args = list_make2(var, makeConst(arr, -1, InvalidOid, typlen, k->sk_argument, (k->sk_flags & SK_ISNULL) != 0, byval));
		return (Node *)sa;
	}
	get_typlenbyval(right, &typlen, &byval);
	return (Node *)make_opclause(opno, BOOLOID, false, (Expr *)var, (Expr *)makeConst(right, -1, k->sk_collation, typlen, k->sk_argument, (k->sk_flags & SK_ISNULL) != 0, byval), InvalidOid, k->sk_collation);
}
List *sift_srcfold_scankey_quals(Relation index, ScanKey keys, int nkeys) {
	List *quals = NIL;
	for (int i = 0; i < nkeys; i++)
		if (keys[i].sk_strategy != COL_STRAT_JSONB_EXISTS && keys[i].sk_strategy != COL_STRAT_JSONB_TYPE)
			quals = lappend(quals, key_clause(index, &keys[i]));
	return quals;
}
static Node *heap_vars_mutator(Node *node, Relation host) {
	Var *v;
	if (node == NULL)
		return NULL;
	if (IsA(node, RestrictInfo))
		return heap_vars_mutator((Node *)((RestrictInfo *)node)->clause, host);
	if (IsA(node, Var) && ((Var *)node)->varno == INDEX_VAR) {
		v = copyObject((Var *)node);
		v->varno = 1;
		v->varnosyn = 1;
		if (host->rd_index != NULL)
			v->varattno = v->varattnosyn = heap_var(host, v->varattno)->varattno;
		return (Node *)v;
	}
	return expression_tree_mutator(node, heap_vars_mutator, host);
}
List *sift_srcfold_heap_quals(Relation host, const List *indexqual) {
	List *quals = NIL;
	foreach_ptr(Node, q, indexqual)
		quals = lappend(quals, heap_vars_mutator(q, host));
	return quals;
}
