/* check-memory: allow-allocs generic PG host leaf primitives follow caller MemoryContext */
/* check-memory: allow-allocs planner/explain/sort allocations follow statement metadata */
/* check-memory: allow-allocs statement-scoped leaf primitives only */
#include "postgres.h"
#include <sys/mman.h>
#include "access/detoast.h"
#include "access/relation.h"
#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_statistic.h"
#include "executor/nodeSubplan.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "storage/latch.h"
#include "tcop/pquery.h"
#include "tcop/tcopprot.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/formatting.h"
#include "utils/ruleutils.h"
#include "utils/timestamp.h"
#include "utils/varlena.h"
#include "agg/ffi.h"
#include "agg/par/ffi.h"
#include "agg/ext.h"
#include "agg/accumulator.h"
#include "agg/expr/pg.h"
#include "agg/two/ffi.h"
#include "core/cachebudget.h"
#include "core/ffi.h"
#include "core/runtime.h"
#include "col/f2/ffi.h"
#include "col/f2/preagg/ffi.h"
#include "postgres/ffi.h"
#include "access/hash.h"
#include "access/table.h"
#include "catalog/index.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_authid.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_proc.h"
#include "datatype/timestamp.h"
#include "executor/instrument.h"
#include "executor/nodeIndexscan.h"
#include "funcapi.h"
#include "libpq/pqformat.h"
#include "optimizer/pathnode.h"
#include "parser/parse_oper.h"
#include "rewrite/rewriteManip.h"
#include "storage/lmgr.h"
#include "utils/acl.h"
#include "utils/selfuncs.h"
#include "storage/proc.h"
#include "utils/sortsupport.h"
#include "utils/syscache.h"
#include "utils/typcache.h"
#include "utils/uuid.h"
#include "agg/gen/gen.h"
#include "agg/star/ffi.h"
#include "col/ffi.h"
#include "col/hll.h"
#include "core/pg.h"
#include "core/store/ops.h"
#include "postgres/pg_exec_group.h"
#include "postgres/callbacks/ast.h"
SiftStatus sift_vx_index(SiftAggInput *in, const IndexOptInfo *ix)
{
	in->indexoid = ix->indexoid;
	in->nkeys = ix->ncolumns;
	for (int i = 0; i < ix->ncolumns; i++)
		in->keys[i] = ix->indexkeys[i];
	return SIFT_STATUS_OK;
}
SiftStatus sift_vx_relation(SiftAggInput *in, Relation idx) {
	in->indexoid = RelationGetRelid(idx);
	in->nkeys = idx->rd_index->indnatts;
	if (in->nkeys > 0)
		memcpy(in->keys, idx->rd_index->indkey.values, (Size) in->nkeys * sizeof(AttrNumber));
	return SIFT_STATUS_OK;
}
SiftStatus sift_vx_table(SiftAggInput *in, Relation rel) {
	in->indexoid = RelationGetRelid(rel);
	in->is_table = true;
	in->nkeys = RelationGetDescr(rel)->natts;
	return SIFT_STATUS_OK;
}
SiftStatus sift_vx_var(const Var *var, int64 *att, int64 *mod, uint64 *type, SiftErrBuf *err) { SIFT_LEAF_TRY(
		*att = var->varattno;
		*mod = var->vartypmod;
		*type = sift_base_type(var->vartype);
	); }
SiftStatus sift_vx_holds(const SiftAggInput *in, int64 att, uint64 cls, bool *ok) {
	*ok = sift_agg_input_holds(in, att, cls);
	return SIFT_STATUS_OK;
}
SiftStatus sift_vx_copy(MemoryContext ctx, Datum value, Datum *result, SiftErrBuf *err) { SIFT_LEAF_TRY(
		MemoryContext old = MemoryContextSwitchTo(ctx);
		*result = datumCopy(value, false, -1);
		MemoryContextSwitchTo(old);
	); }
SiftStatus sift_vx_pattern(MemoryContext ctx, const char *data, uint64 len, bool icase, text **result, int64 *flags, SiftErrBuf *err) { SIFT_LEAF_TRY(
		MemoryContext old = MemoryContextSwitchTo(ctx);
		*result = cstring_to_text_with_len(data, len);
		*flags = REG_ADVANCED | (icase ? REG_ICASE : 0);
		MemoryContextSwitchTo(old);
	); }
SiftStatus sift_vx_numeric_copy(MemoryContext ctx, Datum value, Datum *result, bool *nan, SiftErrBuf *err) { SIFT_LEAF_TRY(
		MemoryContext old = MemoryContextSwitchTo(ctx);
		*result = datumCopy(value, false, -1);
		*nan = numeric_is_nan(DatumGetNumeric(*result));
		MemoryContextSwitchTo(old);
	); }
SiftStatus sift_vx_scale(Datum value, bool *special, int64 factor, int64 *scale, int64 *result, bool *failed, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (!(*special)) {
			Numeric num = DatumGetNumeric((Datum)value);
			(*special) = numeric_is_nan(num) || numeric_is_inf(num);
			if (!(*special))
				(*scale) = DatumGetInt32(DirectFunctionCall1(numeric_scale, (Datum)value));
		} else {
			bool bad = false;
			{
				(*result) = sift_numeric_int8(
					sift_numeric_mul(DatumGetNumeric((Datum)value), int64_to_numeric(factor), &bad), &bad);
				(*failed) = bad;
			}
		}
	); }
SiftStatus sift_vx_text(Datum value, char **data, uint64 *len, SiftErrBuf *err) { SIFT_LEAF_TRY(
		text *t = DatumGetTextPP(value);
		*data = VARDATA_ANY(t);
		*len = VARSIZE_ANY_EXHDR(t);
	); }
SiftStatus sift_vx_param(const Param *param, ParamListInfo params, EState *estate, bool *found, bool *null_out, Datum *value, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const Param *p = (const Param *)param;
		Datum val = (Datum)0;
		bool isnull = true;
		if (p->paramkind == PARAM_EXEC) {
			EState *es = (EState *)estate;
			(*found) = true;
			if (es && es->es_param_exec_vals) {
				ParamExecData *prm = &es->es_param_exec_vals[p->paramid];
				if (prm->execPlan)
					ExecSetParamPlan(prm->execPlan, GetPerTupleExprContext(es));
				{
					val = prm->value;
					isnull = prm->isnull;
				}
			}
		} else if (p->paramkind == PARAM_EXTERN)
			(*found) = !params || sift_agg_param_value((ParamListInfo)params, p, &val, &isnull);
		{
			(*value) = (uint64)val;
			(*null_out) = isnull;
		}
	); }
SiftStatus sift_vx_zone(MemoryContext ctx, const char *name, bool named, bool *found, bool *utc, void **zone, SiftErrBuf *err) { SIFT_LEAF_TRY(
		pg_tz *tzp = named ? sift_agg_resolve_tz((const char *)name) : session_timezone;
		if (named) {
			(*found) = tzp != NULL;
			(*utc) = tzp != NULL && zone_is_utc(tzp);
		}
		if (tzp && (!named || !(*utc)))
			(*zone) = zone_open((MemoryContext)ctx, tzp);
	); }
SiftStatus sift_vx_date(const Node *expr, bool unwrap, uint64 *type, void **arg, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const Node *e = (const Node *)expr;
		(*type) = sift_base_type(exprType(e));
		if (unwrap && IsA(e, FuncExpr)) {
			const FuncExpr *f = (const FuncExpr *)e;
			const char *fn;
			if (list_length(f->args) == 1 &&
				(f->funcid < FirstGenbkiObjectId || get_func_namespace(f->funcid) == PG_CATALOG_NAMESPACE) &&
				(fn = get_func_name(f->funcid)) && (!strcmp(fn, "timestamptz") || !strcmp(fn, "timestamp")) &&
				exprType(linitial(f->args)) == DATEOID)
				(*arg) = linitial(f->args);
		}
	); }
SiftStatus sift_vx_constant(const Node *expr, bool *found, Datum *value, bool *isnull)
{
	const Node *e = (const Node *)expr;
	while (IsA(e, RelabelType))
		e = (const Node *)((const RelabelType *)e)->arg;
	(*found) = IsA(e, Const);
	if ((*found)) {
		(*value) = (uint64)((const Const *)e)->constvalue;
		(*isnull) = ((const Const *)e)->constisnull;
	}
	return SIFT_STATUS_OK;
}
SiftStatus sift_vx_when(const List *list, int64 index, Expr **expr, Expr **result) {
	const CaseWhen *arm = list_nth(list, index);
	*expr = arm->expr;
	*result = arm->result;
	return SIFT_STATUS_OK;
}
SiftStatus sift_vx_array(const ScalarArrayOpExpr *expr, int64 limit, bool *isnull, uint64 *type, bool *large, int64 *count, Datum **values, bool **flags, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const Const *arr = (const Const *)lsecond(((const ScalarArrayOpExpr *)expr)->args);
		Datum *el = NULL;
		bool *nulls = NULL;
		int n = 0;
		{
			(*isnull) = arr->constisnull;
			(*type) = get_element_type(arr->consttype);
		}
		if (!arr->constisnull) {
			ArrayType *at = DatumGetArrayTypeP(arr->constvalue);
			if (ArrayGetNItems(ARR_NDIM(at), ARR_DIMS(at)) > limit)
				(*large) = true;
			else
				sift_agg_array_elems(at, &el, &nulls, &n);
		} {
			(*count) = n;
			(*values) = el;
			(*flags) = nulls;
		}
	); }
SiftStatus sift_vx_bounds(MemoryContext ctx, const Node *expr, ParamListInfo params, SiftAggVexpr *result, uint64 rel, uint64 input, bool *added, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggVexpr *out = (SiftAggVexpr *)result;
		SiftAggInput *in = (SiftAggInput *)(uintptr_t)input;
		sift_agg_bounds_of((const Node *)expr, (Index)rel, (ParamListInfo)params, in, &out->nbounds,
						   out->bound);
		if (out->nsets < SIFT_AGG_MAX_SETS &&
			(sift_agg_or_ranges_of((MemoryContext)ctx, (const Node *)expr, (Index)rel, (ParamListInfo)params,
								   in, &out->set[out->nsets]) ||
			 sift_agg_null_range_of((MemoryContext)ctx, (const Node *)expr, (Index)rel, (ParamListInfo)params,
									in, &out->set[out->nsets])))
			out->nsets++;
		if (out->ninsets < SIFT_AGG_MAX_INSETS && sift_agg_inset_of((MemoryContext)ctx, (const Node *)expr, (Index)rel, (ParamListInfo)params, in, &out->inset[out->ninsets])) {
			out->ninsets++;
			(*added) = true;
		}
	); }
SiftStatus sift_vx_cstring(const Node *expr, bool *ok, char **result, SiftErrBuf *err) { SIFT_LEAF_TRY(
		*ok = expr && IsA(expr, Const) && !((const Const *)expr)->constisnull &&
			  ((const Const *)expr)->consttype == TEXTOID;
		if (*ok)
			*result = TextDatumGetCString(((const Const *)expr)->constvalue);
	); }
SiftStatus sift_vx_collation(uint64 oid, bool *binary, bool *deterministic, bool *ctype, bool *ascii, SiftErrBuf *err) { SIFT_LEAF_TRY(
		*binary = oid && sift_collate_is_c(oid);
		*deterministic = oid && sift_collation_deterministic(oid);
		*ctype = !oid || sift_ctype_is_c(oid);
		*ascii = oid && sift_collation_ascii_lower(oid);
	); }
SiftStatus sift_vx_type(const Node *e, uint64 *type, SiftErrBuf *err) { SIFT_LEAF_TRY(*type = sift_base_type(exprType(e))); }
SiftStatus sift_vx_function(const FuncExpr *f, uint64 *coll, bool *variadic) {
	*coll = f->inputcollid;
	*variadic = f->funcvariadic;
	return SIFT_STATUS_OK;
}
SiftStatus sift_vx_elements(List *list, int64 count, List **items) {
	*items = count == 1 && IsA(linitial(list), ArrayExpr) ? ((ArrayExpr *)linitial(list))->elements : list;
	return SIFT_STATUS_OK;
}
SiftStatus sift_vx_literal(const Node *expr, int64 mode, int64 *kind, uint64 *type, uint64 *len, bool *found, void **arg, void **value, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		const Node *e = (const Node *)expr;
		if (mode == 1 || mode == 4) {
			while (e && IsA(e, RelabelType))
				e = (const Node *)((const RelabelType *)e)->arg;
			if (mode == 1 && e && IsA(e, Const) && !((const Const *)e)->constisnull && (sift_base_type(((const Const *)e)->consttype) == TEXTOID || sift_base_type(((const Const *)e)->consttype) == VARCHAROID)) {
				text *t = DatumGetTextPP(((const Const *)e)->constvalue);
				{
					(*found) = true;
					(*arg) = VARDATA_ANY(t);
					(*type) = VARSIZE_ANY_EXHDR(t);
				}
			} else if (mode == 4) {
				(*arg) = unconstify(Node *, e);
				if (e && IsA(e, Const)) { {
						(*kind) = ((const Const *)e)->constisnull ? 1 : 2;
						(*type) = ((const Const *)e)->consttype;
					}
					if ((*kind) == 2 && (*type) == UNKNOWNOID) {
						(*value) = DatumGetCString(((const Const *)e)->constvalue);
						(*len) = (uint32)strlen((const char *)(*value));
					}
				}
			}
		}
	); }
SiftStatus sift_vx_add(SiftInSet *set, Datum value, int64 scale, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_in_set_add_numeric(set, value, scale)); }
SiftStatus sift_vx_filter(SiftVexprCtx *ctx, const SiftVexprProg *prog, const SiftVec *cols, const SiftVexprMaskIn *masks, uint64 *mask, uint64 count, uint64 *result, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftVexprIn in = {.cols = cols, .masks = masks};
		*result = sift_vexpr_filter(ctx, prog, &in, mask, count);
	); }
SiftStatus sift_vx_order(MemoryContext ctx, const SiftAggSpec *plan, TupleTableSlot *slot, ExprState **states, TupleDesc *desc, TupleTableSlot **input, uint64 *minimal, uint64 *context, int64 *count, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		MemoryContext old = MemoryContextSwitchTo((MemoryContext)ctx);
		const SiftAggSpec *spec = (const SiftAggSpec *)plan;
		TupleDesc node_d = ((TupleTableSlot *)slot)->tts_tupleDescriptor, d;
		ExprState **exprs = (ExprState **)states;
		int ne = 0;
		for (int i = 0; i < spec->nord; i++)
			ne += (spec->ord_expr && list_nth(spec->ord_expr, i));
		d = CreateTemplateTupleDesc(node_d->natts + ne);
		for (int a = 0; a < node_d->natts; a++)
			TupleDescCopyEntry(d, a + 1, node_d, a + 1);
		for (int i = 0, a = node_d->natts; i < spec->nord; i++) {
			const Node *e = spec->ord_expr ? (const Node *)list_nth(spec->ord_expr, i) : NULL;
			exprs[i] = e ? ExecInitExpr((Expr *)e, NULL) : NULL;
			if (e) {
				TupleDescInitEntry(d, ++a, NULL, exprType(e), exprTypmod(e), 0);
				TupleDescInitEntryCollation(d, a, exprCollation(e));
			}
		} {
			sift_tupdesc_finalize(d);
			(*desc) = d;
			(*input) = MakeSingleTupleTableSlot(d, &TTSOpsVirtual);
			(*minimal) = SIFT_U64_PTR(MakeSingleTupleTableSlot(d, &TTSOpsMinimalTuple));
			(*context) = SIFT_U64_PTR(CreateStandaloneExprContext());
			(*count) = node_d->natts;
			MemoryContextSwitchTo(old);
		}
	); }
SiftStatus sift_vx_step(MemoryContext ctx, TupleTableSlot *src, TupleTableSlot *dest, ExprContext *context, ExprState **states, void *group, int64 attrs, int64 orders, bool grouped, SiftAggGroupNext next, bool *result, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		MemoryContext old = MemoryContextSwitchTo((MemoryContext)ctx);
		TupleTableSlot *slot = (TupleTableSlot *)src, *in = (TupleTableSlot *)dest;
		ExprContext *ec = (ExprContext *)context;
		ExprState **exprs = (ExprState **)states;
		const int natts = (int)attrs, nord = (int)orders;
		bool got = grouped ? sift_agg_group_next((SiftAggGroup *)group, slot->tts_values, slot->tts_isnull)
						   : next(group, slot);
		(*result) = got;
		if (got) { {
				ExecClearTuple(in);
				if (natts > 0) {
					memcpy(in->tts_values, slot->tts_values, (Size) natts * sizeof(Datum));
					memcpy(in->tts_isnull, slot->tts_isnull, (Size) natts * sizeof(bool));
				}
				memset(in->tts_isnull + natts, true, (in->tts_tupleDescriptor->natts - natts) * sizeof(bool));
				ExecStoreVirtualTuple(in);
				ec->ecxt_scantuple = in;
			}
			for (int i = 0, a = natts; i < nord; i++)
				if (exprs[i]) {
					in->tts_values[a] = ExecEvalExpr(exprs[i], ec, &in->tts_isnull[a]);
					a++;
				}
			ResetExprContext(ec);
		}
		MemoryContextSwitchTo(old);
	); }
SiftStatus sift_vx_slot(TupleTableSlot *src, TupleTableSlot *dest, int64 count, SiftErrBuf *err) { SIFT_LEAF_TRY(
		slot_getsomeattrs(src, count);
		if (count > 0) {
			memcpy(dest->tts_values, src->tts_values, (Size) count * sizeof(Datum));
			memcpy(dest->tts_isnull, src->tts_isnull, (Size) count * sizeof(bool));
		}
	); }
SiftStatus sift_vx_end(SiftAggSweep *sweep, TupleTableSlot *input, TupleTableSlot *output, ExprContext *ctx, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (sweep)
			sift_agg_sweep_end(sweep);
		ExecDropSingleTupleTableSlot(input);
		ExecDropSingleTupleTableSlot(output);
		FreeExprContext(ctx, true);
	); }
SiftStatus sift_vx_spread(const SiftAggScanSrc *scan, int64 att, double *freq, double *distinct, bool *found, uint64 *rows, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftAggScanSrc *src = (const SiftAggScanSrc *)scan;
		HeapTuple tp = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(RelationGetRelid(src->heap)),
									   Int16GetDatum(src->index->rd_index->indkey.values[(int)att - 1]),
									   BoolGetDatum(false));
		{
			(*freq) = 0;
			(*found) = HeapTupleIsValid(tp);
		}
		if ((*found)) {
			AttStatsSlot mcv;
			{
				(*distinct) = ((Form_pg_statistic)GETSTRUCT(tp))->stadistinct;
				(*rows) = (uint64)src->heap->rd_rel->reltuples;
			}
			if (get_attstatsslot(&mcv, tp, STATISTIC_KIND_MCV, InvalidOid, ATTSTATSSLOT_NUMBERS)) {
				(*freq) = mcv.nnumbers > 0 ? mcv.numbers[0] * src->heap->rd_rel->reltuples : 0;
				free_attstatsslot(&mcv);
			}
			ReleaseSysCache(tp);
		}
	); }
SiftStatus sift_vx_meta(const SiftAggScanSrc *src, bool *indexed, double *limit) {
	*indexed = src->index != NULL;
	*limit = get_hash_memory_limit();
	return SIFT_STATUS_OK;
}
SiftStatus sift_vx_next(SiftAggSweep *sweep, SiftAggGroup **result, SiftErrBuf *err) { SIFT_LEAF_TRY(*result = sift_agg_sweep_next(sweep)); }
SiftStatus sift_vx_done(SiftAggSweep *sweep, SiftAggGroup *group, uint64 *spills, SiftErrBuf *err) { SIFT_LEAF_TRY(
		sift_agg_sweep_done(sweep, group);
		*spills = sift_agg_sweep_spills(sweep);
	); }
SiftStatus sift_vx_begin(void **handle, const SiftAggScanSrc *src, Snapshot snapshot, SiftAggScanStats *stats, TupleDesc desc, SiftAggSweepLead *key, uint64 oid, bool first, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggSweepLead *lead = (SiftAggSweepLead *)key;
		bool rev = false;
		{
			get_equality_op_for_ordering_op((Oid)oid, &rev);
			lead->desc = rev;
			lead->nulls_first = first;
		}
		(*handle) =
			sift_agg_sweep_begin((const SiftAggSpec *)(*handle), (const SiftAggScanSrc *)src,
								 (Snapshot)snapshot, (SiftAggScanStats *)stats, (TupleDesc)desc, lead);
	); }
SiftStatus sift_vx_explain(const ExplainState *es, bool *analyze, bool *text_format, bool *verbose) {
	*analyze = es->analyze;
	*text_format = es->format == EXPLAIN_FORMAT_TEXT;
	*verbose = es->verbose;
	return SIFT_STATUS_OK;
}
static SiftCatMemo proc_memo_ring = SIFT_CATMEMO_SYSCACHES(PROCOID);
SiftStatus sift_ca_numeric(const uint16 *arg0, int32 index0, uint64 *value0, uint32 oid0, uint32 oid1, uint32 oid2, uint32 oid3, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		const uint32 header[] = {oid0, oid1, oid2, oid3};
		char buf[(4 + 21) * sizeof(uint16)];
		StringInfoData w = {.data = buf, .maxlen = sizeof(buf)};
		for (int i = 0; i < 4 + index0; i++)
			pq_writeint16(&w, i < 4 ? (int16)header[i] : (int16)((const uint16 *)arg0)[index0 - 1 - (i - 4)]);
		(*value0) = (uint64)DirectFunctionCall3(numeric_recv, PointerGetDatum(&w),
												ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1));
	); }
SiftStatus sift_ca_raw_size(uint64 *value0, SiftErrBuf *err) { SIFT_LEAF_TRY((*value0) = (uint64)toast_raw_datum_size((Datum)(*value0))); }
SiftStatus sift_ca_image_hash(bool flag0, int32 index0, uint64 *value0, uint32 oid1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(*value0) = (uint64)hash_combine(murmurhash32(oid1),
										 datum_image_hash((Datum)(*value0), flag0, (int16)index0));
	); }
SiftStatus sift_ca_image_eq(bool flag0, int32 index0, uint64 *value0, uint64 value1, SiftErrBuf *err) { SIFT_LEAF_TRY((*value0) = (uint64)datum_image_eq((Datum)(*value0), (Datum)value1, flag0, (int16)index0)); }
SiftStatus sift_ca_text(void **arg0, uint64 value0, uint32 *oid0, SiftErrBuf *err) {
	struct varlena *plain = sift_varlena_packed(value0);
	if (likely(plain != NULL)) {
		(*arg0) = VARDATA_ANY(plain);
		(*oid0) = VARSIZE_ANY_EXHDR(plain);
		return SIFT_STATUS_OK;
	}
	SIFT_LEAF_TRY(
		const text *t = pg_detoast_datum_packed((struct varlena *)DatumGetPointer((Datum)value0));
		((*arg0) = VARDATA_ANY(t), (*oid0) = VARSIZE_ANY_EXHDR(t));
	); }
SiftStatus sift_ca_serialize(bool flag0, void **arg0, int32 index0, uint64 *value0, uint32 *oid0, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		bool n = false;
		uint32 len =
			(*oid0) == 2 ? (uint32)datumEstimateSpace((Datum)(*value0), false, flag0, (int16)index0) : 0;
		char *buf = (*oid0) == 2 ? palloc(len) : NULL;
		char *at =
			(*oid0) == 0
				? (char *)sift_hbytes_room((SiftHugeBytes *)(*arg0),
										   datumEstimateSpace((Datum)(*value0), false, flag0, (int16)index0))
			: (*oid0) == 2 ? buf
						   : (char *)(*arg0);
		if ((*oid0) != 1)
			datumSerialize((Datum)(*value0), false, flag0, (int16)index0, &at);
		(*oid0) == 0
			? (void)(((SiftHugeBytes *)(*arg0))->len = (Size)(at - (char *)((SiftHugeBytes *)(*arg0))->buf))
		: (*oid0) == 2 ? (void)(((*arg0) = buf, (*oid0) = len))
					   : (void)((*value0) = (uint64)datumRestore(&at, &n), (*arg0) = at);
	); }
SiftStatus sift_ca_type(bool *flag0, bool *flag1, bool *flag2, FmgrInfo *arg0, void *arg1, int32 *index0, uint64 *value0, uint32 *oid0, uint32 *oid1, uint32 *oid2, uint32 *oid3, SiftErrBuf *err) { SIFT_LEAF_TRY(
		TypeCacheEntry *te =
			lookup_type_cache((*oid0), TYPECACHE_HASH_PROC_FINFO | TYPECACHE_EQ_OPR_FINFO |
										   TYPECACHE_CMP_PROC_FINFO | TYPECACHE_LT_OPR | TYPECACHE_GT_OPR);
		if (arg0)
			fmgr_info_copy(&((FmgrInfo *)arg0)[0], &te->hash_proc_finfo, (MemoryContext)arg1),
				fmgr_info_copy(&((FmgrInfo *)arg0)[1], &te->eq_opr_finfo, (MemoryContext)arg1),
				OidIsValid(te->cmp_proc)
					? fmgr_info_copy(&((FmgrInfo *)arg0)[2], &te->cmp_proc_finfo, (MemoryContext)arg1)
					: (void)0;
		((*value0) = sizeof(FmgrInfo), (*oid0) = 0, (*oid1) = te->eq_opr, (*oid2) = te->lt_opr,
		 (*oid3) = te->gt_opr, (*index0) = te->typlen, (*flag0) = OidIsValid(te->eq_opr),
		 (*flag1) = OidIsValid(te->hash_proc), (*flag2) = te->typbyval);
	); }
SiftStatus sift_ca_sort_support(void *arg0, void **arg1, uint32 oid1, uint32 oid2, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		SortSupportData *ss = MemoryContextAllocZero((MemoryContext)arg0, sizeof(SortSupportData));
		*ss = (SortSupportData){.ssup_cxt = (MemoryContext)arg0, .ssup_collation = oid1};
		PrepareSortSupportFromOrderingOp(oid2, ss);
		(*arg1) = ss;
	); }
SiftStatus sift_ca_compare(void *arg0, int32 *index0, uint64 value0, uint64 value1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void)((*index0) =
				   ApplySortComparator((Datum)value0, false, (Datum)value1, false, (SortSupport)arg0));
	); }
SiftStatus sift_ca_desc_equal(bool *flag0, void *arg0, void *arg1, SiftErrBuf *err) { SIFT_LEAF_TRY((void)((*flag0) = equalTupleDescs((TupleDesc)arg0, (TupleDesc)arg1))); }
SiftStatus sift_ca_generation(uint64 *value0) {
	(void)((*value0) = sift_catmemo_gen(&proc_memo_ring));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ca_catalogs(int32 *index0, int32 *index1, int32 *index2, int32 *index3, uint32 *oid0, uint32 *oid1, uint32 *oid2, uint32 *oid3, uint32 *oid4) {
	(void)(((*index0) = RELOID, (*index1) = PROCOID, (*index2) = OPEROID, (*index3) = TYPEOID, (*oid0) = 0,
			(*oid1) = 0, (*oid2) = 0, (*oid3) = GetUserId(), (*oid4) = COLLOID));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ca_covers(bool *flag0, void *arg0, uint32 oid1, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		if (ConditionalLockRelationOid(oid1, AccessShareLock)) {
			Relation ix = try_index_open(oid1, NoLock);
			ix ? index_close(ix, ((*flag0) = sift_jrnl_covers_rows((Relation)arg0, ix)) ? NoLock
																						: AccessShareLock)
			   : UnlockRelationOid(oid1, AccessShareLock);
		}
	); }
SiftStatus sift_ca_relation(bool *flag0, void **arg0, void **arg1, void **arg2, void **arg3, uint32 *oid0, uint32 *oid1, uint32 *oid2, uint32 *oid3, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Relation h = (Relation)(*arg0);
		Oid rid = RelationGetRelid(h);
		(*arg1) ? (void)(*(RelFileLocator *)(*arg1) = h->rd_locator) : (void)0,
			(*arg2) ? (void)(*(TupleDesc *)(*arg2) = CreateTupleDescCopyConstr(RelationGetDescr(h)))
					: (void)0,
			((*arg0) = NULL, (*arg1) = NULL, (*arg2) = NULL, (*arg3) = RelationGetDescr(h), (*oid0) = 0,
			 (*oid1) = rid, (*oid2) = GetSysCacheHashValue1(RELOID, ObjectIdGetDatum(rid)),
			 (*oid3) = GetUserId(), (*flag0) = agg_relid_has_rls(rid));
	); }
SiftStatus sift_ca_locator(bool *flag0, void **arg0, const SiftConnStamp *arg1, void *arg2, uint32 oid0, uint32 oid1, uint32 *oid2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Relation ix = index_open(oid1, NoLock);
		oid0 == 3 ? (void)(*(RelFileLocator *)(*arg0) = ix->rd_locator) : (void)0,
			(*oid2) = oid0 == 3 ? GetSysCacheHashValue1(RELOID, ObjectIdGetDatum(oid1)) : 0,
			(*flag0) = oid0 == 4 ? sift_jrnl_unchanged((Relation)(*arg0), ix, (const SiftConnStamp *)arg1,
													   (Snapshot)arg2)
								 : oid0 == 5 && sift_jrnl_take((Relation)(*arg0), ix, (Snapshot)arg2, (SiftConnStamp *)arg1) == SIFT_CONN_OK,
			index_close(ix, NoLock);
	); }
SiftStatus sift_ca_procedure(uint32 oid, char **name, char **source, uint32 *result, int32 *volatility, bool *gives_set, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		HeapTuple t = SearchSysCache1(PROCOID, ObjectIdGetDatum(oid));
		Form_pg_proc p;
		if (!HeapTupleIsValid(t))
			ereport(ERROR, (errcode(ERRCODE_UNDEFINED_FUNCTION), errmsg("function %u does not exist", oid)));
		p = (Form_pg_proc)GETSTRUCT(t);
		*name = pstrdup(NameStr(p->proname));
		*source = TextDatumGetCString(SysCacheGetAttrNotNull(PROCOID, t, Anum_pg_proc_prosrc));
		*result = p->prorettype;
		*volatility = (int32)p->provolatile;
		*gives_set = p->proretset;
		ReleaseSysCache(t);
	);
}
SiftStatus sift_ca_index(bool *flag0, bool *flag1, bool *flag2, bool *flag3, void *arg0, int32 *index0, int32 *index1, int32 *index2, uint32 *oid0, uint32 *oid1, uint32 *oid2, bool input_b4, uint32 input_w1, SiftErrBuf *err) {
	SIFT_LEAF_TRY( {
			HeapTuple ct = SearchSysCache1(RELOID, ObjectIdGetDatum((*oid1))), it;
			bool ne, np;
			Oid am;
			if (!HeapTupleIsValid(ct))
				goto done;
			am = ((Form_pg_class)GETSTRUCT(ct))->relam, ReleaseSysCache(ct),
			it = SearchSysCache1(INDEXRELID, ObjectIdGetDatum((*oid1)));
			if (!HeapTupleIsValid(it))
				goto done;
			(void)SysCacheGetAttr(INDEXRELID, it, Anum_pg_index_indexprs, &ne),
				(void)SysCacheGetAttr(INDEXRELID, it, Anum_pg_index_indpred, &np);
			if (arg0) {
				oidvector *ic = (oidvector *)DatumGetPointer(
					SysCacheGetAttrNotNull(INDEXRELID, it, Anum_pg_index_indclass));
				*index2 = Min(ic->dim1, *index2);
				if (*index2 > 0)
					memcpy(arg0, ic->values, (size_t)*index2 * sizeof(Oid));
			}
			((*oid0) = 0, (*oid1) = 0, (*oid2) = am, (*index0) = ((Form_pg_index)GETSTRUCT(it))->indnkeyatts,
			 (*index1) = ((Form_pg_index)GETSTRUCT(it))->indnatts, (*flag0) = true,
			 (*flag1) = !ne, (*flag2) = !np, (*flag3) = input_b4 && sift_agg_rel_owned(input_w1, false)),
				ReleaseSysCache(it);
		}
	done:
		(void)0;
	); }
SiftStatus sift_ca_attribute(bool *flag0, int32 index0, uint32 oid1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		HeapTuple at = SearchSysCache2(ATTNUM, ObjectIdGetDatum(oid1), Int16GetDatum(index0));
		Form_pg_attribute fa = HeapTupleIsValid(at) ? (Form_pg_attribute)GETSTRUCT(at) : NULL;
		(*flag0) =
			!fa || fa->attisdropped || !OidIsValid(fa->atttypid) || agg_type_user_compared(fa->atttypid),
		fa ? ReleaseSysCache(at) : (void)0;
	); }
SiftStatus sift_ca_column(bool *flag0, bool *flag1, bool *flag2, void **arg0, void **arg1, void **arg2, int32 index0,
			   uint32 *oid0, uint32 *oid1, uint32 *oid2, uint32 *oid3, uint32 *oid4, uint32 input_w2,
			   uint32 input_w3, uint32 input_w4, uint32 input_w5, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		Oid h = (*oid1), opf, opc, lhs, rhs;
		AttrNumber att = (AttrNumber)index0;
		SiftCmpStrategy cmp = 0;
		if ((*oid0) == 0) {
			if (!(*flag0)) {
				Relation ix = index_open(h, AccessShareLock);
				h = ix->rd_index->indrelid, att = ix->rd_index->indkey.values[att - 1],
				index_close(ix, AccessShareLock);
			}
			(*arg0) = att > 0 ? get_attname(h, att, false) : NULL,
			(*arg1) = (*arg0) && (*flag1) ? (void *)quote_identifier((const char *)(*arg0)) : NULL;
		} else
			OidIsValid((*oid2)) ? get_ordering_op_properties((*oid2), &opf, &opc, &cmp) : (void)0,
				((*arg0) = OidIsValid(input_w3) ? generate_collation_name(input_w3)
						   : OidIsValid(h)		? get_rel_name(h)
												: NULL,
				 (*arg1) = OidIsValid(input_w4) ? get_func_name(input_w4) : NULL,
				 (*arg2) = OidIsValid(input_w2) ? get_opname(input_w2) : NULL, (*oid0) = 0,
				 (*oid1) = OidIsValid(input_w2) ? get_opcode(input_w2) : InvalidOid,
				 (*oid2) = OidIsValid(input_w4) ? get_func_namespace(input_w4) : InvalidOid, (*oid3) = 0,
				 (*oid4) = OidIsValid(input_w5) ? IndexGetRelation(input_w5, false) : InvalidOid,
				 (*flag0) = OidIsValid(input_w2) && cmp == SIFT_CMP_GT,
				 (*flag1) = OidIsValid(h) && get_op_hash_functions(h, &lhs, &rhs),
				 (*flag2) = OidIsValid(input_w3) && get_collation_isdeterministic(input_w3));
	); }
SiftStatus sift_ca_budgets(bool *flag0, bool *flag1, bool *flag2, bool *flag3, bool *flag4, double *cost0, double *cost1,
				double *cost2, double *cost3, int32 *index0, int32 *index1, uint64 *value0, uint64 *value1,
				uint64 *value2, uint64 *value3, uint64 *value4, uint64 *value5)
{
	((*value0) = sift_hash_budget(), (*value1) = sift_work_budget(), (*value2) = get_hash_memory_limit(),
	 (*value3) = sift_stat_v[SIFT_STAT_DICT_SHARED_HITS],
	 (*value4) = sift_stat_v[SIFT_STAT_DICT_SHARED_MISSES], (*value5) = (uint64)GetCurrentTimestamp(),
	 (*index0) = work_mem, (*index1) = BLCKSZ, (*cost0) = cpu_operator_cost, (*cost1) = cpu_tuple_cost,
	 (*cost2) = seq_page_cost, (*cost3) = random_page_cost, (*flag0) = sift_enable_agg,
	 (*flag1) = sift_enable_dim_cache, (*flag2) = parallel_leader_participation,
	 (*flag3) = IsParallelWorker(), (*flag4) = sift_agg_defer_route_init);
	return SIFT_STATUS_OK;
}
SiftStatus sift_ca_pacer(bool *flag0, bool flag1, int64 *num0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		TimestampTz t0 = 0;
		(*flag0) = flag1 ? (sift_pacer_record_foreground(GetCurrentTimestamp() - (TimestampTz)(*num0)), true)
						 : sift_pacer_fg_sample_begin(&t0),
		(*num0) = (int64)t0;
	); }
SiftStatus sift_ca_stats(const int64 *arg0)
{
	static const SiftStat ids[13] = {SIFT_STAT_GROUP_SPILLS,	 SIFT_STAT_SCANS,
									 SIFT_STAT_WORKERS,			 SIFT_STAT_UNITS,
									 SIFT_STAT_UNITS_PREAGG,	 SIFT_STAT_UNITS_PRUNED_ZONE,
									 SIFT_STAT_UNITS_PRUNED_SET, SIFT_STAT_UNITS_PRUNED_SEARCH,
									 SIFT_STAT_ROWS_DECODED,	 SIFT_STAT_ROWS_VETTED,
									 SIFT_STAT_ROWS_DIRTY,		 SIFT_STAT_LOOKUP_HITS,
									 SIFT_STAT_LOOKUP_MISSES};
	for (int i = 0; i < 13; i++)
		sift_stat_add(ids[i], ((const int64 *)arg0)[i]);
	return SIFT_STATUS_OK;
}
SiftStatus sift_ca_phase(int32 index0, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		sift_phase_visit(
			index0 == 0	  ? sift_resource_id(agg_parallel_distinct, agg_group_scan_sink_visits, count)
			: index0 == 1 ? sift_resource_id(agg_group_spill_replay, index_page_read_visits, count)
						  : sift_resource_id(agg_group_spill_replay, index_page_write_visits, count));
	); }
extern bool sift_f2_agg_eval_const_or_runtime(const SiftAggSpec *spec, const Node *r, Datum *out, bool *isnull);
extern Datum sift_f2_bare_datum_of(Oid typid, const char *bytes, uint32 len, MemoryContext cx);
extern void sift_f2_stream_drain(void *s, void (*emit) (void *, uint64));
SiftStatus sift_f2as_cb_ioss(Relation rel, bool *vis, bool *cov, Bitmapset **want, bool *out, SiftErrBuf *err) {
	SIFT_LEAF_TRY_ERR(err, *out = sift_col_ioss_take(rel, vis, cov, want));
}
SiftStatus sift_f2as_cb_eval_const(const void *spec, const Node *n, uint64 *out, bool *isnull, bool *valid, SiftErrBuf *err) {
	SIFT_LEAF_TRY_ERR(err, *valid = sift_f2_agg_eval_const_or_runtime(spec, n, (Datum *) out, isnull));
}
SiftStatus sift_f2as_cb_bare_datum(Oid typ, const char *bytes, uint32 len, MemoryContext cx, uint64 *out, SiftErrBuf *err) {
	SIFT_LEAF_TRY_ERR(err, *out = (uint64) sift_f2_bare_datum_of(typ, bytes, len, cx));
}
SiftStatus sift_f2as_cb_drain(void *scan, void *emit, SiftErrBuf *err) {
	SIFT_LEAF_TRY_ERR(err, sift_f2_stream_drain(scan, (void (*) (void *, uint64)) emit));
}
bool sift_f2as_cb_qguard(Relation rel, void *cb, void *st, const char *msg) {
	return sift_derived_quarantine_guard(rel, (void (*) (void *)) cb, st, CurrentMemoryContext, msg);
}
SiftStatus sift_f2as_cb_corrupt(Relation rel, uint64 seg, const char *msg, SiftErrBuf *err) {
	SIFT_LEAF_TRY_ERR(err, SIFT_SEG_CORRUPT(rel, seg, "%s", msg));
}
bool sift_f2as_cb_filter(void *cb, void *cx, const void *f) { return ((bool (*) (void *, const void *)) cb)(cx, f); }
void sift_f2as_cb_invoke(void *cb, void *cx) { ((void (*) (void *)) cb)(cx); }
void sift_f2as_cb_consume(void *cb, void *cx, const void *row) { ((void (*) (void *, const void *)) cb)(cx, row); }
bool sift_f2as_cb_sink(void *cb, void *cx, void *part, bool last, void *res) {
	return ((SiftF2PartSink) cb)(cx, part, last, res);
}
bool sift_f2as_cb_cmp(void *cb, void *cx, const void *l, const void *r) {
	return ((bool (*) (void *, const void *, const void *)) cb)(cx, l, r);
}
const uint64 *sift_f2as_cb_lookup(void *cb, void *cx, uint64 k, uint32 i) {
	return ((const uint64 *(*) (void *, uint64, uint32)) cb)(cx, k, i);
}
void sift_f2as_cb_row(void *cb, void *cx, uint64 tid, const void *row) { ((void (*) (void *, uint64, const void *)) cb)(cx, tid, row); }
