/*
 * host_pg/agg_exec_pg_core_b_scan.c - thin SIFT_HOST_TRY PG leaf primitives
 * for pipe/prune/scan/col-scan dispatchers and col-scan CustomScanMethods.
 */
/* check-memory: allow-allocs statement-scoped leaf primitives only */
#include "host_pg/agg_exec_core_b.h"

static const SiftVec *key_expr_vec_bs(SiftAggPipe *p, SiftAggKeyExpr *ke, SiftAggPipeBatch *b, const SiftBatchSel *bs) {
	const SiftVec *in[SIFT_AGG_MAX_COLS];
	for (int j = 0; j < ke->nin; j++)
		in[j] = &b->vec[p->rslot[ke->col[j]]];
	sift_agg_pgexpr_derive(ke->x, in, bs, &ke->out);
	return &ke->out.vec;
}
SiftStatus sift_cb_pipe_op(uint32 op, SiftCoreBArgs *a, SiftErrBuf *err) {
	SiftStatus	st;
	SIFT_HOST_TRY(err, st) {
		if (op == 1) {
			const SiftAggExt *x = a->p2;
			SiftAggKeyExpr *ke = MemoryContextAllocZero(a->p0, sizeof(SiftAggKeyExpr));
			SiftAggPgIn pin[SIFT_AGG_MAX_COLS];
			List	   *vars;
			SIFT_INVARIANT(sift_agg_pgexpr_vars(a->p3, SIFT_AGG_PGX_RELID, 0, &vars), "a key of the join is an expression of at most %d columns", SIFT_AGG_MAX_COLS);
			ke->nin = list_length(vars);
			for (int j = 0; j < ke->nin; j++) {
				const SiftAggCol *c = &x->rcol[((const Var *) list_nth(vars, j))->varattno - 1];
				ke->col[j] = (int) (c - x->rcol);
				pin[j] = (SiftAggPgIn) {.typid = c->typid, .scale = c->scale};
			}
			ke->x = sift_agg_pgexpr_open(a->p0, a->p1, sift_agg_pgexpr_renumber(a->p3, SIFT_AGG_PGX_RELID, 0, vars), ke->nin, pin);
			ke->x->restype = getBaseType(exprType(a->p3));
			sift_vx_out_init(&ke->out, a->p0);
			a->p4 = ke;
		} else if (op == 2)
			sift_agg_pgexpr_reset_cache(((SiftAggKeyExpr *) a->p0)->x);
		else if (op == 3)
			a->p4 = unconstify(SiftVec *, key_expr_vec_bs(a->p0, a->p1, a->p2, a->p3));
		else if (op == 4)
			a->u0 = ((SiftAggKeyExpr *) a->p0)->x->restype;
		else if (op == 6) {
			int16		tl;
			bool		tbv;
			get_typlenbyval((Oid) a->u0, &tl, &tbv);
			a->i0 = tl;
			a->b0 = tbv;
		} else if (op == 9)
			a->p2 = sift_agg_resid_new(a->p0, a->p1);
		else if (op == 10) {
			const SiftAggExt *x = a->p0;
			List	   *vars = pull_var_clause(a->p1, PVC_RECURSE_PLACEHOLDERS);
			int			n = 0;
			SIFT_LINEAR_WALK(var_w, list_length(vars));
			foreach_node(Var, v, vars) {
				SIFT_WALK_STEP(var_w);
				n = Max(n, x->rcol[v->varattno - 1].src == SAGG_SRC_ELEM ? x->ndims : x->rcol[v->varattno - 1].src == SAGG_SRC_DIM ? x->rcol[v->varattno - 1].dim + 1 : 0);
			}
			a->i0 = n;
		} else if (op == 11)
			a->p1 = (a->p0 != NULL && ((const SiftAggExec *) a->p0)->joined != NULL) ? ((const SiftAggExec *) a->p0)->joined[(int) a->i0] : NULL;
		else if (op == 12) {
			SiftAggPipe *p = a->p0;
			const SiftAggSpec *sp = p->spec;
			if (p->group == NULL && p->fclause == NULL && sp->nfilters > 0) {
				p->fclause = MemoryContextAlloc(p->cx, sizeof(SiftClause) * sp->nfilters);
				for (int f = 0; f < sp->nfilters; f++)
					SIFT_INVARIANT(sift_agg_clause_bind(p->cx, list_nth(sp->filter, f), sp, &p->fclause[f]), "the FILTER clause %d of the aggregate pipe of relation %u is not compiled", f, sp->relid);
			}
			a->p1 = p->group != NULL ? p->group->clause : p->fclause;
		} else if (op == 13) {
			SiftAggPipe *p = a->p0;
			if (a->u0 == 1)
				p->gate->raise(p->gate->raise_arg, (int) a->i0);
			else if (a->u0 == 2)
				p->gate->raise_jexpr(p->gate->raise_arg, p, a->p1);
			else
				sift_error_throw(a->u0 == 3 ? p->gate->late_row : p->gate->exists_err);
		} else if (op == 14)
			sift_agg_pgexpr_derive_begin(((SiftAggKeyExpr *) a->p0)->x, &((SiftAggKeyExpr *) a->p0)->out);
		else if (op == 15) {
			SiftAggPipe *p = a->p0;
			SiftAggKeyExpr *ke = a->p1;
			SiftAggPipeBatch *b = a->p2;
			const SiftVec *in[SIFT_AGG_MAX_COLS];
			for (int i = 0; i < ke->nin; i++)
				in[i] = &b->vec[p->rslot[ke->col[i]]];
			sift_agg_pgexpr_derive_row(ke->x, in, (uint16) a->u0, &ke->out, a->p3);
		} else if (op == 16) {
			sift_agg_pgexpr_derive_end(((SiftAggKeyExpr *) a->p0)->x, a->p1, a->b0, &((SiftAggKeyExpr *) a->p0)->out);
			a->p2 = &((SiftAggKeyExpr *) a->p0)->out.vec;
		} else if (op == 17) {
			SiftAggPipe *p = a->p0;
			SiftAggPipeBatch *b = a->p1;
			if (p->gate->reach != NULL)
				p->gate->reach(p->gate->reach_arg, b->bs, p->keyvec, p->argvec);
			else if (p->sink != NULL)
				p->sink(p->sink_arg, b->bs, p->keyvec, p->argvec);
			else {
				if (p->rows != NULL)
					sift_agg_rows_update(p->rows, b->bs, p->keyvec, (const uint64 *) b->vec[p->nfact - 1].data);
				if (p->group != NULL)
					sift_agg_group_update(p->group, b->bs, p->keyvec, p->argvec);
			}
		} else if (op == 18)
			a->p0 = AllocSetContextCreate(CurrentMemoryContext, "sift late jexpr", ALLOCSET_SMALL_SIZES);
		else if (op == 19) {
			SiftAggPipe *p = a->p0;
			SiftAggPipeBatch *b = a->p1;
			const SiftVec *rv[SIFT_AGG_RESID_COLS];
			for (int i = 0; i < p->spec->ext->nrcol; i++)
				rv[i] = &b->vec[p->rslot[i]];
			if (a->b0)
				sift_agg_resid_filter_head(p->resid, (int) a->i0, (int) a->i1, rv, a->p2);
			else
				sift_agg_resid_filter(p->resid, (int) a->i0, rv, a->p2);
		} else if (op == 20) {
			sift_agg_resid_free(((SiftAggPipe *) a->p0)->resid);
			((SiftAggPipe *) a->p0)->resid = NULL;
		}
	} SIFT_HOST_CATCH();
	return st;
}

static bool is_elem_param(const Node *n) {
	return IsA(n, Param) && ((const Param *) n)->paramkind == PARAM_EXTERN && ((const Param *) n)->paramid == 0;
}
static bool uses_elem_param(Node *n, void *ctx) {
	return n && (is_elem_param(n) || expression_tree_walker(n, uses_elem_param, ctx));
}
static bool exec_value_w(Node *n, void *ctx) {
	return n && ((IsA(n, Param) && ((const Param *) n)->paramkind == PARAM_EXEC) || IsA(n, SubPlan) || expression_tree_walker(n, exec_value_w, ctx));
}
static Node *elem_as_const(Node *n, Const *elem) {
	return !n ? NULL : is_elem_param(n) ? (Node *) elem : expression_tree_mutator(n, elem_as_const, elem);
}
static bool part_key_eq(PlannerInfo *root, RelOptInfo *parent, Node *e, Oid opno, Oid collid) {
	for (int r = 1; r < root->simple_rel_array_size; r++) {
		RelOptInfo *rel = root->simple_rel_array[r];
		Node	   *x;
		if (!rel || !rel->part_scheme || (rel != parent && !bms_equal(rel->top_parent_relids, parent->relids)))
			continue;
		x = rel == parent ? e : adjust_appendrel_attrs_multilevel(root, e, rel, parent);
		x = IsA(x, RelabelType) ? (Node *) ((RelabelType *) x)->arg : x;
		for (int i = 0; i < rel->part_scheme->partnatts; i++)
			if (list_member(rel->partexprs[i], x) && (!OidIsValid(rel->part_scheme->partcollation[i]) || rel->part_scheme->partcollation[i] == collid) && get_op_opfamily_strategy(opno, rel->part_scheme->partopfamily[i]) == (rel->part_scheme->strategy == PARTITION_STRATEGY_HASH ? HTEqualStrategyNumber : BTEqualStrategyNumber))
				return true;
	}
	return false;
}
static bool init_step_exprs(PartitionPruneContext *cx, const PartitionPruneStepOp *op, PlanState *ps) {
	ListCell   *e = list_head(op->exprs);
	bool		has_nc = false;
	for (int k = 0; k < cx->partnatts && e; k++) {
		if (bms_is_member(k, op->nullkeys))
			continue;
		if (!IsA(lfirst(e), Const)) {
			cx->exprstates[PruneCxtStateIdx(cx->partnatts, op->step.step_id, k)] = ExecInitExpr(lfirst(e), ps);
			has_nc = true;
		}
		e = lnext(op->exprs, e);
	}
	return has_nc;
}
static void match_level(PruneLevel *lv, int j, Bitmapset **keep, MemoryContext scratch) {
	const PartitionedRelPruneInfo *pi = lv[j].pi;
	Bitmapset  *parts = pi->present_parts;
	if (lv[j].desc) {
		MemoryContext old = MemoryContextSwitchTo(scratch);
		parts = get_matching_partitions(&lv[j].cx, lv[j].steps);
		MemoryContextSwitchTo(old);
	}
	for (int i = -1; (i = bms_next_member(parts, i)) >= 0;)
		if (pi->subplan_map[i] >= 0)
			*keep = bms_add_member(*keep, pi->subplan_map[i]);
		else if (pi->subpart_map[i] >= 0)
			match_level(lv, pi->subpart_map[i], keep, scratch);
}
SiftStatus sift_cb_prune_op(uint32 op, SiftCoreBArgs *a, SiftErrBuf *err) {
	SiftStatus	st;
	SIFT_HOST_TRY(err, st) {
		if (op == 1) {
			RelOptInfo *parent = a->p1;
			List	   *quals = extract_actual_clauses(parent->baserestrictinfo, false), *subpaths = NIL, *ordered;
			a->b0 = enable_partition_pruning && quals != NIL;
			if (a->b0) {
				SIFT_LINEAR_WALK(leaf_w, list_length((List *) a->p2));
				foreach_ptr(RelOptInfo, leaf, (List *) a->p2) {
					SIFT_WALK_STEP(leaf_w);
					Path	   *p = makeNode(Path);
					p->parent = leaf;
					subpaths = lappend(subpaths, p);
				}
				ordered = sift_agg_quals_in_order(a->p0, parent->baserestrictinfo);
				a->p0 = quals;
				a->p1 = subpaths;
				a->p2 = ordered;
				a->i0 = list_length(ordered);
			}
		} else if (op == 2) {
			Expr	   *cl = list_nth(a->p2, (int) a->i0);
			const ScalarArrayOpExpr *sa = IsA(cl, ScalarArrayOpExpr) ? (const ScalarArrayOpExpr *) cl : NULL;
			Expr	   *arr = sa ? lsecond(sa->args) : NULL;
			if (a->p4 == NULL && arr && sa->useOr && !IsA(arr, Const) && !IsA(arr, ArrayExpr) && !contain_var_clause((Node *) arr) && !contain_volatile_functions((Node *) arr) && !exec_value_w((Node *) arr, NULL) && part_key_eq(a->p0, a->p1, linitial(sa->args), sa->opno, sa->inputcollid)) {
				Param	   *p = makeNode(Param);
				p->paramkind = PARAM_EXTERN;
				p->paramid = 0;
				p->paramtype = get_element_type(getBaseType(exprType((Node *) arr)));
				p->paramtypmod = -1;
				p->paramcollid = exprCollation((Node *) arr);
				p->location = -1;
				a->p4 = arr;
				cl = make_opclause(sa->opno, BOOLOID, false, linitial(sa->args), (Expr *) p, InvalidOid, sa->inputcollid);
			}
			a->p3 = lappend(a->p3, cl);
		} else if (op == 3) {
			PartitionPruneInfo *pr = sift_make_partition_pruneinfo(a->p0, a->p1, a->p2, a->p3);
			a->p0 = pr;
			a->i0 = pr != NULL ? list_length(pr->prune_infos) : 0;
		} else if (op == 4) {
			List	   *pi_list = (List *) list_nth(((PartitionPruneInfo *) a->p1)->prune_infos, (int) a->i0);
			SIFT_LINEAR_WALK(pi_w, list_length(pi_list));
			a->b0 = false;
			a->b1 = false;
			foreach_node(PartitionedRelPruneInfo, pi, pi_list) {
				SIFT_WALK_STEP(pi_w);
				fix_opfuncids((Node *) pi->initial_pruning_steps);
				a->p2 = lappend_oid(a->p2, planner_rt_fetch(pi->rtindex, (PlannerInfo *) a->p0)->relid);
				if (uses_elem_param((Node *) pi->initial_pruning_steps, NULL))
					a->b0 = true;
				if (pi->initial_pruning_steps != NIL)
					a->b1 = true;
			}
		} else if (op == 5) {
			RestrictInfo *ri = list_nth_node(RestrictInfo, a->p1, (int) a->i0);
			NullTest   *guard = NULL;
			Expr	   *other;
			if (!ri->pseudoconstant && agg_planned_qual_may_raise(a->p0, (Node *) ri->clause))
				a->i0 = 1;
			else if ((other = sift_agg_qual_optional_param(ri->clause, &guard)) == NULL)
				a->i0 = 0;
			else {
				a->i0 = 2;
				a->p0 = copyObject(guard);
				a->p1 = is_andclause(other) ? ((BoolExpr *) other)->args : list_make1(other);
			}
		} else if (op == 6)
			a->p0 = lappend(a->p0, list_make4(a->p1, a->p2, a->p3, a->p4));
		else if (op == 7)
			a->b0 = IsA(a->p0, Const) || IsA(a->p0, Param);
		else if (op == 8) {
			PartitionPruneInfo *pr = a->p0;
			PlanState  *ps = a->p2;
			MemoryContext pcxt = sift_mem_allocset_create(CurrentMemoryContext, "sift part prune");
			MemoryContext sc = AllocSetContextCreate(pcxt, "sift part prune step", ALLOCSET_SMALL_SIZES);
			MemoryContext old = MemoryContextSwitchTo(pcxt);
			PruneKeepCx *kc = palloc0(sizeof(PruneKeepCx));
			kc->prune_cxt = pcxt;
			kc->scratch = sc;
			kc->old = old;
			if (a->p1 != NULL) {
				bool		isnull;
				Datum		d = ExecEvalExprSwitchContext(ExecInitExpr(a->p1, ps), ps->ps_ExprContext, &isnull);
				if (!isnull) {
					ArrayType  *arr = DatumGetArrayTypePCopy(d);
					Oid			et = ARR_ELEMTYPE(arr);
					int16		len;
					bool		byval;
					char		align;
					get_typlenbyvalalign(et, &len, &byval, &align);
					deconstruct_array(arr, et, len, byval, align, &kc->values, &kc->nulls, &kc->n);
					kc->slot = makeConst(et, -1, exprCollation(a->p1), len, 0, true, byval);
				}
			}
			kc->keep = bms_copy(pr->other_subplans);
			a->p0 = kc;
			a->i0 = list_length(pr->prune_infos);
			a->i1 = kc->n;
			a->b0 = kc->slot != NULL;
		} else if (op == 9) {
			PruneKeepCx *kc = a->p0;
			List	   *levels = list_nth(((PartitionPruneInfo *) a->p1)->prune_infos, (int) a->i0);
			PlanState  *ps = a->p3;
			const int	nlv = list_length(levels);
			PruneLevel *lv = palloc(nlv * sizeof(PruneLevel));
			int			ri = (int) a->i1;
			for (int j = 0; j < nlv; j++, ri++) {
				Relation	r = table_open(list_nth_oid(a->p2, ri), AccessShareLock);
				PartitionDesc desc;
				const PartitionedRelPruneInfo *pi = list_nth(levels, j);
				if (!ps->state->es_partition_directory)
					ps->state->es_partition_directory = CreatePartitionDirectory(ps->state->es_query_cxt, false);
				desc = PartitionDirectoryLookup(ps->state->es_partition_directory, r);
				lv[j] = (PruneLevel) {.pi = pi, .key = RelationGetPartitionKey(r)};
				if (pi->initial_pruning_steps != NIL && desc->nparts == pi->nparts && memcmp(desc->oids, pi->relid_map, sizeof(Oid) * pi->nparts) == 0)
					lv[j].desc = desc;
				table_close(r, NoLock);
			}
			a->p0 = lv;
			a->i0 = nlv;
			a->i1 = ri;
			a->u0 = bms_num_members(kc->keep);
		} else if (op == 10) {
			PruneKeepCx *kc = a->p0;
			PruneLevel *lv = &((PruneLevel *) a->p1)[(int) a->i0];
			if (lv->desc) {
				const int	nn = list_length(lv->pi->initial_pruning_steps) * lv->key->partnatts;
				lv->steps = kc->slot == NULL ? lv->pi->initial_pruning_steps : (List *) elem_as_const((Node *) lv->pi->initial_pruning_steps, kc->slot);
				lv->cx = (PartitionPruneContext) {lv->key->strategy, lv->key->partnatts, lv->desc->nparts, lv->desc->boundinfo, lv->key->partcollation, lv->key->partsupfunc, palloc0(sizeof(FmgrInfo) * nn), kc->prune_cxt, a->p2, ((PlanState *) a->p2)->ps_ExprContext, palloc0(sizeof(ExprState *) * nn)};
				lv->reinit_exprs = false;
				SIFT_LINEAR_WALK(step_w, list_length(lv->steps));
				foreach_ptr(PartitionPruneStep, step, lv->steps) {
					SIFT_WALK_STEP(step_w);
					if (IsA(step, PartitionPruneStepOp))
						lv->reinit_exprs |= init_step_exprs(&lv->cx, (PartitionPruneStepOp *) step, a->p2);
				}
				if (!a->b0)
					lv->reinit_exprs = false;
			}
		} else if (op == 11) {
			PruneKeepCx *kc = a->p0;
			match_level(a->p1, 0, &kc->keep, kc->scratch);
			MemoryContextReset(kc->scratch);
			if (a->b0)
				ResetExprContext(((PlanState *) a->p2)->ps_ExprContext);
			a->u0 = bms_num_members(kc->keep);
		} else if (op == 12) {
			PruneKeepCx *kc = a->p0;
			PruneLevel *lv = a->p1;
			a->b0 = !kc->nulls[(int) a->i0];
			if (a->b0) {
				kc->slot->constisnull = false;
				kc->slot->constvalue = kc->values[(int) a->i0];
				for (int j = 0; j < (int) a->i1; j++)
					if (lv[j].desc && lv[j].reinit_exprs) {
						SIFT_LINEAR_WALK(re_w, list_length(lv[j].steps));
						MemoryContextSwitchTo(kc->scratch);
						foreach_ptr(PartitionPruneStep, step, lv[j].steps) {
							SIFT_WALK_STEP(re_w);
							if (IsA(step, PartitionPruneStepOp))
								(void) init_step_exprs(&lv[j].cx, (PartitionPruneStepOp *) step, a->p2);
						}
						MemoryContextSwitchTo(kc->prune_cxt);
					}
			}
		} else if (op == 13) {
			PruneKeepCx *kc = a->p0;
			Bitmapset  *res = NULL;
			MemoryContextSwitchTo(kc->old);
			if (a->b0)
				res = bms_copy(kc->keep);
			MemoryContextDelete(kc->prune_cxt);
			a->p0 = res;
		} else if (op == 15) {
			List	   *opt = list_nth(a->p0, (int) a->i0);
			bool		guard = false;
			a->b0 = sift_agg_qual_eval_null_test(castNode(NullTest, linitial(opt)), ((PlanState *) a->p1)->state->es_param_list_info, &guard) && !guard;
			a->p0 = lsecond(opt);
			a->p1 = lthird(opt);
			a->p2 = lfourth(opt);
		} else if (op == 16)
			a->p0 = bms_int_members(a->p0, a->p1);
		else if (op == 18)
			a->p0 = list_make4(a->p0, a->p1, a->p2, a->p3);
		else if (op == 20) {
			const List *pinfos = ((const PartitionPruneInfo *) a->p0)->prune_infos;
			SIFT_LINEAR_WALK(lv_w, list_length(pinfos));
			a->b0 = false;
			foreach_ptr(List, levels, pinfos) {
				SIFT_LINEAR_WALK(pi_w, list_length(levels));
				SIFT_WALK_STEP(lv_w);
				foreach_node(PartitionedRelPruneInfo, pi, levels) {
					SIFT_WALK_STEP(pi_w);
					if (pi->initial_pruning_steps != NIL)
						a->b0 = true;
				}
			}
		} else if (op == 21) {
			PlannerInfo *root = a->p0;
			const List *pinfos = ((const PartitionPruneInfo *) a->p1)->prune_infos;
			bool		has_s = false, eq = true;
			SIFT_LINEAR_WALK(lv_w, list_length(pinfos));
			foreach_ptr(List, levels, pinfos) {
				SIFT_LINEAR_WALK(pi_w, list_length(levels));
				SIFT_WALK_STEP(lv_w);
				foreach_node(PartitionedRelPruneInfo, pi, levels) {
					const StrategyNumber eqs = root->simple_rel_array[pi->rtindex]->part_scheme->strategy == PARTITION_STRATEGY_HASH ? HTEqualStrategyNumber : BTEqualStrategyNumber;
					SIFT_LINEAR_WALK(st_w, list_length(pi->initial_pruning_steps));
					SIFT_WALK_STEP(pi_w);
					if (pi->initial_pruning_steps != NIL)
						has_s = true;
					foreach_ptr(PartitionPruneStep, step, pi->initial_pruning_steps) {
						SIFT_WALK_STEP(st_w);
						if (IsA(step, PartitionPruneStepOp) && ((const PartitionPruneStepOp *) step)->opstrategy != eqs)
							eq = false;
					}
				}
			}
			a->b0 = has_s;
			a->b1 = eq;
			a->d0 = a->p2 != NULL ? estimate_array_length(root, a->p2) : 1.0;
		}
	} SIFT_HOST_CATCH();
	return st;
}

static bool has_exec_param_w(Node *n, void *ctx) {
	return n != NULL && ((IsA(n, Param) && ((const Param *) n)->paramkind != PARAM_EXTERN) || expression_tree_walker(n, has_exec_param_w, ctx));
}
SiftStatus sift_cb_scan_op(uint32 op, SiftCoreBArgs *a, SiftErrBuf *err) {
	SiftStatus	st;
	SIFT_HOST_TRY(err, st) {
		if (op == 1) {
			SiftAggInput *in = palloc0(sizeof(SiftAggInput));
			if (a->p2 != NULL)
				sift_agg_input_init_rel(in, a->p2);
			else
				sift_agg_input_init_table(in, a->p1);
			sift_agg_input_bind(in, a->p0);
			a->p0 = in;
			a->p1 = in->col;
			a->u0 = in->indexoid;
			a->i0 = in->ncols;
		} else if (op == 2) {
			const SiftAggSpec *sp = a->p0;
			SiftAggInput probe = *(const SiftAggInput *) a->p1;
			probe.ncols = 0;
			a->p0 = sift_agg_bq_open(CurrentMemoryContext, sp->vqual, &probe, (SiftAggBqCol) a->p2, a->p3, sp->exec, sp->vqual_ordered);
		} else if (op == 3) {
			((SiftAggInput *) a->p2)->ncols = (int) a->i0;
			a->p0 = ((const SiftStoreOps *) a->p0)->open(a->p1, a->p2, NULL, false);
		} else if (op == 4) {
			SiftAggBatch b;
			a->b0 = ((SiftAggSource *) a->p0)->next(a->p0, &b);
			if (a->b0) {
				for (int i = 0; i < (int) a->i0; i++)
					((SiftVec *) a->p1)[i] = b.col[i];
				a->u0 = b.n;
				a->p2 = unconstify(uint64 *, b.mask);
			}
		} else if (op == 5)
			sift_agg_bq_filter(a->p0, a->p1);
		else if (op == 6)
			((SiftAggSource *) a->p0)->close(a->p0);
		else if (op == 10)
			a->p1 = OidIsValid(((const SiftAggState *) a->p0)->spec->text_indexoid) ? sift_agg_text_open(((const SiftAggState *) a->p0)->spec, ((const SiftAggState *) a->p0)->sources[0].heap, ((const SiftAggState *) a->p0)->css.ss.ps.state->es_snapshot, CurrentMemoryContext) : NULL;
		else if (op == 12) {
			SiftAggState *as = a->p0;
			as->star_passes = sift_agg_star_passes(as->star);
			as->star_shared = sift_agg_star_shared(as->star);
			sift_agg_star_close(as->star);
		} else if (op == 13) {
			SiftAggState *as = a->p0;
			SiftAggScanSrc pass = as->sources[(int) a->i0];
			pass.spec = a->p1;
			if (as->star != NULL && pass.index != NULL)
				pass.keys = sift_agg_star_scan_keys(as->star, pass.index, pass.keys, a->b0 ? 0 : pass.nkeys, pass.ops->zone->in_keys_max, &pass.nkeys);
			else if (a->b0)
				pass.nkeys = 0;
			if (a->b0)
				pass.ops->jsonb->unnest_run(pass.spec, as->group, pass.heap, pass.index, pass.keys, pass.nkeys, a->p2, pass.router, &as->stats, as->star);
			else {
				SiftAggText *text = OidIsValid(as->spec->text_indexoid) ? sift_agg_text_open(as->spec, as->sources[0].heap, as->css.ss.ps.state->es_snapshot, CurrentMemoryContext) : NULL;
				if (pass.index == NULL)
					pass.ops->zone->scan_table(pass.spec, as->group, pass.heap, pass.quals, a->p2, as->gpu.skip, as->gpu.nskip, &as->stats, as->star, text ? sift_agg_text_chunk : NULL, text);
				else
					pass.ops->zone->scan_run(pass.spec, as->group, pass.heap, pass.index, pass.keys, pass.nkeys, a->p2, as->gpu.skip, as->gpu.nskip, pass.router, &as->stats, as->star, text ? sift_agg_text_chunk : NULL, text);
				if (text != NULL)
					sift_agg_text_close(text);
			}
		} else if (op == 14) {
			const SiftAggScanSrc *src = &((SiftAggState *) a->p0)->sources[(int) a->i0];
			if (!a->b0) {
				Bitmapset  *paths = NULL;
				for (int i = 0; i < (int) a->i1; i++)
					paths = bms_add_member(paths, ((const int *) a->p1)[i]);
				a->b0 = src->ops->jsonb->float8_paths_bounded(src->index == NULL ? src->heap : src->index, src->index == NULL, paths, 0x1p400);
				bms_free(paths);
			} else {
				MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift avg bounds");
				MemoryContext old = MemoryContextSwitchTo(cx);
				SiftAggScanStats stats = {0};
				SiftAggGroup *g = sift_agg_group_new(a->p1, cx, NULL);
				Datum	   *vals = palloc((int) a->i1 * sizeof(Datum));
				if (src->index == NULL)
					src->ops->zone->scan_table(a->p1, g, src->heap, src->quals, a->p2, NULL, 0, &stats, NULL, NULL, NULL);
				else
					src->ops->zone->scan_run(a->p1, g, src->heap, src->index, src->keys, src->nkeys, a->p2, NULL, 0, src->router, &stats, NULL, NULL, NULL);
				sift_agg_group_finish(g);
				SIFT_INVARIANT(sift_agg_group_next(g, vals, a->p3), "the average bounds have no row");
				for (int j = 0; j < (int) a->i1; j++)
					((double *) a->p4)[j] = ((bool *) a->p3)[j] ? 0.0 : DatumGetFloat8(vals[j]);
				sift_agg_group_free(g);
				MemoryContextSwitchTo(old);
				MemoryContextDelete(cx);
			}
		} else if (op == 16) {
			SiftAggState *as = a->p0;
			if (a->b0) {
				as->path_avgs_unsafe = a->b1;
				as->path_avgs_checked = true;
			} else {
				a->p0 = as->spec;
				a->p1 = as->star;
				a->p2 = as->gcx;
				a->i0 = as->nsources;
				a->i1 = as->path_avgs;
				a->u0 = as->sources != NULL ? 1 : 0;
				a->b0 = as->path_avgs_checked;
				a->b1 = as->path_avgs_unsafe;
			}
		} else if (op == 18) {
			SiftAggState *as = a->p0;
			const CustomScan *plan = (const CustomScan *) as->css.ss.ps.plan;
			if (as->par != NULL || as->spec->ext != NULL) {
				if (as->pg_fallback == NULL)
					as->pg_fallback = ExecInitNode(llast(plan->custom_plans), as->css.ss.ps.state, as->eflags);
				as->fallback = as->pg_fallback;
			} else {
				if (as->css.custom_ps == NIL)
					as->css.custom_ps = list_make1(ExecInitNode(llast(plan->custom_plans), as->css.ss.ps.state, as->eflags));
				as->fallback = linitial(as->css.custom_ps);
			}
		} else if (op == 19) {
			SiftAggState *as = a->p0;
			if (a->b0)
				a->i0 = (int64) sift_agg_star_open(as->star, (uint32) a->u0, as->nsources);
			else {
				SiftStarOpen pass0 = as->star_preopened ? (as->star_preopened = false, SSO_SCAN) : (int) a->i0 >= 0 ? sift_agg_star_open_deferred(as->star, as->sources != NULL ? as->nsources : 1, (int) a->i0) : sift_agg_star_open(as->star, 0, as->nsources);
				if (pass0 == SSO_SCAN)
					sift_agg_scope_route_bind_star(as->spec, as->sources, as->nsources, as->star, a->p1, as->css.ss.ps.state->es_query_cxt);
				else
					sift_agg_scope_route_clear_star(as->spec, as->sources, as->nsources);
				a->b0 = pass0 != SSO_DONE && !sift_agg_star_one_pass(as->star);
				if (a->b0)
					as->star_multipass = true;
				a->i0 = (int64) pass0;
			}
		} else if (op == 21) {
			SiftAggState *as = a->p0;
			const SiftAggSpec *sp = a->p1;
			TupleDesc	desc = as->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor;
			if (sp->nparts == 0 && sp->ext == NULL && !OidIsValid(sp->text_indexoid))
				as->group = sift_agg_gpu_agg(sp, as->sources[0].heap, as->sources[0].index, a->p2, as->css.ss.ps.plan->plan_rows, as->css.ss.ps.qual != NULL, as->gcx, desc, &as->gpu);
			if (sp->part_finish)
				as->pcx = sift_mem_allocset_create(as->gcx, "sift agg partition groups");
			if (as->group == NULL)
				as->group = sift_agg_group_new(sp, sp->part_finish ? as->pcx : as->gcx, desc);
			sift_agg_group_set_budget(as->group, as->exec_budget);
			a->b0 = as->gpu.nskip > 0 || as->gpu.cpu_rows != NULL;
		} else if (op == 22)
			a->b0 = sift_agg_dist_sweep(&((SiftAggState *) a->p0)->group, ((SiftAggState *) a->p0)->gcx, ((SiftAggState *) a->p0)->spec, ((SiftAggState *) a->p0)->sources, ((SiftAggState *) a->p0)->nsources, a->p1, &((SiftAggState *) a->p0)->stats, ((SiftAggState *) a->p0)->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor);
		else if (op == 23) {
			sift_agg_group_finish(((SiftAggState *) a->p0)->group);
			if (a->b0)
				MemoryContextSwitchTo(a->p1);
		} else if (op == 24) {
			SiftAggState *as = a->p0;
			a->b0 = as->spec->part_finish && ++as->part_at < as->nsources;
			if (a->b0) {
				a->p2 = MemoryContextSwitchTo(as->rcx);
				sift_agg_group_free(as->group);
				MemoryContextReset(as->pcx);
				as->group = sift_agg_group_new(as->spec, as->pcx, as->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor);
				sift_agg_group_set_budget(as->group, as->exec_budget);
				a->i0 = as->part_at;
				a->p1 = as->css.ss.ps.state->es_snapshot;
			}
		} else if (op == 25) {
			if (a->u0 == 1) {
				SiftAggState *as = a->p0;
				if (!as->source_entered) {
					as->source_entered = true;
					for (int k = 0; k < as->nsources; k++)
						sift_agg_source_enter(as->sources[k].index != NULL ? as->sources[k].index : as->sources[k].heap, as->sources[k].index == NULL, ((EState *) a->p1)->es_snapshot);
				}
			} else if (a->u0 == 2) {
				PlanState  *ps = a->p0;
				while (ps != NULL && IsA(ps, SubqueryScanState))
					ps = ((SubqueryScanState *) ps)->subplan;
				if (ps != NULL && IsA(ps, NestLoopState) && outerPlanState(ps) != NULL && IsA(outerPlanState(ps), CustomScanState) && sift_has_agg_spec((const CustomScan *) outerPlanState(ps)->plan))
					((SiftAggState *) outerPlanState(ps))->arm.detached = true;
			} else {
				SiftAggState *as = a->p0;
				if (as->par != NULL)
					sift_agg_par_node_shutdown(as->par);
				if (as->pg_fallback != NULL)
					ExecShutdownNode(as->pg_fallback);
			}
		} else if (op == 27) {
			SiftAggState *as = a->p0;
			if (a->u0 == 4) {
				a->b0 = as->path_avgs != 0;
				if (a->b0) {
					as->path_avgs_checked = false;
					a->p1 = as->css.ss.ps.state->es_snapshot;
				}
			} else if (a->u0 == 5)
				sift_agg_par_node_set_alone(as->par, a->b0);
			else {
				if (a->u0 == 1)
					sift_agg_par_node_initialize(as->par, a->p1, a->p2);
				else if (a->u0 == 2) {
					exec_agg_bind_params(as);
					sift_agg_par_node_reinitialize(as->par, a->p1, a->p2);
				} else {
					exec_agg_bind_params(as);
					sift_agg_par_node_worker(as->par, a->p2);
				}
				if (as->par != NULL && sift_agg_par_node_attached(as->par))
					sift_agg_fuse_detach(&as->arm);
			}
		} else if (op == 29) {
			SiftAggState *as = a->p0;
			const SiftAggScanSrc *src = &as->sources[(int) a->i0];
			a->p0 = unconstify(SiftAggSpec *, src->spec);
			a->p1 = (void *) (uintptr_t) as->gpu.cpu_rows;
			a->p2 = unconstify(SiftStoreOps *, src->ops);
			a->p3 = src->heap;
			a->p4 = src->index;
			a->u0 = (uint64) (uintptr_t) as->css.ss.ps.state;
			a->u1 = (uint64) (uintptr_t) as->group;
			a->u2 = (uint64) (uintptr_t) &as->stats;
			a->b0 = as->spec->ext != NULL && as->spec->ext->unnest;
			a->b1 = src->ops->zone == NULL;
		} else if (op == 30) {
			if (!a->b0) {
				MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, a->p0);
				a->p1 = MemoryContextSwitchTo(cx);
				a->p0 = cx;
			} else {
				MemoryContextSwitchTo(a->p1);
				MemoryContextDelete(a->p0);
			}
		} else if (op == 40) {
			PlannerInfo *root = a->p0;
			RelOptInfo *rel = a->p1;
			Bitmapset  *attrs = NULL;
			int			first;
			SIFT_LINEAR_WALK(ri_w, list_length(rel->baserestrictinfo));
			foreach_node(RestrictInfo, r, rel->baserestrictinfo) {
				SIFT_WALK_STEP(ri_w);
				pull_varattnos((Node *) r->clause, rel->relid, &attrs);
			}
			pull_varattnos((Node *) rel->reltarget->exprs, rel->relid, &attrs);
			first = bms_next_member(attrs, -1);
			a->u0 = (uint64) sift_enable_agg | ((uint64) sift_enable_col_scan << 1) | ((uint64) enable_indexscan << 2) | ((uint64) sift_planning_without_sift_agg << 3) | ((uint64) (((RangeTblEntry *) a->p2)->rtekind == RTE_RELATION) << 4) | ((uint64) (rel->reloptkind == RELOPT_BASEREL) << 5) | ((uint64) (rel->baserestrictinfo != NIL) << 6) | ((uint64) (root->rowMarks != NIL || root->parse->rowMarks != NIL) << 7) | ((uint64) (root->parse->resultRelation == rel->relid) << 8) | ((uint64) (root->parse->hasAggs || root->parse->groupClause != NIL || root->parse->groupingSets != NIL || root->parse->distinctClause != NIL) << 9) | ((uint64) sift_agg_base_rel_ok(root, rel) << 10) | ((uint64) (first >= 0 && first < -FirstLowInvalidHeapAttributeNumber) << 11);
			a->u1 = rel->relid;
			a->p0 = rel->baserestrictinfo;
		} else if (op == 41) {
			int			nsrc = 0;
			a->p0 = sift_agg_rel_sources_alloc(a->p0, a->p1, &nsrc);
			a->i0 = nsrc;
		} else if (op == 43) {
			SiftAggVexpr vx;
			if (a->b0)
				a->b0 = sift_agg_vexpr_quals(CurrentMemoryContext, a->p0, (Index) a->u0, NULL, a->p1, &vx);
			else {
				RestrictInfo *ri = a->p1;
				SiftAggInput probe = *(SiftAggInput *) a->p2;
				a->i0 = 0;
				if (!ri->pseudoconstant && ri->security_level == 0 && !contain_volatile_functions((Node *) ri->clause) && !contain_subplans((Node *) ri->clause) && !has_exec_param_w((Node *) ri->clause, NULL) && !agg_node_may_raise((Node *) ri->clause)) {
					if (sift_agg_vexpr_quals(CurrentMemoryContext, list_make1(ri->clause), (Index) a->u0, NULL, &probe, &vx)) {
						*(SiftAggInput *) a->p2 = probe;
						a->i0 = 1;
						a->p0 = ri->clause;
					} else {
						Node	   *batch = copyObject((Node *) ri->clause);
						ChangeVarNodes(batch, (Index) a->u0, SIFT_AGG_BQ_RELID, 0);
						if (sift_agg_bq_plan_ok(a->p0, a->p3, (Expr *) batch)) {
							a->i0 = 2;
							a->p0 = ri->clause;
							a->p1 = batch;
						}
					}
				}
			}
		} else if (op == 44) {
			if (!a->b0) {
				Oid			ty, co;
				int32		tm;
				get_atttypetypmodcoll((Oid) a->u0, (AttrNumber) a->i0, &ty, &tm, &co);
				a->u0 = ty;
				a->i0 = tm;
				a->u1 = co;
			} else
				a->i0 = sift_agg_input_add_value(a->p0, makeVar((Index) (a->u0 >> 32), (AttrNumber) (a->i0 >> 32), (Oid) a->u0, (int32) a->i0, (Oid) a->u1, 0));
		} else if (op == 45) {
			Bitmapset  *attrs = NULL;
			pull_varattnos(a->p0, SIFT_AGG_BQ_RELID, &attrs);
			a->p0 = attrs;
		} else if (op == 46) {
			if (!a->b0) {
				RelOptInfo *rel = a->p0;
				Relation	heap = table_open((Oid) a->u0, NoLock);
				AttrNumber *atts = palloc(Max(RelationGetNumberOfAttributes(heap), 1) * sizeof(AttrNumber));
				a->i0 = sift_agg_sip_read_attrs(heap, list_make2(rel->reltarget->exprs, extract_actual_clauses(rel->baserestrictinfo, false)), rel->relid, atts);
				table_close(heap, NoLock);
				a->p0 = atts;
			} else {
				RelOptInfo *rel = a->p1;
				const SiftAggRelSource *src = a->p2;
				double	   *c = (double *) (uintptr_t) a->u0;
				if (a->b1)
					sift_agg_scan_price(a->p0, rel, src->ix, 0, a->p3, &c[0], &c[1]);
				else {
					PathTarget	empty = {.exprs = NIL};
					RelOptInfo	filt = *rel;
					filt.reltarget = &empty;
					c[10] = list_length(a->p4) == list_length(rel->baserestrictinfo) ? rel->rows : clamp_row_est(rel->tuples * clauselist_selectivity(a->p0, a->p4, rel->relid, JOIN_INNER, NULL));
					sift_agg_scan_price(a->p0, &filt, src->ix, 0, a->p3, &c[0], &c[1]);
					get_tablespace_page_costs(rel->reltablespace, &c[13], NULL);
					c[11] = sift_agg_fetch_cost(false);
					c[12] = sift_agg_cold_share(rel->pages);
				}
				c[2] = rel->reltarget->cost.startup;
				c[3] = rel->reltarget->cost.per_tuple;
				c[4] = rel->baserestrictcost.startup;
				c[5] = rel->baserestrictcost.per_tuple;
				c[6] = cpu_tuple_cost;
				c[7] = cpu_operator_cost;
				c[8] = rel->rows;
				c[9] = (double) rel->pages;
			}
		} else if (op == 47) {
			if (a->b0)
				sift_agg_add_path(a->p0, &sift_agg_col_scan_path_methods, a->d0, a->d1, ((RelOptInfo *) a->p0)->rows, NIL, list_make3(list_make3_int((int) a->u0, (int) a->u1, (int) a->b1), a->p1, a->p2), NIL);
			else {
				CustomPath *best = a->p2;
				CustomScan *cs = sift_agg_sip_plan_init(a->p1, best, a->p3, a->p4, &sift_agg_col_scan_plan_methods, 1, 2);
				if (best->custom_private != NIL && linitial(best->custom_private) != NIL)
					((PlannerInfo *) a->p0)->glob->relationOids = lappend_oid(((PlannerInfo *) a->p0)->glob->relationOids, (Oid) linitial_int(linitial(best->custom_private)));
				a->p0 = &cs->scan.plan;
			}
		} else if (op == 48) {
			RsCScanState *cs = a->p0;
			if (a->b0)
				cs->rs = a->p1;
			else {
				const CustomScan *plan = (const CustomScan *) cs->css.ss.ps.plan;
				AttrNumber *attnos = NULL;
				Datum	   *fvals = NULL;
				bool	   *fnull = NULL;
				int			nattrs = 0;
				sift_agg_sip_begin_attrs(cs->css.ss.ss_currentRelation, plan, &attnos, &nattrs, &fvals, &fnull);
				a->p0 = ((EState *) a->p1)->es_query_cxt;
				a->p1 = plan->custom_private;
				a->p2 = attnos;
				a->p3 = fvals;
				a->p4 = fnull;
				a->i0 = nattrs;
			}
		} else if (op == 49) {
			RsCScanState *cs = a->p0;
			EState	   *estate = cs->css.ss.ps.state;
			if (!a->b0) {
				Relation	source = sift_agg_source_open((Oid) a->u0, false, AccessShareLock, a->p1);
				MemoryContext cx = sift_mem_allocset_create(estate->es_query_cxt, "sift col scan");
				List	   *bq = NIL;
				SiftAggVexpr *vxp = NULL;
				sift_agg_source_enter(source, false, estate->es_snapshot);
				sift_agg_source_close(source, false, NoLock);
				if (a->p3 != NULL) {
					MemoryContext old = MemoryContextSwitchTo(cx);
					bq = (List *) sift_agg_bind_param_node(a->p3, estate->es_param_list_info);
					MemoryContextSwitchTo(old);
				}
				if (a->p2 != NULL) {
					vxp = MemoryContextAllocZero(cx, sizeof(SiftAggVexpr));
					SIFT_INVARIANT(sift_agg_vexpr_quals(cx, a->p2, (Index) a->u1, estate->es_param_list_info, a->p1, vxp), "columnar scan vexpr quals of index %u failed to compile", (Oid) a->u0);
				}
				a->p0 = cx;
				a->p1 = bq;
				a->p2 = vxp;
				a->p3 = estate;
				a->u0 = RelationGetRelid(cs->css.ss.ss_currentRelation);
			} else {
				MemoryContext cx = (MemoryContext) (uintptr_t) a->u1;
				const SiftAggInput *in_ptr = a->p1;
				a->p0 = sift_agg_rel_open(estate, in_ptr, a->p2, false);
				a->p1 = a->p3 != NULL ? MemoryContextAllocAligned(cx, sizeof(SiftBatchSel), 64, MCXT_ALLOC_ZERO) : NULL;
				a->p2 = a->p3 != NULL ? sift_agg_bq_open(cx, a->p3, in_ptr, (SiftAggBqCol) (uintptr_t) a->u0, a->p4, NULL, false) : NULL;
			}
		} else if (op == 50) {
			if (a->u0 == 0)
				a->p1 = ((RsCScanState *) a->p0)->rs;
			else if (a->u0 == 1)
				a->b0 = ((SiftAggSource *) a->p0)->next(a->p0, a->p1);
			else if (a->u0 == 2)
				sift_agg_bq_filter(a->p0, a->p1);
			else {
				RsCScanState *cs = a->p0;
				SipEmitReq *r = a->p1;
				a->p0 = sift_agg_sip_emit_row(cs->css.ss.ss_ScanTupleSlot, a->p2, a->p3, a->p4, r->attnos, r->nattrs, r->fvals, r->fnull, r->slots, r->cols, cs->css.ss.ps.ps_ExprContext->ecxt_per_tuple_memory, r->fetches);
			}
		} else if (op == 51) {
			if (a->u0 == 1) {
				sift_agg_release_src_cx(a->p0, a->p1);
				if (a->b0)
					sift_cscan_rescan(a->p2);
			} else {
				sift_agg_explain_index(a->p0, (Oid) a->u1, false);
				if (((ExplainState *) a->p0)->analyze && a->b0)
					ExplainPropertyUInteger("Rows Reread From Heap", NULL, a->u2, a->p0);
			}
		}
	} SIFT_HOST_CATCH();
	return st;
}

static bool cscan_recheck(ScanState *ss, TupleTableSlot *slot) {
	return true;
}
static TupleTableSlot *col_scan_exec(CustomScanState *node) {
	return ExecScan(&node->ss, sift_col_scan_next_rs, cscan_recheck);
}
const CustomPathMethods sift_agg_col_scan_path_methods = {"Sift Scan", sift_col_scan_plan_path_rs, NULL};
static const CustomExecMethods col_scan_exec_methods = {"Sift Scan", sift_col_scan_begin_rs, col_scan_exec, sift_col_scan_end_rs, sift_col_scan_rescan_rs, NULL, NULL, NULL, NULL, NULL, NULL, NULL, sift_col_scan_explain_rs};
SIFT_CSCAN_CREATE_STATE(col_scan_create_state, RsCScanState, col_scan_exec_methods, &TTSOpsVirtual)
const CustomScanMethods sift_agg_col_scan_plan_methods = {"Sift Scan", col_scan_create_state};
