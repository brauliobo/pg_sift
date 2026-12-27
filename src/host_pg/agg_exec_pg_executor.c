#include "postgres.h"
#include "agg/pg/rescan.h"
#include "host_pg/agg_exec_pg_ile.h"
typedef struct SiftRsScanState
{
	CustomScanState css;
	void *rs;
} SiftRsScanState;
static inline uint64
ile_stmt(int k, void *p)
{
	if (k == 0)
		pgstat_count_index_scan((Relation)p);
	else if (k == 1)
		pgstat_count_heap_scan((Relation)p);
	else if (k == 2)
		SIFT_COL_OPEN_GATE();
	else if (k == 3)
		ResetExprContext((ExprContext *)p);
	else
		CHECK_FOR_INTERRUPTS();
	return 0;
}
static const SiftHybridStore agg_text_store = {.host = SIFT_HYB_HOST_TABLE};

extern SiftStatus sift_ile_switch(MemoryContextData *arg0, uint64 *out);
SiftStatus
sift_ile_switch(MemoryContextData *arg0, uint64 *out)
{
	out[0] = (U(MemoryContextSwitchTo(arg0)));
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ile_alloc(MemoryContext ctx, uint64 size, bool zero, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_alloc(MemoryContext ctx, uint64 size, bool zero, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		out[0] =
			U(MemoryContextAllocExtended(ctx ? ctx : CurrentMemoryContext, size, zero ? MCXT_ALLOC_ZERO : 0));
	}
	SIFT_HOST_CATCH();
	return status;
}
extern SiftStatus sift_ile_free(void *arg0, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_free(void *arg0, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		out[0] = ((pfree(arg0), 0));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_owned(uint64 arg0, void *arg1, uint64 arg2, uint64 arg3, uint64 *out,
								 SiftErrBuf *err);
SiftStatus
sift_ile_owned(uint64 arg0, void *arg1, uint64 arg2, uint64 arg3, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		out[0] = ((
			arg3 != 0 ? ((P(SiftRsOwned, arg0)->ptr = NULL), 0)
					  : U(sift_rs_own(P(MemoryContextData, arg0), arg1, (void (*)(void *))(uintptr_t)arg2))));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_reset(uint64 arg0, uint64 arg1, uint64 arg2, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_reset(uint64 arg0, uint64 arg1, uint64 arg2, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		out[0] = ((arg0 == 2   ? (MemoryContextReset(P(MemoryContextData, arg1)), 0)
				   : arg0 == 3 ? (MemoryContextDelete(P(MemoryContextData, arg1)), 0)
				   : arg0 == 0 ? U(sift_mem_allocset_create(P(MemoryContextData, arg1),
															arg2 == 0	? "sift agg sip"
															: arg2 == 1 ? "sift agg sip par"
															: arg2 == 2 ? "sift agg text"
																		: "sift agg text recheck"))
							   : U(AllocSetContextCreateInternal(CurrentMemoryContext,
																 arg1 == 0 ? "sift periodic calendar"
																		   : "sift agg sip rescan",
																 ALLOCSET_SMALL_SIZES))));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_hooks(uint64 arg0, PlannerInfo *arg1, uint64 arg2, RelOptInfo *arg3, uint64 arg4,
								 void *arg5, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_hooks(uint64 arg0, PlannerInfo *arg1, uint64 arg2, RelOptInfo *arg3, uint64 arg4, void *arg5,
			   uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		out[0] = ((
			arg0 == 0
				? (sift_agg_topn_upper_paths(arg1, (UpperRelationKind)arg2, arg3, P(RelOptInfo, arg4), arg5),
				   sift_agg_window_upper_paths(arg1, (UpperRelationKind)arg2, arg3, P(RelOptInfo, arg4),
											   arg5),
				   sift_agg_first_upper_paths(arg1, (UpperRelationKind)arg2, arg3, P(RelOptInfo, arg4), arg5),
				   sift_agg_stream_upper_paths(arg1, (UpperRelationKind)arg2, arg3, P(RelOptInfo, arg4),
											   arg5),
				   0)
				: ((arg0 == 1 ? sift_agg_two_upper_paths(arg1, (UpperRelationKind)arg2, arg3,
														 P(RelOptInfo, arg4), arg5)
							  : sift_agg_batch_agg_paths(arg1, P(RelOptInfo, arg2), arg3,
														 P(GroupPathExtraData, arg4))),
				   0)));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_store_stats(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4,
									   uint64 arg5, uint64 arg6, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_store_stats(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4, uint64 arg5,
					 uint64 arg6, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftStoreStats st = {0};
		out[0] =
			(arg0 == 7	 ? (P(const SiftStoreOps, arg1)
								->par->source_plan(P(EState, arg2), P(const SiftAggInput, arg3),
												   P(SiftParPlan, arg4)),
							0)
			 : arg0 == 0 ? P(const SiftStoreOps, arg1)
							   ->leaf_holds((Oid)arg2, arg3 != 0, (int)arg4, (SiftAggClass)arg5)
			 : arg0 == 1
				 ? P(const SiftOrderOps, arg1)->sorted_by((Oid)arg2, arg3 != 0, P(const int, arg4), (int)arg5)
			 : arg0 == 2 ? (P(const SiftStoreOps, arg1)->card_view != NULL
								? U(P(const SiftStoreOps, arg1)->card_view((Oid)arg2, arg3 != 0))
								: 0)
			 : arg0 == 3 ? (uint64)(int64)(P(const SiftStoreOps, arg1)->card_leaf != NULL
											   ? P(const SiftStoreOps, arg1)->card_leaf((Oid)arg2, (int)arg3)
											   : -1)
			 : arg0 == 4 ? F64U(P(const SiftStoreOps, arg1)->stats((Oid)arg2, arg3 != 0, &st)
									? (arg4 != 0 ? st.addr_frac : st.row_frac)
									: 0.0)
			 : arg0 == 5 ? U(sift_store_ops_require((Oid)arg1, arg2 != 0)
								 ->open(P(EState, arg3), P(const SiftAggInput, arg4),
										P(const SiftAggVexpr, arg5), arg6 != 0))
						 : (P(const SiftStoreOps, arg1)->par != NULL &&
							P(const SiftStoreOps, arg1)->par->source_plan != NULL));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_card(const SiftCardStatsView *arg0, uint64 arg1, uint64 *out);
SiftStatus
sift_ile_card(const SiftCardStatsView *arg0, uint64 arg1, uint64 *out)
{
	const SiftColCardStats *cs = sift_card_col(arg0, (uint32)arg1);
	out[0] =
		((cs != NULL ? p5(out, 1, cs->total_rows, cs->null_rows, (uint64)cs->min_i64, (uint64)cs->max_i64)
					 : 0));
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ile_unpack(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 *out,
								  SiftErrBuf *err);
SiftStatus
sift_ile_unpack(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		out[0] =
			((arg0 == 1	  ? (sift_agg_derive_unpack(P(SiftAggSpec, arg1), P(const List, arg2), (int)arg3), 0)
			  : arg0 == 3 ? (sift_agg_part_prune_unpack(P(List, arg1), P(SiftAggSpec, arg2)), 0)
			  : arg0 == 8 ? (sift_agg_bind_params(P(SiftAggSpec, arg1), P(ParamListInfoData, arg2)), 0)
			  : arg0 == 0 ? U(sift_agg_derive_pack(P(List, arg1), P(const SiftAggSpec, arg2)))
			  : arg0 == 2 ? U(sift_agg_part_prune_pack(P(const SiftAggSpec, arg1)))
			  : arg0 == 4 ? U(sift_agg_marker_pack(P(const SiftAggMarker, arg1)))
			  : arg0 == 5 ? U(sift_agg_marker_unpack(P(const List, arg1)))
			  : arg0 == 6 ? U(sift_agg_scope_route_pack(P(const SiftAggScopeRoute, arg1)))
			  : arg0 == 7 ? U(sift_agg_scope_route_unpack(P(const List, arg1)))
						  : P(const ParamListInfoData, arg1)->numParams));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_bind(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4, uint64 arg5,
								SiftAggVexpr *arg6, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_bind(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4, uint64 arg5,
			  SiftAggVexpr *arg6, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		out[0] =
			((arg0 == 3	  ? (sift_agg_input_bind(P(SiftAggInput, arg1), P(EState, arg2)), 0)
			  : arg0 == 0 ? (uint64)(int64)sift_agg_input_add_var(P(SiftAggInput, arg1), P(const Var, arg2))
			  : arg0 == 1 ? (uint64)(int64)sift_agg_input_add_text(P(SiftAggInput, arg1), P(const Var, arg2))
			  : arg0 == 2 ? (uint64)(int64)sift_agg_input_add_value(P(SiftAggInput, arg1), P(const Var, arg2))
			  : arg0 == 4 ? sift_agg_vexpr_quals(P(MemoryContextData, arg1), P(const List, arg2), (Index)arg3,
												 P(ParamListInfoData, arg4), P(SiftAggInput, arg5), arg6)
						  : (uint64)sift_agg_vec_datum(P(const SiftVec, arg1), (uint16)arg2, (Oid)arg3,
													   (int16)arg4, P(bool, arg5))));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_close(uint64 arg0, uint64 arg1, uint64 arg2, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_close(uint64 arg0, uint64 arg1, uint64 arg2, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		out[0] = ((arg0 == 1   ? (table_close(P(RelationData, arg1), (LOCKMODE)arg2), 0)
				   : arg0 == 3 ? (index_close(P(RelationData, arg1), (LOCKMODE)arg2), 0)
				   : arg0 == 6 ? ile_stmt(0, P(RelationData, arg1))
				   : arg0 == 0 ? U(table_open((Oid)arg1, (LOCKMODE)arg2))
				   : arg0 == 2 ? U(index_open((Oid)arg1, (LOCKMODE)arg2))
				   : arg0 == 4 ? p3(out, RelationGetRelid(P(RelationData, arg1)),
									(uint64)RelationGetNumberOfAttributes(P(RelationData, arg1)),
									U(RelationGetDescr(P(RelationData, arg1))))
							   : p3(out, TupleDescAttr(P(TupleDescData, arg1), (int)arg2 - 1)->atttypid,
									TupleDescAttr(P(TupleDescData, arg1), (int)arg2 - 1)->attisdropped,
									TupleDescAttr(P(TupleDescData, arg1), (int)arg2 - 1)->attnotnull)));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_custom_state(uint64 arg0, uint64 arg1, void *arg2, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_custom_state(uint64 arg0, uint64 arg1, void *arg2, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		CustomScanState *css = P(CustomScanState, arg0);
		const CustomScan *cs = arg1 == 2   ? P(const CustomScan, arg0)
							   : arg1 == 0 ? (const CustomScan *)css->ss.ps.plan
										   : NULL;
		out[0] =
			((arg1 == 0	  ? p8(out, U(((SiftRsScanState *)css)->rs), U(cs), U(css->ss.ss_currentRelation),
							   U(css->ss.ps.state), U(css->ss.ss_ScanTupleSlot), U(css->ss.ps.ps_ExprContext),
							   U(cs->custom_private), cs->scan.plan.parallel_aware)
			  : arg1 == 1 ? ((((SiftRsScanState *)css)->rs = arg2), 0)
			  : arg1 == 2 ? p3(out, U(cs->scan.plan.targetlist), U(cs->scan.plan.qual), cs->scan.scanrelid)
			  : arg1 == 3 ? p3(out, U(P(EState, arg0)->es_query_cxt), U(P(EState, arg0)->es_snapshot),
							   U(P(EState, arg0)->es_param_list_info))
			  : arg1 == 4 ? U(P(ExprContext, arg0)->ecxt_per_tuple_memory)
			  : arg1 == 5 ? U(ExecInitQual(P(List, arg0), NULL))
						  : (sift_cscan_rescan(css), 0)));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_slot(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, const bool *arg4,
								uint64 arg5, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_slot(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, const bool *arg4, uint64 arg5, uint64 *out,
			  SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		{
			bool nl = false;
			uint64 rv = 0;
			if (arg0 == 7)
			{
				TupleTableSlot *sl = P(TupleTableSlot, arg1);
				ExecClearTuple(sl);
				memset(sl->tts_isnull, true, sl->tts_tupleDescriptor->natts * sizeof(bool));
				for (int i = 0; i < (int)arg5; i++)
					sl->tts_values[P(const AttrNumber, arg2)[i] -
								   1] = P(const Datum, arg3)[i],
								   sl->tts_isnull[P(const AttrNumber, arg2)[i] - 1] = arg4[i];
				{
					out[0] = (U(ExecStoreVirtualTuple(sl)));
					goto done;
				}
			}
			{
				out[0] =
					(arg0 == 4 ? ((rv = (uint64)slot_getattr(P(TupleTableSlot, arg1), (AttrNumber)arg2, &nl)),
								  p2(out, rv, nl))
					 : arg0 == 0
						 ? U(sift_table_beginscan(P(RelationData, arg1), P(SnapshotData, arg2), 0, NULL))
					 : arg0 == 1 ? U(table_slot_create(P(RelationData, arg1), NULL))
					 : arg0 == 2 ? table_scan_getnextslot(P(TableScanDescData, arg1), ForwardScanDirection,
														  P(TupleTableSlot, arg2))
					 : arg0 == 3 ? ((P(ExprContext, arg1)->ecxt_scantuple = P(TupleTableSlot, arg2)),
									arg3 == 0 || ExecQual(P(ExprState, arg3), P(ExprContext, arg1)))
					 : arg0 == 5 ? (ile_stmt(3, P(ExprContext, arg1)), ile_stmt(4, NULL))
								 : (ExecDropSingleTupleTableSlot(P(TupleTableSlot, arg1)),
									table_endscan(P(TableScanDescData, arg2)), 0));
				goto done;
			}
		}
	done:
		(void)0;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_explain(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4,
								   uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_explain(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4, uint64 *out,
				 SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		out[0] =
			(arg0 == 6
				 ? (arg2 == 0	? (sift_agg_explain_index(P(ExplainState, arg1), (Oid)arg3, arg4 != 0), 0)
					: arg2 == 1 ? (ExplainPropertyList("Lookup Joins", list_make1(get_rel_name((Oid)arg3)),
													   P(ExplainState, arg1)),
								   0)
					: arg2 == 2
						? (ExplainPropertyInteger("Join Key Filters", NULL, 1, P(ExplainState, arg1)), 0)
					: arg2 == 3 ? (ExplainPropertyUInteger("Rows Reread From Heap", NULL, arg3,
														   P(ExplainState, arg1)),
								   0)
					: arg2 == 4
						? (sift_agg_explain_count(P(ExplainState, arg1), P(const char, arg3), (int64)arg4), 0)
						: P(ExplainState, arg1)->analyze)
			 : arg0 == 0
				 ? U(sift_agg_source_open((Oid)arg1, arg2 != 0, (LOCKMODE)arg3, P(SiftAggInput, arg4)))
			 : arg0 == 1 ? (sift_agg_source_enter(P(RelationData, arg1), arg2 != 0, P(SnapshotData, arg3)), 0)
			 : arg0 == 2 ? (sift_agg_source_close(P(RelationData, arg1), arg2 != 0, (LOCKMODE)arg3), 0)
			 : arg0 == 3 ? sift_sip_budget_bytes()
			 : arg0 == 4
				 ? sift_sip_is_empty(P(const SiftSipFilter, arg1))
				 : p2(out, P(const SiftSipFilter, arg1)->n_blocks, P(const SiftSipFilter, arg1)->key_type));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_rank(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4, uint64 *out,
								SiftErrBuf *err);
SiftStatus
sift_ile_rank(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		{
			ItemPointerData tid;
			float4 sc = 0;
			if (arg0 == 2)
			{
				List *qs = P(List, arg2);
				SiftQuery **q = palloc(Max(list_length(qs), 1) * sizeof(SiftQuery *));
				int n = 0;
				foreach_node (Const, c, qs)
				{
					if (c->constisnull)
					{
						out[0] = (0);
						goto done;
					}
					q[n++] =
						sift_state_query(P(SiftIndexState, arg1), VARDATA_ANY(DatumGetTextPP(c->constvalue)),
										 VARSIZE_ANY_EXHDR(DatumGetTextPP(c->constvalue)));
				}
				{
					out[0] = (U(sift_plan_bind(P(SiftIndexState, arg1), q, n, (int)arg3)));
					goto done;
				}
			}
			{
				out[0] =
					(arg0 == 11 ? (sift_rank_next(P(SiftRanker, arg1), &tid, &sc)
									   ? ((*P(SiftKey, arg2) = sift_f2_tid(&tid)), (*P(float4, arg3) = sc), 1)
									   : 0)
					 : arg0 == 0 ? U(sift_state_open(P(RelationData, arg1), P(MemoryContextData, arg2)))
					 : arg0 == 1 ? sift_agg_spec_reads_score(P(const SiftAggSpec, arg1))
					 : arg0 == 3 ? sift_plan_recheck_needed(P(const SiftPlan, arg1))
					 : arg0 == 4 ? U(sift_rank_begin(P(SiftPlan, arg1), 0, (SiftVerifyFn)(uintptr_t)arg2,
													 P(void, arg3)))
					 : arg0 == 5 ? U(sift_iter_begin(P(SiftPlan, arg1)))
					 : arg0 == 6 ? sift_iter_next(P(SiftMatchIter, arg1), P(SiftPageMatch, arg2))
					 : arg0 == 7
						 ? U(sift_hybrid_begin(P(MemoryContextData, arg1), SIFT_HYB_BM25_TO_COL,
											   &agg_text_store, (Size)work_mem * 1024 / 2, NULL, NULL))
					 : arg0 == 8
						 ? sift_hybrid_b_chunk(P(SiftHybridRun, arg1), (SiftHybridHitFn)(uintptr_t)arg2,
											   P(void, arg3), arg4 != 0)
					 : arg0 == 9
						 ? U(P(SiftHybridRun, arg1)->br)
						 : sift_match_page_next(P(SiftPageMatch, arg1), P(int, arg2), P(SiftKey, arg3)));
				goto done;
			}
		}
	done:
		(void)0;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_visibility(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4,
									  uint64 arg5, uint64 arg6, uint64 arg7, uint64 arg8, SiftPlan *arg9,
									  uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_visibility(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 arg4, uint64 arg5, uint64 arg6,
					uint64 arg7, uint64 arg8, SiftPlan *arg9, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		{
			if (arg0 == 4)
			{
				out[0] =
					(arg1 == 0 ? (sift_agg_input_init_table(P(SiftAggInput, arg2), P(RelationData, arg3)), 0)
					 : arg1 == 1 ? (sift_agg_input_init_info(P(SiftAggInput, arg2), P(IndexOptInfo, arg3)), 0)
					 : arg1 == 2 ? (sift_agg_input_init_rel(P(SiftAggInput, arg2), P(RelationData, arg3)), 0)
					 : arg1 == 3 ? (ile_stmt(1, P(RelationData, arg2)), ile_stmt(2, NULL))
					 : arg1 == 4 ? (sift_quarantine_net(P(RelationData, arg2),
														sift_meta_peek_format(P(RelationData, arg2)).flags),
									ile_stmt(0, P(RelationData, arg2)))
					 : arg1 == 5 ? IsolationIsSerializable()
					 : arg1 == 6 ? (PredicateLockRelation(P(RelationData, arg2), P(SnapshotData, arg3)), 0)
					 : arg1 == 7 ? (sift_pg_propagate_params(P(PlanState, arg2), P(Bitmapset, arg3)), 0)
								 : (ExecReScan(P(PlanState, arg2)), 0));
				goto done;
			}
			if (arg0 == 0)
			{
				SiftVis *vis = palloc0(sizeof(SiftVis));
				{
					out[0] =
						(sift_vis_begin(vis, P(RelationData, arg1), P(SnapshotData, arg3),
										P(RelationData, arg2),
										sift_plan_dir_version(P(const SiftPlan, arg4))),
						 p4(out, U(vis), U(BuildIndexInfo(P(RelationData, arg2))), U(CreateExecutorState()),
							U(table_slot_create(P(RelationData, arg1), NULL))));
					goto done;
				}
			}
			if (arg0 == 1 || arg0 == 2)
			{
				ItemPointerData tid;
				text *doc = NULL;
				bool ok;
				if (arg0 == 1)
					ItemPointerSet(&tid, (BlockNumber)arg7, (OffsetNumber)arg8);
				ok = sift_vis_fetch(P(SiftVis, arg1), arg0 == 1 ? &tid : P(ItemPointerData, arg6),
									P(TupleTableSlot, (arg0 == 1 ? arg5 : arg4)));
				if (ok)
					doc = sift_bm25_slot_doc(
						P(RelationData, arg2), P(RelationData, arg3), P(IndexInfo, (arg0 == 1 ? arg4 : arg7)),
						P(TupleTableSlot, (arg0 == 1 ? arg5 : arg4)), P(EState, (arg0 == 1 ? arg6 : arg5)));
				ResetPerTupleExprContext(P(EState, (arg0 == 1 ? arg6 : arg5)));
				{
					out[0] = (arg0 == 1 ? (doc != NULL && sift_plan_recheck(arg9, doc))
										: p2(out, ok && doc != NULL, U(doc)));
					goto done;
				}
			}
			{
				out[0] = ((arg1 ? (sift_rank_end(P(SiftRanker, arg1)), 0) : 0),
						  (arg2 ? (sift_iter_end(P(SiftMatchIter, arg2)), 0) : 0),
						  (arg3 ? (ExecDropSingleTupleTableSlot(P(TupleTableSlot, arg3)),
								   FreeExecutorState(P(EState, arg4)), sift_vis_end(P(SiftVis, arg5)), 0)
								: 0),
						  (arg6 ? (sift_hybrid_end(P(SiftHybridRun, arg6)), 0) : 0),
						  (arg7 ? (sift_state_close(P(SiftIndexState, arg7)), 0) : 0), 0);
				goto done;
			}
		}
	done:
		(void)0;
	}
	SIFT_HOST_CATCH();
	return status;
}
