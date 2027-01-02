#include "table/f1/ffi.h"
#include "core/sift.h"
#include "agg/ffi.h"
#include "agg/expr/pg.h"
#include "agg/ext.h"
#include "agg/accumulator.h"
#include "agg/vec.h"
#include "agg/star/ffi.h"
#include "agg/par/ffi.h"
#include "col/ffi.h"
#include "col/f1/portable.h"
#include "col/f2/ffi.h"
#include "col/f2/journal.h"
#include "col/f2/part/ffi.h"
#include "col/col.h"
#include "col/granule/filter.h"
#include "col/skip/skip.h"
#include "core/cachebudget.h"
#include "core/pg.h"
#include "core/runtime.h"
#include "utils/inet.h"
#include "utils/rangetypes.h"
#include "utils/relfilenumbermap.h"
#include "postgres/pg_exec_group.h"
#include "access/detoast.h"
#include "catalog/pg_am.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_collation_d.h"
#include "catalog/pg_depend.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_subscription_rel.h"
#include "catalog/pg_trigger.h"
#include "commands/event_trigger.h"
#include "commands/tablecmds.h"
#include "executor/spi.h"
#include "funcapi.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "parser/parse_oper.h"
#include "pgstat.h"
#include "storage/lock.h"
#include "storage/predicate.h"
#include "storage/proc.h"
#include "tcop/pquery.h"
#include "utils/rls.h"
#include "utils/selfuncs.h"
#include "utils/varlena.h"
#include "storage/procarray.h"
#include "tsearch/ts_cache.h"
#include "tsearch/ts_public.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/rls.h"
#include "utils/ruleutils.h"
#include "utils/snapmgr.h"
#include "utils/syscache.h"
#include "utils/tuplesort.h"
#include "utils/typcache.h"
#include "utils/wait_event.h"
#include "agg/planning.h"
#include "bm25/ffi.h"
#include "bm25/runs.h"
#include "core/ffi.h"
#include "core/limits.h"
#include "core/span.h"
#include "core/store/ops.h"
#include "postgres/callbacks/am.h"

static inline SiftAggClass sift_agg_col_class(const SiftAggCol *c) { return c->scale == SIFT_AGG_SCALE_DATUM || c->typid == JSONBOID ? SAGG_C_DATUM : sift_agg_class(c->typid); }
static inline int sift_agg_col_batch_attno(const SiftAggCol *c) {
	if (c->jleaf == 0)
		return c->attno;
	return c->jtype ? sift_agg_col_input_attno(c) : SIFT_AGG_JLEAF_VATT + c->jleaf - 1;
}
static inline bool sift_vn_carries_nan(const SiftAggDerive *d) { return d->kind == SVD_NUM_EXPR; }
static inline bool sift_agg_xdim_key_is_col(const SiftAggXDim *xd, int k) { return xd->kx[k] == 0; }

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
	SiftVec vec[SIFT_AGG_MAX_COLS], tidvec;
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
	SiftAggSource *src;
	bool count_only;
	SiftAggGroup *into;
	uint64 gated_scratch[SIFT_VEC_WORDS];
	void *rs;
	SiftRsOwned *own;
};
static bool fold_reads_vatt(Node *n, void *vatt) { return n && ((IsA(n, Var) && ((const Var *) n)->varattno == *(const int *) vatt) || expression_tree_walker(n, fold_reads_vatt, vatt)); }
static bool fold_sl(const SiftAggSpec *s, SiftAggCol c) { return c.derive > 0 && sift_agg_pgexpr_sourceless(s, &s->derive[c.derive - 1]); }
static int fold_col_for(SiftSrcFold *f, SiftAggCol c, bool takes_nan, int gate) {
	if (c.derive > 0)
		c = f->a.spec->derive[c.derive - 1].src;
	SiftAggClass cls = sift_agg_col_class(&c);
	int attno = sift_agg_col_batch_attno(&c), vatt = sift_agg_col_input_attno(&c), slot = 0;
	bool is_new = false;
	SIFT_INVARIANT((c.attno > 0 || c.attno == SIFT_AGG_SCORE_ATTNO || sift_agg_attno_found(c.attno) >= 0) && cls != SAGG_C_NONE, "column %d of relation %s is not one the source fold reads", c.attno, sift_rel_label(f->a.spec->relid));
	bool reads_vatt = fold_reads_vatt((Node *) f->a.spec->vqual, &vatt);
	SIFT_RS_CALL(NULL, sift_rs_srcfold_add_col(f->rs, attno, c.jmember, (int) cls, takes_nan, gate, vatt, c.jsonb_cast, c.jint, sift_agg_vatt_raises(vatt), reads_vatt, f->in.ncols, &slot, &is_new, &_sift_eb));
	if (is_new)
		f->in.col[f->in.ncols++] = (SiftAggInCol){
			.attno = attno,
			.typid = c.typid,
			.scale = c.scale,
			.path = c.jmember > 0 ? sift_agg_member_path(f->a.spec, c.jmember) : NIL,
			.numeric_match = c.jmember > 0 ? sift_agg_member_numeric_match(f->a.spec, c.jmember) : NULL,
			.type = cls == SAGG_C_F64	  ? SVEC_F64
					: cls == SAGG_C_TEXT  ? SVEC_STRVIEW
					: cls == SAGG_C_DATUM ? SVEC_DATUM
										  : SVEC_I64,
			.jsonb_cast = c.jsonb_cast,
			.jint = c.jint};
	return slot;
}
static int fold_slot_of(SiftSrcFold *f, const SiftAggCol *c, bool tn) { return c->derive > 0 ? f->in.ncols + c->derive - 1 : c->src == SAGG_SRC_DIM ? sift_agg_pipe_dim_slot(f->pipe, c->dim, c->slot) : fold_col_for(f, *c, tn, 0); }
static const SiftVec *fold_bq_col(void *arg, const SiftAggInCol *c) {
	SiftSrcFold *f = arg;
	return &f->vec[fold_col_for(f, sift_agg_vatt_is_json(c->attno) ? sift_agg_spec_vatt_col(f->a.spec, c->attno, c->typid, c->scale) : (SiftAggCol) {.attno = c->attno, .typid = c->typid, .scale = c->scale}, false, 0)];
}
static void fold_setup_quals(SiftSrcFold *f) {
	List *source = NIL;
	SIFT_LINEAR_WALK(walk, list_length(f->a.quals));
	ParamListInfo pli = f->a.estate ? f->a.estate->es_param_list_info : NULL;
	(void) (f->a.is_table ? (sift_agg_input_init_table(&f->in, f->a.host), 0) : (sift_agg_input_init_rel(&f->in, f->a.host), 0), f->a.estate ? (sift_agg_input_bind(&f->in, f->a.estate), 0) : 0);
	foreach_ptr(Node, cl, f->a.quals) {
		SiftAggInput sc = f->in;
		SiftAggVexpr pr;
		SiftTextQual tq;
		const Var *col;
		MemoryContext tr = AllocSetContextCreate(f->cx, "sift source fold trial", ALLOCSET_SMALL_SIZES), old = MemoryContextSwitchTo(tr);
		bool ok = !sift_text_qual_of(cl, 1, &tq, &col) && sift_agg_vexpr_quals(tr, list_make1(cl), 1, pli, &sc, &pr);
		SIFT_WALK_STEP(walk);
		(void) (MemoryContextSwitchTo(old), MemoryContextDelete(tr), (*(ok ? &source : &f->residual) = lappend(ok ? source : f->residual, cl)));
	}
	if (source != NIL && !sift_agg_vexpr_quals(f->cx, source, 1, pli, &f->in, f->quals = palloc0(sizeof(SiftAggVexpr))))
		SIFT_INVARIANT(false, "the quals of the aggregate scan of %s compiled when each was tried alone", sift_rel_label(f->a.spec->relid));
	for (int i = 0; i < f->a.spec->vqual_prune_n; i++) {
		SiftAggRangeSet set;
		if (!sift_agg_ranges_of(f->cx, list_nth(f->a.spec->vqual, i), 1, pli, &f->in, &set))
			continue;
		if (!f->quals)
			f->quals = palloc0(sizeof(SiftAggVexpr));
		if (f->quals->nsets == SIFT_AGG_MAX_SETS)
			return;
		(void) ((f->quals->set[f->quals->nsets++] = set), (f->a.stats->src_filters += set.periodic));
	}
}
static void fold_bind_cols(SiftSrcFold *f) {
	const SiftAggSpec *spec = f->a.spec;
	const SiftAggExt *x = spec->ext;
	int nvec = sift_agg_spec_nvec(spec);
	SiftAggCol flag;
	for (int i = 0; i < spec->nkeys; i++)
		if (spec->key[i].src != SAGG_SRC_DIM && !fold_sl(spec, spec->key[i]))
			f->keyvec[i] = &f->vec[fold_col_for(f, spec->key[i], sift_agg_key_takes_nan(spec, i), 0)];
	for (int v = 0; v < nvec; v++)
		if (sift_agg_vec_col(spec, v) && sift_agg_vec_col(spec, v)->src != SAGG_SRC_DIM && !fold_sl(spec, *sift_agg_vec_col(spec, v)))
			f->argvec[v] = &f->vec[fold_col_for(f, *sift_agg_vec_col(spec, v), sift_agg_vec_takes_nan(spec, v), sift_agg_vec_fclause(spec, v))];
	for (int d = 0; x && d < x->ndims; d++) {
		for (int k = 0; k < x->dim[d].nkeys; k++)
			if (sift_agg_xdim_key_is_col(&x->dim[d], k) && x->dim[d].fsrc[k] == SAGG_SRC_ATTR)
				fold_col_for(f, sift_agg_xdim_key_col(&x->dim[d], k), false, 0);
		if (sift_agg_star_found_col(f->a.star, d, &flag))
			fold_col_for(f, flag, false, 0);
	}
	for (int i = 0; x && i < x->nrcol; i++)
		if (x->rcol[i].src == SAGG_SRC_ATTR && x->rcol[i].derive == 0)
			fold_col_for(f, x->rcol[i], false, 0);
	(void) (spec->scope_weights ? (f->scope_member = &f->vec[fold_col_for(f, spec->scope_weights->col, false, 0)]) : NULL, (f->derived = palloc0_array(SiftAggDerived, Max(spec->nderive, 1))), (f->nderived = spec->nderive));
	for (int k = 0; k < spec->nderive; k++) {
		SiftAggDerived *dv = &f->derived[k];
		const SiftAggDerive *sd = &spec->derive[k];
		(void) ((dv->d = sd), sift_vx_out_init(&dv->out, f->cx));
		for (int j = 0; j < k && !dv->prefix; j++)
			if (sift_vn_prefix_of(&spec->derive[j], sd))
				dv->prefix = &f->derived[j];
		if (!sift_agg_pgexpr_sourceless(spec, sd))
			dv->src = &f->vec[fold_col_for(f, sd->src, sd->kind == SVD_PG_EXPR || sift_vn_carries_nan(sd), 0)];
		for (int i = 0; i < sd->ncond; i++)
			dv->cond[i] = &f->vec[fold_col_for(f, sd->cond[i], sift_vn_carries_nan(sd), 0)];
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
		(void) (f->a.is_table ? (sift_agg_input_init_table(&in, f->a.host), 0)
							  : (sift_agg_input_init_rel(&in, f->a.host), 0),
				f->residual != NIL
					? (f->bq_prefix = sift_agg_bq_open(f->cx, f->residual, &in, fold_bq_col, f, NULL, false))
					: NULL,
				spec->vqual != NIL
					? ((f->bq = sift_agg_bq_open(f->cx, spec->vqual, &in, fold_bq_col, f, spec->exec,
												 spec->vqual_ordered)),
					   sift_agg_bq_limit_text_pruning(f->bq, spec->vqual_prune_n, list_length(spec->vqual)),
					   (f->bq_uncast = sift_agg_bq_open_uncast(f->cx, spec->vqual, &in, fold_bq_col, f, spec->exec,
															   spec->vqual_ordered)))
					: NULL);
	}
	for (int k = 0; k < f->nderived; k++)
		if (f->derived[k].d->kind == SVD_PG_EXPR)
			f->derived[k].pg = sift_agg_pgexpr_bind(f->cx, spec, f->derived[k].d, fold_bq_col, f, f->derived[k].pgin);
	f->bins = palloc0_array(FoldBin, Max(spec->nbins, 1));
	for (int b = 0; b < spec->nbins; b++)
		(void) ((f->bins[f->nbins] =
					 (FoldBin){.key = spec->bin[b].key,
							   .bin = sift_agg_datebin(&spec->bin[b]),
							   .src = f->keyvec[spec->bin[b].key],
							   .out = MemoryContextAllocAligned(f->cx, add_size(mul_size(SIFT_VEC_LEN, sizeof(int64)), SIFT_VEC_PAD),
																SIFT_VEC_ALIGN, 0)}),
				(f->keyvec[spec->bin[b].key] = &f->bins[f->nbins++].vec));
	if (sift_agg_ext_piped(x)) {
		int nbin = f->in.ncols + f->nderived, nfact = nbin + f->nbins + (f->a.rows != NULL);
		SiftVecType *type = palloc_array(SiftVecType, Max(nfact, 1));
		f->fact = palloc_array(SiftVec *, Max(nfact, 1));
		for (int i = 0; i < f->in.ncols; i++)
			(void) ((type[i] = f->in.col[i].type), (f->fact[i] = &f->vec[i]));
		for (int k = 0; k < f->nderived; k++)
			(void) ((type[f->in.ncols + k] = sift_agg_derive_vec_type(spec, f->derived[k].d)), (f->fact[f->in.ncols + k] = &f->derived[k].out.vec));
		for (int b = 0; b < f->nbins; b++)
			(void) ((type[nbin + b] = SVEC_I64), (f->fact[nbin + b] = &f->bins[b].vec));
		(void) (f->a.rows ? ((type[nfact - 1] = SVEC_I64),
							 (f->tidvec = (SiftVec){.type = SVEC_I64,
													.all_valid = true,
													.dense = true,
													.data = MemoryContextAllocAligned(
														f->cx, add_size(mul_size(SIFT_VEC_LEN, sizeof(uint64)), SIFT_VEC_PAD),
														SIFT_VEC_ALIGN, 0)}),
							 (f->fact[nfact - 1] = &f->tidvec))
						  : NULL,
				(f->pipe = sift_agg_pipe_new(f->cx, spec, f->a.group, f->a.rows, nfact, type)),
				sift_agg_pipe_take_emit(f->pipe, &f->a.emit, &f->a.emit_arg),
				sift_agg_star_attach(f->a.star, f->pipe));
		for (int d = 0; d < x->ndims; d++) {
			for (int k = 0; k < x->dim[d].nkeys; k++)
				if (sift_agg_xdim_key_is_col(&x->dim[d], k)) {
					SiftAggCol key = sift_agg_xdim_key_col(&x->dim[d], k);
					f->pipe->fslot[d][k] = fold_slot_of(f, &key, key.scale == SIFT_AGG_SCALE_DATUM);
				}
			f->pipe->found_slot[d] = sift_agg_star_found_col(f->a.star, d, &flag) ? fold_slot_of(f, &flag, false) : -1;
		}
		for (int i = 0; i < x->nrcol; i++)
			f->pipe->rslot[i] = fold_slot_of(f, &x->rcol[i], true);
		for (int i = 0; i < spec->nkeys; i++)
			f->pipe->key_slot[i] = fold_slot_of(f, &spec->key[i], sift_agg_key_takes_nan(spec, i));
		for (int b = 0; b < f->nbins; b++)
			f->pipe->key_slot[f->bins[b].key] = nbin + b;
		for (int v = 0; v < nvec; v++)
			f->pipe->arg_slot[v] = sift_agg_vec_col(spec, v) ? fold_slot_of(f, sift_agg_vec_col(spec, v), sift_agg_vec_takes_nan(spec, v)) : -1;
	}
}
static Var *fold_heap_var(Relation index, int att) {
	SIFT_INVARIANT(att >= 1 && att <= index->rd_index->indnatts, "fold_heap_var: index attno %d out of range", att);
	AttrNumber ha = index->rd_index->indkey.values[att - 1];
	Oid tid, coll;
	int32 tm;
	if (ha == 0)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a scan key of index \"%s\" is on an expression the stored columns do not give", RelationGetRelationName(index)), errhint("Run the statement with sift.enable_agg = off.")));
	return get_atttypetypmodcoll(index->rd_index->indrelid, ha, &tid, &tm, &coll), makeVar(1, ha, getBaseType(tid), tm, coll, 0);
}
static Node *fold_key_clause(Relation index, const ScanKeyData *k) {
	Var *var = fold_heap_var(index, k->sk_attno);
	int a = k->sk_attno - 1, base = k->sk_strategy == COL_STRAT_NE ? BTEqualStrategyNumber : k->sk_strategy == COL_STRAT_NOT_LIKE ? COL_STRAT_LIKE : k->sk_strategy;
	Oid right = OidIsValid(k->sk_subtype) ? k->sk_subtype : var->vartype;
	int16 tl;
	bool bv;
	if (k->sk_flags & (SK_SEARCHNULL | SK_SEARCHNOTNULL)) {
		NullTest *nt = makeNode(NullTest);
		Var *arg = var;
		if (var->vartype == JSONBOID) {
			const SiftColSchema *sch = sift_col_rel_private(index, CurrentMemoryContext)->schema;
			arg = NULL;
			for (int c = 0; c < sch->ncols && !arg; c++)
				if (sch->cols[c].attno == k->sk_attno && sift_col_def_is_present(&sch->cols[c]))
					arg = makeVar(1, SIFT_AGG_JHELD_VATT + c, INT8OID, -1, InvalidOid, 0);
			if (!arg)
				ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a scan key of index \"%s\" tests a document that has no presence leaf", RelationGetRelationName(index)), errhint("Run the statement with sift.enable_agg = off.")));
		}
		return (nt->arg = (Expr *) arg), (nt->nulltesttype = (k->sk_flags & SK_SEARCHNULL) ? IS_NULL : IS_NOT_NULL), (Node *) nt;
	}
	Oid opno = get_opfamily_member(index->rd_opfamily[a], var->vartype, right, base);
	if (!OidIsValid(opno) && index->rd_opcintype[a] != var->vartype)
		opno = get_opfamily_member(index->rd_opfamily[a], index->rd_opcintype[a], right, base);
	if (base != k->sk_strategy && OidIsValid(opno))
		opno = get_negator(opno);
	if (!OidIsValid(opno))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a scan key of index \"%s\" is not one the stored columns decide", RelationGetRelationName(index)), errhint("Run the statement with sift.enable_agg = off.")));
	if (k->sk_flags & SK_SEARCHARRAY) {
		ScalarArrayOpExpr *sa = makeNode(ScalarArrayOpExpr);
		Oid arr = get_array_type(right);
		return get_typlenbyval(arr, &tl, &bv), (sa->opno = opno), (sa->opfuncid = get_opcode(opno)),
			   (sa->useOr = true), (sa->inputcollid = k->sk_collation),
			   (sa->args = list_make2(
					var, makeConst(arr, -1, InvalidOid, tl, k->sk_argument, (k->sk_flags & SK_ISNULL) != 0, bv))),
			   (Node *) sa;
	}
	return get_typlenbyval(right, &tl, &bv), (Node *) make_opclause(opno, BOOLOID, false, (Expr *) var, (Expr *) makeConst(right, -1, k->sk_collation, tl, k->sk_argument, (k->sk_flags & SK_ISNULL) != 0, bv), InvalidOid, k->sk_collation);
}
static Node *fold_heap_vars_mut(Node *node, Relation host) {
	if (!node || IsA(node, RestrictInfo))
		return node ? fold_heap_vars_mut((Node *) ((RestrictInfo *) node)->clause, host) : NULL;
	if (IsA(node, Var) && ((Var *) node)->varno == INDEX_VAR) {
		Var *v = copyObject((Var *) node);
		return (v->varno = v->varnosyn = 1), (host->rd_index ? (v->varattno = v->varattnosyn = fold_heap_var(host, v->varattno)->varattno) : 0), (Node *) v;
	}
	return expression_tree_mutator(node, fold_heap_vars_mut, host);
}
int sift_srcfold_bounds(const SiftAggVexpr *q, SiftSrcBound *o) {
	int nb = q->nbounds;
	for (int i = 0; i < nb; i++) {
		const SiftAggBound *b = &q->bound[i];
		o[i] = (SiftSrcBound) {.slot = b->slot, .has_lo = b->has_lo, .has_hi = b->has_hi, .lo = b->lo, .hi = b->hi, .isnull = false};
	}
	for (int i = 0; i < q->ninsets; i++)
		o[nb + i] = (SiftSrcBound) {.slot = q->inset[i].slot, .has_lo = true, .lo = q->inset[i].vmin, .has_hi = true, .hi = q->inset[i].vmax, .nvals = q->inset[i].n, .vals = q->inset[i].vals};
	return nb + q->ninsets;
}
void sift_cm_fold_chunk(void *stats, void *p1) {
	((SiftAggScanStats *) stats)->chunks++;
	((SiftAggScanStats *) stats)->bridge_tids += ((const SiftTidBridge *) p1)->ntids;
}
const SiftAggInput *sift_srcfold_input(const SiftSrcFold *f) { return &f->in; }
bool sift_srcfold_joins_none(const SiftSrcFold *f) { return f->pipe && sift_agg_star_joins_none(f->a.star); }
int sift_srcfold_nranges(const SiftAggVexpr *quals, int i0) { return ((const SiftAggVexpr *) quals)->set[i0].nranges; }
int sift_srcfold_nsets(const SiftAggVexpr *quals) { return ((const SiftAggVexpr *) quals)->nsets; }
int sift_srcfold_range(const SiftAggVexpr *quals, int set, int range, SiftSrcBound *out) {
	const SiftAggRange *r = &quals->set[set].range[range];
	for (int i = 0; i < r->nbounds; i++) {
		const SiftAggBound *b = &r->bound[i];
		out[i] = (SiftSrcBound) {.slot = b->slot, .has_lo = b->has_lo, .has_hi = b->has_hi,
			.lo = b->lo, .hi = b->hi, .isnull = b->isnull};
	}
	return r->nbounds;
}
void sift_srcfold_set_into(SiftSrcFold *f, struct SiftAggGroup *into) { f->into = into; }
const uint64 *sift_srcfold_tags(const SiftSrcFold *f) { return f->tag; }
SiftStatus sift_cm_fold_arm(void *arms, int64 i0, void *common, SiftSrcOpen open_fn, void *open_arg, SiftErrBuf *eb) {
	CF_TRY(eb, const SiftAggScanArm *arm = &((const SiftAggScanArm *) arms)[(int) i0];
	const SiftSrcFoldArgs *cm = common;
	SiftSrcFoldArgs a = *cm;
	(a.spec = arm->spec), (a.group = arm->group), (a.stats = arm->stats), (a.gate = cm->is_table ? NULL : arm->gate), (a.star = arm->star), (cm->is_table ? (a.quals = sift_srcfold_heap_quals(cm->host, arm->spec->indexqual)) : NIL);
	SiftSrcFold *af = sift_srcfold_new(&a, sift_mem_allocset_create(CurrentMemoryContext, "sift source fold arm"));
	sift_srcfold_run(af, open_fn, open_arg), sift_srcfold_finish(af), sift_cache_delete_context(af->cx));
}
int64 sift_cm_fold_arm_count(void *cohort) { return ((const SiftAggFuseCohort *) cohort)->narms; }
typedef struct CmFoldBatch {
	void *selection;
	void *mask;
	void *state;
	void *vectors;
	uint64 rows;
	int64 ncols;
	bool count_only;
	bool prefix;
	bool qualified;
	bool gated;
} CmFoldBatch;
CmFoldBatch sift_cm_fold_batch(void *p0, void *p1) {
	CmFoldBatch result = {0};
	SiftSrcFold *f = p0;
	const SiftAggBatch *b = p1;
	(f->a.stats->batches++, (f->tag = b->tag), (result.selection = &f->bs), (result.mask = (void *) b->mask),
	 (result.state = f->rs), (result.vectors = f->vec), (result.rows = b->n), (result.ncols = f->in.ncols),
	 (result.count_only = f->count_only), (result.prefix = f->bq_prefix != NULL),
	 (result.qualified = f->bq != NULL), (result.gated = f->a.gate != NULL));
	return result;
}
SiftStatus sift_cm_fold_bind(void *p0, bool *result_out, SiftErrBuf *eb) {
	CF_TRY(eb, SiftSrcFold *f = p0;
	(fold_bind_cols(f), (*result_out = f->bq != NULL)));
}
SiftStatus sift_cm_fold_union_rows(SiftSrcFold *f, uint64 rows, SiftErrBuf *eb) { CF_TRY(eb, sift_clause_union_rows(f->gate_clause, f->argvec + sift_agg_spec_fvec(f->a.spec), f->bs.n_raw, f->bs.mask, rows, 0, f->gated_scratch)); }
SiftStatus sift_cm_fold_refuse_nan(SiftSrcFold *f, uint64 column, SiftErrBuf *eb) { CF_TRY(eb, sift_agg_refuse_nan(&f->vec[column], &f->bs)); }
SiftStatus sift_cm_fold_close(void *src, SiftErrBuf *eb) { CF_TRY(eb, ((SiftAggSource *) src)->close(src)); }
typedef struct CmFoldColumns {
	void *columns;
	void *raises;
	void *tags;
	void *scratch;
	bool uncast;
} CmFoldColumns;
CmFoldColumns sift_cm_fold_columns(void *p0, void *p1) {
	CmFoldColumns result = {0};
	SiftSrcFold *f = p0;
	const SiftAggBatch *b = p1;
	((result.columns = (void *) b->col), (result.raises = (void *) b->raises), (result.tags = (void *) f->tag),
	 (result.scratch = f->gated_scratch), (result.uncast = f->bq_uncast != NULL));
	return result;
}
SiftStatus sift_cm_fold_count(void *p0, uint64 u0, SiftErrBuf *eb) {
	CF_TRY(eb, SiftSrcFold *f = p0;
	sift_agg_group_add_rows(f->a.group, (uint16) u0));
}
SiftStatus sift_cm_fold_counts(void *p0, void *p1, bool has_raise, int64 rcol, uint64 rtag, void *p2, void *cur, bool *result_out, SiftErrBuf *eb) {
	CF_TRY(eb, SiftSrcFold *f = p0;
	SiftAggSource *src = p1;
	if (has_raise)
	src->raise(src, (int) rcol, rtag);
	if ((*result_out = src->granules != NULL)) {
	SiftAggGranCounts g = {0};
	SiftAggScanStats *s = f->a.stats;
	uint64 st[10] = {s->grans, s->grans_pruned_zone, s->grans_pruned_skip, s->grans_pruned_search, s->bridge_rows, s->rows, s->heap_vet_rows, s->log_vet_rows, s->heap_reread_rows, s->point_rows};
	src->granules(src, &g);
	uint64 cu[10] = {g.read, g.pruned_zone, g.pruned_skip, g.pruned_search, g.bridge_rows, g.rows, g.vetted, g.log_vetted, g.reread, g.point_rows};
	memcpy(p2, st, sizeof(st)), memcpy(cur, cu, sizeof(cu));
	});
}
SiftStatus sift_cm_fold_create(void *args, void *p1, void *p2, void *own, void **out_p4, void **out_p5, bool *out_b0, SiftErrBuf *eb) {
	CF_TRY(eb, SiftSrcFold * f;
	const SiftSrcFoldArgs *a = args;
		   MemoryContext cx = p1, old = MemoryContextSwitchTo(cx);
		   f = sift_palloc0_aligned(SiftSrcFold, 1);
		   (f->a = *a), (f->cx = cx), (f->rs = p2),
		   (f->own = own), fold_setup_quals(f),
		   (f->count_only = !a->gate && !a->spec->scope_weights && !a->emit && !a->spec->rows && !a->spec->ext &&
							a->spec->vqual == NIL && f->residual == NIL && sift_agg_spec_count_only(a->spec)),
		   /* check-memory: allow one pointer per grouping key in the aggregate plan */
		   (f->keyvec = palloc0_array(SiftVec *, Max(a->spec->nkeys, 1))),
		   (f->argvec = palloc0_array(SiftVec *, Max(sift_agg_spec_nvec(a->spec), 1))), (*out_p4 = f),
		   (*out_p5 = old), (*out_b0 = f->count_only);
	); }
SiftStatus sift_cm_fold_derive(void *p0, SiftErrBuf *eb) {
	CF_TRY(eb, SiftSrcFold *f = p0;
		   (sift_agg_derive_batch(f->pipe	   ? NULL
								  : !f->a.emit ? f->a.group
											   : f->into,
								  f->derived, f->nderived, &f->bs, f->argvec),
			(f->a.spec->affine ? (sift_vx_affine_check(f->a.spec, f->keyvec[0], &f->bs), 0) : 0)));
}
SiftStatus sift_cm_fold_drain(void *p0, void *p1, SiftErrBuf *eb) {
	CF_TRY(eb, SiftSrcFold *f = p0;
	SiftAggSource *src = p1;
	SiftAggBatch b;
	SiftErrCtx ctx;
	sift_errctx_push(&ctx, RelationGetRelid(f->a.host));
	PG_TRY();
	{
	while (src->next(src, &b))
	sift_srcfold_batch(f, &b);
	}
	PG_FINALLY();
	{
	sift_errctx_pop(&ctx);
	}
	PG_END_TRY());
}
typedef struct CmFoldDrainInfo {
	bool no_joins;
	void *state;
} CmFoldDrainInfo;
CmFoldDrainInfo sift_cm_fold_drain_info(void *p0) {
	CmFoldDrainInfo result = {0};
	SiftSrcFold *f = p0;
	((result.no_joins = f->pipe && sift_agg_star_joins_none(f->a.star)), (result.state = f->rs));
	return result;
}
SiftStatus sift_cm_fold_emit(void *p0, uint64 b_n, SiftErrBuf *eb) {
	CF_TRY(
		eb, SiftSrcFold *f = p0; for (int i = 0; i < f->nbins; i++) {
			FoldBin *bn = &f->bins[i];
			uint32 er;
			sift_datebin_raise(sift_datebin_batch(&bn->bin, &f->bs, bn->src, bn->out, &er)), (bn->vec = *bn->src),
				(bn->vec.data = bn->out), (bn->vec.type = SVEC_I64);
		}(void) (f->a.emit && f->scope_member
					 ? (sift_agg_scope_emit(f->a.spec->scope_weights, f->scope_member, &f->bs, f->keyvec, f->argvec,
											f->a.emit, f->a.emit_arg),
						0)
				 : f->a.emit	   ? (f->a.emit(f->a.emit_arg, &f->bs, f->keyvec, f->argvec), 0)
				 : f->pipe		   ? ((f->a.rows ? (memcpy(f->tidvec.data, f->tag, (size_t) b_n * sizeof(uint64)),
													(f->tidvec.len = (uint16) b_n))
												 : 0),
									  sift_agg_pipe_run(f->pipe, f->fact, &f->bs), 0)
				 : f->scope_member ? (sift_agg_scope_fold(f->a.spec->scope_weights, f->scope_member, f->a.group,
														  &f->bs, f->keyvec, f->argvec),
									  0)
								   : (sift_agg_group_update(f->a.group, &f->bs, f->keyvec, f->argvec), 0)));
}
SiftStatus sift_cm_fold_filter(void *p0, SiftErrBuf *eb) {
	CF_TRY(eb, SiftSrcFold *f = p0;
	sift_agg_bq_filter(f->bq, &f->bs));
}
SiftStatus sift_cm_fold_finish(void *p0, SiftErrBuf *eb) {
	CF_TRY(eb, SiftSrcFold *f = p0;
	sift_agg_pipe_finish(f->pipe));
}
SiftStatus sift_cm_fold_gate(void *p0, void *allowed, SiftErrBuf *eb) {
	CF_TRY(eb, SiftSrcFold *f = p0;
		   sift_clause_eval(f->a.gate, f->argvec + sift_agg_spec_fvec(f->a.spec), f->bs.n_raw, NULL, allowed));
}
SiftStatus sift_cm_fold_gates(void *fold, SiftErrBuf *eb) {
	CF_TRY(eb, SiftSrcFold *f = fold;
	f->gate_clause = palloc_array(SiftClause, f->a.spec->nfilters); /* check-memory: allow bounded by unit, granule, plan, or directory size */
	for (int g = 0; g < f->a.spec->nfilters; g++)
	if (!sift_agg_clause_bind(f->cx, list_nth(f->a.spec->filter, g), f->a.spec, &f->gate_clause[g]))
	SIFT_INVARIANT(false, "the FILTER clause %d of the aggregate scan of %s is not compiled", g, sift_rel_label(f->a.spec->relid)));
}
SiftStatus sift_cm_fold_heap_quals(void *indexqual, void *host, void **result_out, SiftErrBuf *eb) {
	CF_TRY(eb, List *q = NIL;
		   foreach_ptr(Node, n, (const List *) indexqual) q = lappend(q, fold_heap_vars_mut(n, host));
		   *result_out = q);
}
SiftStatus sift_cm_fold_open(void *p0, SiftSrcOpen open_fn, void *open_arg, void **result_out, SiftErrBuf *eb) {
	CF_TRY(eb, SiftSrcFold *f = p0; (*result_out = f->src = open_fn(
										 open_arg, &f->in, f->quals, f->bq_prefix ? f->bq_prefix : f->bq)));
}
SiftStatus sift_cm_fold_prefix(void *p0, SiftErrBuf *eb) {
	CF_TRY(eb, SiftSrcFold *f = p0;
	sift_agg_bq_filter(f->bq_prefix, &f->bs));
}
SiftStatus sift_cm_fold_scan_end(void *p0, SiftErrBuf *eb) {
	CF_TRY(eb, SiftSrcFold *f = p0;
	(f->pipe ? (sift_agg_star_scan_end(f->a.star, f->pipe), 0) : 0));
}
SiftStatus
sift_cm_fold_scan_quals(int64 nkeys, void *keys, void *p0, void **result_out, SiftErrBuf *eb)
{
	CF_TRY(eb, List *q = NIL;
		   for (int i = 0; i < (int) nkeys; i++) if (((ScanKey) keys)[i].sk_strategy != COL_STRAT_JSONB_EXISTS &&
													 ((ScanKey) keys)[i].sk_strategy != COL_STRAT_JSONB_TYPE) q =
			   lappend(q, fold_key_clause(p0, &((ScanKey) keys)[i]));
		   *result_out = q);
}
void * sift_cm_fold_state(void *p0) {
	SiftSrcFold *f = p0;
	return f->rs;
}
SiftStatus sift_cm_fold_uncast(void *p0, void *p1, SiftErrBuf *eb) {
	CF_TRY(eb, SiftSrcFold *f = p0;
	sift_agg_bq_filter(f->bq_uncast, p1));
}
void sift_cm_fold_update_stats(void *p0, void *p1) {
	SiftSrcFold *f = p0;
	const uint64 *a = p1;
	SiftAggScanStats *s = f->a.stats;
	s->grans = a[0];
	s->grans_pruned_zone = a[1];
	s->grans_pruned_skip = a[2];
	s->grans_pruned_search = a[3];
	s->bridge_rows = a[4];
	s->rows = a[5];
	s->heap_vet_rows = a[6];
	s->log_vet_rows = a[7];
	s->heap_reread_rows = a[8];
	s->point_rows = a[9];
}
SiftStatus
sift_cm_fold_vectors(void *p0, void *old_cx, SiftErrBuf *eb)
{
	CF_TRY(
		eb, SiftSrcFold *f = p0; for (int i = 0; i < f->in.ncols; i++) {
			f->vec[i].type = f->in.col[i].type;
			SIFT_INVARIANT(f->in.col[i].path == NIL || f->residual == NIL,
						   "a member of a document of %s is read for rows a qual of the fold leaves out",
						   sift_rel_label(f->a.spec->relid));
		} MemoryContextSwitchTo(old_cx));
}

static bool bm25a_same_key(Relation idx, const Datum *a, const bool *an, const Datum *b, const bool *bn) {
	for (int k = 0; k < IndexRelationGetNumberOfKeyAttributes(idx); k++) {
		TypeCacheEntry *tc;
		if (an[k] || bn[k]) {
			if (an[k] != bn[k])
				return false;
			continue;
		}
		tc = lookup_type_cache(TupleDescAttr(RelationGetDescr(idx), k)->atttypid, TYPECACHE_EQ_OPR_FINFO);
		if (!OidIsValid(tc->eq_opr))
			ereport(ERROR, (errcode(ERRCODE_UNDEFINED_FUNCTION), errmsg("could not identify an equality operator for type %s", format_type_be(tc->type_id))));
		if (!DatumGetBool(FunctionCall2Coll(&tc->eq_opr_finfo, idx->rd_indcollation[k], a[k], b[k])))
			return false;
	}
	return true;
}

BM25_REQUEST_BEGIN(bm25_pg_probe_begin, Bm25PgProbeBegin)
		Relation h = a->heap, idx = a->index;
		IndexInfo *ii = BuildIndexInfo(idx);
		EState *es = CreateExecutorState();
		a->info = ii;
		a->estate = es;
		a->slot = a->copy_slot ? MakeSingleTupleTableSlot(CreateTupleDescCopyConstr(RelationGetDescr(h)),
														  table_slot_callbacks(h))
							   : table_slot_create(h, NULL);
		a->fetch = a->copy_slot ? NULL : sift_table_index_fetch_begin(h);
		a->predicate = ii->ii_Predicate ? ExecPrepareQual(ii->ii_Predicate, es) : NULL;
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_probe_row, Bm25PgProbeRow)
		SnapshotData dirty;
		ItemPointerData tid;
		Datum rv[INDEX_MAX_KEYS];
		bool rn[INDEX_MAX_KEYS], ag = false, ad = false;
		const Bm25PgProbeBegin *p = a->probe;
		EState *es = p->estate;
		TupleTableSlot *sl = p->slot;
		InitDirtySnapshot(dirty);
		ItemPointerSet(&tid, a->block, a->offset);
		a->status = 0;
		a->found = table_index_fetch_tuple(p->fetch, &tid, &dirty, sl, &ag, &ad);
		if (a->found) {
			ExprContext *ec = GetPerTupleExprContext(es);
			if (a->values) {
				ResetExprContext(ec);
				ec->ecxt_scantuple = sl;
				FormIndexDatum(p->info, sl, es, a->values, a->isnull);
			} else if (TransactionIdIsValid(dirty.xmin))
				a->status = 2;
			else {
				ResetExprContext(ec);
				ec->ecxt_scantuple = sl;
				if (!p->predicate || ExecQual(p->predicate, ec)) {
					FormIndexDatum(p->info, sl, es, rv, rn);
					if (bm25a_same_key(p->index, a->keys, a->nulls, rv, rn))
						a->status = !TransactionIdIsValid(dirty.xmax) ? 1 : 2;
				}
			}
			if (a->status == 2) {
				a->xid = TransactionIdIsValid(dirty.xmin) ? dirty.xmin : dirty.xmax;
				a->token = dirty.speculativeToken;
			}
		}
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_unique_error, Bm25PgUniqueError)
		Relation h = a->heap, idx = a->index;
		ereport(ERROR, (errcode(ERRCODE_UNIQUE_VIOLATION),
						a->building ? errmsg("could not create unique index \"%s\"", RelationGetRelationName(idx))
								: errmsg("duplicate key value violates unique constraint \"%s\"",
										 RelationGetRelationName(idx)),
						a->detail ? errdetail(a->building ? "Key %s is duplicated." : "Key %s already exists.",
											(const char *) a->detail)
								: 0,
						errtableconstraint(h, RelationGetRelationName(idx))));
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_directory, Bm25PgDirectory)
		SiftDirSnapshot *dir = sift_dir_read_memo(a->index);
		if (sift_dir_layout_differs(dir, (uint32) a->flags))
			sift_lane_layout_error(a->index, "analyzer options");
		*(Bm25aDirMeta *) a->meta = (Bm25aDirMeta) {dir->version, dir->nsegs, dir->meta.flags, false};
		a->directory = dir;
BM25_REQUEST_END
BM25_REQUEST_BEGIN(bm25_pg_column_info, Bm25PgColumnInfo)
		Form_pg_attribute att = TupleDescAttr(RelationGetDescr((Relation) a->index), (int) a->column);
		a->name = NameStr(att->attname);
		a->type_id = att->atttypid;
BM25_REQUEST_END
SiftStatus sift_cm_peek_format(void *idx, uint64 *out_u0, uint64 *out_u1, uint64 *out_u2, SiftErrBuf *eb) { CF_TRY(eb, SiftMetaPeek p = sift_meta_peek_format(idx); ((*out_u0 = p.status), (*out_u1 = p.major), (*out_u2 = p.flags))); }
SiftStatus sift_cm_refuse_alter(void *p0, void *p1, SiftErrBuf *eb) { CF_TRY(eb, sift_lane_alter_refuse(p0, p1)); }
SiftStatus sift_cm_relation_oid(uint64 hoid, const void *schema, const void *name, int64 lockmode, bool missing_ok, uint64 *result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = sift_conn_relation_oid((Oid) hoid, schema, name, (LOCKMODE) lockmode, missing_ok))); }
SiftStatus sift_cm_relation_options(void *p0, bool *out_b0, uint64 *out_u0, SiftErrBuf *eb) {
	CF_TRY(eb, Oid rid = RelationGetRelid((Relation) p0); HeapTuple t = SearchSysCache1(RELOID, ObjectIdGetDatum(rid));
		SIFT_INVARIANT(HeapTupleIsValid(t), "sift_col: the pg_class row of index %u exists", rid);
		Datum d = SysCacheGetAttr(RELOID, t, Anum_pg_class_reloptions, out_b0);
		(*out_u0 = *out_b0 ? 0 : PointerGetDatum(PG_DETOAST_DATUM_COPY(d))), ReleaseSysCache(t));
}
SiftStatus sift_cm_root_tuples(void *p0, uint64 blk, void *p1, SiftErrBuf *eb) { CF_TRY(eb, Buffer buf = ReadBuffer(p0, (BlockNumber) blk); LockBuffer(buf, BUFFER_LOCK_SHARE), heap_get_root_tuples(BufferGetPage(buf), p1), UnlockReleaseBuffer(buf)); }
static int handed_pattern(const char *pat, bool infix, char **hpat) { int kind; SIFT_RS_CALL(NULL, sift_rs_col_like_handed_pattern(pat, (int) strlen(pat), infix, hpat, &kind, &_sift_eb)); return kind; }
SiftStatus sift_r3_pred_handed_sel_try(void *root, void *p1, bool infix, double *out_sel, SiftErrBuf *err) {
	CF_TRY(err, const IndexPath *path = p1; List *quals = NIL;
		foreach_node(IndexClause, ic, path->indexclauses)
			foreach_node(RestrictInfo, ri, ic->indexquals) {
				const OpExpr *oe = (const OpExpr *) ri->clause; Expr *handed = NULL;
				if (IsA(oe, OpExpr) && list_length(oe->args) == 2 && IsA(lsecond(oe->args), Const) && !((const Const *) lsecond(oe->args))->constisnull && get_op_opfamily_strategy(oe->opno, path->indexinfo->opfamily[ic->indexcol]) == COL_STRAT_LIKE) {
					const Const *cn = lsecond(oe->args); char *hpat = NULL; int kind = handed_pattern(TextDatumGetCString(cn->constvalue), infix, &hpat);
					if (kind == 1) handed = make_opclause(oe->opno, oe->opresulttype, false, linitial(oe->args), (Expr *) makeConst(cn->consttype, cn->consttypmod, cn->constcollid, -1, CStringGetTextDatum(hpat), false, false), oe->opcollid, oe->inputcollid);
					else if (kind == 2) { NullTest *nt = makeNode(NullTest); nt->arg = linitial(oe->args); nt->nulltesttype = IS_NOT_NULL; nt->location = -1; handed = (Expr *) nt; }
				}
				quals = lappend(quals, handed ? (Node *) handed : (Node *) ri);
			}
		*out_sel = quals == NIL ? 1.0 : clauselist_selectivity(root, quals, path->indexinfo->rel->relid, JOIN_INNER, NULL));
}
SiftStatus sift_cm_sql_callback(bool b2, uint64 relid, uint64 u1, int64 sql_fn, void *fcinfo, uint64 *result_out, SiftErrBuf *eb) {
	CF_TRY(eb, SiftErrCtx ctx; (void)(b2 ? (sift_errctx_push_diagnostic(&ctx, (Oid) relid), 0) : 0, (*result_out = sift_col_ops_of_major((uint16) u1)->sql((SiftColSqlFn) sql_fn, fcinfo)), b2 ? (sift_errctx_pop(&ctx), 0) : 0));
}
SiftStatus sift_cm_storage_info(void *p0, bool *out_b0, bool *out_b1, bool *out_b2, void **out_p1, SiftErrBuf *eb) {
	CF_TRY(eb, SiftApiAm am; Relation rel = p0; (*out_b0 = sift_api_am_of(rel, &am) && am != SIFT_API_BM25), (*out_b1 = *out_b0 && sift_api_am_is_derived(am)), (*out_b2 = RELKIND_HAS_STORAGE(rel->rd_rel->relkind)), (*out_p1 = *out_b1 ? (void *) sift_api_am_name(am) : NULL));
}
SiftStatus sift_r3_pred_tz_to_date_try(size_t d, int32 *out_day, bool *out_valid_neighbors, SiftErrBuf *err) { CF_TRY(err, DateADT day = DatumGetDateADT(DirectFunctionCall1(timestamptz_date, (Datum) d)); ((*out_day = day), (*out_valid_neighbors = IS_VALID_DATE(day - 1) && IS_VALID_DATE(day + 1)))); }
SiftStatus sift_r3_lock_wait_for_lockers_try(uint32 relid, int mode, SiftErrBuf *err) { CF_TRY(err, LOCKTAG tag; SET_LOCKTAG_RELATION(tag, MyDatabaseId, (Oid) relid); WaitForLockers(tag, (LOCKMODE) mode, false)); }
SiftStatus sift_cm_reindex_heap(uint64 copy, uint64 u1, uint64 *result_out, SiftErrBuf *eb) {
	CF_TRY(eb, if (ActivePortal && ActivePortal->commandTag == CMDTAG_REINDEX) {
		CommandCounterIncrement();
		if (get_rel_relam((Oid) copy) == (Oid) u1 && get_rel_relkind((Oid) copy) == RELKIND_INDEX) {
			HeapTuple tup = SearchSysCache1(INDEXRELID, ObjectIdGetDatum((Oid) copy));
			SIFT_INVARIANT(HeapTupleIsValid(tup), "created index has no pg_index row");
			(*result_out = ((Form_pg_index) GETSTRUCT(tup))->indisready ? InvalidOid : ((Form_pg_index) GETSTRUCT(tup))->indrelid), ReleaseSysCache(tup);
		}
	});
}
SiftStatus sift_r3_th_drop_trigger(void *index, uint32 trig_oid, SiftErrBuf *err) { CF_TRY(err, sift_undepend(RelationRelationId, RelationGetRelid((Relation) index), DEPENDENCY_NORMAL, TriggerRelationId, (Oid) trig_oid), CommandCounterIncrement(), sift_col_track_delete_trigger((Oid) trig_oid)); }
SiftStatus sift_r3_th_enable_trigger(void *p0, uint32 relid, void *name, SiftErrBuf *err) {
	CF_TRY(err, Relation heap = p0, rel = (Oid) relid == RelationGetRelid(heap) ? heap : table_open((Oid) relid, AccessShareLock);
		(void)(EnableDisableTrigger(rel, name, InvalidOid, TRIGGER_FIRES_ALWAYS, false, false, ShareRowExclusiveLock), rel != heap ? (table_close(rel, NoLock), 0) : 0));
}
SiftStatus sift_r3_th_lock_to_arm_heap(void *heap, uint32 relid, SiftErrBuf *err) {
	CF_TRY(err, (!CheckRelationLockedByMe(heap, ShareRowExclusiveLock, true) && !ConditionalLockRelationOid((Oid) relid, ShareRowExclusiveLock) ? (sift_col_drain_writers((Oid) relid, ShareRowExclusiveLock), LockRelationOid((Oid) relid, ShareRowExclusiveLock), 0) : 0));
}
SiftStatus sift_r3_th_open_copy_origin(void *p0, void *index, uint32 origin, void **orig_out, SiftErrBuf *err) {
	*orig_out = NULL;
	CF_TRY(err, Relation heap = p0, idx = index, o = OidIsValid((Oid) origin) && (Oid) origin != RelationGetRelid(idx) ? try_relation_open((Oid) origin, AccessShareLock) : NULL;
		if (o) {
			Form_pg_index a = idx->rd_index, b = o->rd_index;
			if (o->rd_rel->relkind == RELKIND_INDEX && o->rd_rel->relam == idx->rd_rel->relam && b->indrelid == RelationGetRelid(heap) && b->indnatts == a->indnatts && b->indnkeyatts == a->indnkeyatts && b->indisunique == a->indisunique &&
				memcmp(b->indkey.values, a->indkey.values, a->indnatts * sizeof(int16)) == 0 && memcmp(o->rd_opfamily, idx->rd_opfamily, a->indnkeyatts * sizeof(Oid)) == 0 && memcmp(o->rd_indcollation, idx->rd_indcollation, a->indnkeyatts * sizeof(Oid)) == 0 &&
				equal(RelationGetIndexExpressions(o), RelationGetIndexExpressions(idx)) && equal(RelationGetIndexPredicate(o), RelationGetIndexPredicate(idx))) *orig_out = o;
			else relation_close(o, AccessShareLock);
		});
}
SiftStatus sift_r3_th_subscribed(uint32 relid, bool *out, SiftErrBuf *err) {
	*out = false;
	CF_TRY(err, Relation volatile rel = NULL; SysScanDesc volatile scan = NULL; ScanKeyData key;
		PG_TRY(); { rel = table_open(SubscriptionRelRelationId, AccessShareLock); ScanKeyInit(&key, Anum_pg_subscription_rel_srrelid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum((Oid) relid)); scan = systable_beginscan(rel, InvalidOid, false, NULL, 1, &key); *out = HeapTupleIsValid(systable_getnext(scan)); }
		PG_FINALLY(); { (void)(scan ? (systable_endscan(scan), 0) : 0, rel ? (table_close(rel, AccessShareLock), 0) : 0); } PG_END_TRY());
}
SiftStatus sift_cm_names_am_name(uint64 info, void **result_out, SiftErrBuf *eb) { CF_TRY(eb, HeapTuple amtp = SearchSysCache1(AMOID, ObjectIdGetDatum((Oid) info)); (*result_out = HeapTupleIsValid(amtp) ? pstrdup(NameStr(((Form_pg_am) GETSTRUCT(amtp))->amname)) : NULL), (HeapTupleIsValid(amtp) ? (ReleaseSysCache(amtp), 0) : 0)); }
SiftStatus sift_cm_names_append_option(void *p1, void *text, void **result_out, SiftErrBuf *eb) { CF_TRY(eb, *result_out = lappend(*result_out, makeDefElem(pstrdup(p1), (Node *) makeString(text), -1))); }
SiftStatus sift_cm_names_before_ddl(void *fcinfo, uint64 *out_u0, void **out_p1, void **out_p2, SiftErrBuf *eb) {
	CF_TRY(eb, FunctionCallInfo fc = fcinfo;
		if (!CALLED_AS_EVENT_TRIGGER(fc)) ereport(ERROR, (errcode(ERRCODE_E_R_I_E_EVENT_TRIGGER_PROTOCOL_VIOLATED), errmsg("not fired by the event trigger manager")));
		Node *stmt = ((EventTriggerData *) fc->context)->parsetree;
		if (IsA(stmt, AlterTableStmt) && castNode(AlterTableStmt, stmt)->objtype == OBJECT_TABLE) sift_check_alter_table_deps(stmt, RangeVarGetRelid(castNode(AlterTableStmt, stmt)->relation, NoLock, true), AlterTableGetLockLevel(castNode(AlterTableStmt, stmt)->cmds));
		RangeVar *rv = IsA(stmt, AlterObjectSchemaStmt) && (((AlterObjectSchemaStmt *) stmt)->objectType == OBJECT_TABLE || ((AlterObjectSchemaStmt *) stmt)->objectType == OBJECT_MATVIEW) ? ((AlterObjectSchemaStmt *) stmt)->relation : NULL;
		Oid relid = rv ? RangeVarGetRelid(rv, NoLock, true) : InvalidOid; *out_u0 = relid;
		if (OidIsValid(relid)) (*out_p1 = sift_namespace_name(get_rel_namespace(relid))), (*out_p2 = sift_rel_name(relid)));
}
SiftStatus sift_cm_names_capture_identity(void *heap, void *p1, bool *out_b0, uint64 *out_u0, uint64 *out_u1, SiftErrBuf *eb) { CF_TRY(eb, uint32 bh = 0, sh = 0; ((*out_b0 = sift_derived_capture_identity(heap, p1, &bh, &sh)), (*out_u0 = bh), (*out_u1 = sh))); }
SiftStatus sift_cm_names_change_info(const void *p0, uint64 u0, int64 *out_i0, void **out_p1, void **out_p2, void **out_p3, uint64 *out_u1, SiftErrBuf *eb) {
	CF_TRY(eb, const Node *stmt = p0; Oid relid = (Oid) u0; const RenameStmt *rs = IsA(stmt, RenameStmt) ? (const RenameStmt *) stmt : NULL; const AlterObjectSchemaStmt *as = IsA(stmt, AlterObjectSchemaStmt) ? (const AlterObjectSchemaStmt *) stmt : NULL;
		(*out_i0 = 0), (OidIsValid(relid) ? (*out_p1 = sift_namespace_name(get_rel_namespace(relid))) : NULL);
		if (rs && (rs->renameType == OBJECT_SCHEMA || rs->renameType == OBJECT_COLUMN)) (*out_i0 = rs->renameType == OBJECT_SCHEMA ? 1 : 2), (*out_p2 = rs->subname), (*out_p3 = rs->newname);
		else if (rs && (rs->renameType == OBJECT_TABLE || rs->renameType == OBJECT_MATVIEW || rs->renameType == OBJECT_INDEX)) (*out_i0 = rs->renameType == OBJECT_INDEX ? 4 : 3), (*out_u1 = rs->renameType == OBJECT_INDEX && OidIsValid(relid) ? IndexGetRelation(relid, false) : InvalidOid), (*out_p2 = rs->relation->relname), (*out_p3 = rs->newname);
		else if (as && (as->objectType == OBJECT_TABLE || as->objectType == OBJECT_MATVIEW)) (*out_i0 = 5), (*out_p3 = as->newschema));
}
SiftStatus sift_cm_names_check_rename(void *p0, SiftStatus (*sift_rs_col_names_follow_ddl)(void *, SiftErrBuf *), SiftErrBuf *eb) {
	CF_TRY(eb, Node *stmt = p0; if (IsA(stmt, RenameStmt) || IsA(stmt, AlterObjectSchemaStmt)) {
		SIFT_INVARIANT(SPI_connect() == SPI_OK_CONNECT, "sift: SPI_connect failed"); sift_rs_names_set_following(true);
		PG_TRY(); { CF_CALL(NULL, sift_rs_col_names_follow_ddl(stmt, &_sift_eb)); } PG_FINALLY(); { sift_rs_names_set_following(false); sift_rs_names_before_clear(); } PG_END_TRY();
		SPI_finish();
	});
}
SiftStatus sift_cm_names_namespace(uint64 host, void **result_out, SiftErrBuf *eb) { CF_TRY(eb, *result_out = sift_namespace_name(get_rel_namespace((Oid) host))); }
SiftStatus sift_cm_names_parse_options(void *p0, void *from, void *to, uint64 *result_out, SiftErrBuf *eb) {
	CF_TRY(eb, FunctionCallInfo fcinfo = p0; ArrayType *a = PG_GETARG_ARRAYTYPE_P(0); Datum *elems; bool *nulls; int n;
		deconstruct_array_builtin(a, TEXTOID, &elems, &nulls, &n);
		for (int i = 0; i < n; i++) if (!nulls[i]) elems[i] = CStringGetTextDatum(sift_names_rewrite_expr(TextDatumGetCString(elems[i]), from, to));
		*result_out = PointerGetDatum(construct_md_array(elems, nulls, ARR_NDIM(a), ARR_DIMS(a), ARR_LBOUND(a), TEXTOID, -1, false, TYPALIGN_INT)));
}
SiftStatus sift_cm_names_positions(uint64 indexoid, int64 attno, void *p0, void **out_p1, int64 *out_i1, SiftErrBuf *eb) {
	CF_TRY(eb, Oid ioid = (Oid) indexoid; HeapTuple tp = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(ioid));
		SIFT_INVARIANT(HeapTupleIsValid(tp), "sift: cache lookup failed for index %u", ioid);
		Form_pg_index ix = (Form_pg_index) GETSTRUCT(tp); int *pa = palloc_array(int, Max(ix->indnatts, 1)), np = 0;
		for (int pos = 0; pos < ix->indnatts; pos++) if (ix->indkey.values[pos] == (AttrNumber) attno && strcmp(get_attname(ioid, pos + 1, false), p0) != 0) pa[np++] = pos;
		ReleaseSysCache(tp), (*out_p1 = pa), (*out_i1 = np));
}
SiftStatus sift_cm_names_rekey(void *heap, void *p1, uint64 bhash, uint64 shash, SiftErrBuf *eb) { CF_TRY(eb, sift_derived_rekey(heap, p1, (uint32) bhash, (uint32) shash)); }
SiftStatus sift_cm_names_rename_attribute(uint64 indexoid, int64 pos, void *p0, SiftErrBuf *eb) {
	CF_TRY(eb, Relation attrel = table_open(AttributeRelationId, RowExclusiveLock); HeapTuple tp = SearchSysCacheCopy2(ATTNUM, ObjectIdGetDatum((Oid) indexoid), Int16GetDatum((int) pos + 1));
		if (!HeapTupleIsValid(tp)) ereport(ERROR, (errcode(ERRCODE_UNDEFINED_COLUMN), errmsg("column %d of relation with OID %u does not exist", (int) pos + 1, (Oid) indexoid)));
		namestrcpy(&((Form_pg_attribute) GETSTRUCT(tp))->attname, p0); sift_cat_update(attrel, tp), heap_freetuple(tp), table_close(attrel, RowExclusiveLock), CommandCounterIncrement());
}
SiftStatus sift_cm_names_set_options(void *p0, void *renamed, SiftErrBuf *eb) { CF_TRY(eb, sift_col_set_options(p0, renamed)); }
SiftStatus sift_cm_names_spi_oids(void *sql, void *err_msg, void **out_p2, int64 *out_i0, SiftErrBuf *eb) {
	CF_TRY(eb, SIFT_INVARIANT(SPI_execute(sql, true, 0) == SPI_OK_SELECT, "%s", (const char *) err_msg);
		Oid *rels = SPI_processed > 0 ? palloc_array(Oid, (Size) SPI_processed) : NULL;
		for (uint64 i = 0; i < SPI_processed; i++) { bool nl; rels[i] = DatumGetObjectId(SPI_getbinval(SPI_tuptable->vals[i], SPI_tuptable->tupdesc, 1, &nl)); }
		((*out_p2 = rels), (*out_i0 = (int64) SPI_processed)));
}
SiftStatus sift_cm_names_suggest_info(void *p0, void *col, int64 *out_i0, uint64 *out_u0, bool *out_b0, SiftErrBuf *eb) {
	CF_TRY(eb, Relation rel = p0; Oid relid = RelationGetRelid(rel);
		if (pg_class_aclcheck(relid, GetUserId(), ACL_SELECT) != ACLCHECK_OK) aclcheck_error(ACLCHECK_NO_PRIV, get_relkind_objtype(rel->rd_rel->relkind), RelationGetRelationName(rel));
		if (check_enable_rls(relid, InvalidOid, false) == RLS_ENABLED) ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("\"%s\" has row-level security", RelationGetRelationName(rel)), errhint("Declare the paths by hand: the documents are not read past a policy.")));
		AttrNumber attno = get_attnum(relid, col); *out_i0 = attno;
		if (attno > 0 && attno <= RelationGetDescr(rel)->natts) { Form_pg_attribute a = TupleDescAttr(RelationGetDescr(rel), attno - 1); (*out_u0 = a->atttypid), (*out_b0 = sift_attr_is_virtual(a)); });
}
SiftStatus sift_cm_names_table_options(void **out_p0, void **out_p1, void **out_p2, int64 *out_i0, SiftErrBuf *eb) {
	CF_TRY(eb, SIFT_INVARIANT(SPI_execute("SELECT rel::pg_catalog.oid, name, value FROM sift.table_option_values WHERE name IN ('connect', 'scope') ORDER BY 1, 2", true, 0) == SPI_OK_SELECT, "%s", "sift: table options failed");
		Oid *rels = SPI_processed > 0 ? palloc_array(Oid, (Size) SPI_processed) : NULL; char **names = SPI_processed > 0 ? palloc_array(char *, (Size) SPI_processed) : NULL, **vals = SPI_processed > 0 ? palloc_array(char *, (Size) SPI_processed) : NULL;
		for (uint64 i = 0; i < SPI_processed; i++) { bool nl; rels[i] = DatumGetObjectId(SPI_getbinval(SPI_tuptable->vals[i], SPI_tuptable->tupdesc, 1, &nl)); (names[i] = SPI_getvalue(SPI_tuptable->vals[i], SPI_tuptable->tupdesc, 2)), (vals[i] = SPI_getvalue(SPI_tuptable->vals[i], SPI_tuptable->tupdesc, 3)); }
		((*out_p0 = rels), (*out_p1 = names), (*out_p2 = vals), (*out_i0 = (int64) SPI_processed)));
}
SiftStatus sift_cm_names_update_oid_text_text(uint64 relid, void *p1, void *p2, void *sql, SiftErrBuf *eb) { CF_TRY(eb, Oid at[3] = {OIDOID, TEXTOID, TEXTOID}; Datum vs[3] = {ObjectIdGetDatum((Oid) relid), CStringGetTextDatum(p1), CStringGetTextDatum(p2)}; SIFT_INVARIANT(SPI_execute_with_args(sql, 3, at, vs, NULL, false, 0) >= 0, "sift: the update of a name failed")); }
SiftStatus sift_cm_names_update_text_oid_text(void *p1, uint64 relid, void *p2, void *sql, SiftErrBuf *eb) { CF_TRY(eb, Oid at[3] = {TEXTOID, OIDOID, TEXTOID}; Datum vs[3] = {CStringGetTextDatum(p1), ObjectIdGetDatum((Oid) relid), CStringGetTextDatum(p2)}; SIFT_INVARIANT(SPI_execute_with_args(sql, 3, at, vs, NULL, false, 0) >= 0, "sift: the update of a name failed")); }
SiftStatus sift_cm_names_update_text_text(void *p1, void *p2, void *sql, SiftErrBuf *eb) { CF_TRY(eb, Oid at[3] = {TEXTOID, TEXTOID, TEXTOID}; Datum vs[3] = {CStringGetTextDatum(p1), CStringGetTextDatum(p2), (Datum) 0}; SIFT_INVARIANT(SPI_execute_with_args(sql, 2, at, vs, NULL, false, 0) >= 0, "sift: the update of a name failed")); }
const SiftColOptions *sift_col_options(Relation index) {
	static SiftColOptions defaults = {.compact_l0_threshold = -1, .dead_scale_factor = -1, .write_buffer_limit = SIFT_DEFAULT_WRITE_BUFFER_LIMIT, .dead_rewrite_pct = SIFT_COL_DEAD_AUTO, .rollup_on_demand = true, .vacuum_truncate = true, .cluster_advice = true, .dict_lookup = SIFT_COL_DICT_AUTO, .cube_minmax = true, .key_table = true, .superunit = SIFT_SUPER_DEFAULT_FAN};
	if (index->rd_options && index->rd_rel->relam == sift_catalog()->col_am) return (const SiftColOptions *) index->rd_options;
	defaults.write_buffer_limit = (int) sift_limit(write_buffer_kb, SIFT_DEFAULT_WRITE_BUFFER_LIMIT);
	return &defaults;
}
