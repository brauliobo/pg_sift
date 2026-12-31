#include "postgres.h"
#include "postgres/pg_exec_group.h"
#include "executor/spi.h"
#include "table/f1/ffi.h"
#include "postgres/callbacks/plan.h"
SiftStatus sift_ile_path_cost(Path *arg0, uint64 *out) {
#if PG_VERSION_NUM < 180000
	out[0] = p5(out, F64U(arg0->startup_cost), F64U(arg0->total_cost), F64U(sift_strip_disable_cost(arg0->startup_cost)),
				F64U(sift_strip_disable_cost(arg0->total_cost)), 1);
#else
	out[0] = p5(out, F64U(arg0->startup_cost), F64U(arg0->total_cost), F64U(arg0->startup_cost), F64U(arg0->total_cost), 0);
#endif
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_index_info(const IndexOptInfo *arg0, uint64 *out) {
	out[0] = (p6(out, arg0->relam, arg0->indexoid, arg0->pages, (uint64)(int64)arg0->indexkeys[0],
				 arg0->opfamily != NULL ? arg0->opfamily[0] : 0,
				 (uint64)arg0->hypothetical | ((uint64)(arg0->indpred != NIL) << 1) |
					 ((uint64)arg0->predOK << 2)));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_rel_paths(const RelOptInfo *arg0, uint64 *out) {
	out[0] = (p3(out, U(arg0->indexlist), arg0->reltarget != NULL ? U(arg0->reltarget->exprs) : 0,
				 U(arg0->reltarget)));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_planner(const PlannerInfo *arg0, uint64 *out) {
	out[0] = (p6(out, U(arg0->all_baserels), U(arg0->join_info_list), U(arg0->eq_classes),
				 arg0->glob->parallelModeOK, U(arg0->simple_rel_array), (uint64)arg0->simple_rel_array_size));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_join_inputs(const Path *path, uint64 *out) {
	if (IsA(path, NestPath)) {
		const JoinPath *join = &((const NestPath *)path)->jpath;
		out[0] = p4(out, (uint64)join->jointype, U(join->joinrestrictinfo), U(join->innerjoinpath), U(join->outerjoinpath));
	} else
		out[0] = p2(out, IsA(path, MemoizePath) ? U(((const MemoizePath *)path)->subpath) : 0,
					path->parent != NULL ? U(path->parent->relids) : 0);
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_rel_facts(const RelOptInfo *rel, uint64 *out) {
	out[0] = p8(out, (uint64)rel->max_attr, U(rel->notnullattnums), U(rel->pathlist), U(rel->subroot),
				U(rel->cheapest_total_path), U(rel->lateral_relids), F64U(rel->baserestrictcost.per_tuple), U(rel->relids));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_index_facts(const IndexOptInfo *index, uint64 *out) {
	out[0] = p8(out,
				(uint64)index->unique | ((uint64)index->immediate << 1) | ((uint64)index->hypothetical << 2) |
					((uint64)sift_index_nulls_not_distinct(index) << 3),
				(uint64)index->nkeycolumns, U(index->indpred), U(index->indexprs), U(index->opfamily),
				U(index->indexcollations), U(index->rel), U(index->indexkeys));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_path_facts(const Path *path, uint64 *out) {
	out[0] = p8(out,
				(uint64)(path->param_info != NULL) |
					((uint64)(path->pathtype == T_Gather || path->pathtype == T_GatherMerge) << 1) |
					((uint64)sift_path_disabled(path) << 2),
				F64U(path->startup_cost), F64U(sift_strip_disable_cost(path->total_cost)), F64U(disable_cost),
				F64U(path->total_cost), F64U(path->rows), U(PATH_REQ_OUTER(path)), U(path->parent));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_json(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4, uint64 arg5, uint64 arg6, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY( {
			if (arg0 == 2 || (arg0 == 3 && arg2 == 4) || arg0 == 9) {
				SiftStoreSchema sc = {0};
				if (arg0 == 2) {
					SiftAggRel rel = sift_agg_plan_rel(P(AggPlan, arg1));
					List *path = NIL;
					{
						out[0] =
							((rel.numeric_paths = true),
							 (sift_agg_json_read(&rel, P(Expr, arg2), P(SiftAggCol, arg3)) ||
							  sift_agg_json_map_member(&rel, P(Expr, arg2), P(SiftAggCol, arg3), &path)));
						goto done;
					}
				}
				if (arg0 == 3) {
					bool ok = P(const SiftStoreOps, arg1)->schema != NULL &&
							  P(const SiftStoreOps, arg1)->jsonb != NULL &&
							  P(const SiftStoreOps, arg1)->jsonb->paths_exact != NULL &&
							  P(const SiftStoreOps, arg1)->jsonb->float8_paths_bounded != NULL &&
							  P(const SiftStoreOps, arg1)->jsonb->recordset_exact != NULL &&
							  P(const SiftStoreOps, arg1)->schema((Oid)arg3, false, &sc) && sc.leaves != NULL;
					{
						out[0] = (p2(out, ok, U(sc.leaves)));
						goto done;
					}
				}
				AggPlan *p = P(AggPlan, arg1);
				const SiftAggRelSource *s = P(const SiftAggRelSource, arg2);
				{
					out[0] = ((p->relid = s->reloid), (p->index = s->ix), (p->tab_att = s->part_att),
							  (s->is_table ? sift_agg_plan_table(p, s->reloid)
							   : !sift_agg_index_owned(s->ix)
								   ? 0
								   : (sift_agg_plan_index(p, P(RelationData, arg3)), p->ops != NULL)));
					goto done;
				}
			} {
				out[0] =
					(arg0 == 0 ? p8(out, U(P(const AggPlan, arg1)->root), U(P(const AggPlan, arg1)->rel),
									U(P(const AggPlan, arg1)->pg_input), P(const AggPlan, arg1)->relid,
									U(P(const AggPlan, arg1)->index), U(P(const AggPlan, arg1)->ops),
									(uint64)P(const AggPlan, arg1)->is_table |
										((uint64)(P(const AggPlan, arg1)->ops != NULL && P(const AggPlan, arg1)->ops->jsonb != NULL && P(const AggPlan, arg1)->ops->jsonb->paths_exact != NULL) << 1) |
										((uint64)(P(const AggPlan, arg1)->ops != NULL && P(const AggPlan, arg1)->ops->jsonb != NULL && P(const AggPlan, arg1)->ops->jsonb->recordset_exact != NULL) << 2),
									U(P(const AggPlan, arg1)->leaves.schema))
					 : arg0 == 1
						 ? p4(out, U(&P(const AggPlan, arg1)->spec), U(P(const AggPlan, arg1)->spec.ext),
							  U(P(const AggPlan, arg1)->xseed), U(P(const AggPlan, arg1)->test_dims))
					 : arg0 == 3
						 ? (arg2 == 0 ? P(const SiftStoreOps, arg1)
											->jsonb->paths_exact(P(RelationData, arg3), arg4 != 0, P(const Bitmapset, arg5))
							: arg2 == 1
								? P(const SiftStoreOps, arg1)
									  ->jsonb->float8_paths_bounded(P(RelationData, arg3), arg4 != 0, P(const Bitmapset, arg5), U64F(arg6))
							: arg2 == 2 ? P(const SiftStoreOps, arg1)
											  ->jsonb->recordset_exact(P(RelationData, arg3), arg4 != 0, (int)arg5, P(const Bitmapset, arg6))
										: (P(const SiftStoreOps, arg1)->jsonb->path_declared != NULL &&
										   P(const SiftStoreOps, arg1)
											   ->jsonb->path_declared((Oid)arg3, false, (int)arg4,
																	  P(const List, arg5))))
					 : arg0 == 4 ? U(sift_agg_member_path(P(const SiftAggSpec, arg1), (int)arg2))
					 : arg0 == 5 ? ((*P(SiftAggCol, arg3) =
										 sift_agg_member_col(P(const SiftAggSpec, arg1), (int)arg2)),
									0)
					 : arg0 == 6 ? ((*P(SiftAggCol, arg5) =
										 sift_agg_vatt_col((int)arg1, (int)arg2, (Oid)arg3, (int)arg4)),
									0)
					 : arg0 == 7
						 ? U(sift_agg_plan_json_vars(P(AggPlan, arg1), P(const Expr, arg2), true))
						 : p4(out, (uint64)P(const SiftColSchema, arg1)->ncols,
							  (uint64)(int64)P(const SiftColSchema, arg1)->cols[(int)arg2].attno,
							  (uint64)P(const SiftColSchema, arg1)->cols[(int)arg2].kind |
								  ((uint64)P(const SiftColSchema, arg1)->cols[(int)arg2].type << 8) |
								  ((uint64)(P(const SiftColSchema, arg1)->cols[(int)arg2].parent >= 0) << 16) |
								  ((uint64)(int64)P(const SiftColSchema, arg1)->cols[(int)arg2].parent << 24),
							  U(P(const SiftColSchema, arg1)->cols[(int)arg2].path)));
				goto done;
			}
		}
	done:
		(void)0;
	); }
SiftStatus sift_table_pg_is_sift_table(Oid in_oid, bool *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_relid_is_sift_table(in_oid)); }
SiftStatus sift_table_pg_table_am(Oid in_oid, Oid *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_relid_relam(in_oid)); }
SiftStatus sift_table_pg_namespace_oid(const char *in_str, Oid *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = get_namespace_oid(in_str, true)); }
SiftStatus sift_table_pg_relation_exists(Oid in_oid, bool *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = SearchSysCacheExists1(RELOID, ObjectIdGetDatum(in_oid))); }
SiftStatus sift_table_pg_col_am(Oid *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_catalog()->col_am); }
SiftStatus sift_table_pg_scope_am(Oid *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_catalog()->scope_am); }
SiftStatus sift_table_pg_require_relation(Oid in_oid, Oid *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_rel_must_exist(in_oid)); }
SiftStatus sift_table_pg_meta_status(Relation in_relation, int *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_meta_peek_format(in_relation).status); }
SiftStatus sift_table_pg_inheritors(Oid in_oid, LOCKMODE in_mode, List **out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = find_all_inheritors(in_oid, in_mode, NULL)); }
SiftStatus sift_table_pg_open_verifiable(Oid in_oid, Relation *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_tbl_open_verifiable(in_oid)); }
SiftStatus sift_table_pg_has_extension(bool *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_db_has_extension()); }
SiftStatus sift_table_pg_read_trigger(FunctionCallInfo in_fc, bool in_bool, Oid *out_old_id, Oid *out_new_id, bool *out_updated, HeapTuple *out_tuple, SiftErrBuf *err) { SIFT_LEAF_TRY(
		TriggerData *td = (TriggerData *)(in_fc)->context;
		TupleDesc d;
		bool nl, is_upd;
		Oid old_id, new_id = InvalidOid;
		sift_check_catalog_trigger(in_fc,
		                           in_bool == 0 ? "sift.table_paths_trg" : "sift.table_option_values_trg",
		                           in_bool == 0 ? "sift.table_paths" : "sift.table_option_values");
		d = td->tg_relation->rd_att;
		is_upd = TRIGGER_FIRED_BY_UPDATE(td->tg_event);
		old_id = DatumGetObjectId(heap_getattr(td->tg_trigtuple, 1, d, &nl));
		if (nl)
			old_id = InvalidOid;
		if (is_upd) {
			new_id = DatumGetObjectId(heap_getattr(td->tg_newtuple, 1, d, &nl));
			if (nl)
				new_id = InvalidOid;
		}
		*out_new_id = new_id;
		*out_updated = is_upd;
		*out_tuple = is_upd ? td->tg_newtuple : td->tg_trigtuple;
		*out_old_id = old_id;
	); }
SiftStatus sift_table_pg_removable(GlobalVisState *globalvisstate, TransactionId in_xid, bool *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(
		TransactionId xm = in_xid;
		*out_value = !TransactionIdIsInProgress(xm) &&
		             (!TransactionIdIsNormal(xm) || TransactionIdDidCommit(xm)) &&
		             sift_vis_removable_xid(globalvisstate, xm);
	); }
SiftStatus sift_table_pg_pack_context(MemoryContext *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_value = sift_mem_allocset_create(CurrentMemoryContext, "sift row pack parts")); }
void sift_table_pg_index_delete_info(Relation in_relation, TM_IndexDeleteOp *tm_indexdeleteop, GlobalVisState **out_visibility, int *out_count) {
	*out_visibility = GlobalVisTestFor(in_relation);
	*out_count = (tm_indexdeleteop)->ndeltids;
}
SiftStatus sift_table_pg_reindex_ready(Oid in_oid, TransactionId in_xid, bool *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(
		HeapTuple t = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(in_oid));
		bool ok = HeapTupleIsValid(t) && ((Form_pg_index)GETSTRUCT(t))->indisvalid &&
		          ((Form_pg_index)GETSTRUCT(t))->indisready &&
		          TransactionIdEquals(HeapTupleHeaderGetXmin(t->t_data), in_xid);
		if (HeapTupleIsValid(t))
			ReleaseSysCache(t);
		*out_value = ok;
	); }
SiftStatus sift_table_pg_constraint_attr(const char *in_str, Oid in_oid, AttrNumber *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(
		AttrNumber att = InvalidAttrNumber;
#ifdef CONSTRAINT_NOTNULL
		Oid co = get_relation_constraint_oid(in_oid, in_str, true);
		HeapTuple tp = OidIsValid(co) ? SearchSysCache1(CONSTROID, ObjectIdGetDatum(co)) : NULL;
		if (HeapTupleIsValid(tp)) {
			if (((Form_pg_constraint)GETSTRUCT(tp))->contype == CONSTRAINT_NOTNULL) {
				bool nl;
				Datum v = SysCacheGetAttr(CONSTROID, tp, Anum_pg_constraint_conkey, &nl);
				if (!nl && ARR_NDIM(DatumGetArrayTypeP(v)) == 1 && ARR_DIMS(DatumGetArrayTypeP(v))[0] == 1)
					att = ((int16 *)ARR_DATA_PTR(DatumGetArrayTypeP(v)))[0];
			}
			ReleaseSysCache(tp);
		}
#endif
		*out_value = att;
	); }
