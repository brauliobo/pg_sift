/*
 * src/host_pg/f1_pg_eng_unnest_a.c - Thin PG Executor/Slot/Array/AST leaf shims for Format 1 unnest
 * (all open/batch/read/arms/test/rollup/count orchestration lives in r3_f1_bm_ffi/f1_engine/unnest*.rs).
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "agg/fuse/fuse.h"
#include "agg/group/int.h"
#include "agg/pg_exec.h"
#include "agg/unnest/array_len.h"
#include "agg/unnest/cells.h"
#include "agg/unnest/pairs.h"
#include "agg/unnest/path.h"
#include "agg/unnest/test.h"
#include "col/f1_engine/store_ops_preagg_ext.h"
#include "col/f1_engine/store_ops_preagg_pred.h"
#include "col/f1_engine/store_ops_unnest.h"
#include "col/source_fold.h"
#include "core/popcount.h"
typedef struct UnCubeBindInC {
	void *u, *group, *stats;
	int list, nel;
	uint64 dims;
	int col_leaf[SIFT_AGG_XELEM_COLS], etype[SIFT_AGG_XELEM_COLS];
	int naggs;
	const int *agg_kind, *agg_src, *agg_slot;
	const bool *agg_is_f64;
	const SiftF1Pred *row_preds;
	int nrow_preds;
	bool (*offer_tramp)(void *, const SiftF1ReaderOps *, void *, const SiftSrcUnit *);
} UnCubeBindInC;
typedef struct UnCountBindInC {
	void *group, *stats;
	const void *pred_ptr;
	bool (*offer_tramp)(void *, const SiftF1ReaderOps *, void *, const SiftSrcUnit *);
} UnCountBindInC;
typedef struct UnBatchInfoC {
	int n;
	uint32 words;
	int ntests, nst, nbq;
	bool has_where, where_flags, has_bq, row_tests;
	const uint64 *b_mask;
	uint64 *bs_mask, *poison, *held;
	const uint64 *const *raises;
	const int *bqcol;
	uint32 *pidx, *eidx;
	const uint64 *b_tags;
	const uint64 *sp[SIFT_AGG_XSTREAMS];
} UnBatchInfoC;
typedef struct UnTestMetaC {
	int needs[SIFT_AGG_XTESTS];
	bool nullables[SIFT_AGG_XTESTS], fneed[SIFT_AGG_XTESTS], flag_used[SIFT_AGG_XTESTS];
	int stream[SIFT_AGG_XTESTS];
	bool has_heap_test[SIFT_AGG_XTESTS];
	const uint64 *yes_p[SIFT_AGG_XTESTS], *kn_p[SIFT_AGG_XTESTS];
	int64 *flag_data[SIFT_AGG_XTESTS];
	uint64 *flag_valid[SIFT_AGG_XTESTS];
} UnTestMetaC;
typedef struct ArmMap {
	int col[SIFT_AGG_MAX_COLS], child[SIFT_F1_MAX_ELEM_COLS];
	SiftVec vcol[SIFT_AGG_MAX_COLS];
	const uint64 *vraises[SIFT_AGG_MAX_COLS];
	SiftF1ElemBatch eb;
	const SiftF1ElemBatch *eb_ptr;
} ArmMap;
StaticAssertDecl(sizeof(SiftAggBatch) <= 128, "SiftAggBatch fits in Rust stack buffer");
extern const SiftF1Pred *sift_f1_zone_tests_preds(const SiftF1ZoneTests *t, int *n);
extern SiftStatus sift_rs_f1_un_cube_offer(void *arg, const void *rd, void *src, const SiftSrcUnit *unit, bool *out_done, SiftErrBuf *eb);
extern SiftStatus sift_rs_f1_un_cnt_offer(void *arg, const void *rd, void *src, const SiftSrcUnit *unit, bool *out_done, SiftErrBuf *eb);
static AttrNumber un_heap_column(const UnRun *u, int att) { return u->spec->is_table ? (AttrNumber) att : u->index->rd_index->indkey.values[att - 1]; }
static SiftVecType un_vec_type(SiftAggClass cls) { return cls == SAGG_C_F64 ? SVEC_F64 : cls == SAGG_C_TEXT ? SVEC_STRVIEW : SVEC_I64; }
static SiftF1Scan un_scan(const UnRun *u, const SiftF1Range *range) { return (SiftF1Scan) {.range = range, .elem = u->has_elems ? u->espec : NULL, .nelem = u->has_elems ? u->nst : 0}; }
static void un_heap_att(UnRun *u, AttrNumber att) {
	if (att > 0)
		u->heap_atts = list_append_unique_int(u->heap_atts, att);
}
static ExprState *un_heap_expr(UnRun *u, Expr *e) {
	MemoryContext old = MemoryContextSwitchTo(u->estate->es_query_cxt);
	ExprState *state = ExecPrepareExpr(e, u->estate);
	MemoryContextSwitchTo(old);
	foreach_ptr(Var, v, pull_var_clause((Node *)e, 0))
		un_heap_att(u, v->varattno);
	return state;
}
static bool un_heap_load(UnRun *u, uint64 tag) {
	TupleTableSlot *slot = u->heap_slot;
	int n = list_length(u->heap_atts);
	for (int i = 0; i < n; i++)
		u->hatt[i] = (AttrNumber)list_nth_int(u->heap_atts, i);
	bool found = u->src->fetch(u->src, tag, u->hatt, n, u->hval, u->hnull);
	SIFT_INVARIANT(found, "a row the aggregate scan keeps is there when it is read from the heap");
	u->stats->heap_reread_rows++;
	u->stats->grans_reread += sift_f1_source_units(u->src) != u->reread_unit;
	u->reread_unit = sift_f1_source_units(u->src);
	ExecClearTuple(slot);
	memset(slot->tts_isnull, true, slot->tts_tupleDescriptor->natts * sizeof(bool));
	for (int i = 0; i < n; i++) {
		slot->tts_values[u->hatt[i] - 1] = u->hval[i];
		slot->tts_isnull[u->hatt[i] - 1] = u->hnull[i];
	}
	ExecStoreVirtualTuple(slot);
	ItemPointerSet(&slot->tts_tid, (BlockNumber)(tag >> 16), (OffsetNumber)(tag & 0xFFFF));
	u->econtext->ecxt_scantuple = slot;
	ResetExprContext(u->econtext);
	return u->hqual == NULL || ExecQual(u->hqual, u->econtext);
}
static uint32 un_heap_elems(UnRun *u, int s, SiftVec *ev, ErrorData **err) {
	const UnStream *st = &u->st[s];
	bool isnull;
	Datum d = st->arr != NULL ? ExecEvalExprSwitchContext(st->arr, u->econtext, &isnull) : slot_getattr(u->heap_slot, st->heap_att, &isnull);
	Datum *elems = NULL;
	bool *nulls = NULL;
	int nel = 0;
	if (isnull)
		return 0;
	if (st->rec != NULL)
		return sift_agg_recfn_call(st->rec, d, u->bcx, ev, err);
	deconstruct_array(DatumGetArrayTypeP(d), st->el->type, st->typlen, st->typbyval, st->typalign, &elems, &nulls, &nel);
	ev[0] = (SiftVec){.type = st->etype[0], .all_valid = false};
	ev[0].data = MemoryContextAllocAligned(u->bcx, Max((size_t)nel, 1) * sift_gather_width(st->etype[0]) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
	ev[0].valid = palloc0(((nel + 63) / 64 + 1) * sizeof(uint64));
	for (int k = 0; k < nel; k++) {
		if (nulls[k])
			continue;
		ev[0].valid[k >> 6] |= UINT64CONST(1) << (k & 63);
		if (st->etype[0] == SVEC_STRVIEW) {
			struct varlena *t = pg_detoast_datum_packed((struct varlena *)DatumGetPointer(elems[k]));
			((SiftStrView *)ev[0].data)[k] = sift_vstr_make(VARDATA_ANY(t), VARSIZE_ANY_EXHDR(t));
		} else
			((int64 *)ev[0].data)[k] = st->el->type == INT2OID ? DatumGetInt16(elems[k]) : st->el->type == INT4OID ? DatumGetInt32(elems[k]) : DatumGetInt64(elems[k]);
	}
	return (uint32)nel;
}
static void un_emit_loaded_row(UnRun *u, uint32 row) {
	MemoryContext old = MemoryContextSwitchTo(u->bcx);
	SiftVec ev[SIFT_AGG_XELEM_COLS] = {0};
	ErrorData **late, *err = NULL;
	for (int c = 0; c < u->nel; c++)
		ev[c].type = u->st[0].etype[c];
	uint32 nel = un_heap_elems(u, 0, ev, sift_un_fn_late(u->x) ? &err : NULL);
	if (err != NULL)
		sift_un_emit_late_row(&u->em, u->fv, ev, row, NULL, err, u->x->elem.semi ? SIFT_UN_FN_EXISTS : SIFT_UN_FN_JOIN);
	else {
		const uint64 *keep = sift_agg_late_keep(u->probe, u->eev, u->st[0].rec, u->econtext, u->bcx, ev, nel, &late);
		if (u->x->elem.left && sift_unnest_count_bits(keep, 0, nel) == 0) {
			u->pidx[0] = row;
			u->eidx[0] = SIFT_GATHER_NONE;
			sift_un_emit_pairs(&u->em, u->fv, ev, 1);
		} else
			(void)sift_un_emit_chunk(&u->em, u->fv, ev, keep, nel, row, late);
	}
	MemoryContextSwitchTo(old);
}
static void un_fill_test_meta(const UnRun *u, UnTestMetaC *m) {
	for (int k = 0; k < u->ntests; k++) {
		m->needs[k] = u->x->test[k].need;
		m->nullables[k] = u->x->test[k].nullable;
		m->fneed[k] = u->flag_where[k] || u->flag_used[k];
		m->flag_used[k] = u->flag_used[k];
		m->stream[k] = u->x->test[k].stream;
		m->has_heap_test[k] = u->heap_test[k] != NULL;
		m->yes_p[k] = u->yes[k];
		m->kn_p[k] = u->known[k];
		m->flag_data[k] = u->flag_data[k];
		m->flag_valid[k] = u->flag_valid[k];
	}
}
static SiftVecType un_col_vec_type(const UnCol *c) {
	return c->scale == SIFT_AGG_SCALE_DATUM ? SVEC_DATUM : c->typid == NUMERICOID ? SVEC_NUM64 : un_vec_type(c->cls);
}
static bool un_reads_batch(const SiftAggCol *c) {
	return c->src == SAGG_SRC_ATTR && c->derive == 0 && !sift_agg_col_is_flag(c);
}
static int un_col_index(void *arg, const SiftAggCol *col, bool month) {
	UnRun *u = arg;
	const SiftAggCol *c = col;
	SiftAggCol json;
	if (sift_agg_vatt_is_json(c->attno)) {
		json = sift_agg_vatt_col(c->attno, c->attno, c->typid, c->scale);
		c = &json;
	}
	SiftAggClass cls = sift_agg_class(c->typid);
	bool presence = c->jtype && c->typid == BOOLOID;
	int attno = presence ? sift_agg_col_input_attno(c) : c->jleaf > 0 ? SIFT_AGG_JLEAF_VATT + c->jleaf - 1 : c->attno;
	if ((c->jtype && !presence) || (c->attno >= SIFT_AGG_JLEAF_VATT && c->jleaf == 0) || cls == SAGG_C_DATUM || cls == SAGG_C_NONE)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("the aggregate scan of an unnest over Format 1 reads no column of type %u", c->typid),
						errhint("Group by and aggregate integer, numeric, date, timestamp, float8 or text columns of the table that is unnested.")));
	for (int i = 0; i < u->ncols; i++)
		if (u->cols[i].attno == attno && u->cols[i].month == month && u->cols[i].scale == c->scale)
			return i;
	if (u->ncols == SIFT_AGG_MAX_COLS)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("the aggregate scan of an unnest reads at most %d columns of the table", SIFT_AGG_MAX_COLS),
						errhint("Aggregate fewer columns of the table that is unnested.")));
	u->cols[u->ncols] = (UnCol){.attno = attno, .typid = c->typid, .scale = c->scale, .cls = cls, .month = month};
	return u->ncols++;
}
static void un_add_col(UnRun *u, const SiftAggCol *c, bool month, bool takes_nan) {
	u->cols[un_col_index(u, c, month)].nan_refused |= !takes_nan;
}
static int un_test_col(void *arg, const SiftAggCol *col) {
	int i = un_col_index(arg, col, false);
	((UnRun *)arg)->cols[i].nan_refused = true;
	return i;
}
static const SiftVec *un_bq_col(void *arg, const SiftAggInCol *c) {
	UnRun *u = arg;
	SiftAggCol col = sift_agg_vatt_is_json(c->attno) ? sift_agg_spec_vatt_col(u->spec, c->attno, c->typid, c->scale) : (SiftAggCol){.attno = c->attno, .typid = c->typid, .scale = c->scale};
	u->bqcol[u->nbq] = sift_agg_unnest_cardinality_input(&u->x->elem, c) ? -1 : un_col_index(u, &col, false);
	return &u->bqv[u->nbq++];
}
static bool un_reads_virtual(Node *node, void *host) {
	if (node == NULL)
		return false;
	if (IsA(node, Var) && ((Var *)node)->varno == INDEX_VAR && ((Var *)node)->varattno > RelationGetNumberOfAttributes((Relation)host))
		return true;
	return expression_tree_walker(node, un_reads_virtual, host);
}
bool sift_cpg_un_cube_has_rollup(const SiftF1ReaderOps *rd) { return rd->unit_rollup != NULL; }
SiftStatus sift_cpg_un_cube_emit(UnRun *u, SiftVec *ev, int nel, uint64 *keep, const AggAcc *acc, uint32 n, SiftErrBuf *eb) {
	CF_TRY(eb,
		memset(keep, 0, (SIFT_VEC_WORDS + 1) * sizeof(uint64));
		if (u->eev != NULL)
			sift_agg_elem_eval(u->eev, ev, 0, n, NULL, keep);
		else
			for (uint32 i = 0; i < n; i++)
				keep[i >> 6] |= UINT64CONST(1) << (i & 63);
		for (int e = 0; e < nel; e++)
			ev[e].len = (uint16)n;
		sift_un_emit_cells(&u->em, ev, keep, acc, n);
	);
}
SiftStatus sift_cpg_f1rd_seg_elem_count(const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit, const SiftColPred *pred, uint64 *rows, bool *ok, SiftErrBuf *eb) {
	CF_TRY(eb, *ok = rd->seg_elem_count(src, unit, pred, rows));
}
bool sift_cpg_un_arm_path_eq(const void *a, const void *b) { return equal(a, b); }
static bool un_cube_offer_tramp(void *arg, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *u) {
	CF_RET(NULL, bool, false, sift_rs_f1_un_cube_offer(arg, rd, src, u, &_cf_o, &_sift_eb));
}
static bool un_cnt_offer_tramp(void *arg, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *u) {
	CF_RET(NULL, bool, false, sift_rs_f1_un_cnt_offer(arg, rd, src, u, &_cf_o, &_sift_eb));
}
SiftStatus sift_cpg_un_op(int op, CpgCall *c, SiftErrBuf *eb) {
	CF_TRY(eb,
		switch (op) {
			case 1: {
				int n = c->i[0] > 0 ? (int)c->i[0] : ((SiftAggFuseCohort *)c->p[0])->narms;
				c->i[0] = n;
				c->p[0] = sift_palloc0_aligned(UnRun, n);
				if (n > 0 && c->p[1] == NULL && c->i[0] >= 1) {
					c->p[1] = palloc0(n * sizeof(ArmMap));
					c->p[2] = palloc0(sizeof(SiftAggInput));
					c->p[3] = palloc0(sizeof(SiftF1ElemSpec));
				}
				break;
			}
			case 2: {
				UnRun *u = c->p[0];
				const SiftAggSpec *spec = c->p[1];
				SiftAggGroup *g = c->p[2];
				Relation heap = c->p[3], index = c->p[4], host = spec->is_table ? heap : index;
				SiftAggScanStats *stats = c->p[5];
				SiftAggStarRun *star = (SiftAggStarRun *)(uintptr_t)c->u[0];
				*u = (UnRun){.spec = spec, .star = star, .x = spec->ext, .index = index, .stats = stats, .nel = spec->ext->elem.ncols, .ntests = spec->ext->ntests, .nst = 1 + spec->ext->nstreams};
				u->bcx = sift_mem_allocset_create(CurrentMemoryContext, "sift f1 unnest heap rows");
				u->pidx = palloc(SIFT_VEC_LEN * sizeof(uint32));
				u->eidx = palloc(SIFT_VEC_LEN * sizeof(uint32));
				u->estate = CreateExecutorState();
				{
					MemoryContext old = MemoryContextSwitchTo(u->estate->es_query_cxt);
					u->econtext = sift_agg_exec_context(spec);
					MemoryContextSwitchTo(old);
				}
				u->heap_slot = MakeSingleTupleTableSlot(RelationGetDescr(heap), &TTSOpsVirtual);
				u->heap_slot->tts_tableOid = RelationGetRelid(heap);
				foreach_ptr(Var, v, pull_var_clause((Node *)u->x->heap_where, 0))
					un_heap_att(u, v->varattno);
				u->hqual = spec->exec->heap_qual;
				for (int s = 0; s < u->nst; s++) {
					UnStream *st = &u->st[s];
					const SiftAggXElem *el = sift_agg_ext_stream(u->x, s);
					const Expr *arr = sift_agg_ext_stream_array(u->x, s);
					st->el = el;
					for (int k = 0; k < el->ncols; k++)
						st->etype[k] = un_vec_type(sift_agg_class(el->col_type[k]));
					if (el->fn == SAGG_E_UNNEST)
						get_typlenbyvalalign(el->type, &st->typlen, &st->typbyval, &st->typalign);
					else if (!sift_agg_elem_fn_tests_only(el->fn))
						st->rec = sift_agg_recfn_new(CurrentMemoryContext, el, sift_agg_ext_stream_names(u->x, s));
					if (arr != NULL)
						st->arr = un_heap_expr(u, unconstify(Expr *, arr));
					else
						un_heap_att(u, st->heap_att = un_heap_column(u, el->attno));
				}
				if (u->st[0].rec != NULL)
					u->st[0].rec->need_val = u->x->late_where != NIL;
				u->probe = u->st[0].rec != NULL ? sift_agg_late_probe_open(u->x->late_probe, u->x->late_where, u->estate, u->st[0].rec) : NULL;
				foreach_ptr(Var, v, pull_var_clause((Node *)u->x->late_probe, 0)) if (v->varno != INNER_VAR) un_heap_att(u, v->varattno);
				for (int i = 0; i < spec->nkeys; i++)
					if (un_reads_batch(&spec->key[i]))
						un_add_col(u, &spec->key[i], sift_agg_key_bin(spec, i) != NULL, sift_agg_key_takes_nan(spec, i));
				for (int v = 0; v < sift_agg_spec_nvec(spec); v++)
					if (sift_agg_vec_col(spec, v) != NULL && un_reads_batch(sift_agg_vec_col(spec, v)))
						un_add_col(u, sift_agg_vec_col(spec, v), false, sift_agg_vec_takes_nan(spec, v));
				for (int d = 0; d < u->x->ndims; d++)
					for (int k = 0; k < u->x->dim[d].nkeys; k++)
						if (sift_agg_xdim_key_is_col(&u->x->dim[d], k) && u->x->dim[d].fsrc[k] == SAGG_SRC_ATTR) {
							SiftAggCol key = sift_agg_xdim_key_col(&u->x->dim[d], k);
							un_add_col(u, &key, false, false);
						}
				for (int i = 0; i < u->x->nrcol; i++)
					if (un_reads_batch(&u->x->rcol[i]))
						un_add_col(u, &u->x->rcol[i], false, false);
				for (int k = 0; k < spec->nderive; k++) {
					const SiftAggDerive *d = &spec->derive[k];
					if (d->kind == SVD_PG_EXPR) {
						SiftAggPgItem it;
						sift_agg_pgexpr_item(spec, d, &it);
						for (int j = 0; j < it.nin; j++)
							if (un_reads_batch(&it.col[j]))
								un_add_col(u, &it.col[j], false, true);
						continue;
					}
					for (int j = 0; j <= d->ncond; j++)
						if (un_reads_batch(j == 0 ? &d->src : &d->cond[j - 1]))
							un_add_col(u, j == 0 ? &d->src : &d->cond[j - 1], false, false);
				}
				for (int i = 0; u->x->where != NIL && i < spec->nfcols; i++)
					if (un_reads_batch(&spec->fcol[i]))
						un_add_col(u, &spec->fcol[i], false, true);
				for (int k = 0; k < u->ntests; k++)
					for (int j = 0; j < u->x->test[k].ncmps; j++) {
						SiftAggCol outer = {.attno = u->x->test[k].cmp[j].outer, .typid = u->x->test[k].cmp[j].outer_type};
						u->outer_slot[k * SIFT_AGG_XCMPS + j] = un_col_index(u, &outer, false);
					}
				if (u->x->where != NIL) {
					bool bound = sift_agg_clause_bind(CurrentMemoryContext, u->x->where, spec, &u->where);
					u->has_where = true;
					SIFT_INVARIANT(bound, "the WHERE clause of the aggregate scan of an unnest compiled when it was planned");
					u->wvecs = palloc0(Max(spec->nfcols, 1) * sizeof(SiftVec *));
					u->wcol = palloc(Max(spec->nfcols, 1) * sizeof(int));
					for (int i = 0; i < spec->nfcols; i++) {
						u->wcol[i] = un_reads_batch(&spec->fcol[i]) ? un_col_index(u, &spec->fcol[i], false) : -1;
						if (sift_agg_col_is_flag(&spec->fcol[i])) {
							int k = spec->fcol[i].attno - SIFT_AGG_XFLAG_VATT;
							u->flag_where[k] = u->where_flags = true;
							u->wvecs[i] = &u->flagv[k];
						}
					}
				}
				if (u->x->elem_where != NIL)
					u->eev = sift_agg_elem_eval_open(CurrentMemoryContext, u->x->elem_where);
				if (spec->vqual != NIL) {
					SiftAggInput in;
					if (spec->is_table)
						sift_agg_input_init_table(&in, host);
					else
						sift_agg_input_init_rel(&in, host);
					u->bq = sift_agg_bq_open(CurrentMemoryContext, spec->vqual, &in, un_bq_col, u, spec->exec, spec->vqual_ordered);
				}
				if (u->ntests > 0) {
					int k = 0;
					u->tests = sift_agg_row_tests_open_exec(CurrentMemoryContext, spec);
					u->path_bounds = sift_agg_unnest_path_bounds(u->x);
					foreach_ptr(List, tq, u->x->test_quals) {
						for (int j = 0; j < u->x->test[k].ncmps; j++) {
							u->outer_att[k * SIFT_AGG_XCMPS + j] = un_heap_column(u, u->x->test[k].cmp[j].outer);
							un_heap_att(u, u->outer_att[k * SIFT_AGG_XCMPS + j]);
						}
						if (lsecond(tq) != NIL)
							u->heap_test[k] = un_heap_expr(u, linitial(lsecond(tq)));
						u->flag_data[k] = palloc0(SIFT_VEC_LEN * sizeof(int64));
						u->flag_valid[k] = palloc0(SIFT_VEC_WORDS * sizeof(uint64));
						k++;
					}
					if (u->tests != NULL)
						sift_agg_row_tests_bind_dims(u->tests, star, un_test_col, u);
				}
				{
					SiftUnColumn *cols = palloc(Max(u->ncols, 1) * sizeof(SiftUnColumn));
					for (int i = 0; i < u->ncols; i++)
						cols[i] = (SiftUnColumn){.type = un_col_vec_type(&u->cols[i]), .month = u->cols[i].month, .nan_refused = u->cols[i].nan_refused};
					SiftUnLayout layout = {.cols = cols, .etype = u->st[0].etype, .ndims = u->x->elem.semi ? u->x->ndims : u->x->nmain, .index = un_col_index, .arg = u};
					u->em = (SiftUnEmit){.spec = spec, .obs = &u->obs, .ncols = u->ncols, .eused = u->eused, .flag_used = u->flag_used, .flagv = u->flagv, .pidx = u->pidx, .eidx = u->eidx, .probe = u->probe, .econtext = u->econtext};
					sift_un_setup(&u->em, &layout, g, star);
					u->pipe = u->em.pipe;
					u->row_slot = u->em.row_slot;
					pfree(cols);
				}
				{
					const SiftSrcLayout *lay = sift_f1_reader_of(spec->is_table)->layout(host);
					if (spec->is_table)
						sift_agg_input_init_table(&u->in, heap);
					else
						sift_agg_input_init_rel(&u->in, index);
					for (int i = 0; i < u->ncols; i++)
						u->in.col[i] = (SiftAggInCol){.attno = u->cols[i].attno, .typid = u->cols[i].typid, .scale = u->cols[i].scale, .type = un_col_vec_type(&u->cols[i])};
					u->in.ncols = u->ncols;
					u->has_elems = true;
					for (int s = 0; s < u->nst; s++) {
						const SiftAggXElem *el = u->st[s].el;
						SiftVecType type[SIFT_AGG_XELEM_COLS];
						int leaf[SIFT_AGG_XELEM_COLS];
						for (int k = 0; k < el->ncols; k++)
							type[k] = un_vec_type(sift_agg_class(sift_agg_elem_read_type(el, k)));
						memcpy(leaf, el->col_leaf, sizeof(leaf));
						u->has_elems &= el->image != 0 ? sift_f1_image_spec(lay, el->group_leaf, el->image, type[0], &u->espec[s]) : sift_f1_elem_spec(lay, el->group_leaf, el->ncols, leaf, type, el->col_kind, &u->espec[s]);
						u->espec[s].objects = el->fn == SAGG_E_RECORDSET || el->fn == SAGG_E_PATH;
						u->espec[s].null_arrays = el->fn == SAGG_E_UNNEST;
						u->espec[s].none_is_null = el->fn != SAGG_E_PATH;
						for (int k = 0; k < el->ncols; k++) {
							u->espec[s].child_int_bits[k] = (uint8)sift_agg_elem_int_bits(el, k);
							u->espec[s].child_null_raises[k] = sift_agg_elem_null_cast_raises(el, k);
						}
					}
					bool calls = false;
					const List *eqs = u->has_elems && !spec->is_table ? sift_agg_ext_required_elems(u->x, 0, &calls) : NIL;
					SiftColPred *preds = palloc(Max(list_length(eqs), 1) * sizeof(SiftColPred));
					SiftColValue *vals = palloc0((list_length(eqs) + 1) * sizeof(SiftColValue));
					int n = 0;
					foreach_node(OpExpr, o, eqs) n += sift_agg_elem_leaf_pred(&u->x->elem, o, &preds[n], &vals[n]);
					if (n > 0) {
						SiftColPred *held = palloc(2 * sizeof(SiftColPred));
						SiftColPrune *kids = palloc(3 * sizeof(SiftColPrune)), *z = palloc(sizeof(SiftColPrune));
						held[0] = (SiftColPred){.col = u->x->elem.group_leaf, .op = SIFT_COLOP_LT, .nvals = 1, .vals = &vals[n]};
						held[1] = (SiftColPred){.col = u->x->elem.group_leaf, .op = SIFT_COLOP_ISNULL};
						kids[0] = (SiftColPrune){.preds = preds, .npreds = n};
						kids[1] = (SiftColPrune){.preds = &held[0], .npreds = 1};
						kids[2] = (SiftColPrune){.preds = &held[1], .npreds = 1};
						*z = (SiftColPrune){.any = true, .nkids = calls ? 3 : 2, .kids = kids};
						u->elems = z;
					}
				}
				c->p[0] = host;
				c->p[1] = CurrentMemoryContext;
				c->b[0] = star != NULL && sift_agg_star_joins_none(star);
				break;
			}
			case 3: {
				UnRun *u = c->p[0];
				Relation host = c->p[1];
				UnCubeBindInC *bi = c->p[2];
				uint64 dims = 0;
				const SiftAggElemFn fn = u->x->elem.fn;
				c->b[0] = false;
				if (u->has_elems && u->x->ndims == 0 && u->espec[0].image == 0 &&
					(fn == SAGG_E_RECORDSET || fn == SAGG_E_ELEMS_TEXT || fn == SAGG_E_MEMBERS || fn == SAGG_E_EACH || fn == SAGG_E_EACH_TEXT) &&
					sift_agg_elem_cells_ok(u->spec, u->eev, &dims)) {
					SiftF1ZoneTests *zt = NULL;
					if (u->x->heap_where == NIL || (zt = sift_f1_zone_tests(host, sift_f1_reader_of(u->spec->is_table)->layout(host), u->x->heap_where)) != NULL) {
						int naggs = u->spec->naggs;
						int *ak = palloc(Max(naggs, 1) * sizeof(int)), *as = palloc(Max(naggs, 1) * sizeof(int)), *al = palloc(Max(naggs, 1) * sizeof(int));
						bool *af = palloc(Max(naggs, 1) * sizeof(bool));
						for (int j = 0; j < naggs; j++) {
							ak[j] = u->spec->agg[j].kind;
							as[j] = u->spec->agg[j].arg.src;
							al[j] = u->spec->agg[j].arg.slot;
							af[j] = sift_agg_class(u->spec->agg[j].arg.typid) == SAGG_C_F64;
						}
						*bi = (UnCubeBindInC){.u = u, .group = u->pipe->group, .stats = u->stats, .list = u->espec[0].group_leaf, .nel = u->nel, .dims = dims, .naggs = naggs, .agg_kind = ak, .agg_src = as, .agg_slot = al, .agg_is_f64 = af, .offer_tramp = un_cube_offer_tramp};
						bi->row_preds = sift_f1_zone_tests_preds(zt, &bi->nrow_preds);
						for (int e = 0; e < u->nel; e++) {
							bi->col_leaf[e] = u->x->elem.col_leaf[e];
							bi->etype[e] = u->st[0].etype[e];
						}
						c->b[0] = true;
					}
				}
				break;
			}
			case 4:
				((UnRun *)c->p[0])->cube = c->p[1];
				break;
			case 5: {
				const UnRun *u = c->p[0];
				UnCountBindInC *bi = c->p[1];
				const SiftAggSpec *spec = u->spec;
				const SiftAggExt *x = u->x;
				c->b[0] = false;
				if (spec->nkeys == 0 && spec->naggs == 1 && spec->agg[0].kind == SAGG_COUNT_STAR && spec->agg[0].fclause == 0 && spec->nsets == 0 && spec->nfilters == 0 && spec->nfuncs == 0 &&
					spec->text_queries == NIL && spec->jsonqual == NIL && spec->vqual == NIL && spec->pgexpr == NIL && spec->indexqual == NIL && !spec->rows && !spec->is_table && !spec->tid_range &&
					u->has_elems && x->row_tests && x->ndims == 0 && x->nrcol == 0 && x->resid == NIL && x->nstreams == 0 && x->where == NIL && x->elem_where == NIL && x->ntests == 1 &&
					x->test[0].need == 1 && x->test[0].ncmps == 0) {
					bool calls = false;
					const List *parts = linitial((const List *)linitial(x->test_quals)), *eqs = sift_agg_ext_required_elems(x, 0, &calls);
					SiftColPred *pred = palloc0(sizeof(SiftColPred));
					SiftColValue *val = palloc0(sizeof(SiftColValue));
					if (list_length(parts) == 1 && list_length(linitial(parts)) == 1 && list_length(eqs) == 1 && sift_agg_elem_leaf_pred(&x->elem, linitial(eqs), pred, val)) {
						*bi = (UnCountBindInC){.group = u->pipe->group, .stats = u->stats, .pred_ptr = pred, .offer_tramp = un_cnt_offer_tramp};
						c->b[0] = true;
					}
				}
				break;
			}
			case 6: {
				UnRun *u = c->p[0];
				Relation heap = c->p[1], index = c->p[2], host = u->spec->is_table ? heap : index;
				ScanKey keys = c->p[3];
				int nkeys = (int)c->i[0];
				Snapshot snap = c->p[4];
				const SiftF1Range *range = c->p[5];
				SiftF1Scan scan = un_scan(u, range);
				SiftAggVexpr *vx = NULL, *cand = palloc0(sizeof(SiftAggVexpr));
				SiftAggInput probe = u->in;
				EState *estate = u->spec->exec != NULL && u->spec->exec->ps != NULL ? u->spec->exec->ps->state : NULL;
				List *stored = NIL;
				if (estate != NULL)
					sift_agg_input_bind(&probe, estate);
				foreach_ptr(Node, q, u->x->where) if (!un_reads_virtual(q, host)) stored = lappend(stored, q);
				stored = list_concat(sift_srcfold_heap_quals(host, stored), sift_srcfold_scankey_quals(host, keys, nkeys));
				if (stored != NIL && sift_agg_vexpr_quals(CurrentMemoryContext, stored, 1, estate != NULL ? estate->es_param_list_info : NULL, &probe, cand)) {
					u->in = probe;
					vx = cand;
				}
				scan.cube = u->cube;
				scan.elems = u->elems;
				scan = sift_f1_spec_scan(&scan, u->spec);
				u->src = sift_f1_source_open(CurrentMemoryContext, snap, &u->in, vx, &scan);
				c->p[0] = u->src;
				c->b[0] = u->has_elems;
				break;
			}
			case 7: {
				SiftAggSource *src = c->p[0];
				SiftAggBatch *b = c->p[1];
				bool has_elems = c->b[0];
				bool got = src->next(src, b);
				c->b[0] = got;
				c->p[2] = got && has_elems ? (void *)sift_f1_source_elems(src) : NULL;
				break;
			}
			case 8: {
				UnRun *u = c->p[0];
				SiftAggSource *src = c->p[1];
				if (c->b[0] && u != NULL) {
					SiftAggGranCounts grans = {0};
					src->granules(src, &grans);
					u->stats->grans += grans.read;
					u->stats->grans_pruned_zone += grans.pruned_zone;
					u->stats->grans_pruned_skip += grans.pruned_skip;
				}
				src->close(src);
				if (u != NULL)
					u->src = NULL;
				break;
			}
			case 9: {
				UnRun *u = c->p[0];
				if (u->star != NULL)
					sift_agg_star_scan_end(u->star, u->pipe);
				else
					sift_agg_pipe_finish(u->pipe);
				ExecDropSingleTupleTableSlot(u->heap_slot);
				FreeExprContext(u->econtext, true);
				FreeExecutorState(u->estate);
				MemoryContextDelete(u->bcx);
				break;
			}
			case 10: {
				UnRun *u = c->p[0];
				const SiftAggBatch *b = c->p[1];
				const SiftF1ElemBatch *const *eb = c->p[2];
				UnBatchInfoC *bi = c->p[3];
				u->stats->batches++;
				if (u->row_slot >= 0)
					sift_agg_pipe_semi_reset(u->pipe);
				memset(u->bs.mask, 0, sizeof(u->bs.mask));
				u->bs.n_raw = b->n;
				*bi = (UnBatchInfoC){.n = b->n, .words = (uint32)((b->n + 63) / 64), .ntests = u->ntests, .nst = u->nst, .nbq = u->nbq, .has_where = u->has_where, .where_flags = u->where_flags,
									 .has_bq = u->bq != NULL, .row_tests = u->x->row_tests, .b_mask = b->mask, .bs_mask = u->bs.mask, .poison = u->poison, .held = u->held,
									 .raises = b->raises, .bqcol = u->bqcol, .pidx = u->pidx, .eidx = u->eidx, .b_tags = b->tag};
				for (int s = 0; eb != NULL && s < u->nst; s++)
					bi->sp[s] = eb[s]->poison;
				break;
			}
			case 11: {
				UnRun *u = c->p[0];
				const SiftAggBatch *b = c->p[1];
				const SiftF1ElemBatch *const *eb = c->p[2];
				const uint32 words = (uint32)((b->n + 63) / 64);
				SiftVec ev[SIFT_AGG_XSTREAMS][SIFT_AGG_XELEM_COLS];
				SiftAggStreamIn in[SIFT_AGG_XSTREAMS];
				MemoryContextReset(u->bcx);
				memset(u->held, 0, sizeof(u->held));
				if (eb != NULL) {
					for (int s = 0; s < u->nst; s++) {
						const SiftAggXElem *el = sift_agg_ext_stream(u->x, s);
						for (int k = 0; k < el->ncols; k++)
							ev[s][k] = sift_agg_elem_col_vec(el, k, u->st[s].etype[k], eb[s]->child_data[k], eb[s]->child_valid[k], eb[s]->layout.n_elems, u->bcx);
						in[s] = (SiftAggStreamIn){.lay = &eb[s]->layout, .doc_valid = eb[s]->doc_valid, .ev = ev[s]};
					}
					for (uint32 w = 0; w < words; w++)
						u->held[w] = u->bs.mask[w] & ~u->poison[w];
					foreach_ptr(SiftAggPathBound, bound, u->path_bounds) {
						const SiftF1ElemBatch *stream = eb[bound->stream];
						int slot = bound->slot;
						if (slot >= 0 && slot < u->espec[bound->stream].nchild && u->espec[bound->stream].child_type[slot] == SVEC_F64)
							sift_agg_unnest_path_recheck_rows(u->held, b->n, stream->child_data[slot], stream->child_valid[slot], stream->layout.offsets, bound->value);
					}
					for (uint32 w = 0; w < words; w++)
						u->poison[w] |= u->bs.mask[w] & ~u->held[w];
					sift_agg_row_tests_eval(u->tests, in, b->col, u->outer_slot, u->held, u->yes, u->known);
				}
				un_fill_test_meta(u, c->p[3]);
				break;
			}
			case 12: {
				UnRun *u = c->p[0];
				const UnTestMetaC *m = c->p[1];
				for (int k = 0; k < u->ntests; k++)
					if (m->fneed[k])
						u->flagv[k] = (SiftVec){.data = u->flag_data[k], .valid = u->flag_valid[k], .len = (uint16)c->i[0], .all_valid = false, .dense = true, .type = SVEC_I64};
				break;
			}
			case 13: {
				UnRun *u = c->p[0];
				const SiftAggBatch *b = c->p[1];
				const SiftF1ElemBatch *const *eb = c->p[2];
				const uint64 *heap = c->p[3];
				const int words = (b->n + 63) / 64;
				if (u->has_where) {
					uint64 keep[SIFT_VEC_WORDS];
					for (int i = 0; i < u->spec->nfcols; i++)
						if (u->wcol[i] >= 0)
							u->wvecs[i] = (SiftVec *)&b->col[u->wcol[i]];
					sift_clause_eval(&u->where, u->wvecs, b->n, NULL, keep);
					for (int w = 0; w < words; w++)
						u->bs.mask[w] &= keep[w] | (u->where_flags ? ~u->held[w] : 0);
				}
				for (int i = 0; i < u->ncols; i++)
					u->fv[i] = u->cols[i].month ? sift_un_month_column(&u->em, i, &b->col[i], b->n, u->bs.mask, u->bcx) : b->col[i];
				if (u->bq != NULL && eb != NULL) {
					int64 card[SIFT_VEC_LEN + SIFT_VEC_PAD / sizeof(int64)] pg_attribute_aligned(SIFT_VEC_ALIGN);
					u->bs.n_raw = b->n;
					u->bs.n_active = (uint16)c->u[0];
					u->bs.all_active = u->bs.n_active == u->bs.n_raw;
					u->bs.has_sel = false;
					for (int i = 0; i < u->nbq; i++)
						u->bqv[i] = u->bqcol[i] < 0 ? sift_agg_unnest_cardinality(&eb[0]->layout, eb[0]->doc_valid, card) : u->fv[u->bqcol[i]];
					sift_agg_bq_filter(u->bq, &u->bs);
					for (int w = 0; w < words; w++)
						u->bs.mask[w] |= heap[w];
				}
				for (int w = 0; w < words; w++)
					u->stats->rows += sift_pc64(u->bs.mask[w]);
				break;
			}
			case 14: {
				UnRun *u = c->p[0];
				const SiftF1ElemBatch *const *eb = c->p[1];
				uint64 *fallback = c->p[2];
				SiftVec ev[SIFT_AGG_XELEM_COLS];
				SiftUnnestIn in = {.lay = &eb[0]->layout, .parent_mask = u->bs.mask, .poison = u->poison, .doc_valid = eb[0]->doc_valid, .left = u->x->elem.left};
				SiftUnnestCursor cur = {0};
				MemoryContextReset(u->bcx);
				for (int k = 0; k < u->nel; k++)
					ev[k] = sift_agg_elem_col_vec(&u->x->elem, k, u->st[0].etype[k], eb[0]->child_data[k], eb[0]->child_valid[k], eb[0]->layout.n_elems, u->bcx);
				if (u->eev != NULL) {
					uint64 *keep = MemoryContextAllocZero(u->bcx, ((eb[0]->layout.n_elems + 63) / 64 + 1) * sizeof(uint64));
					sift_agg_elem_eval(u->eev, ev, 0, eb[0]->layout.n_elems, &in, keep);
					in.elem_mask = keep;
				}
				while (!sift_unnest_done(&in, &cur)) {
					uint32 m = sift_unnest_expand(&in, &cur, u->pidx, u->eidx, SIFT_UN_BATCH, fallback);
					if (m > 0)
						sift_un_emit_pairs(&u->em, u->fv, ev, m);
				}
				break;
			}
			case 15:
				sift_un_emit_pairs(&((UnRun *)c->p[0])->em, ((UnRun *)c->p[0])->fv, NULL, (uint32)c->u[0]);
				break;
			case 16: {
				UnRun *u = c->p[0];
				const SiftAggBatch *b = c->p[1];
				MemoryContextReset(u->bcx);
				if (un_heap_load(u, b->tag[c->u[0]]))
					un_emit_loaded_row(u, (uint32)c->u[0]);
				break;
			}
			case 17: {
				UnRun *u = c->p[0];
				c->p[2] = MemoryContextSwitchTo(u->bcx);
				c->b[0] = un_heap_load(u, c->u[0]);
				un_fill_test_meta(u, c->p[1]);
				break;
			}
			case 18:
				MemoryContextSwitchTo(c->p[0]);
				break;
			case 19: {
				UnRun *u = c->p[0];
				bool isnull = false;
				Datum d = ExecEvalExprSwitchContext(u->heap_test[c->i[0]], u->econtext, &isnull);
				c->b[0] = !isnull;
				c->b[1] = !isnull && DatumGetBool(d);
				break;
			}
			case 20: {
				UnRun *u = c->p[0];
				const bool *elems = c->p[1];
				bool *yes = c->p[2];
				ErrorData **err = c->p[3];
				int s = (int)c->i[0];
				uint32 row = (uint32)c->u[0];
				bool where = c->b[0], joined = sift_agg_stream_joined(u->x, s), held = !where || joined;
				SiftVec ev[SIFT_AGG_XELEM_COLS] = {0};
				SiftAggRecFn *rec = u->st[s].rec;
				ErrorData **late = NULL;
				uint32 nel = un_heap_elems(u, s, ev, held ? err : NULL);
				c->b[0] = joined;
				if (*err == NULL) {
					if (nel > 0 && rec != NULL) {
						late = MemoryContextAllocZero(u->bcx, nel * sizeof(ErrorData *));
						sift_agg_recfn_values(rec, NULL, u->bcx, ev, nel, late);
					}
					for (int k = 0; *err == NULL && k < u->ntests; k++) {
						SiftVec outer[SIFT_AGG_XCMPS];
						union {
							int64 i;
							double f;
						} cell[SIFT_AGG_XCMPS];
						uint64 valid[SIFT_AGG_XCMPS];
						if (!elems[k] || u->x->test[k].stream != s)
							continue;
						for (int j = 0; j < u->x->test[k].ncmps; j++) {
							Oid type = u->x->test[k].cmp[j].outer_type;
							bool isnull = false;
							Datum d = slot_getattr(u->heap_slot, u->outer_att[k * SIFT_AGG_XCMPS + j], &isnull);
							valid[j] = !isnull;
							if (!isnull) {
								if (type == FLOAT8OID)
									cell[j].f = DatumGetFloat8(d);
								else
									cell[j].i = type == INT2OID ? DatumGetInt16(d) : type == INT4OID ? DatumGetInt32(d) : DatumGetInt64(d);
							}
							outer[j] = (SiftVec){.data = &cell[j], .valid = &valid[j], .len = 1, .all_valid = false, .dense = true, .type = type == FLOAT8OID ? SVEC_F64 : SVEC_I64};
						}
						yes[k] = nel > 0 && sift_agg_row_test_one(u->tests, k, ev, nel, outer, u->fv, row, late, held ? err : NULL);
					}
				}
				break;
			}
			case 21: {
				UnRun *u = c->p[0];
				SiftVec none[SIFT_AGG_XELEM_COLS] = {0};
				for (int k = 0; k < u->nel; k++)
					none[k].type = u->st[0].etype[k];
				sift_un_emit_late_row(&u->em, u->fv, none, (uint32)c->u[0], NULL, c->p[1], c->b[0] ? SIFT_UN_FN_GROUPS : SIFT_UN_FN_EXISTS);
				break;
			}
			case 22: {
				UnRun *u = c->p[0];
				if (c->b[0]) {
					u->pidx[0] = (uint32)c->u[0];
					u->eidx[0] = SIFT_GATHER_NONE;
					sift_un_emit_pairs(&u->em, u->fv, NULL, 1);
				} else
					un_emit_loaded_row(u, (uint32)c->u[0]);
				break;
			}
			case 23: {
				UnRun *u = &((UnRun *)c->p[0])[c->i[0]];
				ArmMap *m = &((ArmMap *)c->p[1])[c->i[0]];
				if (!c->b[0]) {
					const SiftAggScanArm *a = &((const SiftAggScanArm *)c->p[2])[c->i[0]];
					c->p[0] = u;
					c->p[1] = (void *)a->spec;
					c->p[2] = a->group;
					c->p[3] = a->stats;
					c->p[4] = a->star;
				} else {
					SiftAggInput *in = c->p[2];
					if (c->i[0] == 0) {
						*in = u->in;
						in->ncols = 0;
					}
					c->p[0] = in->col;
					c->p[1] = &in->ncols;
					c->p[2] = u->in.col;
					c->p[3] = m->col;
					c->p[4] = &u->espec[0];
					c->p[5] = m->child;
					c->i[0] = u->in.ncols;
					c->i[1] = SIFT_AGG_MAX_COLS;
					c->b[0] = u->spec->tid_range;
					c->b[1] = u->nst > 1;
					c->b[2] = u->has_elems;
				}
				break;
			}
			case 24: {
				UnRun *u = c->p[0];
				const bool *alone = c->p[1];
				SiftF1Scan scan = {.elem = c->b[0] ? c->p[4] : NULL, .nelem = c->b[0] ? 1 : 0};
				SiftAggSource *src = sift_f1_source_open(CurrentMemoryContext, c->p[2], c->p[3], NULL, &scan);
				for (int i = 0; i < c->i[0]; i++)
					if (!alone[i])
						u[i].src = src;
				c->p[0] = src;
				break;
			}
			case 25: {
				UnRun *u = &((UnRun *)c->p[0])[c->i[0]];
				ArmMap *m = &((ArmMap *)c->p[1])[c->i[0]];
				SiftAggSource *src = c->p[2];
				const SiftAggBatch *b = c->p[3];
				SiftAggBatch *view = c->p[4];
				const SiftF1ElemBatch *eb0 = c->b[0] ? sift_f1_source_elems(src)[0] : NULL;
				*view = *b;
				for (int k = 0; k < u->in.ncols; k++)
					m->vcol[k] = b->col[m->col[k]];
				view->col = m->vcol;
				if (b->raises != NULL) {
					for (int k = 0; k < u->in.ncols; k++)
						m->vraises[k] = b->raises[m->col[k]];
					view->raises = m->vraises;
				}
				if (u->has_elems) {
					m->eb = *eb0;
					for (int k = 0; k < u->espec[0].nchild; k++) {
						m->eb.child_data[k] = eb0->child_data[m->child[k]];
						m->eb.child_valid[k] = eb0->child_valid[m->child[k]];
					}
					m->eb_ptr = &m->eb;
					c->p[5] = &m->eb_ptr;
				} else
					c->p[5] = NULL;
				break;
			}
			case 26: {
				UnRun *u = c->p[0];
				SiftF1Scan base = un_scan(u, NULL), sc = sift_f1_spec_scan(&base, u->spec);
				u->src = sift_f1_source_open(CurrentMemoryContext, c->p[1], &u->in, NULL, &sc);
				c->p[0] = u->src;
				break;
			}
		}
	);
}
void sift_f1_unnest_run(const SiftAggSpec *spec, SiftAggGroup *g, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap, const struct SiftScopeRouter *router, SiftAggScanStats *stats,
						SiftAggStarRun *star) {
	CF_CALL(NULL, sift_rs_f1_unnest_run(spec, g, heap, index, keys, nkeys, snap, stats, star, &_sift_eb));
}
void sift_f1_unnest_run_arms(SiftAggFuseCohort *cohort, const SiftAggScanArm *arms, Relation heap, Relation index, Snapshot snap, bool *alone) {
	CF_CALL(NULL, sift_rs_f1_unnest_arms(cohort, arms, heap, index, snap, alone, &_sift_eb));
}
typedef struct F1UnPar {
	UnRun u;
	Relation heap, index;
	Snapshot snap;
	const void *view;
	MemoryContext cx, morsel_cx;
} F1UnPar;
static struct SiftAggScan *un_par_begin(const SiftAggSpec *spec, Relation heap, Relation index, ScanKey keys, int nkeys, const struct SiftStoreQuals *quals, Snapshot snap, SiftAggScanStats *stats, struct SiftAggStarRun *star, struct SiftAggRows *rows, SiftAggBatchFn emit, void *emit_arg) {
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f1 unnest parallel scan"), old = MemoryContextSwitchTo(cx);
	F1UnPar *p = sift_palloc0_aligned(F1UnPar, 1);
	SIFT_INVARIANT(index != NULL, "a parallel unnest reads a sift_col index");
	*p = (F1UnPar){.heap = heap, .index = index, .snap = snap, .cx = cx, .morsel_cx = sift_mem_allocset_create(cx, "sift f1 unnest parallel morsel")};
	CF_CALL(NULL, sift_rs_f1_unnest_open(&p->u, spec, NULL, heap, index, stats, star, &_sift_eb));
	p->u.star = NULL;
	MemoryContextSwitchTo(old);
	return (struct SiftAggScan *)p;
}
static void un_par_plan(struct SiftAggScan *scan, const struct SiftScopeRouter *router, SiftParPlan *out) {
	F1UnPar *p = (F1UnPar *)scan;
	sift_f1_par_plan(p->heap, p->index, p->snap, p->cx, out);
}
static void un_par_morsel_begin(struct SiftAggScan *scan, const uint64 *view, uint32 nview) {
	((F1UnPar *)scan)->view = nview > 0 ? view : NULL;
}
static void un_par_morsel(struct SiftAggScan *scan, SiftAggGroup *into, const SiftParPartHdr *ref, uint32 first, uint32 n) {
	F1UnPar *p = (F1UnPar *)scan;
	SiftF1Range range = {.view = p->view, .sb_lo = first, .sb_hi = first + n};
	MemoryContext old = MemoryContextSwitchTo(p->morsel_cx);
	p->u.pipe->group = into;
	CF_CALL(NULL, sift_rs_f1_unnest_read(&p->u, p->heap, p->index, NULL, 0, p->snap, &range, &_sift_eb));
	MemoryContextSwitchTo(old);
	MemoryContextReset(p->morsel_cx);
}
static void un_par_end(struct SiftAggScan *scan) {
	F1UnPar *p = (F1UnPar *)scan;
	CF_CALL(NULL, sift_rs_f1_unnest_close(&p->u, &_sift_eb));
	MemoryContextDelete(p->cx);
}
const SiftStoreParOps sift_f1_unnest_par_ops = {.begin = un_par_begin, .plan = un_par_plan, .morsel_begin = un_par_morsel_begin, .morsel = un_par_morsel, .end = un_par_end};
