/*
 * host_pg/agg_exec_pg_core_b.c - thin SIFT_HOST_TRY PG leaf primitives
 * for core/two-level/explain dispatchers (Wave-32 Slice 5B).
 */
/* check-memory: allow-allocs statement-scoped leaf primitives only */
#include "host_pg/agg_exec_core_b.h"

void *sift_host_current_mcxt(void) {
	return (void *) CurrentMemoryContext;
}
void *sift_host_alloc_huge(void *cx, size_t bytes, size_t align, bool zero, SiftErrBuf *err) {
	MemoryContext mcx = cx != NULL ? (MemoryContext) cx : CurrentMemoryContext;
	int			flags = MCXT_ALLOC_HUGE | (zero ? MCXT_ALLOC_ZERO : 0);
	void	   *ptr = NULL;
	SiftStatus	st;
	SIFT_HOST_TRY(err, st) {
		ptr = align > MAXIMUM_ALIGNOF ? MemoryContextAllocAligned(mcx, bytes, align, flags) : MemoryContextAllocExtended(mcx, bytes, flags);
	} SIFT_HOST_CATCH();
	return st == SIFT_STATUS_OK ? ptr : NULL;
}
void *sift_host_realloc_huge(void *ptr, size_t new_bytes, SiftErrBuf *err) {
	void	   *out = NULL;
	SiftStatus	st;
	SIFT_HOST_TRY(err, st) {
		out = repalloc_huge(ptr, new_bytes);
	} SIFT_HOST_CATCH();
	return st == SIFT_STATUS_OK ? out : NULL;
}
void sift_host_mem_release_os(uint64_t bytes) {
	sift_mem_release_os((uint64) bytes);
}
int sift_host_numeric_cmp(uintptr_t a, uintptr_t b) {
	volatile int res = 0;
	SiftErrBuf	eb = {0};
	SiftStatus	st;
	SIFT_HOST_TRY(&eb, st) {
		res = DatumGetInt32(DirectFunctionCall2(numeric_cmp, (Datum) a, (Datum) b));
	} SIFT_HOST_CATCH();
	(void) st;
	return res;
}
uint32_t sift_host_numeric_hash(uintptr_t a) {
	volatile uint32_t res = 0;
	SiftErrBuf	eb = {0};
	SiftStatus	st;
	SIFT_HOST_TRY(&eb, st) {
		res = DatumGetUInt32(DirectFunctionCall1(hash_numeric, (Datum) a));
	} SIFT_HOST_CATCH();
	(void) st;
	return res;
}
bool sift_par_host_ordering_desc(Oid sortop) {
	bool volatile desc = false;
	SIFT_PG_TRY_QUIET(); {
		Oid			of, oi;
		SiftCmpStrategy cs;
		get_ordering_op_properties(sortop, &of, &oi, &cs);
		desc = (cs == SIFT_CMP_GT);
	} SIFT_PG_CATCH_QUIET(); {
		FlushErrorState();
	} SIFT_PG_END_TRY_QUIET();
	return desc;
}
int sift_pg_qual_var_count(List *indexqual, List *vqual) {
	int volatile count = 0;
	SIFT_PG_TRY_QUIET(); {
		Bitmapset  *atts = NULL;
		List	   *vars = pull_var_clause((Node *) list_concat_copy(indexqual, vqual), PVC_RECURSE_PLACEHOLDERS);
		SIFT_LINEAR_WALK(var_w, list_length(vars));
		foreach_node(Var, v, vars) {
			SIFT_WALK_STEP(var_w);
			atts = bms_add_member(atts, v->varattno - FirstLowInvalidHeapAttributeNumber);
		}
		count = bms_num_members(atts);
	} SIFT_PG_CATCH_QUIET(); {
		FlushErrorState();
	} SIFT_PG_END_TRY_QUIET();
	return count;
}
static double osa_sample_column(bool array, double fraction, int n, int zeros, double lo, double hi) {
	ExprContext *ec = CreateStandaloneExprContext();
	MemoryContext old = MemoryContextSwitchTo(ec->ecxt_per_tuple_memory);
	SortGroupClause order = {.type = T_SortGroupClause, .tleSortGroupRef = 1, .sortop = Float8LessOperator, .eqop = get_equality_op_for_ordering_op(Float8LessOperator, NULL)};
	TargetEntry *input = makeTargetEntry((Expr *) makeConst(FLOAT8OID, -1, InvalidOid, sizeof(double), 0, true, FLOAT8PASSBYVAL), 1, NULL, false);
	Aggref		ref = {.xpr.type = T_Aggref, .args = list_make1(input), .aggorder = list_make1(&order)};
	AggStatePerTransData pt = {.aggref = &ref};
	AggStatePerAggData pa = {.aggref = &ref};
	AggState	as = {.ss.ps.type = T_AggState, .curaggcontext = ec, .curpertrans = &pt};
	FmgrInfo	fn;
	LOCAL_FCINFO(fcinfo, 3);
	Datum		state = 0, frac = Float8GetDatum(fraction), res;
	double		value;
	SIFT_LINEAR_WALK(sample_w, n);
	input->ressortgroupref = 1;
	fmgr_info(F_ORDERED_SET_TRANSITION, &fn);
	InitFunctionCallInfoData(*fcinfo, &fn, 2, InvalidOid, (Node *) &as, NULL);
	for (int i = 0; i < n; i++) {
		SIFT_WALK_STEP(sample_w);
		fcinfo->args[0] = (NullableDatum) {state, i == 0};
		fcinfo->args[1] = (NullableDatum) {Float8GetDatum(i < zeros ? lo : hi), false};
		state = FunctionCallInvoke(fcinfo);
	}
	as.curpertrans = NULL;
	as.curperagg = &pa;
	fmgr_info(array ? F_PERCENTILE_CONT_FLOAT8_MULTI_FINAL : F_PERCENTILE_CONT_FLOAT8_FINAL, &fn);
	InitFunctionCallInfoData(*fcinfo, &fn, 3, InvalidOid, (Node *) &as, NULL);
	fcinfo->args[0] = (NullableDatum) {state, false};
	fcinfo->args[1] = (NullableDatum) {array ? PointerGetDatum(sift_construct_float8_array(&frac, 1)) : frac, false};
	fcinfo->args[2] = (NullableDatum) {0, true};
	res = FunctionCallInvoke(fcinfo);
	value = array ? ((const double *) ARR_DATA_PTR(DatumGetArrayTypeP(res)))[0] : DatumGetFloat8(res);
	MemoryContextSwitchTo(old);
	FreeExprContext(ec, true);
	return value;
}
SiftStatus sift_cb_osa_round(void *ctx pg_attribute_unused(), uint32 op, uint64 a, uint64 b pg_attribute_unused(), int64 c, uint64 *out, SiftErrBuf *err) {
	SiftStatus	st;
	SIFT_HOST_TRY(err, st) {
		double		v = 0.0;
		if (op == 1)
			v = c == 0 ? osa_sample_column(a != 0, 0.56593902927640549, 34, 19, 0.0, 1.0) : osa_sample_column(a != 0, 0.518606283111404, 2, 1, 118.1387346305022, 265.62691770481342);
		else if (op == 2) {
			Datum		state[3] = {Float8GetDatum(2.0), Float8GetDatum(2000000000.014), Float8GetDatum(0.0)};
			v = ((const double *) ARR_DATA_PTR(DatumGetArrayTypeP(DirectFunctionCall2(float8_accum, PointerGetDatum(sift_construct_float8_array(state, 3)), Float8GetDatum(1000000000.001)))))[2];
		}
		memcpy(out, &v, sizeof(v));
	} SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_col_scan_pg_cb(uint32 op, uint64 a, uint64 b, uint64 c, uint64 *out, SiftErrBuf *err) {
	SiftStatus	st;
	SIFT_HOST_TRY(err, st) {
		if (op == 1) {
			const IndexOptInfo *ix = (const IndexOptInfo *) (uintptr_t) a;
			int64		pos = -1;
			for (int k = 0; (AttrNumber) (int64) b > 0 && k < ix->nkeycolumns; k++)
				if (ix->indexkeys[k] == (AttrNumber) (int64) b)
					pos = k;
			out[0] = (uint64) pos;
		} else if (op == 2)
			out[0] = op_in_opfamily((Oid) c, ((const IndexOptInfo *) (uintptr_t) a)->opfamily[(int) b]) ? 1 : 0;
		else if (op == 3)
			out[0] = OidIsValid(get_opfamily_member(((const IndexOptInfo *) (uintptr_t) a)->opfamily[(int) b], (Oid) c, (Oid) c, BTEqualStrategyNumber)) ? 1 : 0;
		else if (op == 4)
			out[0] = get_commutator((Oid) a);
		else if (op == 5)
			out[0] = bms_is_member((int) c, pull_varnos((PlannerInfo *) (uintptr_t) a, (Node *) (uintptr_t) b)) ? 1 : 0;
		else if (op == 6)
			SIFT_OUT2(out, SIFT_U64_PTR(((const RowCompareExpr *) (uintptr_t) a)->largs), SIFT_U64_PTR(((const RowCompareExpr *) (uintptr_t) a)->opnos));
		else if (op == 7)
			SIFT_OUT3(out, ((const ScalarArrayOpExpr *) (uintptr_t) a)->useOr, ((const ScalarArrayOpExpr *) (uintptr_t) a)->opno, SIFT_U64_PTR(((const ScalarArrayOpExpr *) (uintptr_t) a)->args));
	} SIFT_HOST_CATCH();
	return st;
}
SiftHll *sift_host_approx_ensure_acc(AggGenAgg *ga, AggAcc *acc) {
	SiftHll    *h = MemoryContextAlloc(ga->cx->ecxt_per_tuple_memory, sizeof(SiftHll));
	sift_hll_init(h, ga->cx->ecxt_per_tuple_memory);
	acc->v0 = (uint64) PointerGetDatum(h);
	acc->n = AGGGEN_INIT;
	return h;
}
Oid sift_host_approx_arg0_typid(const AggGenAgg *ga) {
	return ga->col[ga->arg[0].col].typid;
}
void sift_cb_pipe_invoke_sink(const void *sink, void *arg, SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec) {
	((SiftAggBatchFn) sink)(arg, bs, keyvec, argvec);
}
static MemoryContext vexpr_batch_cxt(MemoryContext cxt, MemoryContext *bcxt) {
	if (*bcxt == NULL)
		*bcxt = AllocSetContextCreate(cxt, "sift vexpr batch", ALLOCSET_SMALL_SIZES);
	return *bcxt;
}

SiftStatus sift_cb_core_op(uint32 op, SiftCoreBArgs *a, SiftErrBuf *err) {
	SiftStatus	st;
	SIFT_HOST_TRY(err, st) {
		if (op == 1) {
			OwnedWrap  *w = MemoryContextAllocZero(a->p0, (Size) a->u0);
			w->rs = a->p1;
			w->own = sift_rs_own(a->p0, a->p1, (void (*)(void *)) a->p2);
			a->p3 = w;
		} else if (op == 2) {
#ifdef SIFT_TESTING
			a->p0 = &sift_du_stats;
#else
			a->p0 = NULL;
#endif
		} else if (op == 3)
			((void (*)(void *, uint64)) a->p0)(a->p1, a->u0);
		else if (op == 4)
			((void (*)(void *, uint32, uint64)) a->p0)(a->p1, (uint32) a->u0, a->u1);
		else if (op == 5)
			((SiftDictSeenEmit) a->p0)(a->p1, a->p2, (uint32) a->u0);
		else if (op == 6) {
			const SiftTournOps *ops = a->p0;
			if (a->u0 == 1)
				ops->expand(a->p1, a->p2, a->p3);
			else if (a->u0 == 2)
				ops->frontier_next(a->p1, a->p2, a->p3);
			else
				ops->scan(a->p1, a->p2, a->p3);
		} else if (op == 7) {
			if (a->u0 == 1)
				sift_phase_visit(sift_resource_id(agg_topn_frontier, tourn_page_frontier_visits, count));
			else if (a->u0 == 2)
				sift_phase_visit(sift_resource_id(agg_topn_execute, tourn_push_visits, count));
			else if (a->u0 == 3)
				sift_progress_value(sift_resource_id(agg_topn_f2_expand, frontier_tokens, tokens), a->u1);
			else if (a->u0 == 4)
				sift_phase_visit(sift_resource_id(agg_topn_winners, win_add_visits, count));
			else if (a->u0 == 5)
				sift_progress_value(sift_resource_id(agg_topn_f2_expand, winners_rows, rows), a->u1);
			else {
				sift_progress_value(sift_resource_id(agg_topn_f2_expand, frontier_tokens, tokens), a->u1);
				sift_progress_value(sift_resource_id(agg_topn_f2_expand, winners_rows, rows), a->u2);
				sift_progress_pass(SIFT_PHASE_agg_topn_f2_expand);
			}
		} else if (op == 8) {
			if (a->u1 == 1)
				a->b0 = sift_collate_is_c((Oid) a->u0);
			else
				a->p0 = get_collation_name((Oid) a->u0);
		} else if (op == 9) {
			if (a->b0)
				sift_gspill_put_bucket_ht(a->p0, (uint32) a->u0, a->p1);
			else
				sift_gspill_put_ht(a->p0, a->p1);
		} else if (op == 10) {
			if (a->u0 == 1)
				((const SiftRadixShape *) a->p0)->flush(a->p0, a->p1, a->p2, (SiftRecPut) a->p3, a->p4);
			else if (a->u0 == 2)
				((SiftRecPut) a->p0)(a->p1, a->u1, a->p2, (uint32) a->u2);
			else {
				SiftRecMerge *m = a->p0;
				RecActC    *act = a->p1;
				if (a->u0 == 3)
					m->shape->init(m->shape, act->slot, act->dst_ext);
				else if (a->u0 == 4)
					m->shape->merge(m->shape, act->slot, act->dst_ext, &act->src_slot, act->src_ext);
				else
					m->shape->merge_rec(m->shape, m, a->p2);
			}
		} else if (op == 11) {
			const Datum orig = (Datum) a->u0;
			struct varlena *v = PG_DETOAST_DATUM_PACKED(orig);
			int			len = (int) VARSIZE_ANY_EXHDR(v);
			if (a->b0)
				len = bpchartruelen(VARDATA_ANY(v), len);
			a->p0 = VARDATA_ANY(v);
			a->u0 = (uint64) len;
			a->p1 = (Pointer) v != DatumGetPointer(orig) ? v : NULL;
		} else if (op == 12) {
			if (a->b0) {
				bytea	   *w = DatumGetByteaP(DirectFunctionCall1(numeric_send, (Datum) a->u0));
				memset(VARDATA(w) + 6, 0, sizeof(uint16));
				a->p0 = w;
				a->p1 = VARDATA(w);
				a->u0 = (uint64) (VARSIZE(w) - VARHDRSZ);
			} else if (numeric_is_nan(DatumGetNumeric((Datum) a->u0)))
				a->i0 = 1;
			else if (numeric_is_inf(DatumGetNumeric((Datum) a->u0)))
				a->i0 = DatumGetBool(DirectFunctionCall2(numeric_lt, (Datum) a->u0, NumericGetDatum(int64_to_numeric(0)))) ? 3 : 2;
			else {
				a->i0 = 0;
				a->p0 = DatumGetCString(DirectFunctionCall1(numeric_out, (Datum) a->u0));
			}
		} else if (op == 13) {
			if (a->u0 == E_FOVF)
				float_overflow_error();
			else if (a->u0 == E_FUNF)
				float_underflow_error();
			else if (a->u0 == E_FDIV0)
				float_zero_divide_error();
			else
				sift_error_rethrow(a->p0);
		} else if (op == 14) {
			VexprExtReq *r = a->p0;
			const SiftVecOp *vop = r->op;
			if (r->act == 5)
				vx_ext_num_arith(vexpr_batch_cxt(r->cxt, r->batch_cxt), r->d, r->valid, r->src_a, r->src_b, (SiftVecOpCode) vop->op, r->chk, r->n, r->fail);
			else if (r->act == 6)
				vx_ext_cast_to_datum(vexpr_batch_cxt(r->cxt, r->batch_cxt), r->d, r->src_a, (SiftVecType) vop->type, vop->aux, r->chk, r->n);
			else if (r->act == 7)
				vx_ext_cmp_numeric(r->reg_a, r->reg_b, (SiftCmpOp) vop->aux, r->act_v, r->n, r->dst_v);
			else if (r->act == 8)
				vx_ext_cmp_str(r->reg_a, r->reg_b, vop->ext, (vop->flags & VOP_FLAG_CONST_B) != 0, (SiftCmpOp) vop->aux, vop->collid, r->act_v, r->n, r->dst_v);
			else
				vx_ext_op_run(vexpr_batch_cxt(r->cxt, r->batch_cxt), r->regs, r->own, r->valid_all, r->bufs, r->scratch, r->reg_bytes, vop, r->act_v, r->n, vop->op == VOP_STR_MATCH ? r->dst_v : NULL, vop->op == VOP_STR_MATCH ? r->dst_k : NULL, r->fail);
		} else if (op == 15) {
			if (a->b0)
				a->b0 = ((const AggGenAgg *) a->p0)->hyp;
			else {
				const Aggref *ar = a->p0;
				const bool	hyp = ar->aggkind == AGGKIND_HYPOTHETICAL;
				bool		ok = (ar->aggkind == AGGKIND_ORDERED_SET || hyp) && (hyp ? list_length(ar->aggorder) == list_length(ar->args) : (list_length(ar->aggorder) == 1 && list_length(ar->args) == 1));
				SIFT_LINEAR_WALK(ord_w, list_length(ar->aggorder));
				foreach_node(SortGroupClause, sc, ar->aggorder) {
					SIFT_WALK_STEP(ord_w);
					if (!OidIsValid(sc->sortop))
						ok = false;
				}
				a->b0 = ok;
			}
		} else if (op == 16) {
			if (a->u1 == 0)
				a->p0 = DatumGetUUIDP((Datum) a->u0)->data;
			else if (a->u1 == 1)
				a->d0 = sift_f4_datum_wide((Datum) a->u0);
			else
				a->i0 = sift_cpu.active;
		}
	} SIFT_HOST_CATCH();
	return st;
}

SiftStatus sift_cb_two_op(uint32 op, SiftCoreBArgs *a, SiftErrBuf *err) {
	SiftStatus	st;
	SIFT_HOST_TRY(err, st) {
		if (op == 1) {
			((SiftTwoExtPlan *) a->p2)->spine_hash = a->p1;
			((SiftTwoExtPlan *) a->p2)->arm_desc = ExecGetResultType((PlanState *) list_nth(((const TwoState *) a->p0)->arms, (int) a->i0));
		} else if (op == 2) {
			SiftAggState *ist = a->p0;
			const SiftTwoExtPlan *pl = a->p1;
			a->b0 = ist->star != NULL;
			a->p2 = ist->spec->ext;
			a->i0 = pl->dead_left_dim;
			a->b1 = OidIsValid(pl->dead_lookup.plan.lookup_relid);
		} else if (op == 3)
			a->b0 = agg_lookup_skip_unsafe(list_nth(((SiftAggState *) a->p0)->css.custom_ps, (int) a->i0), ((SiftAggState *) a->p0)->spec->ext->dim[(int) a->i0].probed, NULL);
		else if (op == 4) {
			SiftAggState *ist = a->p0;
			a->b0 = false;
			if (sift_agg_star_open_deferred(ist->star, ist->nsources, (int) a->i0) == SSO_SCAN) {
				ist->star_preopened = true;
				if (sift_agg_star_one_pass(ist->star) && ist->sources[0].ops->jsonb->two_lookup_distinct_ok(ist->star, a->p1)) {
					sift_agg_scope_route_bind_star(ist->spec, ist->sources, ist->nsources, ist->star, ist->css.ss.ps.state->es_snapshot, ist->css.ss.ps.state->es_query_cxt);
					a->b0 = true;
				}
			}
		} else if (op == 5) {
			SiftAggState *ist = a->p0;
			if (ist->star != NULL) {
				ist->star_preopened = false;
				sift_agg_star_close(ist->star);
			}
		} else if (op == 6)
			a->i0 = sift_two_partition_cohorts(a->p0, (int) (a->i0 >> 32), (int) (a->i0 & 0xFFFFFFFF), a->p1, a->p2, a->p3, a->b0, (int) (a->i1 >> 32), (int) (a->i1 & 0xFFFFFFFF), a->p4, (int *) (uintptr_t) a->u0);
		else if (op == 7) {
			const SiftAggState *ist = a->p0;
			const SiftAggExt *x = ist->spec->ext;
			a->b0 = ist->star != NULL;
			a->p1 = unconstify(SiftAggExt *, x);
			a->u0 = x != NULL ? (uint64) x->ndims : 0;
			a->b1 = ist->spec->route != NULL;
			a->u1 = (ist->spec->route != NULL && ist->spec->route->keys != NULL) ? 1 : 0;
			a->i0 = ist->spec->route != NULL ? ist->spec->route->dim : -1;
		} else if (op == 8)
			a->b0 = ((const SiftAggState *) a->p0)->spec->route != NULL && ((const SiftAggState *) a->p0)->sources[0].ops->jsonb->two_scope_level != NULL;
		else if (op == 9)
			a->b0 = ((SiftAggState *) a->p1)->sources[0].ops->jsonb->two_lookup_distinct_ok(((SiftAggState *) a->p0)->star, &((SiftTwoExtPlan *) a->p2)[(int) a->i0]);
		else if (op == 10)
			a->b0 = sift_agg_scope_routers_equal(&((SiftAggState *) a->p0)->sources[0], &((SiftAggState *) a->p1)->sources[0]);
		else if (op == 11) {
			SiftAggState *ist = a->p0;
			sift_agg_scope_route_clear_star(ist->spec, ist->sources, ist->nsources);
			if (!ist->star_preopened && ist->star != NULL) {
				ist->star_preopened = false;
				sift_agg_star_close(ist->star);
			}
		} else if (op == 12) {
			if (((TwoState *) a->p0)->fallback_reason == NULL)
				((TwoState *) a->p0)->fallback_reason = a->p1;
		} else if (op == 13) {
			TwoState   *ts = a->p0;
			PlanState  *arm = list_nth(ts->arms, (int) a->i0);
			const int	id_att = sift_two_arm_id_attno(ts, (int) a->i0);
			a->b0 = id_att > 0 && !sift_two_fold_arm_projection_raises(arm) && (a->p1 == NULL || sift_two_stream_can_add(a->p1, a->p2, arm, id_att, ts->gcx));
			if (a->b0) {
				a->p1 = lappend(a->p1, arm);
				a->p2 = lappend_int(a->p2, id_att);
			}
		} else if (op == 14) {
			a->b0 = list_length(a->p1) == (int) a->i0;
			if (a->b0) {
				SiftTwoCoverage *cov = MemoryContextAllocZero(((TwoState *) a->p0)->gcx, sizeof(*cov));
				cov->cx = ((TwoState *) a->p0)->gcx;
				cov->date_leaf = -1;
				a->p2 = cov;
			}
		} else if (op == 15) {
			CohortPrepReq *r = a->p0;
			TwoState   *ts = r->st;
			SiftAggSpec *ospec = r->disj ? sift_two_fold_outer_spec(ts->spec, &r->plans[r->arm], ts->ndims == 1 && ts->dim_kind[0] == TWO_DIM_SPINE_LEFT, ts->gcx) : ts->spec;
			TwoFold    *afold;
			MemoryContext icx;
			if (r->hash != NULL) {
				r->plans[r->arm].spine_hash = r->hash;
				r->plans[r->arm].arm_desc = ExecGetResultType((PlanState *) list_nth(ts->arms, r->arm));
			}
			if (r->disj)
				afold = sift_two_fold_new(ospec, ts->inputs, ts->fold_cx, ts->gcx, ts->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor);
			else {
				if (r->fold == NULL)
					r->fold = sift_two_open_fold(ts);
				if (r->cohort_stream_ok && r->plans[r->arm].base.rewrite_dist_id != 0)
					sift_two_fold_add_dist_pieces(r->fold, r->plans[r->arm].base.rewrite_dist_id);
				else if (r->has_pair && (r->arm == r->pair_a0 || r->arm == r->pair_a1))
					sift_two_fold_add_dist_pieces(r->fold, r->plans[r->pair_a0].base.rewrite_dist_id | r->plans[r->pair_a1].base.rewrite_dist_id);
				afold = r->fold;
			}
			icx = sift_mem_allocset_create(ts->gcx, "sift agg two shared inner");
			r->sarms[r->idx] = (SiftTwoSharedArm) {.outer_spec = ospec, .outer_group = sift_two_fold_group(afold), .plan = &r->plans[r->arm].base, .inner_spec = r->ist_a->sources[0].spec, .inner_group = sift_agg_group_new(r->ist_a->sources[0].spec, icx, r->css_a->ss.ss_ScanTupleSlot->tts_tupleDescriptor), .stats = &r->ist_a->stats, .star = r->share_star ? r->ist0->star : r->ist_a->star, .cov = r->cov, .allow_bail = r->fold_was_null, .allow_partial = r->cohort_stream_ok};
			a->p0 = afold;
			a->p1 = icx;
			a->u0 = r->ist_a->stats.grans_preagg;
		} else if (op == 16) {
			SiftAggState *ist0 = a->p1;
			SiftAggScanSrc *src0 = &ist0->sources[0];
			ScanKey		keys = src0->keys;
			int			nkeys = src0->nkeys;
			if (ist0->star != NULL && src0->index != NULL)
				keys = sift_agg_star_scan_keys(ist0->star, src0->index, src0->keys, 0, src0->ops->zone->in_keys_max, &nkeys);
			a->b0 = src0->ops->jsonb->unnest_two_level_multi(a->p0, (int) a->i0, src0->heap, src0->index, keys, nkeys, ((EState *) a->p2)->es_snapshot, src0->router);
		} else if (op == 17 || op == 21) {
			CohortFinReq *r = a->p0;
			a->u0 = 0;
			a->i0 = 0;
			if (r->handled) {
				a->u0 = r->ist_a->stats.grans_preagg - r->grans0;
				a->i0 = r->ist_a->stats.derived_preagg_used;
				if (op == 17 && r->needs_stream) {
					r->stream_arms = lappend(r->stream_arms, list_nth(r->cohort_arms, r->idx));
					r->stream_ids = lappend_int(r->stream_ids, list_nth_int(r->cohort_ids, r->idx));
				} else {
					if (r->has_l0 || (op == 21 && r->used_fallback))
						sift_two_drain_inner_group(r->st, r->sub_a, r->css_a, r->sarms[r->idx].inner_group, r->hash, r->afold);
					sift_agg_fuse_detach(&r->ist_a->arm);
					if (op == 21) {
						r->st->preagg_grans += a->u0;
						r->st->stored_preagg_arms += (int) a->i0;
						if (r->disj)
							sift_two_commit_arm_fold(r->st, r->afold);
					}
				}
			} else if (op == 21 && r->disj)
				sift_agg_group_free(sift_two_fold_group(r->afold));
			sift_two_note_inner_group(r->st, r->sarms[r->idx].inner_group);
			sift_agg_group_free(r->sarms[r->idx].inner_group);
			MemoryContextDelete(r->icx);
		} else if (op == 19) {
			TwoState   *ts = a->p0;
			a->p0 = sift_two_stream_cov(ts->spec, ts->inputs, a->p1, a->p2, a->p3 != NULL ? linitial(ts->dims) : NIL, NULL, ts->fold_cx, ts->hash_cx, ts->gcx, ts->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor, a->p3, a->p4, (SiftTwoCoverage *) (uintptr_t) a->u0, &ts->streamed);
		} else if (op == 20)
			a->p0 = sift_two_drop_fold(a->p0);
		else if (op == 22) {
			sift_two_commit_arm_fold(a->p0, a->p1);
			((TwoState *) a->p0)->group = NULL;
		} else if (op == 29) {
			((TwoState *) a->p0)->preagg_grans += a->u0;
			((TwoState *) a->p0)->stored_preagg_arms += (int) a->i0;
		} else if (op == 30)
			a->p1 = &((SiftTwoExtPlan *) a->p0)[(int) a->i0];
		else if (op == 31) {
			const bool	is_d = bms_is_member((int) a->i0, ((const TwoState *) a->p0)->disjoint_arms);
			a->b0 = !a->b0 && is_d;
			a->u0 = is_d ? 1 : 0;
			a->b1 = bms_is_member((int) a->i0, ((const TwoState *) a->p0)->stored_arms);
		}
	} SIFT_HOST_CATCH();
	return st;
}

SiftStatus sift_cb_explain_op(uint32 op, SiftCoreBArgs *a, SiftErrBuf *err) {
	SiftStatus	st;
	SIFT_HOST_TRY(err, st) {
		if (op == 1)
			ExplainPropertyText(a->p1, a->p2, a->p0);
		else if (op == 2)
			ExplainPropertyInteger(a->p1, NULL, a->i0, a->p0);
		else if (op == 3)
			ExplainPropertyUInteger(a->p1, NULL, a->u0, a->p0);
		else if (op == 4)
			a->p0 = lappend(a->p0, pstrdup(a->p1));
		else if (op == 5)
			ExplainPropertyList(a->p1, a->p2, a->p0);
		else if (op == 6) {
			SiftAggState *as = a->p0;
			ExplainState *es = a->p1;
			SiftAggParSummary ps = {0};
			if (es->analyze && as->par != NULL)
				sift_agg_par_node_summary(as->par, &ps);
			*(ExplainStateSnap *) a->p2 = (ExplainStateSnap) {as->spec, &as->stats, as->fallback, as->par, as->rows, as->topk, as->group, as->order, as->star, as->exec_budget != NULL ? as->exec_budget->total : 0, as->exec_budget != NULL ? as->exec_budget->peak_total : 0, as->exec_budget != NULL ? as->exec_budget->comp_peak : NULL, as->nsources > 0 ? RelationGetDescr(as->sources[0].index != NULL ? as->sources[0].index : as->sources[0].heap) : NULL, as->nsources > 0 ? as->sources[0].spec : NULL, as->nsources, as->eflags, as->star_passes, as->star_shared, as->star_multipass, es->analyze, es->verbose, ps.ran, ps.heap_reread_rows, ps.topk_dropped};
		} else if (op == 7) {
			SiftAggState *as = a->p0;
			sift_agg_explain_index(a->p1, sift_agg_spec_part_oid(as->spec, 0), sift_agg_spec_part_is_table(as->spec, 0));
			if (as->nsources > 0)
				sift_agg_explain_reads(as->sources[0].spec, as->sources[0].heap, as->sources[0].index, a->p1);
			if (as->spec->rows)
				sift_agg_rows_explain(a->p1, as->spec);
		} else if (op == 8) {
			SiftAggState *as = a->p0;
			sift_agg_explain_group_keys(&as->css, a->p1, sift_agg_spec_of_source(as->spec, 0), a->p2);
			sift_agg_explain_sets(as->spec, a->p2);
			if (as->spec->topk > 0)
				sift_agg_explain_topn_groups(as->spec, a->p2);
			sift_agg_explain_pushed_aggs(&as->css, a->p1, a->p2);
			if (((ExplainState *) a->p2)->verbose && !a->b0)
				sift_agg_explain_rows_counted(as->spec, a->p2);
		} else if (op == 9) {
			SiftAggState *as = a->p0;
			sift_agg_fuse_explain(&as->arm, a->p1);
			sift_agg_explain_groups(as->spec, as->order, a->u0, a->p1);
			sift_agg_explain_dist_sweep(&as->stats, a->p1);
			if (as->spec->ext != NULL && as->spec->ext->ndims > 0) {
				if (((ExplainState *) a->p1)->verbose)
					ExplainPropertyInteger("Lookup Relation Count", NULL, as->spec->ext->ndims, a->p1);
				sift_agg_explain_lookup_joins(&as->css, as->spec->ext, as->par != NULL ? sift_agg_par_node_lookup_rows(as->par) : 0, a->p1);
			}
		} else if (op == 10) {
			if (a->p2 != NULL)
				sift_agg_found_explain(a->p2, a->p1);
			sift_agg_gpu_explain(&((SiftAggState *) a->p0)->gpu, a->p1);
		} else if (op == 11)
			sift_agg_explain(a->p1, a->p2, a->p3, 0, 0);
		else if (op == 12) {
			if (a->b0)
				a->p0 = strVal((String *) a->p0);
			else {
				const SiftAggSpec *sp = a->p0;
				const SiftAggCol c = sift_agg_member_col(sp, sift_agg_member_vatt((int) a->i0, false));
				a->p0 = NameStr(TupleDescAttr((TupleDesc) a->p1, c.attno - 1)->attname);
				a->p1 = sift_agg_member_path(sp, (int) a->i0);
				a->p2 = format_type_be(c.typid);
			}
		} else if (op == 13)
			a->p1 = NameStr(TupleDescAttr((TupleDesc) a->p0, (int) a->i0)->attname);
		else if (op == 14)
			a->p0 = get_rel_name((Oid) a->u0);
		else if (op == 15)
			sift_agg_topn_explain_fetches(a->p0, a->u0);
		else if (op == 16)
			sift_agg_par_node_explain(((SiftAggState *) a->p0)->par, a->p2);
	} SIFT_HOST_CATCH();
	return st;
}

