/*
 * agg/gen/gen.c - SAGG_GEN_PG: the states, arguments, transition, combine and final of the generic aggregates in the groups of Sift Aggregate (agg/gen/gen.h)
 */
#include "postgres.h"

#include "access/htup_details.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_type.h"
#include "executor/executor.h"
#include "executor/nodeAgg.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/planmain.h"
#include "optimizer/plancat.h"
#include "storage/buffile.h"
#include "parser/parse_agg.h"
#include "utils/acl.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/expandeddatum.h"
#include "utils/lsyscache.h"
#include "utils/numeric.h"
#include "utils/syscache.h"

#include "core/catname.h"
#include "core/compat.h"
#include "agg/datum.h"
#include "agg/ht/ht.h"
#include "agg/group/nan.h"
#include "agg/plan/int.h"
#include "agg/plan/qual.h"
#include "agg/gen/gen.h"
#include "agg/gen/sort.h"
#include "agg/osa/ship.h"
#include "agg/osa/mode.h"
#include "agg/osa/osa.h"
#include "col/api/rel.h"

#define GEN_TMP_ROW_BYTES	((Size) 1 << 20)	/* the scratch of the rows of a batch an aggregate took, given back once it passes this */

/* ---- the argument values ---- */

static Datum
int_vec_datum(const AggGenArg *a, int scale, const SiftVec *v, uint16 r)
{
	const int64 x = v->type == SVEC_I32 ? ((const int32 *) v->data)[r] : v->type == SVEC_BOOL ? ((const uint8 *) v->data)[r] : ((const int64 *) v->data)[r];
	if (a->typid == NUMERICOID)
		return sift_agg_scaled_numeric(sift_i128_of_i64(x), scale);
	return group_int_datum(a->typid, x);
}

/* the value of row r of a vector as a Datum of the argument's type, in the current memory context */
static Datum
vec_datum(const AggGenArg *a, int scale, const SiftVec *v, uint16 r, bool *isnull)
{
	*isnull = !is_valid(v, r);
	if (*isnull)
	{
		*isnull = !acc_nan_row(v, r);
		return *isnull ? (Datum) 0 : sift_col_nan_numeric();
	}
	switch (v->type)
	{
		case SVEC_F64:
			return a->typid == FLOAT4OID ? Float4GetDatum((float4) ((const double *) v->data)[r]) : Float8GetDatum(((const double *) v->data)[r]);
		case SVEC_NUM128:
			return sift_agg_scaled_numeric(((const SiftI128 *) v->data)[r], scale);
		case SVEC_STRVIEW:
			{
				const SiftStrView *s = &((const SiftStrView *) v->data)[r];

				return PointerGetDatum(cstring_to_text_with_len((const char *) sift_strview_bytes(s), s->len));
			}
		case SVEC_DICT32:
			return sift_agg_dict_text(v, r);
		case SVEC_DATUM:
			return ((const Datum *) v->data)[r];
		default:
			return int_vec_datum(a, scale, v, r);
	}
}

static Datum
col_datum(const AggGen *gen, const AggGenAgg *ga, int c, SiftVec *const *argvec, uint16 r, bool *isnull)
{
	const AggGenCol *col = &ga->col[c];
	return vec_datum(&(AggGenArg) {.typid = col->typid}, col->scale, argvec[col->vec], r, isnull);
}

static void
agg_gen_args_of(AggGen *gen, AggGenAgg *ga, SiftVec *const *argvec, uint16 r, Datum *args, bool *nulls)
{
	for (int k = 0; k < ga->nargs; k++)
	{
		const AggGenArg *a = &ga->arg[k];

		if (a->expr != NULL)
		{
			for (int v = 0; v < a->nvars; v++)
			{
				const int	c = a->var[v];

				gen->slot->tts_values[ga->col[c].att - 1] = col_datum(gen, ga, c, argvec, r, &gen->slot->tts_isnull[ga->col[c].att - 1]);
			}
			args[k] = ExecEvalExprSwitchContext(a->expr, gen->tmp, &nulls[k]);
		}
		else if (a->varies)
			args[k] = col_datum(gen, ga, a->col, argvec, r, &nulls[k]);
		else
		{
			args[k] = a->k;
			nulls[k] = a->knull;
		}
	}
}

/* ---- the state of a group ---- */

/* initialize_aggregate */
static void
state_init(AggGenAgg *ga, AggAcc *acc)
{
	acc->n = AGGGEN_INIT;
	if (ga->initnull)
		acc->n |= AGGGEN_NULL | (ga->strict ? AGGGEN_NOVAL : 0);
	else
	{
		MemoryContext old = MemoryContextSwitchTo(ga->cx->ecxt_per_tuple_memory);

		acc->v0 = datumCopy(ga->initval, ga->tbyval, ga->tlen);
		MemoryContextSwitchTo(old);
	}
}

/* ExecAggCopyTransValue: a new pass-by-reference state is copied into the aggregate's memory, the old one freed */
static void
keep_state(AggGenAgg *ga, AggAcc *acc, int64 f, Datum ov, Datum nv, bool nvnull)
{
	if (!ga->tbyval && DatumGetPointer(nv) != DatumGetPointer(ov))
	{
		if (!nvnull)
		{
			MemoryContext old = MemoryContextSwitchTo(ga->cx->ecxt_per_tuple_memory);

			if (!(DatumIsReadWriteExpandedObject(nv, false, ga->tlen) && MemoryContextGetParent(DatumGetEOHP(nv)->eoh_context) == CurrentMemoryContext))
				nv = datumCopy(nv, ga->tbyval, ga->tlen);
			MemoryContextSwitchTo(old);
		}
		if (!(f & AGGGEN_NULL))
		{
			if (DatumIsReadWriteExpandedObject(ov, false, ga->tlen))
				DeleteExpandedObject(ov);
			else
				pfree(DatumGetPointer(ov));
		}
	}
	acc->v0 = (uint64) nv;
	acc->n = (f & ~(AGGGEN_NULL | AGGGEN_NOVAL)) | (nvnull ? AGGGEN_NULL : 0);
}

void
agg_gen_call_context(AggGen *gen, AggGenAgg *ga, bool final)
{
	gen->as->curpertrans = final ? NULL : &ga->pertrans;
	gen->as->curperagg = final ? &ga->peragg : NULL;
	gen->as->curaggcontext = ga->cx;
}

/* advance_transition_function: the transition function on one input; its temporary memory is the batch's */
void
agg_gen_advance(AggGen *gen, AggGenAgg *ga, AggAcc *acc, const Datum *args, const bool *nulls)
{
	FunctionCallInfo fc = ga->tfc;
	int64		f;
	Datum		nv, ov;
	MemoryContext old;
	if (!(acc->n & AGGGEN_INIT))
		state_init(ga, acc);
	f = acc->n;
	if (ga->strict)
	{
		for (int k = 0; k < ga->ntrans; k++)
			if (nulls[k])
				return;
		if (f & AGGGEN_NOVAL)
		{
			old = MemoryContextSwitchTo(ga->cx->ecxt_per_tuple_memory);
			acc->v0 = (uint64) datumCopy(args[0], ga->tbyval, ga->tlen);
			MemoryContextSwitchTo(old);
			acc->n = f & ~(AGGGEN_NOVAL | AGGGEN_NULL);
			return;
		}
		if (f & AGGGEN_NULL)
			return;
	}
	ov = (Datum) acc->v0;
	fc->args[0].value = ov;
	fc->args[0].isnull = (f & AGGGEN_NULL) != 0;
	for (int k = 0; k < ga->ntrans; k++)
	{
		fc->args[k + 1].value = args[k];
		fc->args[k + 1].isnull = nulls[k];
	}
	fc->isnull = false;
	agg_gen_call_context(gen, ga, false);
	old = MemoryContextSwitchTo(gen->tmp->ecxt_per_tuple_memory);
	nv = FunctionCallInvoke(fc);
	MemoryContextSwitchTo(old);
	keep_state(ga, acc, f, ov, nv, fc->isnull);
}

/* advance_combine_function: the state s of another table joins the state d of the same group */
void
agg_gen_combine(AggGen *gen, int j, AggAcc *d, const AggAcc *s)
{
	AggGenAgg   *ga = gen->agg[j];
	FunctionCallInfo fc = ga->cfc;
	int64		f;
	Datum		ov, res;
	MemoryContext old;
	if (!(s->n & AGGGEN_INIT))
		return;
	if (!(d->n & AGGGEN_INIT))
		state_init(ga, d);
	f = d->n;
	if ((s->n & AGGGEN_NULL) && ga->combinefn.fn_strict)
		return;
	if (ga->combinefn.fn_strict && (f & AGGGEN_NULL))
	{
		old = MemoryContextSwitchTo(ga->cx->ecxt_per_tuple_memory);
		d->v0 = (uint64) datumCopy((Datum) s->v0, ga->tbyval, ga->tlen);
		MemoryContextSwitchTo(old);
		d->n = f & ~(AGGGEN_NULL | AGGGEN_NOVAL);
		return;
	}
	ov = (Datum) d->v0;
	fc->args[0].value = ov;
	fc->args[0].isnull = (f & AGGGEN_NULL) != 0;
	fc->args[1].value = (Datum) s->v0;
	fc->args[1].isnull = (s->n & AGGGEN_NULL) != 0;
	fc->isnull = false;
	agg_gen_call_context(gen, ga, false);
	old = MemoryContextSwitchTo(gen->tmp->ecxt_per_tuple_memory);
	res = FunctionCallInvoke(fc);
	MemoryContextSwitchTo(old);
	keep_state(ga, d, f, ov, res, fc->isnull);
	ResetExprContext(gen->tmp);
}

/* finalize_aggregate: the result of the group, in the current memory context */
static Datum
final_value(AggGen *gen, AggGenAgg *ga, AggAcc *acc, bool *isnull)
{
	const int64 f = acc->n;
	FunctionCallInfo fc = ga->ffc;
	bool		anynull = (f & AGGGEN_NULL) != 0;
	Datum		res;

	if (!ga->has_final)
	{
		*isnull = anynull;
		return (Datum) acc->v0;
	}
	agg_gen_call_context(gen, ga, true);
	fc->args[0].value = MakeExpandedObjectReadOnly((Datum) acc->v0, anynull, ga->tlen);
	fc->args[0].isnull = anynull;
	for (int i = 1; i < ga->nfinal; i++)
	{
		fc->args[i].value = i <= ga->ndirect ? ga->dir[i - 1] : (Datum) 0;
		fc->args[i].isnull = i <= ga->ndirect ? ga->dirnull[i - 1] : true;
		anynull |= fc->args[i].isnull;
	}
	if (ga->finalfn.fn_strict && anynull)
	{
		*isnull = true;
		return (Datum) 0;
	}
	fc->isnull = false;
	res = FunctionCallInvoke(fc);
	*isnull = fc->isnull;
	return res;
}

/* a result into the results file: its place (the segment, then the offset in it) */
static uint64
result_put(AggGen *gen, Datum d, int16 len)
{
	const bool	exp = len == -1 && VARATT_IS_EXTERNAL_EXPANDED(DatumGetPointer(d));
	const Datum flat = exp ? datumCopy(d, false, len) : d;
	const Size	n = datumGetSize(flat, false, len);
	int			fileno;
	off_t		off;

	if (gen->results == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(gen->cx);

		gen->results = BufFileCreateTemp(false);
		MemoryContextSwitchTo(old);
	}
	BufFileTell(gen->results, &fileno, &off);
	BufFileWrite(gen->results, &n, sizeof(n));
	BufFileWrite(gen->results, DatumGetPointer(flat), n);
	if (exp)
		pfree(DatumGetPointer(flat));
	return (uint64) fileno << 32 | (uint64) off;
}

static Datum
result_get(AggGen *gen, uint64 at)
{
	Size		n;
	void	   *p;

	if (BufFileSeek(gen->results, (int) (at >> 32), (off_t) (uint32) at, SEEK_SET) != 0)
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not seek in the results file of an aggregate"),
						errhint("Check the free space of the temporary tablespace.")));
	BufFileReadExact(gen->results, &n, sizeof(n));
	p = palloc(n);
	BufFileReadExact(gen->results, p, n);
	return PointerGetDatum(p);
}

static void
results_close(AggGen *gen)
{
	if (gen->results != NULL)
		BufFileClose(gen->results);
	gen->results = NULL;
}

/* keep a group's finalized result in gen->res while it fits gen->limit, or in the results file */
void
agg_gen_keep_result(AggGen *gen, AggGenAgg *ga, AggAcc *acc, Datum value, bool isnull)
{
	bool		to_file = false;

	if (!isnull && !ga->rbyval)
	{
		const Size	sz = datumGetSize(value, false, ga->rlen),
					used = MemoryContextMemAllocated(gen->res, true);
		MemoryContext old;

		to_file = gen->limit != UINT64_MAX && (used >= gen->limit || sz > gen->limit - used);
		old = MemoryContextSwitchTo(to_file ? gen->tmp->ecxt_per_tuple_memory : gen->res);
		value = to_file ? (Datum) result_put(gen, value, ga->rlen) : datumCopy(value, ga->rbyval, ga->rlen);
		MemoryContextSwitchTo(old);
	}
	acc->v0 = (uint64) value;
	acc->n = AGGGEN_DONE | (isnull ? AGGGEN_RNULL : 0) | (to_file ? AGGGEN_FILE : 0);
}

/* the result of a group whose inputs went through the transition function (or none did): made in tmp, then kept in gen->res or the results file */
void
agg_gen_final(AggGen *gen, AggGenAgg *ga, AggAcc *acc)
{
	MemoryContext old = MemoryContextSwitchTo(gen->tmp->ecxt_per_tuple_memory);
	bool		isnull;
	Datum		res;

	if (!(acc->n & AGGGEN_INIT))
		state_init(ga, acc);
	res = final_value(gen, ga, acc, &isnull);
	agg_gen_keep_result(gen, ga, acc, res, isnull);
	acc->n |= AGGGEN_INIT;
	MemoryContextSwitchTo(old);
	ResetExprContext(gen->tmp);
}

Datum
agg_gen_datum(AggGen *gen, int j, AggAcc *acc, bool *isnull)
{
	AggGenAgg   *ga = gen->agg[j];
	Datum		res;

	if (acc->n & AGGGEN_DONE)
	{
		*isnull = (acc->n & AGGGEN_RNULL) != 0;
		return acc->n & AGGGEN_FILE ? result_get(gen, acc->v0) : (Datum) acc->v0;
	}
	if (!(acc->n & AGGGEN_INIT))
		state_init(ga, acc);
	res = final_value(gen, ga, acc, isnull);
	return !*isnull && !ga->rbyval ? datumCopy(res, ga->rbyval, ga->rlen) : res;
}

/* aggregate j of a group takes row r of the batch */
void
agg_gen_fold(AggGen *gen, int j, AggAcc *acc, SiftVec *const *argvec, uint16 r)
{
	AggGenAgg   *ga = gen->agg[j];
	Datum		args[FUNC_MAX_ARGS];
	bool		nulls[FUNC_MAX_ARGS];
	MemoryContext old = MemoryContextSwitchTo(gen->tmp->ecxt_per_tuple_memory);

	agg_gen_args_of(gen, ga, argvec, r, args, nulls);
	if (!ga->sorted)
		agg_gen_advance(gen, ga, acc, args, nulls);
	else if (!ga->ordered || agg_osa_takes(ga, nulls))
	{
		if (acc->v1 == 0)
			acc->v1 = ++ga->nsid;
		acc->aux++;
		if (ga->mode == NULL || !agg_mode_take(ga, (uint32) acc->v1 - 1, args[0]))
			agg_gen_sort_put(ga->sort, (uint32) acc->v1 - 1, args, nulls);
	}
	MemoryContextSwitchTo(old);
	if (gen->tmp->ecxt_per_tuple_memory->mem_allocated > (gen->limit != UINT64_MAX ? Min(GEN_TMP_ROW_BYTES, Max((Size) 32 * 1024, gen->limit / 8)) : GEN_TMP_ROW_BYTES))
		ResetExprContext(gen->tmp);
}

/* ---- the scan has ended ---- */

typedef void (*AggAccFn) (void *arg, int j, AggAcc *acc);

/* every state of aggregate j in the groups of every set */
static void
each_acc(SiftAggGroup *g, int j, AggAccFn fn, void *arg)
{
	for (int s = 0; s < g->nsets; s++)
	{
		AggSet	   *set = &g->set[s];
		const SiftAggSlot64 *slot;

		if (set->nk == 0)
		{
			if (set->plain_row)
				fn(arg, j, &set->plain[j]);
			continue;
		}
		SIFT_HT_FOREACH(&set->ht, slot)
			fn(arg, j, (AggAcc *) (sift_ht_ext(&set->ht, slot) + g->off[j]));
	}
}

typedef struct AggGenIndex
{
	AggGen	   *gen;
	AggGenAgg   *ga;
	AggAcc	  **accs;
} AggGenIndex;

static void
index_acc(void *arg, int j, AggAcc *acc)
{
	AggGenIndex *ix = arg;

	if (acc->v1 != 0)
		ix->accs[acc->v1 - 1] = acc;
	else
		agg_gen_final(ix->gen, ix->ga, acc);
}

/* the inputs of a sorted aggregate are gone: its sort and its count */
static void
end_inputs(AggGenAgg *ga)
{
	if (ga->sort != NULL)
		agg_gen_sort_end(ga->sort);
	if (ga->mode != NULL)
		agg_mode_free(ga->mode);
	ga->sort = NULL;
	ga->mode = NULL;
}

/* the inputs of a sorted aggregate go to a sort of an equal part of work_mem, or to the count of a mode() first */
static void
begin_inputs(AggGenAgg *ga, MemoryContext cx, int sort_kb)
{
	ga->sort = agg_gen_sort_begin(ga, cx, sort_kb);
	ga->mode = agg_mode_new(ga, cx, sort_kb);
}

void
agg_gen_finish(AggGen *gen, SiftAggGroup *g)
{
	for (int j = 0; j < gen->spec->naggs; j++)
	{
		AggGenAgg   *ga = gen->agg[j];
		AggGenIndex	ix = {gen, ga};

		if (ga == NULL || !ga->sorted)
			continue;
		/* check-memory: allow one pointer for each group the scan met, which the group table holds as well */
		ix.accs = palloc0(Max(ga->nsid, 1) * sizeof(AggAcc *));
		each_acc(g, j, index_acc, &ix);
		if (ga->mode != NULL)
			agg_mode_finish(gen, ga, ix.accs, ga->nsid);
		else
			agg_gen_sort_drain(gen, ga, ix.accs, ga->nsid);
		end_inputs(ga);
		pfree(ix.accs);
	}
}

/* ---- the aggregates of a statement ---- */

static Datum
const_arg(Expr *e, MemoryContext cx, Oid typid, bool *isnull)
{
	int16		len;
	bool		byval;
	ExprContext *ec = CreateStandaloneExprContext();
	Datum		d = ExecEvalExprSwitchContext(ExecInitExpr(e, NULL), ec, isnull);
	get_typlenbyval(typid, &len, &byval);
	if (!*isnull)
	{
		MemoryContext old = MemoryContextSwitchTo(cx);

		d = datumCopy(d, byval, len);
		MemoryContextSwitchTo(old);
	}
	FreeExprContext(ec, true);
	return d;
}

static void
check_acl(const Aggref *ref, const Form_pg_aggregate ag, Oid owner)
{
	AclResult	ar = object_aclcheck(ProcedureRelationId, ref->aggfnoid, GetUserId(), ACL_EXECUTE);

	if (ar != ACLCHECK_OK)
		aclcheck_error(ar, OBJECT_AGGREGATE, sift_func_name(ref->aggfnoid));
	foreach_oid(fn, list_make2_oid(ag->aggtransfn, ag->aggfinalfn))
	{
		if (!OidIsValid(fn))
			continue;
		ar = object_aclcheck(ProcedureRelationId, fn, owner, ACL_EXECUTE);
		if (ar != ACLCHECK_OK)
			aclcheck_error(ar, OBJECT_FUNCTION, sift_func_name(fn));
	}
}

/* the functions of the aggregate, ready to be called through fmgr with the AggState as their context */
static void
open_functions(AggGen *gen, AggGenAgg *ga, Form_pg_aggregate ag, Oid *inputTypes, int numArguments)
{
	Aggref	   *ref = ga->ref;
	Expr	   *e;
	build_aggregate_transfn_expr(inputTypes, numArguments, list_length(ref->aggdirectargs), ref->aggvariadic, ga->transtype, ref->inputcollid, ag->aggtransfn,
								 InvalidOid, &e, NULL);
	fmgr_info(ag->aggtransfn, &ga->transfn);
	fmgr_info_set_expr((Node *) e, &ga->transfn);
	ga->strict = ga->transfn.fn_strict;
	ga->tfc = palloc0(SizeForFunctionCallInfo(1 + ga->ntrans));
	InitFunctionCallInfoData(*ga->tfc, &ga->transfn, 1 + ga->ntrans, ref->inputcollid, (Node *) gen->as, NULL);
	ga->ndirect = list_length(ref->aggdirectargs);
	if (OidIsValid(ag->aggfinalfn))
	{
		ga->has_final = true;
		ga->nfinal = ag->aggfinalextra ? numArguments + 1 : ga->ndirect + 1;
		build_aggregate_finalfn_expr(inputTypes, ga->nfinal, ga->transtype, ref->aggtype, ref->inputcollid, ag->aggfinalfn, &e);
		fmgr_info(ag->aggfinalfn, &ga->finalfn);
		fmgr_info_set_expr((Node *) e, &ga->finalfn);
		ga->ffc = palloc0(SizeForFunctionCallInfo(ga->nfinal));
		InitFunctionCallInfoData(*ga->ffc, &ga->finalfn, ga->nfinal, ref->inputcollid, (Node *) gen->as, NULL);
	}
	if (OidIsValid(ag->aggcombinefn))
	{
		ga->has_combine = true;
		fmgr_info(ag->aggcombinefn, &ga->combinefn);
		ga->cfc = palloc0(SizeForFunctionCallInfo(2));
		InitFunctionCallInfoData(*ga->cfc, &ga->combinefn, 2, ref->inputcollid, (Node *) gen->as, NULL);
	}
	if (OidIsValid(ag->aggserialfn))
	{
		build_aggregate_serialfn_expr(ag->aggserialfn, &e);
		fmgr_info(ag->aggserialfn, &ga->serialfn);
		fmgr_info_set_expr((Node *) e, &ga->serialfn);
		ga->sfc = palloc0(SizeForFunctionCallInfo(1));
		InitFunctionCallInfoData(*ga->sfc, &ga->serialfn, 1, InvalidOid, (Node *) gen->as, NULL);
		build_aggregate_deserialfn_expr(ag->aggdeserialfn, &e);
		fmgr_info(ag->aggdeserialfn, &ga->deserialfn);
		fmgr_info_set_expr((Node *) e, &ga->deserialfn);
		ga->dfc = palloc0(SizeForFunctionCallInfo(2));
		InitFunctionCallInfoData(*ga->dfc, &ga->deserialfn, 2, InvalidOid, (Node *) gen->as, NULL);
	}
}

static int
att_pos(const List *atts, int att)
{
	for (int i = 0; i < list_length(atts); i++)
		if (list_nth_int(atts, i) == att)
			return i;
	return -1;
}

/* the Var an argument is, when it is one or a relabeling of one: the column the scan reads as it is */
static const Var *
plain_var(const Expr *e)
{
	while (IsA(e, RelabelType))
		e = ((const RelabelType *) e)->arg;
	return IsA(e, Var) ? (const Var *) e : NULL;
}

/* the distinct columns of the table the arguments of the call read, in the order they first appear: the order of the columns of the aggregate in the spec */
static List *
argument_columns(const Aggref *ref)
{
	List	   *atts = NIL;

	foreach_node(TargetEntry, te, ref->args)
		foreach_node(Var, v, pull_var_clause((Node *) te->expr, PVC_RECURSE_PLACEHOLDERS))
			if (!list_member_int(atts, v->varattno))
				atts = lappend_int(atts, v->varattno);
	return atts;
}

static void
init_arguments(AggGen *gen, AggGenAgg *ga, const SiftAggCall *a)
{
	List	   *atts = argument_columns(ga->ref);
	int			k = 0;
	ga->ncols = list_length(atts);
	for (int c = 0; c < ga->ncols; c++)
	{
		const SiftAggCol *col = c == 0 ? &a->arg : c == 1 ? &a->arg2 : &a->xcol[c - 2];

		ga->col[c] = (AggGenCol) {.att = list_nth_int(atts, c),.typid = col->typid,.scale = col->scale,
			.vec = c == 0 ? ga->j : c == 1 ? gen->spec->naggs + ga->j : sift_agg_agg_xvec(gen->spec, ga->j) + c - 2};
		gen->natts = Max(gen->natts, ga->col[c].att);
	}
	foreach_node(TargetEntry, te, ga->ref->args)
	{
		AggGenArg   *arg = &ga->arg[k++];
		const Var  *pv = plain_var(te->expr);
		List	   *vars = pull_var_clause((Node *) te->expr, PVC_RECURSE_PLACEHOLDERS);

		arg->typid = exprType((Node *) te->expr);
		arg->varies = vars != NIL;
		if (vars == NIL)
			arg->k = const_arg(te->expr, gen->cx, arg->typid, &arg->knull);
		else if (pv != NULL)
			arg->col = att_pos(atts, pv->varattno);
		else
		{
			arg->expr = ExecInitExpr(te->expr, NULL);
			arg->var = palloc(list_length(vars) * sizeof(int));
			foreach_node(Var, v, vars)
				arg->var[arg->nvars++] = att_pos(atts, v->varattno);
		}
	}
}

static AggGenAgg *
agg_new(AggGen *gen, int j, Aggref *ref, int sort_kb)
{
	AggGenAgg   *ga = MemoryContextAllocZero(gen->cx, sizeof(AggGenAgg));
	const SiftAggCall *a = &gen->spec->agg[j];
	HeapTuple	tup = SearchSysCache1(AGGFNOID, ObjectIdGetDatum(ref->aggfnoid)),
				proc = SearchSysCache1(PROCOID, ObjectIdGetDatum(ref->aggfnoid));
	Oid			inputTypes[FUNC_MAX_ARGS];
	int			numArguments = get_aggregate_argtypes(ref, inputTypes);
	Form_pg_aggregate ag;
	Datum		txt;
	SIFT_INVARIANT(HeapTupleIsValid(tup) && HeapTupleIsValid(proc), "cache lookup failed for aggregate %u", ref->aggfnoid);
	ag = (Form_pg_aggregate) GETSTRUCT(tup);
	ga->j = j;
	ga->spec = a;
	ga->ref = ref;
	ga->nargs = list_length(ref->args);
	foreach_node(TargetEntry, te, ref->args)
		ga->ntrans += !te->resjunk;
	ga->arg = palloc0(Max(ga->nargs, 1) * sizeof(AggGenArg));
	ga->ordered = ref->aggkind != AGGKIND_NORMAL;
	ga->hyp = ref->aggkind == AGGKIND_HYPOTHETICAL;
	ga->distinct = ref->aggdistinct != NIL;
	ga->sorted = ga->ordered || ga->distinct || ref->aggorder != NIL;
	check_acl(ref, ag, ((Form_pg_proc) GETSTRUCT(proc))->proowner);
	ga->transtype = resolve_aggregate_transtype(ref->aggfnoid, ag->aggtranstype, inputTypes, numArguments);
	get_typlenbyval(ga->transtype, &ga->tlen, &ga->tbyval);
	get_typlenbyval(ref->aggtype, &ga->rlen, &ga->rbyval);
	open_functions(gen, ga, ag, inputTypes, numArguments);
	txt = SysCacheGetAttr(AGGFNOID, tup, Anum_pg_aggregate_agginitval, &ga->initnull);
	if (!ga->initnull)
	{
		Oid			infn,
					ioparam;

		getTypeInputInfo(ga->transtype, &infn, &ioparam);
		ga->initval = OidInputFunctionCall(infn, TextDatumGetCString(txt), ioparam, -1);
	}
	ReleaseSysCache(proc);
	ReleaseSysCache(tup);
	ga->dir = palloc0(Max(ga->ndirect, 1) * sizeof(Datum));
	ga->dirnull = palloc0(Max(ga->ndirect, 1) * sizeof(bool));
	foreach_ptr(Expr, d, ref->aggdirectargs)
		ga->dir[foreach_current_index(d)] = const_arg(d, gen->cx, exprType((Node *) d), &ga->dirnull[foreach_current_index(d)]);
	init_arguments(gen, ga, a);
	ga->cx = CreateStandaloneExprContext();
	ga->pertrans.aggref = ref;
	ga->pertrans.aggshared = false;
	ga->peragg.aggref = ref;
	if (ga->sorted)
		begin_inputs(ga, gen->cx, sort_kb);
	return ga;
}

/* the sorted aggregates share work_mem: each sort holds an equal part of it, and spills to disk beyond */
static int
sort_share_kb(const SiftAggSpec *spec)
{
	int			sorted = 0;
	foreach_node(Aggref, a, spec->genref)
		sorted += a->aggkind != AGGKIND_NORMAL || a->aggdistinct != NIL || a->aggorder != NIL;
	return Max(work_mem / Max(sorted, 1), 64);
}

/* the row the expressions read: attributes no argument reads are NULL integers, the others have the type of their column */
static void
make_slot(AggGen *gen)
{
	TupleDesc	desc = CreateTemplateTupleDesc(gen->natts);
	for (int i = 1; i <= gen->natts; i++)
		TupleDescInitEntry(desc, i, "a", INT4OID, -1, 0);
	for (int j = 0; j < gen->spec->naggs; j++)
		if (gen->agg[j] != NULL)
			foreach_node(TargetEntry, te, gen->agg[j]->ref->args)
				foreach_node(Var, v, pull_var_clause((Node *) te->expr, PVC_RECURSE_PLACEHOLDERS))
				{
					TupleDescInitEntry(desc, v->varattno, "a", v->vartype, v->vartypmod, 0);
					if (OidIsValid(v->varcollid))
						TupleDescInitEntryCollation(desc, v->varattno, v->varcollid);
				}
	sift_tupdesc_finalize(desc);
	gen->slot = MakeSingleTupleTableSlot(desc, &TTSOpsVirtual);
	ExecClearTuple(gen->slot);
	memset(gen->slot->tts_isnull, true, gen->natts * sizeof(bool));
	ExecStoreVirtualTuple(gen->slot);
	gen->tmp->ecxt_scantuple = gen->slot;
}

AggGen *
agg_gen_new(const SiftAggSpec *spec, MemoryContext cx, uint64 limit)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	AggGen	   *gen = palloc0(sizeof(AggGen));
	const int	sort_kb = sort_share_kb(spec);
	int			at = 0;
	gen->spec = spec;
	gen->cx = cx;
	gen->limit = limit;
	gen->as = makeNode(AggState);
	gen->tmp = CreateStandaloneExprContext();
	gen->as->tmpcontext = gen->tmp;
	gen->res = AllocSetContextCreate(cx, "sift agg generic results", ALLOCSET_SMALL_SIZES);
	gen->agg = palloc0(Max(spec->naggs, 1) * sizeof(AggGenAgg *));
	for (int j = 0; j < spec->naggs; j++)
		if (group_is_gen(&spec->agg[j]))
		{
			gen->agg[j] = agg_new(gen, j, list_nth_node(Aggref, spec->genref, at++), sort_kb);
			gen->sorted |= gen->agg[j]->sorted;
		}
	if (gen->natts > 0)
		make_slot(gen);
	MemoryContextSwitchTo(old);
	return gen;
}

void
agg_gen_free(AggGen *gen)
{
	for (int j = 0; j < gen->spec->naggs; j++)
		if (gen->agg[j] != NULL)
		{
			end_inputs(gen->agg[j]);
			FreeExprContext(gen->agg[j]->cx, true);
		}
	if (gen->slot != NULL)
		ExecDropSingleTupleTableSlot(gen->slot);
	FreeExprContext(gen->tmp, true);
	MemoryContextDelete(gen->res);
	results_close(gen);
}

void
agg_gen_hold(AggGen *gen)
{
	for (int j = 0; j < gen->spec->naggs; j++)
	{
		AggGenAgg   *ga = gen->agg[j];

		if (ga == NULL || !ga->sorted)
			continue;
		agg_osa_hold(gen, ga);
		end_inputs(ga);
		ga->nsid = 0;
		begin_inputs(ga, gen->cx, sort_share_kb(gen->spec));
	}
}

void
agg_gen_restart(AggGen *gen)
{
	MemoryContext old = MemoryContextSwitchTo(gen->cx);
	MemoryContextReset(gen->res);
	results_close(gen);
	agg_gen_release(gen);
	for (int j = 0; j < gen->spec->naggs; j++)
		if (gen->agg[j] != NULL && gen->agg[j]->sorted)
		{
			gen->agg[j]->nsid = 0;
			begin_inputs(gen->agg[j], gen->cx, sort_share_kb(gen->spec));
		}
	MemoryContextSwitchTo(old);
}

/* The bytes of the contexts of the states, each read at once; their child contexts are walked on every 64th call, or when the sum nears the limit */
uint64
agg_gen_bytes(AggGen *gen)
{
	const uint64 res = MemoryContextMemAllocated(gen->res, false);
	uint64		bytes = res;
	uint64		nested;
	for (int j = 0; j < gen->spec->naggs; j++)
		if (gen->agg[j] != NULL)
			bytes += gen->agg[j]->cx->ecxt_per_tuple_memory->mem_allocated;
	if ((gen->mem_checks++ & 7) != 0 && bytes == gen->last_direct && bytes + gen->nested_bytes <= gen->limit / 2)
		return bytes + gen->nested_bytes;
	gen->last_direct = bytes;
	nested = MemoryContextMemAllocated(gen->res, true) - res;
	for (int j = 0; j < gen->spec->naggs; j++)
		if (gen->agg[j] != NULL)
		{
			MemoryContext cx = gen->agg[j]->cx->ecxt_per_tuple_memory;

			nested += MemoryContextMemAllocated(cx, true) - cx->mem_allocated;
		}
	gen->nested_bytes = nested;
	return bytes + nested;
}

static bool
anon_record_type(Oid t)
{
	Oid			base = getBaseType(t),
				elem = get_element_type(base);

	return base == RECORDOID || base == RECORDARRAYOID || (OidIsValid(elem) && getBaseType(elem) == RECORDOID);
}

bool
agg_gen_can_spill(const AggGen *gen)
{
	for (int j = 0; j < gen->spec->naggs; j++)
	{
		const AggGenAgg *ga = gen->agg[j];

		if (ga == NULL)
			continue;
		if (ga->sorted || !ga->has_combine || (ga->transtype == INTERNALOID && (ga->sfc == NULL || ga->dfc == NULL)) ||
			anon_record_type(ga->transtype) || anon_record_type(ga->ref->aggtype))
			return false;
		for (int k = 0; k < ga->nargs; k++)
			if (anon_record_type(ga->arg[k].typid))
				return false;
	}
	return true;
}

/* a group table that cannot spill holds more than its memory: the planner's estimate of the groups was far off */
void
agg_gen_no_spill(const AggGen *gen)
{
	ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("the groups of an aggregate that cannot spill outgrow the memory of the group table"),
					errhint("Raise work_mem or hash_mem_multiplier, or run the statement with sift.enable_agg = off.")));
}

/* ---- the planner ---- */
bool
sift_agg_spec_has_gen(const SiftAggSpec *spec)
{
	for (int j = 0; j < spec->naggs; j++)
		if (group_is_gen(&spec->agg[j]))
			return true;
	return false;
}
bool
sift_agg_vec_of_gen(const SiftAggSpec *spec, int v)
{
	for (int j = 0; j < spec->naggs; j++)
		if (group_is_gen(&spec->agg[j]) &&
			(v == j || v == spec->naggs + j || (v >= sift_agg_agg_xvec(spec, j) && v < sift_agg_agg_xvec(spec, j) + spec->agg[j].nxcols)))
			return true;
	return false;
}
/* the bytes of a group: its slot, the states of its aggregates and what a sort or a state of a typical aggregate keeps beside them */
#define AGGGEN_GROUP_BYTES	128
bool
sift_agg_gen_fits(const SiftAggSpec *spec, double groups)
{
	return !sift_agg_spec_has_gen(spec) ||
		(groups > 0 && groups * (sizeof(SiftAggSlot64) + 1 + (double) spec->naggs * sizeof(AggAcc) + AGGGEN_GROUP_BYTES) <= (double) get_hash_memory_limit());
}
/* does the aggregate show a transition or final function that is volatile */
static bool
volatile_fns(Oid agg)
{
	HeapTuple	tup = SearchSysCache1(AGGFNOID, ObjectIdGetDatum(agg));
	Form_pg_aggregate ag;
	bool		vol;

	SIFT_INVARIANT(HeapTupleIsValid(tup), "cache lookup failed for aggregate %u", agg);
	ag = (Form_pg_aggregate) GETSTRUCT(tup);
	vol = func_volatile(ag->aggtransfn) == PROVOLATILE_VOLATILE || (OidIsValid(ag->aggfinalfn) && func_volatile(ag->aggfinalfn) == PROVOLATILE_VOLATILE);
	ReleaseSysCache(tup);
	return vol;
}
static bool
has_tag(Node *n, void *tag)
{
	return n != NULL && (nodeTag(n) == *(const NodeTag *) tag || expression_tree_walker(n, has_tag, tag));
}
/* an expression the executor evaluates by itself: of the columns of the row or of none (then once), stable, and reading nothing the scan cannot give it */
static bool
stable_arg(const Expr *e)
{
	NodeTag		param = T_Param;

	return !contain_volatile_functions((Node *) e) && !contain_subplans((Node *) e) && !contain_agg_clause((Node *) e) && !contain_window_function((Node *) e) &&
		!expression_returns_set((Node *) e) && !has_tag((Node *) e, &param);
}
static int
var_position(const List *vars, const Var *v)
{
	foreach_node(Var, w, vars)
		if (w->varno == v->varno && w->varattno == v->varattno)
			return foreach_current_index(w);
	return -1;
}
/* the distinct columns the arguments read, in the order they first appear: the order of the columns of the aggregate in the spec */
static List *
argument_vars(Aggref *a)
{
	List	   *vars = NIL;

	foreach_node(TargetEntry, te, a->args)
		foreach_node(Var, v, pull_var_clause((Node *) te->expr, PVC_RECURSE_PLACEHOLDERS))
			if (var_position(vars, v) < 0)
				vars = lappend(vars, v);
	return vars;
}
/* a column of any relation of the statement as the attribute the expressions of the aggregates read: its position among the columns that the generic aggregates of the statement read */
static Node *
attribute_of(Node *n, List **vars)
{
	if (n != NULL && IsA(n, Var))
	{
		Var		   *v = (Var *) n;
		int			at = var_position(*vars, v);

		if (at < 0)
		{
			*vars = lappend(*vars, copyObject(v));
			at = list_length(*vars) - 1;
		}
		return (Node *) makeVar(1, at + 1, v->vartype, v->vartypmod, v->varcollid, 0);
	}
	return expression_tree_mutator(n, attribute_of, vars);
}
Aggref *
sift_agg_gen_compile(AggPlan *p, Aggref *a, SiftAggCall *out)
{
	Aggref	   *ref;
	int			col = 0;
	NodeTag		phv = T_PlaceHolderVar;

	if (a->agglevelsup != 0 || a->aggsplit != AGGSPLIT_SIMPLE || list_length(a->args) > FUNC_MAX_ARGS || volatile_fns(a->aggfnoid) || sift_agg_float_factor_sum(a) ||
		(a->aggkind != AGGKIND_NORMAL && !sift_agg_osa_eligible(a)) || (a->aggdistinct != NIL && a->aggkind != AGGKIND_NORMAL) ||
		(a->aggdistinct != NIL && list_length(a->aggdistinct) != list_length(a->args)))
		return NULL;
	foreach_ptr(Node, d, a->aggdirectargs)
		if (contain_var_clause(d) || !stable_arg((Expr *) d) || has_tag(d, &phv))
			return NULL;
	*out = (SiftAggCall) {.kind = a->aggkind == AGGKIND_NORMAL ? SAGG_GEN_PG : SAGG_OSA,.restype = a->aggtype};
	ref = copyObject(a);
	foreach_node(TargetEntry, te, ref->args)
	{
		if (!stable_arg(te->expr) || (te->expr = (Expr *) sift_agg_placeholder_strip_strict((Node *) sift_agg_plan_json_vars(p, te->expr, true))) == NULL ||
			has_tag((Node *) te->expr, &phv))
			return NULL;
	}
	foreach_node(Var, v, argument_vars(ref))
	{
		if (col == AGGGEN_MAX_COLS || !sift_agg_plan_read_column(p, (Expr *) v, true, col == 0 ? &out->arg : col == 1 ? &out->arg2 : &out->xcol[col - 2]))
			return NULL;
		col++;
	}
	out->nxcols = Max(col - 2, 0);
	foreach_node(TargetEntry, te, ref->args)
		te->expr = (Expr *) attribute_of((Node *) te->expr, &p->gen_vars);
	record_plan_function_dependency(p->root, a->aggfnoid);
	return ref;
}
