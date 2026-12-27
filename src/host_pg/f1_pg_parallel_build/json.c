#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "core/steps.h"
#include "access/nbtree.h"
#include "access/parallel.h"
#include "catalog/dependency.h"
#include "catalog/partition.h"
#include "catalog/pg_constraint.h"
#include "common/percentrepl.h"
#include "nodes/bitmapset.h"
#include "nodes/makefuncs.h"
#include "nodes/parsenodes.h"
#include "nodes/tidbitmap.h"
#include "storage/condition_variable.h"
#include "tcop/pquery.h"
#include "utils/date.h"
#include "utils/datum.h"
#include "utils/fmgrprotos.h"
#include "utils/portal.h"
#include "utils/typcache.h"
#include "utils/varlena.h"
#include "utils/wait_event.h"
#include "agg/ffi.h"
#include "agg/engine.h"
#include "agg/expr/pg.h"
#include "agg/fuse/ffi.h"
#include "agg/group/ffi.h"
#include "agg/hybrid/hybrid.h"
#include "agg/qual/bqual.h"
#include "agg/qual/ffi.h"
#include "agg/scope/ffi.h"
#include "agg/topn/ffi.h"
#include "agg/unnest/ffi.h"
#include "agg/unnest/cells_two.h"
#include "agg/planning.h"
#include "agg/ext.h"
#include "agg/win/ffi.h"
#include "col/am/ffi.h"
#include "col/f1/ffi.h"
#include "col/f1/build/choices_gen.h"
#include "col/f1/conn/conn.h"
#include "col/f1/store_ops.h"
#include "col/f1_engine/store_ops_unnest.h"
#include "col/ffi.h"
#include "core/ffi.h"
#include "core/filter.h"
#include "core/scan_types.h"
#include "core/store/ops.h"
#include "core/tidbridge.h"
#include "table/f1/ffi.h"

SIFT_PG_LEAF(sift_parallel_pg_json,
			 (int32 arg_i320, int32 arg_i321, uint64 *arg_u640, void *arg_p0, int32 *arg_i322, bool *arg_b0,
			  uint64 *arg_u641, void **arg_p1, void **arg_p2, uint32 *arg_u320, void **arg_p3, void **arg_p4,
			  bool *arg_b1, bool *arg_b2, bool *arg_b3, int32 *arg_i323, uint32 *arg_u321, int64 arg_i640,
			  void **arg_p5, bool arg_b4, void *arg_p6, SiftErrBuf *err))
{
	int32 k = arg_i320;
	int32 m = arg_i321;
	if (k == 0)
	{
		if (m == 0)
		{
			JsonbContainer *c = &DatumGetJsonbP((Datum) (*arg_u640))->root;
			JsonbValue	v = {0};
			uint8		tag = 5;
			const List *keys = arg_p0;
			SIFT_LINEAR_WALK(walk, list_length(keys));
			foreach_node(String, key, keys)
			{
				SIFT_WALK_STEP(walk);
				if (c == NULL || !JsonContainerIsObject(c) || getKeyJsonValueFromContainer(c, strVal(key), strlen(strVal(key)), &v) == NULL)
				{
					tag = 5;
					c = NULL;
					break;
				}
				tag = 6;
				c = v.type == jbvBinary ? v.val.binary.data : NULL;
			}
			if (tag != 5)
				tag = v.type == jbvString	 ? 0
					  : v.type == jbvNumeric ? 1
					  : v.type == jbvBool	 ? 2
					  : v.type == jbvBinary	 ? (JsonContainerIsObject(c) ? 3 : 4)
											 : 6;
			(*arg_i322) = tag;
		}
		else if (m == 1)
		{
			if ((*arg_i322) == 0)
				(*arg_b0) = DatumGetBool(DirectFunctionCall2(jsonb_exists, (Datum) (*arg_u640), (Datum) (*arg_u641)));
			else if ((*arg_i322) == 1)
				(*arg_u641) = (uint64) PointerGetDatum(PG_DETOAST_DATUM_COPY((Datum) (*arg_u640)));
			else if ((*arg_i322) == 2)
				(*arg_p1) = (void *) sift_f1_json_member((Datum) (*arg_u640), strVal(linitial((const List *) arg_p0)));
			else if ((*arg_i322) == 3)
			{
				Jsonb	   *jb = DatumGetJsonbP((Datum) (*arg_u640));
				(*arg_b0) = sift_agg_json_payload_member((const char *) jb, VARSIZE(jb), arg_p0, (*arg_p1), (const char **) &(*arg_p2), &(*arg_u320));
			}
			else if ((*arg_i322) == 4)
				(*arg_p2) = (void *) sift_f1_source_open(arg_p0, (*arg_p1), (*arg_p2), (*arg_p3), (*arg_p4));
			else if ((*arg_i322) == 5)
			{
				SiftAggSource *src = arg_p0;
				if ((*arg_b0))
					(*arg_b1) = src->next(src, (*arg_p1));
				else if ((*arg_b1))
					src->close(src);
				else if ((*arg_b2))
					src->granules(src, (*arg_p1));
				else
					(*arg_b3) = src->fetch(src, (*arg_u640), (*arg_p1), (*arg_i323), (*arg_p2), (*arg_p3));
			}
			else if ((*arg_i322) == 6)
				(*arg_p2) = (void *) sift_f1_source_elems(arg_p0);
			else
			{
				ItemPointerData tid;
				ItemPointerSet(&tid, (*arg_u320), (OffsetNumber) (*arg_u321));
				(*arg_b0) = table_tuple_fetch_row_version(arg_p0, &tid, (*arg_p1), (*arg_p2));
			}
		}
		else if (m == 2)
		{
			TIDBitmap  *tbm = tbm_create(work_mem * (Size) 1024, NULL);
			uint64		np = (*arg_u640) <= (*arg_u641) ? (*arg_u641) - (*arg_u640) + 1 : 0;
			for (uint64 i = 0; i < np; i++)
				tbm_add_page(tbm, (BlockNumber) ((*arg_u640) + i));
			(*arg_p1) = (void *) sift_filter_build(tbm, work_mem * (Size) 1024, arg_p0);
			tbm_free(tbm);
		}
		else if (m == 3)
			((*arg_i322) == 0	? (void) ((*arg_p2) = sift_srcfold_new(arg_p0, (*arg_p1)))
			 : (*arg_i322) == 1 ? sift_srcfold_run(arg_p0, (SiftSrcOpen) (*arg_p2), (*arg_p1))
			 : (*arg_i322) == 2 ? ((*arg_b0) ? sift_srcfold_finish(arg_p0) : sift_srcfold_batch(arg_p0, (*arg_p1)))
			 : (*arg_i322) == 3
				 ? (void) ((*arg_p2) = (*arg_b0)
										   ? (void *) sift_srcfold_scankey_quals(arg_p0, (*arg_p1), (*arg_i323))
									   : (*arg_b1) ? (void *) sift_srcfold_heap_quals(arg_p0, (*arg_p1))
												   : (void *) sift_srcfold_input(arg_p0))
			 : (*arg_i322) == 4 ? (void) ((*arg_p1) = (void *) sift_srcfold_tags(arg_p0))
			 : (*arg_i322) == 5 ? sift_srcfold_count_chunk(arg_p0, (*arg_p1))
			 : (*arg_i322) == 6 ? ((void (*)(void *, const SiftHybridBatch *)) arg_p0)((*arg_p1), (*arg_p2))
								: (void) ((*arg_b0) = ((SiftAggChunkFn) arg_p0)(
											  (*arg_p1), (const struct SiftTidBridge **) &(*arg_p2))));
		else
		{
			if ((*arg_i322) == 0)
				(*arg_p2) = (void *) sift_store_ops_for_oid((*arg_u320), (*arg_b0));
			else if ((*arg_i322) == 1)
				(*arg_p1) = (*arg_b0) ? (void *) sift_agg_rows_new(arg_p0, (*arg_p1)) : (void *) sift_agg_group_new(arg_p0, (*arg_p1), (*arg_p2));
			else if ((*arg_i322) == 2)
				((*arg_b0) ? sift_agg_rows_finish(arg_p0) : (*arg_b1) ? sift_agg_group_finish(arg_p0) : (void) ((*arg_b2) = (*arg_b3) ? sift_agg_rows_next(arg_p0, &(*arg_u320), &(*arg_u640)) : sift_agg_group_next(arg_p0, (*arg_p1), (*arg_p2))));
			else if ((*arg_i322) == 3)
				((*arg_b0)	 ? sift_agg_rows_put(arg_p0, (*arg_p1), (*arg_p2), (*arg_u640))
				 : (*arg_b1) ? sift_agg_rows_put_raw(arg_p0, (*arg_p1), NULL, NULL, (*arg_p2), (*arg_u640))
				 : (*arg_b2) ? sift_agg_rows_update(arg_p0, (*arg_p1), (*arg_p2), (*arg_p3))
							 : sift_agg_group_update(arg_p0, (*arg_p1), (*arg_p2), (*arg_p3)));
			else if ((*arg_i322) == 4)
				((*arg_b0) ? sift_tourn_push(arg_p0, STOK_GRANULE, 0, 0, 0, &(SiftTournBound) {0}, NULL) : sift_tourn_offer(arg_p0, (*arg_p1)));
			else if ((*arg_i322) == 5)
			{
				Oid			tp = (*arg_u320);
				Oid			opid = OpernameGetOprid(list_make1(makeString(arg_p0)), tp, tp);
				(*arg_u321) = opid;
				if ((*arg_b0))
				{
					Var		   *v = makeVar(INDEX_VAR, (AttrNumber) (*arg_i323), tp, -1, InvalidOid, 0);
					Const	   *c = makeConst(tp, -1, InvalidOid, tp == INT4OID ? 4 : 8, tp == INT4OID ? Int32GetDatum((int32) arg_i640) : Int64GetDatum(arg_i640), false, true);
					OpExpr	   *oe = (OpExpr *) make_opclause(opid, BOOLOID, false, (Expr *) v, (Expr *) c, InvalidOid, InvalidOid);
					set_opfuncid(oe);
					(*arg_p1) = list_make1(oe);
				}
				else if ((*arg_b1))
					ScanKeyEntryInitialize((*arg_p1), 0, (AttrNumber) (*arg_i323), BTGreaterStrategyNumber, tp, InvalidOid, get_opcode(opid), tp == INT4OID ? Int32GetDatum((int32) arg_i640) : Int64GetDatum(arg_i640));
			}
			else if ((*arg_i322) == 6)
			{
				TupleDesc	td = CreateTemplateTupleDesc((*arg_i323));
				const Oid  *tps = arg_p0;
				for (int i = 0; i < (*arg_i323); i++)
					TupleDescInitEntry(td, i + 1, NULL, tps[i], -1, 0);
				sift_tupdesc_finalize(td);
				BlessTupleDesc(td);
				(*arg_p1) = td;
			}
			else if ((*arg_i322) == 7)
			{
				PlanState  *node = (PlanState *) makeNode(CustomScanState);
				node->state = CreateExecutorState();
				sift_agg_exec_begin(arg_p0, node);
				(*arg_p1) = node->state;
			}
			else
			{
				LockRelationOid((*arg_u320), AccessShareLock);
				(*arg_p1) = (void *) sift_store_ops_for_oid((*arg_u320), (*arg_b0));
			}
		}
	}
	else
	{
		if (m == 0)
		{
			if ((*arg_i322) == 0)
				(*arg_b0) = sift_agg_group_takes_cells(arg_p0);
			else if ((*arg_i322) == 1)
				sift_agg_group_merge_cells(arg_p0, (*arg_p1), (*arg_p2), (uint16) (*arg_u320));
			else if ((*arg_i322) == 2)
			{
				SiftVec	   *v = (*arg_p1);
				SiftVec	   *ks[1] = {v};
				v->len = (uint16) (*arg_u320);
				sift_agg_group_merge_dist(arg_p0, (*arg_i323), ks, v, (uint16) (*arg_u320));
			}
			else if ((*arg_i322) == 3)
				sift_agg_sketch_acc(arg_p0, (*arg_p1), (*arg_p2));
			else if ((*arg_i322) == 4)
				(*arg_b0) = sift_agg_vexpr_quals(arg_p0, (*arg_p1), 1, (*arg_p2) ? ((EState *) (*arg_p2))->es_param_list_info : NULL, (*arg_p3), (*arg_p4));
			else if ((*arg_i322) == 5)
				((*arg_b0) ? sift_agg_input_init_table(arg_p0, (*arg_p1)) : (*arg_b1) ? sift_agg_input_init_rel(arg_p0, (*arg_p1)) : sift_agg_input_bind(arg_p0, (*arg_p1)));
			else if ((*arg_i322) == 6)
				(*arg_u640) = (uint64) sift_agg_scaled_numeric((SiftI128) {.lo = (uint64) arg_i640, .hi = arg_i640 < 0 ? -1 : 0}, (*arg_i323));
			else
			{
				(*arg_p1) = (*arg_b0) ? (void *) sift_filter_create(arg_p0) : (sift_filter_add_page(arg_p0, (*arg_u320), (*arg_p1)), NULL);
				if ((*arg_b1))
					(*arg_p2) = list_make1(makeString((*arg_p3)));
				else if ((*arg_b2))
					(*arg_p2) = list_make2(makeString((*arg_p3)), makeString((*arg_p4)));
			}
		}
		else if (m == 1)
		{
			if ((*arg_i322) == 0)
				sift_agg_pgexpr_item(arg_p0, (*arg_p1), (*arg_p2));
			else if ((*arg_i322) == 1)
				(*arg_i323) = sift_agg_calendar_grains(arg_p0, SIFT_AGG_PGX_RELID);
			else if ((*arg_i322) == 2)
				(*arg_p4) = sift_agg_pgexpr_of(arg_p0, (*arg_p1), (*arg_p2), (*arg_p3), &(SiftAggPgIn) {.typid = (*arg_u320), .scale = (*arg_i323)});
			else if ((*arg_i322) == 3)
				(*arg_p3) = sift_agg_pgexpr_open(arg_p0, NULL, (*arg_p1), 1, &(SiftAggPgIn) {.typid = (*arg_u320)});
			else if ((*arg_i322) == 4)
				(*arg_p2) = sift_agg_pgexpr_renumber(arg_p0, 1, 0, (*arg_p1));
			else if ((*arg_i322) == 5)
				(*arg_b0) = sift_agg_pgexpr_vars(arg_p0, 1, 0, (List **) &(*arg_p1));
			else if ((*arg_i322) == 6)
				((*arg_b0) ? sift_agg_pgexpr_derive(arg_p0, (*arg_p1), (*arg_p2), (*arg_p3)) : sift_agg_pgexpr_eval(arg_p0, (*arg_p1), (*arg_p2)));
			else if ((*arg_i322) == 7)
			{
				uint32		erow = 0;
				if ((*arg_b0))
					*(SiftDateBin *) (*arg_p1) = sift_agg_datebin(arg_p0);
				else if ((*arg_b1))
					sift_datebin_raise(sift_datebin_batch(arg_p0, (*arg_p1), (*arg_p2), (*arg_p3), &erow));
				else
					sift_vx_out_init(arg_p0, (*arg_p1));
			}
			else
			{
				SiftAggPgExpr *x = arg_p0;
				(*arg_b0) = !x->isnull[0] && DatumGetBool(x->vals[0]);
			}
		}
		else
		{
			int32		w = (*arg_i322);
			if (w == 0)
				(*arg_p1) = pull_var_clause(arg_p0, 0);
			else if (w == 1)
			{
				(*arg_p2) = (*arg_b0)	? (void *) sift_agg_recfn_new(arg_p0, (*arg_p1), (*arg_p2))
							: (*arg_b1) ? (void *) sift_agg_late_probe_open(arg_p0, (*arg_p1), (*arg_p2), (*arg_p3))
							: (*arg_b2)
								? (void *) sift_agg_elem_eval_open(arg_p0, (*arg_p1))
								: (void *) sift_agg_bq_open(arg_p0, (*arg_p1), (*arg_p2), (SiftAggBqCol) (*arg_p5),
															(*arg_p3), (*arg_p4), (*arg_b3));
				if ((*arg_b0) && (*arg_p2) != NULL && arg_b4)
					((SiftAggRecFn *) (*arg_p2))->need_val = true;
			}
			else if (w == 2)
				(*arg_u320) = sift_agg_recfn_call(arg_p0, (Datum) (*arg_u640), (*arg_p1), (*arg_p2), (*arg_p3));
			else if (w == 3)
				sift_agg_recfn_values(arg_p0, NULL, (*arg_p1), (*arg_p2), (*arg_u320), (*arg_p3));
			else if (w == 4)
				(*arg_p5) = (void *) sift_agg_late_keep(arg_p0, (*arg_p1), (*arg_p2), (*arg_p3), (*arg_p4), (*arg_p5), (*arg_u320), arg_p6);
			else if (w == 5)
				((*arg_b0)	 ? sift_un_emit_late_row(arg_p0, (*arg_p1), (*arg_p2), (*arg_u320), NULL, (*arg_p3),
													 (SiftUnFnAt) (*arg_i323))
				 : (*arg_b1) ? sift_un_emit_pairs(arg_p0, (*arg_p1), (*arg_p2), (*arg_u320))
				 : (*arg_b2) ? (void) sift_un_emit_chunk(arg_p0, (*arg_p1), (*arg_p2), (*arg_p3), (*arg_u320),
														 (*arg_u321), (*arg_p4))
							 : sift_un_emit_cells(arg_p0, (*arg_p1), (*arg_p2), (*arg_p3), (*arg_u320)));
			else if (w == 6)
				((*arg_b0)	 ? sift_un_setup(arg_p0, (*arg_p1), (*arg_p2), (*arg_p3))
				 : (*arg_b1) ? sift_agg_elem_eval(arg_p0, (*arg_p1), 0, (*arg_u320), (*arg_p2), (*arg_p3))
				 : (*arg_b2) ? sift_agg_bq_filter(arg_p0, (*arg_p1))
							 : sift_clause_eval(arg_p0, (*arg_p1), (*arg_i323), NULL, (*arg_p2)));
			else if (w == 7)
				((*arg_b0) ? sift_agg_row_tests_eval(arg_p0, (*arg_p1), (*arg_p2), (*arg_p3), (*arg_p4), (*arg_p5),
													 arg_p6)
				 : (*arg_b1)
					 ? sift_agg_row_tests_bind_dims(arg_p0, (*arg_p1), (SiftAggTestColumnSlot) (*arg_p3), (*arg_p2))
					 : (void) ((*arg_b2) =
								   sift_agg_row_test_one(arg_p0, (*arg_i323), (*arg_p1), (*arg_u320), (*arg_p2),
														 (*arg_p3), (*arg_u321), (*arg_p4), (*arg_p5))));
			else if (w == 8)
				(*arg_p1) = (*arg_b0) ? (void *) sift_agg_row_tests_open_exec(arg_p0, (*arg_p1)) : (*arg_b1) ? (void *) sift_agg_exec_context(arg_p0) : (void *) sift_agg_unnest_path_bounds(arg_p0);
			else if (w == 9)
				((*arg_b0) ? sift_agg_star_scan_end(arg_p0, (*arg_p1)) : (*arg_b1) ? sift_agg_pipe_finish(arg_p0) : (*arg_b2) ? sift_agg_pipe_semi_reset(arg_p0) : sift_f1_par_plan(arg_p0, (*arg_p1), (*arg_p2), (*arg_p3), (*arg_p4)));
			else
				(*arg_b0) = (*arg_b1) ? sift_agg_clause_bind(arg_p0, (*arg_p1), (*arg_p2), (*arg_p3)) : sift_agg_elem_cells_ok(arg_p0, (*arg_p1), &(*arg_u640));
		}
	}
}
SIFT_PG_END
