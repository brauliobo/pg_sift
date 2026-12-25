/*
 * src/host_pg/f1_pg_eng_preagg_a.c - Thin PG AST/DateBin/ReaderOps leaf shims for Format 1 preagg
 * (all Cube/Ktab/DictCount/Rollup/ZoneTests orchestration lives in r3_f1_bm_ffi/f1_engine/cube_orch.rs).
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "agg/agg.h"
#include "agg/cube.h"
#include "agg/engine.h"
#include "agg/expr/pg.h"
#include "agg/group/int.h"
#include "agg/qual/grain.h"
#include "agg/vexpr/str.h"
#include "agg/win/datebin_pg.h"
#include "col/f1/preagg/preagg.h"
#include "col/f1/reader.h"
#include "col/f1/store_ops.h"
#include "col/f1_engine/store_ops_cal.h"
#include "col/f1_engine/store_ops_preagg_ext.h"
#include "col/f1_engine/store_ops_preagg_pred.h"
#include "col/like/simd.h"
#include "col/source_fold.h"
#include "core/int_key.h"
#include "core/store/ops.h"
#include "datatype/timestamp.h"
#include "nodes/primnodes.h"
#include "table/f1/rel.h"
#include "utils/varlena.h"
typedef struct CubeAggFlatC {
	int kind, slot, leaf;
	bool is_float, linear, sketch;
	int nf;
	const SiftF1Pred *f;
	const void *lin;
} CubeAggFlatC;
typedef struct CubeBindInC {
	void *group, *stats, *cal_key;
	int nkeys, key_leaf[2];
	bool key_text[2], filtered, one_dist;
	int dist_leaf, dist_agg, naggs;
	const CubeAggFlatC *aggs;
	const bool *agg_text;
	int npred, nprune;
	const SiftF1Pred *preds;
	bool hist_text;
	Oid hist_typid;
	bool (*offer_tramp)(void *, const SiftF1ReaderOps *, void *, const SiftSrcUnit *);
} CubeBindInC;
typedef struct DcBindInC {
	void *group, *stats;
	int leaf, op;
	const uint8 *val_ptr;
	uint32 val_len;
	bool (*offer_tramp)(void *, const SiftF1ReaderOps *, void *, const SiftSrcUnit *);
} DcBindInC;
typedef struct SiftRollupCoverDescC {
	int list, ndims;
	const int *dims;
	int nmeas;
	const int *meas;
} SiftRollupCoverDescC;
typedef struct PredHostCbs {
	bool (*cal_passes)(void *, const SiftSrcHist *, uint32);
	int (*cal_cell)(void *, const SiftSrcHist *, uint32);
	int64 (*cal_next_cell)(int, int64);
	void (*text_bytes)(const void *, const uint8 **, uint32 *);
	int (*varstr_cmp)(const uint8 *, int, const uint8 *, int, Oid);
} PredHostCbs;
extern SiftStatus sift_rs_f1_cube_offer(void *arg, const void *rd, void *src, const SiftSrcUnit *unit, bool *out_done, SiftErrBuf *eb);
extern SiftStatus sift_rs_f1_ktab_begin(void *stats, void *cx, void *cube, bool has_seg_hist, bool (*tramp)(void *, const SiftF1ReaderOps *, void *, const SiftSrcUnit *), void **out_sink, SiftErrBuf *eb);
extern SiftStatus sift_rs_f1_ktab_offer(void *arg, const void *rd, void *src, const SiftSrcUnit *unit, bool *out_done, SiftErrBuf *eb);
extern SiftStatus sift_rs_f1_dc_offer(void *arg, const void *rd, void *src, const SiftSrcUnit *unit, bool *out_done, SiftErrBuf *eb);
extern SiftStatus sift_rs_f1_zone_tests_net(const SiftF1Pred *preds, int npred, const void *rd, void *src, const SiftSrcUnit *unit, int *out_res, SiftErrBuf *eb);
extern SiftStatus sift_rs_f1_zone_tests_keep_except(const SiftF1Pred *preds, int npred, const void *rd, void *src, const SiftSrcUnit *unit, bool *out_keep, SiftErrBuf *eb);
struct SiftF1CalKey {
	SiftAggPgExpr *x;
	SiftDateBin bin;
	Oid typid;
	int cells;
	int64 *in;
	uint64 valid[SIFT_VEC_WORDS];
	SiftVxOut out;
};
struct SiftF1CalTest {
	SiftAggPgExpr *x;
	Oid typid;
	int cells;
};
static int64 cal_group_value(Oid typid, const SiftSrcHist *h, uint32 r) {
	return h->grain == 0 || typid == DATEOID ? h->key[r] : h->key[r] * USECS_PER_DAY;
}
static bool cal_null_group(const SiftSrcHist *h, uint32 r) {
	return h->has_null && r == h->ngroups - 1;
}
static const SiftSrcLeaf *cal_key_leaf(MemoryContext cx, const SiftAggSpec *spec, const SiftSrcLayout *lay, int *cells, SiftAggPgExpr **x) {
	const SiftAggCol *key = &spec->key[0];
	const SiftAggBin *bin = sift_agg_key_bin(spec, 0);
	const SiftAggDerive *d = key->derive > 0 ? &spec->derive[key->derive - 1] : NULL;
	const SiftSrcLeaf *l;
	SiftAggPgItem it;
	if (key->src != SAGG_SRC_ATTR || key->jleaf > 0)
		return NULL;
	if (bin != NULL) {
		*cells = sift_rs_eng_cal_bin_cells(bin->status, bin->stride_us, bin->origin);
		return d == NULL ? sift_f1_att_leaf(lay, key->attno) : NULL;
	}
	if (d == NULL || d->kind != SVD_PG_EXPR)
		return NULL;
	sift_agg_pgexpr_item(spec, d, &it);
	l = it.nin == 1 && it.col[0].src == SAGG_SRC_ATTR ? sift_f1_att_leaf(lay, it.col[0].attno) : NULL;
	if (l == NULL || (*cells = sift_agg_calendar_grains((const Node *)it.expr, SIFT_AGG_PGX_RELID)) == 0)
		return NULL;
	*x = sift_agg_pgexpr_of(cx, spec, d, &it, &(SiftAggPgIn){.typid = it.col[0].typid, .scale = it.col[0].scale});
	return l;
}
SiftF1CalKey *sift_f1_cal_key_open(MemoryContext cx, const SiftAggSpec *spec, const SiftSrcLayout *lay, int *leaf) {
	const SiftAggBin *bin = sift_agg_key_bin(spec, 0);
	SiftAggPgExpr *x = NULL;
	int cells = 0;
	const SiftSrcLeaf *l = cal_key_leaf(cx, spec, lay, &cells, &x);
	SiftF1CalKey *k;
	if (!sift_f1_leaf_int(l) || cells == 0)
		return NULL;
	k = MemoryContextAllocZero(cx, sizeof(SiftF1CalKey));
	k->x = x;
	if (bin != NULL)
		k->bin = sift_agg_datebin(bin);
	k->typid = l->typid;
	k->cells = cells;
	k->in = MemoryContextAllocAligned(cx, SIFT_VEC_LEN * sizeof(int64) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0);
	sift_vx_out_init(&k->out, cx);
	*leaf = l->id;
	return k;
}
bool sift_cpg_f1_cal_key_fits(const SiftF1CalKey *k, const SiftSrcHist *h) {
	return h->grain == 0 || sift_rs_eng_grain_in(k->cells, h->grain);
}
void sift_cpg_f1_cal_key_put(SiftF1CalKey *k, const SiftSrcHist *h, uint32 r, int row) {
	if (cal_null_group(h, r))
		return;
	k->valid[row >> 6] |= UINT64CONST(1) << (row & 63);
	k->in[row] = cal_group_value(k->typid, h, r);
}
SiftStatus sift_cpg_f1_cal_key_vec(SiftF1CalKey *k, int n, SiftVec **out, SiftErrBuf *eb) {
	CF_TRY(eb,
		SiftBatchSel bs = {.n_raw = (uint16)n, .n_active = (uint16)n, .all_active = true};
		const SiftVec in = {.data = k->in, .valid = k->valid, .len = (uint16)n, .dense = true, .type = SVEC_I64};
		const SiftVec *inp[1] = {&in};
		for (int i = 0; i < n; i++)
			bs.mask[i >> 6] |= UINT64CONST(1) << (i & 63);
		if (k->x != NULL)
			sift_agg_pgexpr_derive(k->x, inp, &bs, &k->out);
		else {
			uint32 err_row;
			sift_datebin_raise(sift_datebin_batch(&k->bin, &bs, &in, k->out.data, &err_row));
			memcpy(k->out.valid, k->valid, sizeof(k->valid));
			k->out.vec = (SiftVec){.data = k->out.data, .valid = k->out.valid, .len = bs.n_raw, .dense = true, .type = SVEC_I64};
		}
		memset(k->valid, 0, sizeof(k->valid));
		*out = &k->out.vec;
	);
}
static bool cal_param_walker(Node *n, void *context) {
	if (n == NULL)
		return false;
	if (IsA(n, Param) || IsA(n, SubLink) || IsA(n, SubPlan))
		return true;
	return expression_tree_walker(n, cal_param_walker, context);
}
static SiftF1CalTest *cal_test_of(const Node *clause, const List *vars, Oid typid) {
	Expr *e;
	SiftF1CalTest *t;
	int cells;
	if (exprType(clause) != BOOLOID || contain_volatile_functions((Node *)clause) || cal_param_walker((Node *)clause, NULL))
		return NULL;
	e = sift_agg_pgexpr_renumber((const Expr *)clause, 1, 0, vars);
	if ((cells = sift_agg_calendar_grains((const Node *)e, SIFT_AGG_PGX_RELID)) == 0)
		return NULL;
	t = palloc(sizeof(SiftF1CalTest));
	*t = (SiftF1CalTest){.x = sift_agg_pgexpr_open(CurrentMemoryContext, NULL, e, 1, &(SiftAggPgIn){.typid = typid}), .typid = typid, .cells = cells};
	return t;
}
static bool cal_test_at(SiftF1CalTest *t, int64 v, bool isnull) {
	SiftBatchSel bs = {.mask = {1}, .n_raw = 1, .n_active = 1, .all_active = true};
	uint64 valid = isnull ? 0 : 1;
	const SiftVec in = {.data = &v, .valid = &valid, .len = 1, .dense = true, .type = SVEC_I64};
	const SiftVec *inp[1] = {&in};
	sift_agg_pgexpr_eval(t->x, inp, &bs);
	return !t->x->isnull[0] && DatumGetBool(t->x->vals[0]);
}
static bool ph_cal_passes(void *cal, const SiftSrcHist *h, uint32 r) {
	SIFT_INVARIANT(h->grain == 0 || cal_null_group(h, r), "a calendar test is made on a cell by its verdict, not as a group of values");
	return cal_test_at(cal, cal_null_group(h, r) ? 0 : h->key[r], cal_null_group(h, r));
}
static int ph_cal_cell(void *cal, const SiftSrcHist *h, uint32 r) {
	SiftF1CalTest *t = cal;
	return !sift_rs_eng_grain_in(t->cells, h->grain) ? SF1V_SOME : cal_test_at(t, cal_group_value(t->typid, h, r), false) ? SF1V_ALL : SF1V_NONE;
}
static int64 ph_cal_next(int grain, int64 day) {
	return sift_cpagg_cal_cell(grain, day);
}
static void ph_text_bytes(const void *tp, const uint8 **p, uint32 *len) {
	const text *t = tp;
	*p = (const uint8 *)VARDATA_ANY(t);
	*len = VARSIZE_ANY_EXHDR(t);
}
static int ph_varstr_cmp(const uint8 *a, int al, const uint8 *b, int bl, Oid col) {
	return varstr_cmp((const char *)a, al, (const char *)b, bl, col);
}
static const PredHostCbs pred_cbs = {ph_cal_passes, ph_cal_cell, ph_cal_next, ph_text_bytes, ph_varstr_cmp};
const void *sift_f1_pred_cbs_ptr(void) {
	return &pred_cbs;
}
static bool pred_int_like(Oid t) {
	return t == INT2OID || t == INT4OID || t == INT8OID;
}
static bool pred_comparable(Oid vt, Oid ct) {
	return (pred_int_like(vt) && pred_int_like(ct)) || (vt == ct && (vt == DATEOID || vt == TIMESTAMPOID || vt == TIMESTAMPTZOID || vt == BOOLOID));
}
static SiftF1CmpOp pred_cmp_op(Oid opno) {
	return (SiftF1CmpOp)sift_rs_eng_pred_cmp_op_name(get_opname(opno));
}
const SiftSrcLeaf *sift_f1_heap_att_leaf(Relation index, const SiftSrcLayout *lay, int att) {
	for (int i = 0; i < index->rd_index->indnatts; i++)
		if (index->rd_index->indkey.values[i] == att)
			return sift_f1_att_leaf(lay, i + 1);
	return NULL;
}
static const SiftSrcLeaf *pred_qual_leaf(Relation host, const SiftSrcLayout *lay, int att) {
	return host->rd_index == NULL ? (att <= RelationGetNumberOfAttributes(host) ? sift_f1_att_leaf(lay, att) : NULL) : sift_f1_heap_att_leaf(host, lay, att);
}
static const SiftSrcLeaf *pred_null_leaf(Relation host, const SiftSrcLayout *lay, int att) {
	if (sift_agg_vatt_is_json(att))
		return sift_agg_vatt_is_type(att) || sift_agg_vatt_is_held(att) || sift_agg_vatt_is_member(att) ? NULL : sift_f1_att_leaf(lay, SIFT_AGG_JLEAF_VATT + sift_agg_vatt_leaf(att));
	return pred_qual_leaf(host, lay, att);
}
static const Var *pred_heap_var(const Node *n) {
	const Var *v = (const Var *)n;
	return n != NULL && IsA(n, Var) && v->varno == 1 && v->varlevelsup == 0 && v->varattno > 0 ? v : NULL;
}
static bool pred_str_test(const SiftSrcLeaf *l, Oid vt, Oid ct, Oid collid, SiftF1CmpOp op) {
	return sift_f1_leaf_plain(l) && l->vtype == SCV_CODE && !l->astext && vt == TEXTOID && ct == TEXTOID && OidIsValid(collid) && ((op != SF1O_EQ && op != SF1O_NE) || get_collation_isdeterministic(collid));
}
static bool leaf_pred_of(Relation host, const SiftSrcLayout *lay, const Node *clause, SiftF1Pred *p) {
	const Var *var;
	const SiftSrcLeaf *l;
	*p = (SiftF1Pred){0};
	if (IsA(clause, NullTest)) {
		const NullTest *nt = (const NullTest *)clause;
		if (nt->argisrow || (var = pred_heap_var((const Node *)nt->arg)) == NULL || (l = pred_null_leaf(host, lay, var->varattno)) == NULL || l->wide || l->lossy)
			return false;
		*p = (SiftF1Pred){.kind = nt->nulltesttype == IS_NULL ? SF1P_NULL : SF1P_NOTNULL, .leaf = l->id};
		return true;
	}
	if (IsA(clause, OpExpr) && list_length(((const OpExpr *)clause)->args) == 2) {
		const OpExpr *op = (const OpExpr *)clause;
		const Const *k = (const Const *)lsecond(op->args);
		if ((var = pred_heap_var(linitial(op->args))) == NULL || !IsA(k, Const) || k->constisnull || (p->op = pred_cmp_op(op->opno)) == 0 || (l = pred_qual_leaf(host, lay, var->varattno)) == NULL)
			return false;
		p->kind = SF1P_CMP;
		p->leaf = l->id;
		if (pred_str_test(l, var->vartype, k->consttype, op->inputcollid, p->op)) {
			p->collid = op->inputcollid;
			p->str = palloc(sizeof(text *));
			p->str[p->n++] = DatumGetTextPP(k->constvalue);
			return true;
		}
		if (!pred_comparable(var->vartype, k->consttype) || !sift_f1_leaf_int(l))
			return false;
		p->val = sift_int_key(k->consttype, k->constvalue);
		return true;
	}
	if (IsA(clause, ScalarArrayOpExpr)) {
		const ScalarArrayOpExpr *sa = (const ScalarArrayOpExpr *)clause;
		const Const *k = (const Const *)lsecond(sa->args);
		Datum *vals;
		bool *nulls;
		int n;
		if (!sa->useOr || pred_cmp_op(sa->opno) != SF1O_EQ || list_length(sa->args) != 2 || (var = pred_heap_var(linitial(sa->args))) == NULL || !IsA(k, Const) || k->constisnull ||
			(l = pred_qual_leaf(host, lay, var->varattno)) == NULL)
			return false;
		p->kind = SF1P_ANY;
		p->leaf = l->id;
		if (pred_str_test(l, var->vartype, get_element_type(k->consttype), sa->inputcollid, SF1O_EQ)) {
			deconstruct_array_builtin(DatumGetArrayTypeP(k->constvalue), TEXTOID, &vals, &nulls, &n);
			p->str = palloc(Max(n, 1) * sizeof(text *));
			for (int i = 0; i < n; i++)
				if (!nulls[i])
					p->str[p->n++] = DatumGetTextPP(vals[i]);
			return true;
		}
		if (!sift_f1_leaf_int(l))
			return false;
		ArrayType *arr = DatumGetArrayTypeP(k->constvalue);
		Oid elem = ARR_ELEMTYPE(arr);
		int16 len;
		bool byval;
		char align;
		if (!pred_comparable(var->vartype, elem))
			return false;
		get_typlenbyvalalign(elem, &len, &byval, &align);
		deconstruct_array(arr, elem, len, byval, align, &vals, &nulls, &n);
		p->set = palloc(Max(n, 1) * sizeof(int64));
		for (int i = 0; i < n; i++)
			if (!nulls[i])
				p->set[p->n++] = sift_int_key(elem, vals[i]);
		return true;
	}
	return false;
}
static bool cal_pred_of(Relation host, const SiftSrcLayout *lay, const Node *clause, SiftF1Pred *p) {
	List *vars;
	const Var *var;
	const SiftSrcLeaf *l;
	if (!sift_agg_pgexpr_vars((const Expr *)clause, 1, 0, &vars) || list_length(vars) != 1 || (var = pred_heap_var(linitial(vars))) == NULL || (l = pred_qual_leaf(host, lay, var->varattno)) == NULL ||
		!sift_f1_leaf_int(l))
		return false;
	*p = (SiftF1Pred){.kind = SF1P_CAL, .leaf = l->id, .cal = cal_test_of(clause, vars, l->typid)};
	return p->cal != NULL;
}
static bool pred_and_of(Relation host, const SiftSrcLayout *lay, const Node *clause, SiftF1Pred *p) {
	if (!is_andclause(clause))
		return leaf_pred_of(host, lay, clause, p);
	const List *args = ((const BoolExpr *)clause)->args;
	*p = (SiftF1Pred){.kind = SF1P_AND, .kid = palloc0(list_length(args) * sizeof(SiftF1Pred))};
	foreach_ptr(Node, arg, args) if (!leaf_pred_of(host, lay, arg, &p->kid[p->n++]) || p->kid[p->n - 1].leaf != p->kid[0].leaf) return false;
	p->leaf = p->kid[0].leaf;
	return true;
}
bool sift_f1_pred_of(Relation host, const SiftSrcLayout *lay, const Node *clause, SiftF1Pred *p) {
	if (IsA(clause, RestrictInfo))
		clause = (const Node *)((const RestrictInfo *)clause)->clause;
	if (!is_orclause(clause))
		return leaf_pred_of(host, lay, clause, p) || cal_pred_of(host, lay, clause, p);
	const List *args = ((const BoolExpr *)clause)->args;
	*p = (SiftF1Pred){.kind = SF1P_OR, .kid = palloc0(list_length(args) * sizeof(SiftF1Pred))};
	foreach_ptr(Node, arg, args) if (!pred_and_of(host, lay, arg, &p->kid[p->n++]) || p->kid[p->n - 1].leaf != p->kid[0].leaf) return false;
	p->leaf = p->kid[0].leaf;
	return true;
}
bool sift_f1_line_acc(const SiftAggLinear *lin, int64 n, SiftSrcI128 sum, int64 lo, int64 hi, AggAcc *out) {
	SiftI128 s;
	*out = (AggAcc){.n = n};
	if (n == 0)
		return true;
	if (!sift_agg_linear_fits(lin, lo, hi) || !sift_agg_linear_sum(lin, (SiftI128){(uint64)sum, (int64)(sum >> 64)}, n, &s))
		return false;
	acc_set_i128(out, s);
	return true;
}
void sift_f1_sum_acc(bool is_float, int64 n, SiftSrcI128 isum, double fsum, AggAcc *out) {
	out->n = n;
	if (n == 0)
		return;
	if (is_float)
		*out = group_acc_of_f64_sum(fsum, 0, n);
	else
		acc_set_i128(out, (SiftI128){(uint64)isum, (int64)(isum >> 64)});
}
bool sift_cpg_f1_agg_takes_cells(SiftAggGroup *g) {
	return sift_agg_group_takes_cells(g);
}
SiftStatus sift_cpg_f1_agg_merge_cells(SiftAggGroup *g, SiftVec *const *keys, const AggAcc *acc, uint16 n, SiftErrBuf *eb) {
	CF_TRY(eb, sift_agg_group_merge_cells(g, keys, acc, n));
}
SiftStatus sift_cpg_f1_agg_merge_dist(SiftAggGroup *g, int agg, SiftVec *v, uint16 n, SiftErrBuf *eb) {
	CF_TRY(eb,
		SiftVec *keys[1] = {v};
		v->len = n;
		sift_agg_group_merge_dist(g, agg, keys, v, n);
	);
}
SiftStatus sift_cpg_f1_agg_sketch_acc(const uint8 *blob, MemoryContext ucx, AggAcc *out, SiftErrBuf *eb) {
	CF_TRY(eb, sift_agg_sketch_acc(blob, ucx, out));
}
void sift_cpg_f1_stats_add(SiftAggScanStats *st, uint64 pz, uint64 pa, uint64 ps, uint64 pd, uint64 pn, uint64 er) {
	st->grans_pruned_zone += pz;
	st->grans_preagg += pa;
	st->grans_preagg_super += ps;
	st->grans_preagg_delta += pd;
	st->grans_preagg_net += pn;
	st->grans_except_read += er;
}
SiftStatus sift_cpg_f1rd_unit_rows(const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *u, int *out, SiftErrBuf *eb) {
	CF_TRY(eb, *out = rd->unit_rows(src, u));
}
SiftStatus sift_cpg_f1rd_unit_agg(const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *u, int leaf, SiftSrcUnitAgg *z, bool *out, SiftErrBuf *eb) {
	CF_TRY(eb, *out = rd->unit_agg(src, u, leaf, z));
}
SiftStatus sift_cpg_f1rd_unit_hist(const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *u, int dim, const SiftSrcRollupNeed *n, SiftSrcHist *h, bool *out, SiftErrBuf *eb) {
	CF_TRY(eb, *out = rd->unit_hist(src, u, dim, n, h));
}
SiftStatus sift_cpg_f1rd_unit_rollup(const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *u, int list, const SiftSrcRollupNeed *n, SiftSrcRollup *r, bool *out, SiftErrBuf *eb) {
	CF_TRY(eb, *out = rd->unit_rollup(src, u, list, n, r));
}
SiftStatus sift_cpg_f1rd_unit_presence(const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *u, int leaf, SiftSrcPresence *p, bool *out, SiftErrBuf *eb) {
	CF_TRY(eb, *out = rd->unit_presence != NULL && rd->unit_presence(src, u, leaf, p));
}
SiftStatus sift_cpg_f1rd_unit_hll(const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *u, int leaf, const uint8 **blob, bool *out, SiftErrBuf *eb) {
	CF_TRY(eb, *out = rd->unit_hll(src, u, leaf, blob));
}
SiftStatus sift_cpg_f1rd_unit_except(const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *u, int leaf, bool *out, SiftErrBuf *eb) {
	CF_TRY(eb, *out = rd->unit_except != NULL && rd->unit_except(src, u, leaf));
}
SiftStatus sift_cpg_f1rd_unit_keeps_except(const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *u, int leaf, bool *out, SiftErrBuf *eb) {
	CF_TRY(eb, *out = rd->unit_keeps_except != NULL && rd->unit_keeps_except(src, u, leaf));
}
const void *sift_cpg_f1rd_unit_seg(const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *u) {
	return rd->unit_seg(src, u);
}
SiftStatus sift_cpg_f1rd_seg_hist(const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *u, int leaf, SiftSrcHist *h, bool *out, SiftErrBuf *eb) {
	CF_TRY(eb, *out = rd->seg_hist(src, u, leaf, h));
}
SiftStatus sift_cpg_f1rd_seg_count(const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *u, int leaf, int op, const uint8 *vp, uint32 vl, uint64 *rows, bool *out, SiftErrBuf *eb) {
	CF_TRY(eb,
		SiftColValue v = {.v.s = (const char *)vp, .len = vl};
		*out = rd->seg_count(src, u, leaf, (SiftColOp)op, &v, rows);
	);
}
SiftStatus sift_cpg_f1_sink_offer(const SiftF1UnitSink *s, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *u, bool *out, SiftErrBuf *eb) {
	CF_TRY(eb, *out = s->offer(s->arg, rd, src, u));
}
SiftStatus sift_cpg_f1_pre_stats_ratio(Relation index, double *ratio, SiftErrBuf *eb) {
	CF_TRY(eb,
		const SiftColPreStats *pre = sift_col_pre_stats(index, false);
		*ratio = Min(pre->rows / Max(pre->units, 1.0), 1.0);
	);
}
void sift_cpg_f1_leaf_typid_text(const SiftSrcFoldArgs *a, int leaf, Oid *typid, bool *is_text) {
	const SiftSrcLayout *lay = sift_f1_reader_of(a->host->rd_index == NULL)->layout(a->host);
	*is_text = lay->leaf[leaf].vtype == SCV_CODE;
	*typid = leaf < SIFT_SRC_CAL ? lay->leaf[leaf].typid : InvalidOid;
}
void sift_cpg_f1_preagg_rollups(const SiftSrcPreagg *pa, SiftRollupCoverDescC *rds, int *nr) {
	*nr = pa->nrollups;
	for (int r = 0; r < pa->nrollups; r++)
		rds[r] = (SiftRollupCoverDescC){pa->rollup[r].list, pa->rollup[r].ndims, pa->rollup[r].dim, pa->rollup[r].nmeas, pa->rollup[r].meas};
}
static bool cube_offer_tramp(void *arg, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *u) {
	CF_RET(NULL, bool, false, sift_rs_f1_cube_offer(arg, rd, src, u, &_cf_o, &_sift_eb));
}
static bool ktab_offer_tramp(void *arg, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *u) {
	CF_RET(NULL, bool, false, sift_rs_f1_ktab_offer(arg, rd, src, u, &_cf_o, &_sift_eb));
}
static bool dc_offer_tramp(void *arg, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *u) {
	CF_RET(NULL, bool, false, sift_rs_f1_dc_offer(arg, rd, src, u, &_cf_o, &_sift_eb));
}
static bool cube_on_expr(Node *node, Relation host) {
	const Var *v = (const Var *)node;
	if (node != NULL && IsA(node, Var))
		return v->varattno < 1 || v->varattno > RelationGetNumberOfAttributes(host) || (host->rd_index != NULL && host->rd_index->indkey.values[v->varattno - 1] == 0);
	return expression_tree_walker(node, cube_on_expr, host);
}
static bool cube_leaf_measure(const SiftSrcLeaf *l, const SiftAggCall *a) {
	return l != NULL && !l->wide && !l->lossy && (l->typid != NUMERICOID || (a->kind != SAGG_COUNT_DISTINCT && l->vtype == SCV_I64 && l->scale == a->arg.scale));
}
static bool cube_extract_body(const SiftSrcFoldArgs *a, const SiftF1Scan *scan, MemoryContext cx, CubeBindInC *out) {
	if (a->emit != NULL || a->star != NULL || a->gate != NULL || a->stats == NULL || a->spec->nkeys > 2 || !sift_agg_spec_cube_aggs(a->spec, true) ||
		(scan != NULL && (scan->keep != NULL || scan->bridge != NULL || scan->ntypes > 0 || scan->tid_range)))
		return false;
	const SiftAggSpec *spec = a->spec;
	const SiftF1ReaderOps *rd = sift_f1_reader_of(a->host->rd_index == NULL);
	const SiftSrcLayout *lay = rd->layout(a->host);
	SiftSrcPreagg pa = {0};
	if (rd->unit_hll != NULL)
		rd->preagg(a->host, &pa);
	out->group = a->group;
	out->stats = a->stats;
	out->nkeys = spec->nkeys;
	out->dist_leaf = -1;
	out->offer_tramp = cube_offer_tramp;
	if (spec->nkeys == 1 && !sift_agg_key_cubeable(spec, 0)) {
		if ((out->cal_key = sift_f1_cal_key_open(cx, spec, lay, &out->key_leaf[0])) == NULL)
			return false;
	}
	else
		for (int i = 0; i < spec->nkeys; i++) {
			const SiftAggCol *k = &spec->key[i];
			const SiftSrcLeaf *l = sift_f1_att_leaf(lay, k->attno);
			out->key_text[i] = sift_agg_class(k->typid) == SAGG_C_TEXT;
			if (!sift_agg_key_cubeable(spec, i) || !sift_f1_leaf_plain(l) || sift_agg_class(k->typid) == SAGG_C_BOOL || (out->key_text[i] ? l->vtype != SCV_CODE : (l->vtype != SCV_I32 && l->vtype != SCV_I64)))
				return false;
			out->key_leaf[i] = l->id;
		}
	CubeAggFlatC *aggs = MemoryContextAllocZero(cx, Max(spec->naggs, 1) * sizeof(*aggs));
	bool *agg_text = MemoryContextAllocZero(cx, Max(spec->naggs, 1) * sizeof(bool));
	SiftAggLinear *lins = MemoryContextAllocZero(cx, Max(spec->naggs, 1) * sizeof(*lins));
	for (int j = 0; j < spec->naggs; j++) {
		const SiftAggCall *ac = &spec->agg[j];
		const SiftSrcLeaf *l = ac->kind == SAGG_COUNT_STAR ? NULL : sift_f1_att_leaf(lay, ac->arg.attno);
		SiftAggClass cls = sift_agg_class(ac->arg.typid);
		aggs[j] = (CubeAggFlatC){.kind = ac->kind, .slot = -1, .leaf = l ? l->id : -1, .is_float = cls == SAGG_C_F64, .sketch = ac->kind == SAGG_GEN_PG, .lin = &lins[j]};
		if (aggs[j].sketch) {
			if (spec->nkeys > 0 || !sift_f1_leaf_plain(l) || !pa.hll[l->id])
				return false;
			continue;
		}
		aggs[j].linear = sift_agg_agg_linear(spec, ac, &lins[j]);
		if (ac->fclause > 0) {
			List *clause = list_nth(spec->filter, ac->fclause - 1);
			if (ac->kind == SAGG_COUNT_DISTINCT || cube_on_expr((Node *)clause, a->host))
				return false;
			const List *quals = sift_srcfold_heap_quals(a->host, clause);
			SiftF1Pred *fp = MemoryContextAllocZero(cx, Max(list_length(quals), 1) * sizeof(SiftF1Pred));
			foreach_ptr(Node, q, (List *)quals) if (!sift_f1_pred_of(a->host, lay, q, &fp[aggs[j].nf++])) return false;
			aggs[j].f = fp;
			out->filtered = true;
		}
		if (ac->kind != SAGG_COUNT_STAR && (!cube_leaf_measure(l, ac) || (cls == SAGG_C_F64) != (l->vtype == SCV_F64) || (cls == SAGG_C_TEXT && l->vtype != SCV_CODE)))
			return false;
		if (ac->kind == SAGG_COUNT_DISTINCT) {
			if (l->vtype != SCV_CODE && l->vtype != SCV_I32 && l->vtype != SCV_I64)
				return false;
			agg_text[j] = l->vtype == SCV_CODE;
			if (spec->nkeys > 0) {
				if (!(l->id == out->key_leaf[0] && out->cal_key == NULL))
					return false;
				continue;
			}
			out->one_dist = out->dist_leaf < 0 || (out->one_dist && out->dist_leaf == l->id);
			if (out->dist_leaf < 0) {
				out->dist_leaf = l->id;
				out->dist_agg = j;
			}
			continue;
		}
		if ((aggs[j].linear && !sift_f1_leaf_int(l)) || ((ac->kind == SAGG_SUM || ac->kind == SAGG_AVG) && cls == SAGG_C_F64))
			return false;
		if (spec->nkeys > 0 && l != NULL && l->id == out->key_leaf[0] && ac->kind != SAGG_COUNT)
			return false;
		if ((ac->kind == SAGG_MIN || ac->kind == SAGG_MAX || ac->kind == SAGG_SUM || ac->kind == SAGG_AVG) && cls == SAGG_C_TEXT)
			return false;
	}
	int ntotal = list_length(a->quals) + list_length(spec->vqual);
	SiftF1Pred *preds = MemoryContextAllocZero(cx, Max(ntotal, 1) * sizeof(SiftF1Pred));
	out->nprune = list_length(a->quals) + spec->vqual_prune_n;
	foreach_ptr(Node, q, list_concat_copy(a->quals, spec->vqual)) {
		SiftF1Pred *p = &preds[out->npred++];
		if (!sift_f1_pred_of(a->host, lay, q, p) || (out->npred > out->nprune && p->kind != SF1P_NULL && p->kind != SF1P_NOTNULL))
			return false;
	}
	out->naggs = spec->naggs;
	out->aggs = aggs;
	out->agg_text = agg_text;
	out->preds = preds;
	return true;
}
SiftStatus sift_cpg_f1_cube_extract(const SiftSrcFoldArgs *a, const SiftF1Scan *scan, MemoryContext cx, CubeBindInC *out, bool *ok_out, SiftErrBuf *eb) {
	CF_TRY(eb, *ok_out = cube_extract_body(a, scan, cx, out));
}
bool sift_f1_count_only(const SiftSrcFoldArgs *a, const SiftF1Scan *scan) {
	const SiftAggSpec *spec = a->spec;
	return a->host->rd_index != NULL && a->emit == NULL && a->star == NULL && a->gate == NULL && a->stats != NULL && sift_agg_spec_cubeable(spec, false, false, false) && spec->nkeys == 0 && !spec->constant_groups &&
		   spec->vqual_prune_n == list_length(spec->vqual) && spec->naggs == 1 && spec->agg[0].kind == SAGG_COUNT_STAR && spec->agg[0].fclause == 0 &&
		   (scan == NULL || (scan->keep == NULL && scan->bridge == NULL && scan->ntypes == 0 && !scan->tid_range));
}
const SiftF1ReaderOps *sift_f1_count_only_reader(const SiftSrcFoldArgs *a, const SiftF1Scan *scan) {
	return sift_f1_count_only(a, scan) ? sift_f1_reader_of(a->host->rd_index == NULL) : NULL;
}
static bool dc_bind_one(Relation host, const SiftSrcLayout *lay, const Node *clause, int *leaf_out, int *op_out, const uint8 **vp, uint32 *vl) {
	const OpExpr *op = (const OpExpr *)clause;
	if (!IsA(clause, OpExpr) || list_length(op->args) != 2)
		return false;
	const Node *vn = linitial(op->args);
	if (vn != NULL && IsA(vn, RelabelType) && ((const RelabelType *)vn)->resulttype == TEXTOID)
		vn = (const Node *)((const RelabelType *)vn)->arg;
	const Var *var = (const Var *)vn;
	const Const *k = lsecond(op->args);
	if (vn == NULL || !IsA(vn, Var) || var->varno != 1 || var->varlevelsup != 0 || var->varattno <= 0 || var->vartype != TEXTOID || !IsA(k, Const) || k->constisnull || k->consttype != TEXTOID ||
		!OidIsValid(op->inputcollid) || !get_collation_isdeterministic(op->inputcollid))
		return false;
	const SiftSrcLeaf *l = sift_f1_heap_att_leaf(host, lay, var->varattno);
	if (l == NULL || l->wide || l->lossy || l->astext || l->vtype != SCV_CODE)
		return false;
	*leaf_out = l->id;
	const text *t = DatumGetTextPP(k->constvalue);
	uint32 len = VARSIZE_ANY_EXHDR(t);
	if (get_opcode(op->opno) != F_TEXTLIKE) {
		*vp = (const uint8 *)VARDATA_ANY(t);
		*vl = len;
		*op_out = sift_rs_eng_dc_cmp_op(get_opname(op->opno), sift_collate_is_c(op->inputcollid));
		return *op_out != 0;
	}
	uint8 *lit = palloc(len + 1);
	SiftLikeShape sh = sift_like_parse((const uint8 *)VARDATA_ANY(t), len, lit, &len);
	*op_out = sh == SIFT_LIKE_PREFIX ? SIFT_COLOP_PREFIX : sh == SIFT_LIKE_EQUAL ? SIFT_COLOP_EQ : sh == SIFT_LIKE_CONTAINS ? SIFT_COLOP_CONTAINS : 0;
	if (*op_out == 0)
		return false;
	*vp = lit;
	*vl = len;
	return true;
}
static bool dc_extract_body(const SiftSrcFoldArgs *a, const SiftF1Scan *scan, MemoryContext cx, DcBindInC *out) {
	const SiftF1ReaderOps *rd = sift_f1_count_only_reader(a, scan);
	if (rd == NULL || rd->seg_count == NULL)
		return false;
	List *tests = list_concat_copy(a->spec->vqual, a->quals);
	if (tests == NIL)
		return false;
	MemoryContext old = MemoryContextSwitchTo(cx);
	const SiftSrcLayout *lay = rd->layout(a->host);
	bool bound = true;
	foreach_ptr(Node, t, tests) {
		if (foreach_current_index(t) == 0)
			bound = bound && dc_bind_one(a->host, lay, t, &out->leaf, &out->op, &out->val_ptr, &out->val_len);
		else {
			int ol = 0, oop = 0;
			const uint8 *ovp = NULL;
			uint32 ovl = 0;
			bound = bound && dc_bind_one(a->host, lay, t, &ol, &oop, &ovp, &ovl) && sift_rs_eng_dc_implies(out->leaf, out->op, out->val_ptr, out->val_len, ol, oop, ovp, ovl);
		}
	}
	MemoryContextSwitchTo(old);
	if (!bound)
		return false;
	out->group = a->group;
	out->stats = a->stats;
	out->offer_tramp = dc_offer_tramp;
	return true;
}
SiftStatus sift_cpg_f1_dc_extract(const SiftSrcFoldArgs *a, const SiftF1Scan *scan, MemoryContext cx, DcBindInC *out, bool *ok_out, SiftErrBuf *eb) {
	CF_TRY(eb, *ok_out = dc_extract_body(a, scan, cx, out));
}
struct SiftF1ZoneTests {
	int n;
	SiftF1Pred *pred;
};
const SiftF1Pred *sift_f1_zone_tests_preds(const SiftF1ZoneTests *t, int *n);
const SiftF1Pred *sift_f1_zone_tests_preds(const SiftF1ZoneTests *t, int *n) {
	*n = t ? t->n : 0;
	return t ? t->pred : NULL;
}
SiftF1ZoneTests *sift_f1_zone_tests(Relation host, const SiftSrcLayout *lay, const List *quals) {
	SiftF1ZoneTests *t = palloc(sizeof(SiftF1ZoneTests));
	*t = (SiftF1ZoneTests){.pred = palloc0(Max(list_length(quals), 1) * sizeof(SiftF1Pred))};
	foreach_ptr(Node, q, quals) if (!sift_f1_pred_of(host, lay, q, &t->pred[t->n++])) return NULL;
	return t;
}
SiftF1UnitSink *sift_f1_cube_begin(const SiftSrcFoldArgs *a, const SiftF1Scan *scan, MemoryContext cx) {
	CF_RET(NULL, void *, NULL, sift_rs_f1_cube_begin(a, scan, cx, &_cf_o, &_sift_eb));
}
void sift_f1_cube_set_group(SiftF1UnitSink *sink, SiftAggGroup *g) {
	sift_rs_f1_cube_set_group(sink, g);
}
SiftF1UnitSink *sift_f1_ktab_begin(const SiftSrcFoldArgs *a, MemoryContext cx, SiftF1UnitSink *cube) {
	const SiftF1ReaderOps *rd = sift_f1_reader_of(a->host->rd_index == NULL);
	CF_RET(NULL, void *, cube, sift_rs_f1_ktab_begin(a->stats, cx, cube, rd->seg_hist != NULL, ktab_offer_tramp, &_cf_o, &_sift_eb));
}
SiftF1UnitSink *sift_f1_dict_count_begin(const SiftSrcFoldArgs *a, const SiftF1Scan *scan, MemoryContext cx, SiftF1UnitSink *next) {
	CF_RET(NULL, void *, next, sift_rs_f1_dict_count_begin(a, scan, cx, next, &_cf_o, &_sift_eb));
}
SiftF1UnitSink *sift_f1_range_count_begin(const SiftSrcFoldArgs *a, const SiftF1Scan *scan, MemoryContext cx, SiftF1UnitSink *next) {
	CF_RET(NULL, void *, next, sift_rs_f1_range_count_begin(a, scan, cx, next, &_cf_o, &_sift_eb));
}
static bool preagg_keeps_cubes(Oid relid, bool is_table) {
	const SiftF1Rel r = sift_f1_rel_open(relid, is_table);
	SiftSrcPreagg pa = {0};
	sift_f1_reader_of(is_table)->preagg(r.rel, &pa);
	sift_f1_rel_close(&r);
	return pa.aggs && pa.ndims > 0;
}
static double preagg_answered(Oid relid, bool is_table, const SiftAggSpec *spec, List *quals) {
	if (is_table)
		return 0.0;
	const SiftF1Rel r = sift_f1_rel_open(relid, is_table);
	const SiftF1ReaderOps *rd = sift_f1_reader_of(is_table);
	SiftAggScanStats stats = {0};
	SiftSrcStats st = {0};
	SiftSrcPreagg pa = {0};
	double cov = 0.0;
	const SiftF1UnitSink *sink = sift_f1_cube_begin(&(SiftSrcFoldArgs){.spec = spec, .stats = &stats, .host = r.rel, .is_table = is_table, .quals = quals}, NULL, CurrentMemoryContext);
	if (sink != NULL) {
		rd->preagg(r.rel, &pa);
		SIFT_RS_CALL(NULL, (sift_rs_f1_rollup_coverage(sink, &pa, r.rel, &cov, &_sift_eb)));
	}
	if (cov > 0.0)
		rd->stats(r.rel, &st);
	sift_f1_rel_close(&r);
	return Max(st.exact_frac + cov - 1.0, 0.0);
}
static double preagg_stored_share(const SiftAggSpec *spec) {
	return preagg_answered(spec->relid, spec->is_table, spec, NIL);
}
const SiftPreaggOps f1_preagg_ops = {.keeps_cubes = preagg_keeps_cubes, .answered = preagg_answered, .stored_share = preagg_stored_share};
