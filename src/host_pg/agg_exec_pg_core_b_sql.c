/*
 * host_pg/agg_exec_pg_core_b_sql.c - thin SIFT_HOST_TRY PG leaf primitives
 * for SQL/stream dispatchers, PG_FUNCTION_INFO_V1 trampolines, and stream CustomScanMethods.
 */
/* check-memory: allow-allocs statement-scoped leaf primitives only */
#include "host_pg/agg_exec_core_b.h"
#include "storage/proc.h"
#include "utils/typcache.h"

int64		sift_stat_v[SIFT_STAT_COUNT];
static SharedStats *shared_stats;
static bool stats_unavail;
static char stats_unavail_why[256];
static const char *const stat_name[] = {
#define SIFT_STAT_NAME(id, name, text) name,
	SIFT_STATS(SIFT_STAT_NAME)
#undef SIFT_STAT_NAME
};
static void stats_init(SIFT_DSM_INIT_ARGS) {
	memset(ptr, 0, sizeof(SharedStats));
}
static SharedStats *stats_table(void) {
	if (shared_stats == NULL && !stats_unavail && (shared_stats = sift_dsm_try("sift_stats_3", sizeof(SharedStats), stats_init)) == NULL) {
		stats_unavail = true;
		strlcpy(stats_unavail_why, sift_dsm_why(), sizeof(stats_unavail_why));
	}
	return shared_stats;
}
static int64 shard_sum(SharedStats *t, int kind, int idx) {
	uint64		sum = 0;
	for (int s = 0; s < 32; s++)
		sum += pg_atomic_read_u64(kind == 0 ? &t->shard[s].stat[idx] : kind == 1 ? &t->shard[s].refused[idx] : &t->shard[s].limit[idx]);
	return (int64) sum;
}

SiftStatus sift_cb_sql_stream_op(uint32 op, SiftCoreBArgs *a, SiftErrBuf *err) {
	SiftStatus	st;
	SIFT_HOST_TRY(err, st) {
		if (op == 1) {
			SharedStats *t = stats_table();
			if (t != NULL)
				pg_atomic_fetch_add_u64(&t->shard[MyProcNumber & 31].stat[(int) a->i0], a->i1);
		} else if (op == 2) {
			SharedStats *t = stats_table();
			if (t != NULL) {
				pg_atomic_fetch_add_u64(&t->shard[MyProcNumber & 31].refused[(int) a->i0], 1);
				if (a->i1 >= 0)
					pg_atomic_fetch_add_u64(&t->shard[MyProcNumber & 31].limit[(int) a->i1], 1);
			}
		} else if (op == 3)
			memset(sift_stat_v, 0, sizeof(sift_stat_v));
		else if (op == 4) {
			SharedStats *t = a->b0 ? NULL : stats_table();
			bool		priv_ok = a->b0 || has_privs_of_role(GetUserId(), ROLE_PG_READ_ALL_STATS);
			if (priv_ok && (a->b0 || t != NULL))
				InitMaterializedSRF(a->p0, 0);
			a->b0 = priv_ok;
			a->p0 = t;
			a->p1 = stats_unavail_why;
			a->i0 = SIFT_STAT_COUNT;
			a->i1 = AGG_REFUSE_COUNT;
			a->u0 = SIFT_LIM_COUNT;
		} else if (op == 5) {
			a->p1 = unconstify(char *, stat_name[(int) a->i0]);
			a->i1 = a->b0 ? sift_stat_v[(int) a->i0] : shard_sum(a->p0, 0, (int) a->i0);
		} else if (op == 6)
			a->i1 = shard_sum(a->p0, 1, (int) a->i0);
		else if (op == 7) {
			a->p1 = unconstify(char *, sift_agg_limit_name((int) a->i0));
			a->i1 = a->b0 ? 0 : shard_sum(a->p0, 2, (int) a->i0);
		} else if (op == 8) {
			ReturnSetInfo *rsi = (ReturnSetInfo *) ((FunctionCallInfo) a->p0)->resultinfo;
			Datum		v[2] = {CStringGetTextDatum(a->p1), Int64GetDatum(a->i0)};
			bool		n[2] = {false, false};
			tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, n);
		} else if (op == 9)
			InitMaterializedSRF(a->p0, 0);
		else if (op == 10) {
			if (get_rel_name((Oid) a->u0) != NULL && get_rel_name((Oid) a->u1) != NULL && pg_class_aclcheck((Oid) a->u1, GetUserId(), ACL_MAINTAIN) == ACLCHECK_OK) {
				ReturnSetInfo *rsi = (ReturnSetInfo *) ((FunctionCallInfo) a->p0)->resultinfo;
				Datum		v[5] = {ObjectIdGetDatum((Oid) a->u1), CStringGetTextDatum(a->p1), Int64GetDatum(a->i0), Int64GetDatum(a->i1), CStringGetTextDatum(a->p2)};
				bool		n[5] = {false};
				tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, n);
			}
		} else if (op == 11) {
			ReturnSetInfo *rsi = (ReturnSetInfo *) ((FunctionCallInfo) a->p0)->resultinfo;
			Datum		v[5] = {ObjectIdGetDatum((Oid) a->u0), CStringGetTextDatum(a->p1), BoolGetDatum(a->b0), Int64GetDatum(a->i0), Int64GetDatum(a->i1)};
			bool		n[5] = {false};
			tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, n);
		} else if (op == 12) {
			MemoryContext aggcxt = NULL;
			a->b0 = AggCheckCallContext(a->p0, &aggcxt);
			a->p1 = aggcxt;
		} else if (op == 13) {
			FunctionCallInfo fcinfo = a->p0;
			ApproxHash *ah = fcinfo->flinfo->fn_extra;
			if (a->b0) {
				ah = MemoryContextAllocZero(fcinfo->flinfo->fn_mcxt, sizeof(ApproxHash));
				ah->kind = (int) a->i0;
				ah->collid = (Oid) a->u1;
				if (ah->kind == 0) {
					TypeCacheEntry *tc = lookup_type_cache((Oid) a->u0, TYPECACHE_HASH_EXTENDED_PROC_FINFO);
					if (!OidIsValid(tc->hash_extended_proc)) {
						a->b0 = false;
						a->p2 = format_type_be((Oid) a->u0);
					} else
						fmgr_info_copy(&ah->fn, &tc->hash_extended_proc_finfo, fcinfo->flinfo->fn_mcxt);
				}
				if (a->b0) {
					fcinfo->flinfo->fn_extra = ah;
					a->p1 = ah;
				}
			} else if (ah == NULL) {
				Oid			collid = PG_GET_COLLATION();
				a->b0 = true;
				a->u0 = get_fn_expr_argtype(fcinfo->flinfo, 1);
				a->u1 = collid;
				a->b1 = !OidIsValid(collid) || get_collation_isdeterministic(collid);
			} else {
				a->b0 = false;
				a->i0 = ah->kind;
				a->p1 = ah;
			}
		} else if (op == 14)
			a->u0 = DatumGetUInt64(FunctionCall2Coll(&((ApproxHash *) a->p0)->fn, ((ApproxHash *) a->p0)->collid, (Datum) a->u0, UInt64GetDatum(0)));
		else if (op == 15) {
			text	   *t = DatumGetTextPP((Datum) a->u0);
			a->p0 = VARDATA_ANY(t);
			a->u0 = VARSIZE_ANY_EXHDR(t);
		} else if (op == 16)
			a->p0 = DatumGetUUIDP((Datum) a->u0)->data;
		else if (op == 17) {
			FunctionCallInfo fcinfo = a->p0;
			StringInfoData out;
			initStringInfo(&out);
			(void) sift_hll_encode((SiftHll *) PG_GETARG_POINTER(0), &out);
			a->u0 = PointerGetDatum(cstring_to_text_with_len(out.data, out.len));
		} else if (op == 18) {
			FunctionCallInfo fcinfo = a->p0;
			bytea	   *b = PG_GETARG_BYTEA_PP(0);
			a->p1 = VARDATA_ANY(b);
			a->u0 = VARSIZE_ANY_EXHDR(b);
		} else if (op == 20) {
			const Aggref *ref = list_nth_node(Aggref, a->p0, (int) a->i0);
			HeapTuple	tup = SearchSysCache1(AGGFNOID, ObjectIdGetDatum(ref->aggfnoid));
			FmgrInfo	fi;
			SIFT_INVARIANT(HeapTupleIsValid(tup), "cache lookup failed for aggregate %u", ref->aggfnoid);
			fmgr_info(((Form_pg_aggregate) GETSTRUCT(tup))->aggtransfn, &fi);
			ReleaseSysCache(tup);
			a->i0 = list_length(ref->args);
			a->u0 = (uint64) (ref->aggdistinct != NIL) | ((uint64) (ref->aggorder != NIL) << 1) | ((uint64) (list_length(ref->args) == 1 && IsA(linitial_node(TargetEntry, ref->args)->expr, Var)) << 2) | ((uint64) (!OidIsValid(ref->inputcollid) || get_collation_isdeterministic(ref->inputcollid)) << 3) | ((uint64) (fi.fn_addr == sift_approx_trans) << 4);
		} else if (op == 21) {
			const AggGenAgg *ga = a->p0;
			const Oid	collid = ga->ref->inputcollid;
			a->i0 = ga->nargs;
			a->u0 = ga->nargs == 1 ? ga->col[ga->arg[0].col].typid : InvalidOid;
			a->u1 = (uint64) (ga->transfn.fn_addr == sift_approx_trans) | ((uint64) ga->sorted << 1) | ((uint64) (ga->nargs == 1 && ga->arg[0].varies) << 2) | ((uint64) (ga->nargs == 1 && ga->arg[0].expr != NULL) << 3) | ((uint64) (!OidIsValid(collid) || get_collation_isdeterministic(collid)) << 4);
		} else if (op == 22) {
			FunctionCallInfo fcinfo = a->p0;
			a->b0 = PG_ARGISNULL((int) a->i0);
			a->u0 = a->b0 ? 0 : (uint64) PG_GETARG_DATUM((int) a->i0);
		} else if (op == 50) {
			if (a->u0 == 1) {
				SortGroupClause *sgc = a->p1;
				bool		desc = false;
				a->p0 = get_sortgroupclause_expr(sgc, ((PlannerInfo *) a->p0)->parse->targetList);
				a->u0 = get_equality_op_for_ordering_op(sgc->sortop, &desc);
				a->b0 = desc;
				a->b1 = sgc->nulls_first;
			} else if (a->u0 == 2) {
				PlannerInfo *root = a->p0;
				const Query *q = root->parse;
				a->b0 = sift_enable_agg && !q->hasTargetSRFs && q->groupingSets == NIL && root->processed_groupClause != NIL && q->hasAggs;
				a->p0 = root->processed_groupClause;
			} else if (a->u0 == 3) {
				bool		ok = true;
				const List *paths = ((RelOptInfo *) a->p1)->pathlist;
				SIFT_LINEAR_WALK(path_w, list_length(paths));
				foreach_ptr(Path, path, paths) {
					SIFT_WALK_STEP(path_w);
					if (IsA(path, CustomPath) && ((const CustomPath *) path)->methods == &sift_agg_group_path_methods && ((const CustomPath *) path)->custom_private != NIL) {
						SiftAggSpec *sp = sift_agg_spec_unpack(linitial(((const CustomPath *) path)->custom_private), NULL);
						const bool	hp = OidIsValid(sp->derived_preagg);
						sift_agg_spec_free(sp);
						if (hp)
							ok = false;
					}
				}
				a->b0 = ok;
				if (ok)
					sift_agg_stage_target(a->p0, (UpperRelationKind) a->i0, a->p1);
			} else if (a->u0 == 4) {
				int			nsrc = 0;
				a->p0 = sift_agg_rel_sources_alloc(a->p0, a->p1, &nsrc);
				a->i0 = nsrc;
			} else {
				const List *idxs = ((RelOptInfo *) a->p0)->indexlist;
				SIFT_LINEAR_WALK(ix_w, list_length(idxs));
				a->b0 = false;
				foreach_node(IndexOptInfo, ix, idxs) {
					SIFT_WALK_STEP(ix_w);
					if (sift_agg_rel_owned(ix->indexoid, false))
						a->b0 = true;
				}
			}
		} else if (op == 53) {
			const FuncExpr *f = a->p1;
			const char *name;
			int			slot = -1;
			a->i0 = 0;
			if (IsA(a->p1, FuncExpr) && get_func_namespace(f->funcid) == PG_CATALOG_NAMESPACE && (name = get_func_name(f->funcid)) != NULL) {
				if (strcmp(name, "date_bin") == 0 && list_length(f->args) == 3 && IsA(lsecond(f->args), Var) && IsA(linitial(f->args), Const) && IsA(lthird(f->args), Const) && (slot = sift_agg_input_add_var(a->p0, lsecond(f->args))) >= 0) {
					const Const *sd = linitial(f->args), *og = lthird(f->args);
					const Var  *v = lsecond(f->args);
					const Interval *iv = sd->constisnull ? NULL : DatumGetIntervalP(sd->constvalue);
					a->i0 = 1;
					a->i1 = slot;
					a->b0 = sd->constisnull;
					a->b1 = og->constisnull;
					a->u0 = iv != NULL ? (uint64) iv->time : 0;
					a->u1 = iv != NULL ? (((uint64) (uint32) iv->day << 32) | (uint32) iv->month) : 0;
					a->u2 = og->constisnull ? 0 : (uint64) DatumGetInt64(og->constvalue);
					a->p2 = ((v->vartype == TIMESTAMPOID || v->vartype == TIMESTAMPTZOID) && og->consttype == v->vartype) ? (void *) 1 : NULL;
				} else if (strcmp(name, "date_trunc") == 0 && list_length(f->args) == 2 && IsA(linitial(f->args), Const) && IsA(lsecond(f->args), Var) && !((const Const *) linitial(f->args))->constisnull && ((const Var *) lsecond(f->args))->vartype == TIMESTAMPOID && (slot = sift_agg_input_add_var(a->p0, lsecond(f->args))) >= 0) {
					a->i0 = 2;
					a->i1 = slot;
					a->p2 = TextDatumGetCString(((const Const *) linitial(f->args))->constvalue);
				}
			}
		} else if (op == 54) {
			if (a->u0 == 1) {
				a->b0 = IsA(a->p1, Var);
				a->i0 = a->b0 ? sift_agg_input_add_var(a->p0, a->p1) : -1;
			} else {
				const Aggref *ar = a->p0;
				SiftAggInput *in = a->p1;
				const char *name = get_func_name(ar->aggfnoid);
				a->b0 = name != NULL && get_func_namespace(ar->aggfnoid) == PG_CATALOG_NAMESPACE && ar->aggorder == NIL && ar->aggdistinct == NIL && ar->aggkind == AGGKIND_NORMAL && !ar->aggvariadic && ar->agglevelsup == 0;
				a->p0 = unconstify(char *, name);
				a->b1 = ar->aggstar;
				a->u0 = ar->aggtype;
				a->i0 = list_length(ar->args);
				a->p1 = ar->aggfilter;
				a->i1 = (a->b0 && !ar->aggstar && a->i0 == 1 && IsA(((TargetEntry *) linitial(ar->args))->expr, Var)) ? sift_agg_input_add_var(in, (Var *) ((TargetEntry *) linitial(ar->args))->expr) : -1;
			}
		} else if (op == 55) {
			const bool	is_tbl = a->b0;
				RelOptInfo *rel = a->p0, *out = a->p1;
				GroupPathExtraData *extra = a->p2;
				List	   *keys = a->p3, *aggs = NIL, *scan_tlist = NIL, *quals = NIL;
				List	   *having = extra->havingQual != NULL ? sift_agg_scan_tlist(list_make1(extra->havingQual), rel->relid, T_Aggref) : NIL;
				bool		ok = true;
				SIFT_LINEAR_WALK(out_w, list_length(out->reltarget->exprs));
				foreach_ptr(Expr, e, out->reltarget->exprs) {
					bool		seen = false;
					SIFT_LINEAR_WALK(te_w, list_length(scan_tlist));
					SIFT_WALK_STEP(out_w);
					if (!IsA(e, Aggref) && !list_member(keys, e))
						ok = false;
					foreach_node(TargetEntry, te, scan_tlist) {
						SIFT_WALK_STEP(te_w);
						if (equal(te->expr, e))
							seen = true;
					}
					if (ok && !seen)
						sift_agg_tlist_add(&scan_tlist, e, NULL, false);
				}
				SIFT_LINEAR_WALK(hav_w, list_length(having));
				foreach_node(TargetEntry, te, having) {
					bool		seen = false;
					SIFT_LINEAR_WALK(cur_w, list_length(scan_tlist));
					SIFT_WALK_STEP(hav_w);
					if (!IsA(te->expr, Aggref) && !list_member(keys, te->expr))
						ok = false;
					foreach_node(TargetEntry, cur, scan_tlist) {
						SIFT_WALK_STEP(cur_w);
						if (equal(cur->expr, te->expr))
							seen = true;
					}
					if (ok && !seen)
						sift_agg_tlist_add(&scan_tlist, te->expr, NULL, false);
				}
				SIFT_LINEAR_WALK(agg_w, list_length(scan_tlist));
				foreach_node(TargetEntry, te, scan_tlist) {
					SIFT_WALK_STEP(agg_w);
					if (IsA(te->expr, Aggref))
						aggs = lappend(aggs, te->expr);
				}
				SIFT_LINEAR_WALK(ri_w, list_length(rel->baserestrictinfo));
				foreach_node(RestrictInfo, ri, rel->baserestrictinfo) {
					SIFT_WALK_STEP(ri_w);
					if (ri->pseudoconstant)
						ok = false;
					quals = lappend(quals, ri->clause);
				}
				a->b0 = ok && aggs != NIL;
				if (a->b0) {
					a->p0 = lappend(list_make5(list_make3_int((int) a->u0, (int) rel->relid, is_tbl), scan_tlist, keys, aggs, (List *) extra->havingQual), quals);
					a->p1 = quals;
					a->p2 = scan_tlist;
				}
		} else if (op == 57) {
			double		groups;
			Path	   *path;
			memcpy(&groups, &a->u0, sizeof(groups));
			path = sift_agg_make_path(a->p1, &sift_agg_stream_path_methods, a->d0, a->d1, groups, ((PlannerInfo *) a->p0)->group_pathkeys, a->p2, NIL);
			path->parallel_safe = a->b1;
			add_path(a->p1, path);
		} else if (op == 56) {
				PlannerInfo *root = a->p0;
				RelOptInfo *rel = a->p1;
				const SiftAggRelSource *src = a->p2;
				SiftAggStreamSpec *sp = a->p3;
				List	   *quals = (List *) (uintptr_t) a->u0, *scan_tlist = (List *) (uintptr_t) a->u1;
				GroupPathExtraData *extra = (GroupPathExtraData *) (uintptr_t) a->i1;
				double	   *c = (double *) (uintptr_t) a->u2;
				SiftAggVexpr probe, *filters = palloc_array(SiftAggVexpr, sp->nfilters);
				bool		ok = true;
				for (int i = 0; i < sp->nfilters && ok; i++)
					ok = sift_agg_vexpr_compile(CurrentMemoryContext, sp->filter[i], sp->rti, NULL, a->p4, &filters[i]);
				ok = ok && sift_agg_vexpr_quals(CurrentMemoryContext, quals, rel->relid, NULL, a->p4, &probe);
				a->b0 = ok;
				if (ok) {
					uint64		ku;
					List	   *keys;
					Node	   *exprs = (Node *) list_make3(quals, extra->havingQual, scan_tlist);
					memcpy(&ku, &a->d0, sizeof(ku));
					keys = (List *) (uintptr_t) ku;
					c[3] = sift_agg_card_groups(root, rel, src->ix, (const SiftCardStatsView *) (uintptr_t) a->i0, keys, rel->rows);
					if (c[3] < 0)
						c[3] = estimate_num_groups(root, keys, rel->rows, NULL, NULL);
					sift_agg_source_scan_price(root, rel, src, 0, &c[0], &c[1]);
					c[2] = sift_agg_open_cost(root, rel, &(SiftAggSpec) {.is_table = src->is_table, .vqual = quals}, src->reloid, src->is_table);
					c[4] = cpu_operator_cost;
					c[5] = cpu_tuple_cost;
					a->b1 = root->glob->parallelModeOK && rel->consider_parallel && !agg_query_has_rls(root) && is_parallel_safe(root, exprs) && !agg_node_has_exec_param(exprs);
					a->d0 = sift_agg_exact_float ? 1.0 : 0.0;
				}
		} else if (op == 58) {
			CustomPath *best = a->p1;
			const List *priv = best->custom_private;
			Plan	   *plan = sift_agg_plan_scan(a->p0, best, a->p2, &sift_agg_stream_plan_methods, (Oid) linitial_int(linitial(priv)), (Node *) list_make3(list_nth(priv, 2), list_nth(priv, 3), list_nth(priv, 5)));
			sift_agg_arm_used(((PlannerInfo *) a->p0)->query_level, SIFT_AGG_ARM_SINGLE);
			plan->qual = list_nth(priv, 4);
			a->p0 = plan;
		} else if (op == 59) {
			if (a->u0 == 0)
				a->p1 = ((RsCScanState *) a->p0)->rs;
			else if (a->u0 == 1) {
				RsCScanState *cs = a->p0;
				a->p0 = ((EState *) a->p1)->es_query_cxt;
				a->p1 = ((const CustomScan *) cs->css.ss.ps.plan)->custom_private;
			} else if (a->u0 == 2) {
				((RsCScanState *) a->p0)->rs = a->p1;
				sift_agg_fifo_open(a->p2, a->p3);
			} else if (a->u0 == 3) {
				EState	   *estate = ((RsCScanState *) a->p0)->css.ss.ps.state;
				Relation	source = sift_agg_source_open((Oid) a->u1, a->b0, AccessShareLock, a->p1);
				MemoryContext cx = sift_mem_allocset_create(estate->es_query_cxt, "sift agg run");
				sift_agg_source_enter(source, a->b0, estate->es_snapshot);
				sift_agg_source_close(source, a->b0, NoLock);
				a->p2 = MemoryContextSwitchTo(cx);
				a->p0 = cx;
				a->p1 = estate;
			} else if (a->u0 == 4) {
				MemoryContext cx = a->p0;
				EState	   *estate = a->p1;
				SiftAggStreamSpec *sp = a->p2;
				SiftAggVexpr quals, *filters = palloc_array(SiftAggVexpr, sp->nfilters);
				for (int i = 0; i < sp->nfilters; i++)
					SIFT_INVARIANT(sift_agg_vexpr_compile(cx, sp->filter[i], sp->rti, estate->es_param_list_info, a->p3, &filters[i]), "the stream of groups of relation %u is not compiled", sp->indexoid);
				SIFT_INVARIANT(sift_agg_vexpr_quals(cx, a->p4, sp->rti, estate->es_param_list_info, a->p3, &quals), "the stream of groups of relation %u is not compiled", sp->indexoid);
				MemoryContextSwitchTo((MemoryContext) (uintptr_t) a->u1);
				a->p0 = sift_agg_rel_open(estate, a->p3, a->p4 == NULL ? NULL : &quals, true);
				a->p1 = filters;
				MemoryContextSwitchTo(cx);
			} else if (a->u0 == 5) {
				const TargetEntry *te = a->p0;
				a->p0 = te->expr;
				a->b0 = IsA(te->expr, Aggref);
			} else {
				sift_stream_init(a->p0, (int) a->i0, (int) a->i1, false, false, 0, SIFT_STREAM_NO_LIMIT, (void (*)(void *, const SiftStreamGroup *)) a->p1, NULL, a->p3);
				sift_stream_add_source(a->p0, (SiftStreamNext) a->p2, a->p4);
				MemoryContextSwitchTo((MemoryContext) (uintptr_t) a->u1);
			}
		} else if (op == 60) {
			if (!a->b0)
				a->p0 = sift_agg_fifo_get(a->p1, ((RsCScanState *) a->p0)->css.ss.ss_ScanTupleSlot);
			else
				a->b0 = sift_stream_step(a->p0);
		} else if (op == 61) {
			if (a->u0 == 1)
				((SiftAggSource *) a->p0)->close(a->p0);
			else if (a->u0 == 2)
				sift_agg_fifo_close(a->p1);
			else if (a->u0 == 3) {
				sift_agg_fifo_clear(a->p1);
				sift_cscan_rescan(a->p0);
			} else {
				sift_agg_explain_index(a->p1, (Oid) linitial_int(linitial(a->p0)), list_nth_int(linitial(a->p0), 2));
				sift_agg_explain_stream_keys(linitial(a->p0), list_nth(a->p0, 2), a->p1);
				if (a->b0)
					sift_agg_explain_count(a->p1, "Groups", (int64) a->u1);
			}
		} else if (op == 62) {
			if (a->u0 == 1)
				a->b0 = ((SiftAggSource *) a->p0)->next(a->p0, a->p1);
			else if (a->u0 == 2)
				sift_datebin_raise((SiftDateBinStatus) a->u1);
			else
				sift_agg_vexpr_filter(a->p0, &((const SiftAggVexpr *) a->p1)[(int) a->i0], a->p2, a->p3);
		} else if (op == 63) {
			if (a->u0 == 1)
				a->p0 = MemoryContextSwitchTo(a->p0);
			else if (a->u0 == 2) {
				MemoryContextSwitchTo(a->p1);
				if (a->b0)
					sift_agg_fifo_put(a->p2, ((RsCScanState *) a->p0)->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor, a->p3, a->p4);
			} else if (a->u0 == 3)
				a->u0 = (uint64) sift_agg_numeric_from_i128((SiftI128) {.lo = a->u1, .hi = a->i0}, (int) a->i1);
			else if (a->u0 == 4)
				a->u0 = (uint64) sift_numavg_datum(a->p0);
			else if (a->u0 == 5)
				a->u0 = (uint64) DirectFunctionCall2(numeric_div, sift_agg_numeric_from_i128((SiftI128) {.lo = a->u1, .hi = a->i0}, (int) a->i1), DirectFunctionCall1(int8_numeric, Int64GetDatum((int64) a->u2)));
			else if (a->u0 == 6)
				a->u0 = (uint64) sift_agg_numeric_from_i128(sift_i128_of_i64(a->i0), (int) a->i1);
			else
				a->u0 = (uint64) sift_int_key_datum((Oid) a->u1, a->i0);
		}
	} SIFT_HOST_CATCH();
	return st;
}

PG_FUNCTION_INFO_V1(sift_stats);
PG_FUNCTION_INFO_V1(sift_stats_read);
PG_FUNCTION_INFO_V1(sift_stats_reset);
PG_FUNCTION_INFO_V1(sift_col_rollup_misses);
PG_FUNCTION_INFO_V1(sift_suggest_indexes);
PG_FUNCTION_INFO_V1(sift_approx_trans);
PG_FUNCTION_INFO_V1(sift_approx_combine);
PG_FUNCTION_INFO_V1(sift_approx_serial);
PG_FUNCTION_INFO_V1(sift_approx_deserial);
PG_FUNCTION_INFO_V1(sift_approx_final);
Datum sift_stats(PG_FUNCTION_ARGS) {
	SIFT_RS_CALL(NULL, sift_rs_sql_stats_rows(fcinfo, false, &_sift_eb));
	return (Datum) 0;
}
Datum sift_stats_read(PG_FUNCTION_ARGS) {
	SIFT_RS_CALL(NULL, sift_rs_sql_stats_rows(fcinfo, PG_GETARG_BOOL(0), &_sift_eb));
	return (Datum) 0;
}
Datum sift_stats_reset(PG_FUNCTION_ARGS) {
	SIFT_RS_CALL(NULL, sift_rs_sql_stats_reset(&_sift_eb));
	PG_RETURN_VOID();
}
Datum sift_col_rollup_misses(PG_FUNCTION_ARGS) {
	SIFT_RS_CALL(NULL, sift_rs_sql_col_rollup_misses(fcinfo, &_sift_eb));
	return (Datum) 0;
}
Datum sift_suggest_indexes(PG_FUNCTION_ARGS) {
	SIFT_RS_CALL(NULL, sift_rs_sql_suggest_indexes(fcinfo, &_sift_eb));
	PG_RETURN_NULL();
}
Datum sift_approx_trans(PG_FUNCTION_ARGS) {
	uint64		out = 0;
	SIFT_RS_CALL(NULL, sift_rs_sql_approx_trans(fcinfo, &out, &_sift_eb));
	PG_RETURN_DATUM((Datum) out);
}
Datum sift_approx_combine(PG_FUNCTION_ARGS) {
	uint64		out = 0;
	bool		isnull = false;
	SIFT_RS_CALL(NULL, sift_rs_sql_approx_combine(fcinfo, &out, &isnull, &_sift_eb));
	if (isnull)
		PG_RETURN_NULL();
	PG_RETURN_DATUM((Datum) out);
}
Datum sift_approx_serial(PG_FUNCTION_ARGS) {
	uint64		out = 0;
	SIFT_RS_CALL(NULL, sift_rs_sql_approx_serial(fcinfo, &out, &_sift_eb));
	PG_RETURN_DATUM((Datum) out);
}
Datum sift_approx_deserial(PG_FUNCTION_ARGS) {
	uint64		out = 0;
	SIFT_RS_CALL(NULL, sift_rs_sql_approx_deserial(fcinfo, &out, &_sift_eb));
	PG_RETURN_DATUM((Datum) out);
}
Datum sift_approx_final(PG_FUNCTION_ARGS) {
	int64		out = 0;
	SIFT_RS_CALL(NULL, sift_rs_sql_approx_final(fcinfo, &out, &_sift_eb));
	PG_RETURN_INT64(out);
}
static bool cscan_recheck(ScanState *ss, TupleTableSlot *slot) {
	return true;
}
static TupleTableSlot *stream_exec(CustomScanState *node) {
	return ExecScan(&node->ss, sift_stream_next_rs, cscan_recheck);
}
const CustomPathMethods sift_agg_stream_path_methods = {"Sift Streaming Aggregate", sift_agg_stream_plan_path_rs, NULL};
static const CustomExecMethods stream_exec_methods = {"Sift Streaming Aggregate", sift_stream_begin_rs, stream_exec, sift_stream_end_rs, sift_stream_rescan_rs, NULL, NULL, NULL, NULL, NULL, NULL, NULL, sift_stream_explain_rs};
SIFT_CSCAN_CREATE_STATE(stream_create_state, RsCScanState, stream_exec_methods, &TTSOpsMinimalTuple)
const CustomScanMethods sift_agg_stream_plan_methods = {"Sift Streaming Aggregate", stream_create_state};
