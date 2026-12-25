/*
 * host_pg/agg_exec_leaf_ast.c - PG AST, sweep, GPU dict, and parallel DSM setup for aggregate execution.
 */
#include "postgres.h"

#ifdef SIFT_TESTING
#include "core/test_phase.h"
#endif

#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "storage/dsm.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "libpq/pqformat.h"
#include "utils/memutils.h"
#include "utils/numeric.h"
#include "agg/group/ext.h"

#include "agg/budget.h"
#include "agg/datum.h"
#include "agg/exec/int.h"
#include "agg/gpu/dict.h"
#include "agg/group/cmp.h"
#include "agg/group/compact.h"
#include "agg/group/int.h"
#include "agg/par/par.h"
#include "agg/safety.h"
#include "agg/sweep.h"
#include "agg/two/fold.h"
#include "agg/unnest/cells_int.h"
#include "core/explain.h"
#include "core/memtrack.h"
#include "core/par/pool.h"
#include "core/store/ops.h"
#include "host_pg/ffi_pg.h"

#define SWEEP_PAIR_BYTES 32

extern void *sift_rs_sweep_plan_new(const SiftAggSpec *spec, const SiftAggSweepLead *lead,
									const SiftUnitZone *zones, const uint32 *unit_refs,
									const uint32 *unit_gs, uint32 n, uint64 hash_budget);
extern void sift_rs_sweep_plan_drop(void *p);
extern uint32 sift_rs_sweep_route_batch(void *p, const SiftBatchSel *bs, const SiftVec *v,
										uint32 *bands_out, uint64 *masks_out, uint16 *counts_out);
extern bool sift_rs_sweep_next_unit(void *p, uint32 *ref_out, uint32 *g_out);
extern void sift_rs_sweep_advance_read(void *p);
extern void sift_rs_sweep_band_meta(const void *p, uint32 b, uint32 emit, uint32 spec_groups_est,
									uint32 *est_open_out, uint32 *groups_est_out);
extern void sift_rs_sweep_info(const void *p, uint32 *n_out, uint32 *read_out, double *rows_out);
extern int sift_rs_sweep_dist_agg(const SiftAggSpec *spec, bool has_ext, int par_strategy, bool any_generic_key);
extern int64 sift_rs_gpu_dict_code_in(const SiftGpuDictView *d, const uint8 *s, uint32 len);
extern void sift_rs_agg_par_dsm_layout(const SiftAggParShape *sh, SiftAggParDsmHdr *h);
extern SiftStatus sift_rs_agg_par_admit(SiftAggParShape *sh, Size plan_window, Size *dsm_bytes_out, SiftErrBuf *err);
extern SiftStatus sift_rs_group_rec_state(SiftAggGroup *g, const int64 *key, const SiftAggStrIn *str,
										  uint64 key_nulls, uint8 **state_out, SiftErrBuf *err);
extern SiftStatus sift_rs_group_slot_of(void *g, void *set, void *ht, const int64 *key,
										const SiftAggStrIn *str_in, uint64 nulls, void **out_slot, SiftErrBuf *err);
extern SiftStatus sift_rs_group_spill_next(void *set, const void **out_ht, SiftErrBuf *err);
extern const uint64 *sift_rs_compact_next_slot(const SiftCompact *c, uint64 *at);
extern SiftStatus sift_rs_compact_upsert(SiftAggGroup *g, AggSet *set, const SiftCompact *c,
										 const uint64 *slot, SiftAggSlot64 **out_slot, SiftErrBuf *err);

/* ---- 1. Sweep & group absorb ---- */

static void
rec_absorb_table(SiftAggGroup *into, AggSet *is, const SiftAggGroup *from, const AggSet *fs, const SiftSaltedHT *ht)
{
	int64		key[SIFT_AGG_MAX_KEYS];
	SiftAggStrIn str[SIFT_AGG_MAX_KEYS];
	uint64		nulls;

	for (uint32 i = 0; i < ht->capacity; i++)
	{
		const SiftAggSlot64 *s = &ht->slots[i];
		const AggAcc *acc;
		AggAcc	   *dst;

		if (!(ht->ctrl[i] & 0x80))
			continue;
		group_slot_keys(from, fs, ht, s, key, str, &nulls);
		acc = (const AggAcc *) sift_ht_ext(ht, s);
		if (is->tlht != NULL)
		{
			uint8	   *st_ptr = NULL;

			if (into->set[0].nk > 0)
				group_table_only(into, &into->set[0]);
			SIFT_RS_CALL(NULL, sift_rs_group_rec_state(into, key, str, nulls, &st_ptr, &_sift_eb));
			dst = (AggAcc *) st_ptr;
		}
		else
		{
			void	   *slot_out = NULL;

			SIFT_RS_CALL(NULL, sift_rs_group_slot_of(into, is, &is->ht, key, str, nulls, &slot_out, &_sift_eb));
			dst = (AggAcc *) sift_ht_ext(&is->ht, (const SiftAggSlot64 *) slot_out);
		}
		for (int j = 0; j < into->spec->naggs; j++)
			group_merge_acc(into, &into->spec->agg[j], &dst[j], &acc[j]);
	}
}

static void
compact_absorb_local(AggSet *into, const AggSet *from)
{
	SiftAggGroup *g = into->owner;
	const SiftCompact *c = from->cmp;
	AggAcc	   *acc = palloc(Max(g->spec->naggs, 1) * sizeof(*acc));
	const uint64 *slot;
	uint64		at = 0;

	while ((slot = sift_rs_compact_next_slot(c, &at)) != NULL)
	{
		SiftAggSlot64 *out_s = NULL;
		AggAcc	   *dst;

		SIFT_RS_CALL(NULL, sift_rs_compact_upsert(g, into, c, slot, &out_s, &_sift_eb));
		dst = (AggAcc *) sift_ht_ext(&into->ht, out_s);
		group_compact_acc(from->owner, from, slot, acc);
		for (int j = 0; j < g->spec->naggs; j++)
			group_merge_acc(g, &g->spec->agg[j], &dst[j], &acc[j]);
	}
	pfree(acc);
}

static bool
agg_group_absorb_local(SiftAggGroup *into, SiftAggGroup *from)
{
	AggSet	   *is = &into->set[0];
	AggSet	   *fs = &from->set[0];
	MemoryContext old = MemoryContextSwitchTo(into->cx);

	SIFT_INVARIANT(into->nsets == 1 && (from->spec == into->spec ||
				   (from->spec->nkeys == into->spec->nkeys && from->spec->naggs == into->spec->naggs &&
					from->spec->key == into->spec->key && from->spec->agg == into->spec->agg)),
				   "a table takes the groups of a table of its own statement and one set of keys");
	SIFT_INVARIANT(into->gkeys == NULL && from->gkeys == NULL, "a table took the groups of another whose generic keys are codes of its own dictionary");
	into->dist_done = true;
	if (fs->nk == 0)
	{
		for (int j = 0; j < into->spec->naggs; j++)
			group_merge_acc(into, &into->spec->agg[j], &is->plain[j], &fs->plain[j]);
		is->plain_row |= fs->plain_row;
	}
	else
	{
		group_table_only(into, is);
		if (fs->cmp != NULL)
			compact_absorb_local(is, fs);
		else if (fs->tlht != NULL)
		{
			for (uint32 b = 0; b < SIFT_TWOLEVEL_BUCKETS; b++)
				if (fs->tlht->bucket_init[b])
					rec_absorb_table(into, is, from, fs, &fs->tlht->buckets[b]);
		}
		else if (fs->it != NULL)
		{
			const void *ht = NULL;

			for (;;)
			{
				SIFT_RS_CALL(NULL, sift_rs_group_spill_next(fs, &ht, &_sift_eb));
				if (ht == NULL)
					break;
				rec_absorb_table(into, is, from, fs, (const SiftSaltedHT *) ht);
			}
		}
		else
			rec_absorb_table(into, is, from, fs, &fs->ht);
	}
	group_spill_if_over(into);
	MemoryContextSwitchTo(old);
	return !into->spilled;
}

struct SiftAggSweep
{
	const SiftAggSpec *spec;
	SiftAggSpec band_spec;
	SiftAggSweepLead lead;
	TupleDesc	desc;
	MemoryContext cx;
	const SiftStoreParOps *par;
	SiftAggScan *scan;
	SiftParPlan plan;
	SiftRsOwned *own;
	void	   *rs;
	uint32		n;
	uint32		emit;
	SiftAggGroup **band;
	MemoryContext *bcx;
	int64		out;
	uint64		spills;
	uint64		hash_budget;
	uint64		cx_base;
	uint32		bands_buf[SIFT_VEC_LEN];
	uint16		counts_buf[SIFT_VEC_LEN];
	uint64	   *masks_buf;
	SiftBatchSel sub;
};

static SiftAggGroup *
sweep_band_group(SiftAggSweep *w, uint32 b)
{
	if (w->band[b] == NULL)
	{
		const Size	cur = MemoryContextMemAllocated(w->cx, true);
		const uint64 used = cur > w->cx_base ? cur - w->cx_base : 0;
		const uint64 avail = w->hash_budget > used ? w->hash_budget - used : 0;
		const uint64 floor = Min(w->hash_budget, (uint64) 64 * 1024);
		uint32		est_open = 1,
					groups_est = 0;

		sift_rs_sweep_band_meta(w->rs, b, w->emit, w->spec->groups_est, &est_open, &groups_est);
		w->band_spec.groups_est = groups_est;
		w->bcx[b] = sift_mem_allocset_create(w->cx, "sift agg sweep band");
		w->band[b] = sift_agg_group_new_within(&w->band_spec, w->bcx[b], w->desc, Max(floor, avail / Max(est_open, 1U)));
	}
	return w->band[b];
}

static void
sweep_route(void *arg, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec)
{
	SiftAggSweep *w = arg;
	const SiftVec *v = w->lead.key >= 0 ? keyvec[w->lead.key] : argvec[w->lead.agg];
	uint32		n_seen;

	SIFT_INVARIANT(v->type == SVEC_I32 || v->type == SVEC_I64, "the lead of a sweep is a vector of integers");
	n_seen = sift_rs_sweep_route_batch(w->rs, bs, v, w->bands_buf, w->masks_buf, w->counts_buf);
	for (uint32 i = 0; i < n_seen; i++)
	{
		w->sub.n_raw = bs->n_raw;
		w->sub.n_active = w->counts_buf[i];
		w->sub.all_active = false;
		w->sub.has_sel = false;
		memcpy(w->sub.mask, w->masks_buf + (size_t) i * SIFT_VEC_WORDS, sizeof(w->sub.mask));
		sift_agg_group_update(sweep_band_group(w, w->bands_buf[i]), &w->sub, keyvec, argvec);
	}
}

SiftAggSweep *
sift_agg_sweep_begin(const SiftAggSpec *spec, const SiftAggScanSrc *src, Snapshot snap, SiftAggScanStats *stats, TupleDesc desc, const SiftAggSweepLead *lead)
{
	const SiftStoreParOps *par = src->ops->par;
	MemoryContext cx,
				old;
	SiftAggSweep *w;
	SiftUnitZone *zones;
	uint32	   *refs,
			   *gs;
	uint32		n = 0;

	if (par == NULL || par->zones == NULL)
		return NULL;
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg sweep");
	old = MemoryContextSwitchTo(cx);
	w = sift_palloc0_aligned(SiftAggSweep, 1);
	*w = (SiftAggSweep) {.spec = spec, .lead = *lead, .desc = desc, .cx = cx, .par = par, .out = -1};
	w->scan = par->begin(spec, src->heap, src->index, src->keys, src->nkeys, src->quals, snap, stats, NULL, NULL, sweep_route, w);
	par->plan(w->scan, NULL, &w->plan);
	for (uint32 r = 0; r < w->plan.nrefs; r++)
		n += sift_par_ref(w->plan.refs, w->plan.ref_bytes, r)->ngranules;
	zones = palloc0(Max(n, 1) * sizeof(SiftUnitZone));
	refs = palloc(Max(n, 1) * sizeof(uint32));
	gs = palloc(Max(n, 1) * sizeof(uint32));
	for (uint32 r = 0, idx = 0; r < w->plan.nrefs; r++)
		for (uint32 g = 0; g < sift_par_ref(w->plan.refs, w->plan.ref_bytes, r)->ngranules; g++, idx++)
		{
			refs[idx] = r;
			gs[idx] = g;
		}
	w->hash_budget = (uint64) get_hash_memory_limit();
	if (n < 2 || !par->zones(w->scan, &w->plan, lead->attno, zones) ||
		(w->rs = sift_rs_sweep_plan_new(spec, lead, zones, refs, gs, n, w->hash_budget)) == NULL)
	{
		par->end(w->scan);
		MemoryContextSwitchTo(old);
		MemoryContextDelete(cx);
		return NULL;
	}
	w->own = sift_rs_own(cx, w->rs, sift_rs_sweep_plan_drop);
	pfree(zones);
	pfree(refs);
	pfree(gs);
	w->n = n;
	w->band_spec = *spec;
	w->band_spec.groups_est = 0;
	w->band = palloc0(n * sizeof(SiftAggGroup *));
	w->bcx = palloc0(n * sizeof(MemoryContext));
	w->masks_buf = palloc((size_t) SIFT_VEC_LEN * SIFT_VEC_WORDS * sizeof(uint64));
	par->morsel_begin(w->scan, w->plan.staged_dead, w->plan.nstaged);
	w->cx_base = MemoryContextMemAllocated(cx, true);
	MemoryContextSwitchTo(old);
	return w;
}

SiftAggGroup *
sift_agg_sweep_next(SiftAggSweep *w)
{
	SIFT_INVARIANT(w->out < 0, "the band of a sweep is handed back before the next");
	for (;;)
	{
		uint32		read_cnt = 0;
		uint32		ref_idx = 0,
					g = 0;

		sift_rs_sweep_info(w->rs, NULL, &read_cnt, NULL);
		while (w->emit < read_cnt)
		{
			const uint32 b = w->emit++;

			if (w->band[b] == NULL)
				continue;
			w->out = b;
			sift_agg_group_finish(w->band[b]);
			return w->band[b];
		}
		if (!sift_rs_sweep_next_unit(w->rs, &ref_idx, &g))
			return NULL;
		{
			MemoryContext old = MemoryContextSwitchTo(w->cx);

			w->par->morsel(w->scan, NULL, sift_par_ref(w->plan.refs, w->plan.ref_bytes, ref_idx), g, 1);
			MemoryContextSwitchTo(old);
			sift_rs_sweep_advance_read(w->rs);
		}
	}
}

static void
sweep_band_free(SiftAggSweep *w, uint32 b)
{
	uint64		puts,
				bytes;

	sift_agg_group_spill_stats(w->band[b], &puts, &bytes);
	w->spills += puts;
	sift_agg_group_free(w->band[b]);
	MemoryContextDelete(w->bcx[b]);
	w->band[b] = NULL;
}

void
sift_agg_sweep_done(SiftAggSweep *w, SiftAggGroup *g)
{
	SIFT_INVARIANT(w->out >= 0 && w->band[w->out] == g, "the band handed back is the one the sweep gave");
	sweep_band_free(w, (uint32) w->out);
	w->out = -1;
}

uint64
sift_agg_sweep_spills(const SiftAggSweep *w)
{
	return w->spills;
}

void
sift_agg_sweep_end(SiftAggSweep *w)
{
	for (uint32 b = 0; b < w->n; b++)
		if (w->band[b] != NULL)
			sweep_band_free(w, b);
	w->par->end(w->scan);
	sift_rs_owned_drop(w->own);
	MemoryContextDelete(w->cx);
}

bool
sift_agg_dist_sweep(SiftAggGroup **g, MemoryContext gcx, const SiftAggSpec *spec, const SiftAggScanSrc *src, int nsources, Snapshot snap, SiftAggScanStats *stats, TupleDesc desc)
{
	bool		any_gen = false;
	int			j = -1;
	SiftAggSweepLead lead;
	SiftAggSweep *w;
	bool		done = true;
	SiftAggGroup *band;
	double		rows = 0;
	uint32		units = 0;

	for (int i = 0; i < spec->nkeys; i++)
		if (sift_agg_key_generic(spec, &spec->key[i]))
			any_gen = true;
	if (nsources == 1 && src->index != NULL)
		j = sift_rs_sweep_dist_agg(spec, spec->ext != NULL, spec->par_strategy, any_gen);
	if (j < 0 || (double) spec->groups_est * SWEEP_GROUP_BYTES > (double) get_hash_memory_limit() ||
		!sift_agg_sweep_lead_col(spec, &spec->agg[j].arg, -1, &lead))
		return false;
	lead.agg = j;
	if ((w = sift_agg_sweep_begin(spec, src, snap, stats, desc, &lead)) == NULL)
		return false;
	sift_rs_sweep_info(w->rs, NULL, NULL, &rows);
	if (rows * SWEEP_PAIR_BYTES <= (double) get_hash_memory_limit() / 2)
	{
		sift_agg_sweep_end(w);
		return false;
	}
	while ((band = sift_agg_sweep_next(w)) != NULL)
	{
		const bool	kept = agg_group_absorb_local(*g, band);

		sift_agg_sweep_done(w, band);
		if (!kept)
		{
			done = false;
			break;
		}
	}
	sift_rs_sweep_info(w->rs, NULL, &units, NULL);
	stats->dist_stream_units = units;
	sift_agg_sweep_end(w);
	if (done)
		return true;
	stats->dist_stream_given_up = true;
	sift_agg_group_free(*g);
	*g = sift_agg_group_new(spec, gcx, desc);
	return false;
}

void
sift_agg_explain_dist_sweep(const SiftAggScanStats *stats, ExplainState *es)
{
	SiftExplainLine ln;

	if (stats->dist_stream_units == 0 || !es->analyze)
		return;
	sift_explain_begin(&ln, es, "Ordered Distinct");
	sift_explain_int(&ln, "Superblocks Read In Key Order", NULL, "distinct stream superblocks", stats->dist_stream_units, SIFT_XI_KEEP);
	sift_explain_end(&ln);
	if (stats->dist_stream_given_up)
		ExplainPropertyBool("Ordered Distinct Abandoned", true, es);
}

/* ---- 2. TwoFold PG AST setup ---- */

typedef struct TwoIn
{
	ExprState  *expr;
	Oid			typid;
	SiftVecType type;
	int16		typlen;
	bool		typbyval;
	void	   *data;
	uint64		valid[SIFT_VEC_WORDS];
	bool		all_valid;
} TwoIn;

struct TwoFold
{
	SiftAggGroup *group;
	ExprContext *econtext;
	MemoryContext bcx;
	int			ninputs;
	TwoIn	   *in;
	SiftVec    *vec;
	SiftVec   **keyvec;
	SiftVec   **argvec;
	SiftBatchSel *bs;
	uint16		n;
	uint64		cells;
	uint64		stream_parallel_batches;
};

typedef struct TwoDirectTest
{
	int32		varno;
	int32		varattno;
	double		cutoff;
	int32		op;
} TwoDirectTest;

struct TwoDirectInput
{
	bool		has_var;
	int32		varno;
	int32		varattno;
	const void *otherwise_node;
	Datum		otherwise_val;
	bool		otherwise_null;
	TwoDirectTest test[SIFT_TWO_BIN_MAX_CLAUSES];
	int32		ntests;
	bool		any;
	bool		spine_expr;
};

static bool
direct_test(TwoDirectTest *t, const Node *n, int natts)
{
	const Node *value;
	SiftTwoBinOp op;
	double		cutoff = 0;

	if (IsA(n, NullTest) && !((const NullTest *) n)->argisrow)
	{
		const NullTest *test = (const NullTest *) n;

		value = (const Node *) test->arg;
		op = test->nulltesttype == IS_NULL ? STWO_BOP_IS_NULL : STWO_BOP_NOT_NULL;
	}
	else if (IsA(n, OpExpr) && list_length(((const OpExpr *) n)->args) == 2)
	{
		const OpExpr *test = (const OpExpr *) n;
		const Node *left = sift_strip_relabel_const(linitial(test->args));
		const Node *right = sift_strip_relabel_const(lsecond(test->args));
		const Node *arg = IsA(left, Const) ? left : right;
		const Oid	func = IsA(left, Const) ? get_opcode(get_commutator(test->opno)) : test->opfuncid;

		if (!IsA(arg, Const) || ((const Const *) arg)->consttype != FLOAT8OID || ((const Const *) arg)->constisnull)
			return false;
		value = arg == left ? right : left;
		cutoff = DatumGetFloat8(((const Const *) arg)->constvalue);
		switch (func)
		{
			case F_FLOAT8LT:
				op = STWO_BOP_LT;
				break;
			case F_FLOAT8LE:
				op = STWO_BOP_LE;
				break;
			case F_FLOAT8GT:
				op = STWO_BOP_GT;
				break;
			case F_FLOAT8GE:
				op = STWO_BOP_GE;
				break;
			case F_FLOAT8EQ:
				op = STWO_BOP_EQ;
				break;
			case F_FLOAT8NE:
				op = STWO_BOP_NE;
				break;
			default:
				return false;
		}
	}
	else
		return false;
	value = sift_strip_relabel_const(value);
	if (!IsA(value, Var))
		return false;
	{
		const Var  *v = (const Var *) value;

		if (v->vartype != FLOAT8OID || v->varno == OUTER_VAR || v->varno == INNER_VAR || v->varattno <= 0 || v->varattno > natts)
			return false;
		*t = (TwoDirectTest) {.varno = (int32) v->varno, .varattno = (int32) v->varattno, .cutoff = cutoff, .op = (int32) op};
	}
	return true;
}

static const Node *
direct_case(TwoDirectInput *in, const CaseExpr *c, int natts)
{
	const CaseWhen *when;
	const Node *cond;

	if (c->arg != NULL || list_length(c->args) != 1 || !IsA(c->defresult, Const) || !((Const *) c->defresult)->constisnull)
		return NULL;
	when = linitial_node(CaseWhen, c->args);
	cond = (const Node *) when->expr;
	if (IsA(cond, BoolExpr))
	{
		const BoolExpr *b = (const BoolExpr *) cond;

		if ((b->boolop != AND_EXPR && b->boolop != OR_EXPR) || list_length(b->args) > lengthof(in->test))
			return NULL;
		in->any = b->boolop == OR_EXPR;
		foreach_ptr(Node, n, b->args)
			if (!direct_test(&in->test[in->ntests++], n, natts))
				return NULL;
	}
	else if (!direct_test(&in->test[in->ntests++], cond, natts))
		return NULL;
	return sift_strip_relabel_const((const Node *) when->result);
}

TwoDirectInput *
sift_two_fold_direct_inputs(List *inputs, int natts)
{
	TwoDirectInput *out = palloc0(Max(list_length(inputs), 1) * sizeof(*out));

	foreach_ptr(Node, expr, inputs)
	{
		TwoDirectInput *in = &out[foreach_current_index(expr)];
		const Node *n = sift_strip_relabel_const(expr);

		if (IsA(n, CaseExpr))
		{
			n = direct_case(in, (const CaseExpr *) n, natts);
			if (n == NULL || (!IsA(n, Const) && (!IsA(n, Var) || ((const Var *) n)->varno == OUTER_VAR)))
				return NULL;
		}
		if (IsA(n, FuncExpr))
		{
			const FuncExpr *fn = (const FuncExpr *) n;

			if ((fn->funcid != F_DATE_TIMESTAMP && fn->funcid != F_DATE_TIMESTAMPTZ) || list_length(fn->args) != 1 ||
				!IsA(linitial(fn->args), Var) || linitial_node(Var, fn->args)->varno != OUTER_VAR)
				return NULL;
			in->spine_expr = true;
			n = linitial(fn->args);
		}
		else if (IsA(n, CoerceViaIO))
		{
			const CoerceViaIO *cast = (const CoerceViaIO *) n;

			if ((cast->resulttype != DATEOID && cast->resulttype != JSONBOID) ||
				!IsA(cast->arg, Var) || ((const Var *) cast->arg)->varno != OUTER_VAR ||
				exprType((const Node *) cast->arg) != TEXTOID)
				return NULL;
			in->spine_expr = true;
			n = (const Node *) cast->arg;
		}
		if (IsA(n, CoalesceExpr))
		{
			const List *args = ((const CoalesceExpr *) n)->args;
			const Node *last = list_length(args) == 2 ? sift_strip_relabel_const(lsecond(args)) : NULL;

			if (last == NULL || !IsA(last, Const))
				return NULL;
			in->otherwise_node = last;
			in->otherwise_val = ((const Const *) last)->constvalue;
			in->otherwise_null = ((const Const *) last)->constisnull;
			n = sift_strip_relabel_const(linitial(args));
		}
		if (IsA(n, Var))
		{
			const Var  *v = (const Var *) n;

			in->has_var = true;
			in->varno = (int32) v->varno;
			in->varattno = (int32) v->varattno;
			if (v->varno == INNER_VAR || v->varattno <= 0 || (v->varno != OUTER_VAR && v->varattno > natts))
				return NULL;
		}
		else if (IsA(n, Const) && in->otherwise_node == NULL)
		{
			in->otherwise_node = n;
			in->otherwise_val = ((const Const *) n)->constvalue;
			in->otherwise_null = ((const Const *) n)->constisnull;
		}
		else
			return NULL;
	}
	return out;
}

TwoFold *
sift_two_fold_new(const SiftAggSpec *spec, List *inputs, ExprContext *econtext, MemoryContext cx, TupleDesc desc)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	TwoFold    *f = palloc0(sizeof(TwoFold));

	f->group = sift_agg_group_new(spec, cx, desc);
	f->econtext = econtext;
	f->bcx = sift_mem_allocset_create(cx, "sift agg two cells");
	f->ninputs = list_length(inputs);
	f->in = palloc0(Max(f->ninputs, 1) * sizeof(TwoIn));
	f->vec = palloc0(Max(f->ninputs, 1) * sizeof(SiftVec));
	foreach_ptr(Expr, e, inputs)
	{
		TwoIn	   *in = &f->in[foreach_current_index(e)];

		in->typid = getBaseType(exprType((Node *) e));
		in->type = sift_agg_vec_type_of(in->typid);
		get_typlenbyval(in->typid, &in->typlen, &in->typbyval);
		in->expr = ExecInitExpr(e, NULL);
		in->data = MemoryContextAllocAligned(cx, SIFT_VEC_LEN * sift_vec_cell_size(in->type) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
	}
	f->keyvec = palloc0(Max(spec->nkeys, 1) * sizeof(SiftVec *));
	for (int i = 0; i < spec->nkeys; i++)
		f->keyvec[i] = &f->vec[spec->key[i].attno - 1];
	f->argvec = palloc0(Max(sift_agg_spec_nvec(spec), 1) * sizeof(SiftVec *));
	for (int j = 0; j < spec->naggs; j++)
		if (sift_agg_kind_reads_column(spec->agg[j].kind))
			f->argvec[j] = &f->vec[spec->agg[j].arg.attno - 1];
	f->bs = palloc_aligned(sizeof(SiftBatchSel), 64, MCXT_ALLOC_ZERO);
	MemoryContextSwitchTo(old);
	return f;
}

bool
sift_two_fold_arm_projection_raises(PlanState *arm)
{
	if (agg_node_may_raise((Node *) arm->plan->targetlist))
		return true;
	return IsA(arm, SubqueryScanState) &&
		agg_node_may_raise((Node *) ((SubqueryScanState *) arm)->subplan->plan->targetlist);
}

/* ---- 3. GPU dict units & parallel DSM ---- */

static bool
gpu_has_text_key(const SiftGpuQuery *q)
{
	for (int i = 0; q->spec != NULL && i < q->spec->nkeys; i++)
		if (sift_gpu_slot_is_text(q, sift_gpu_query_slot(q, q->spec->key[i].attno)))
			return true;
	return false;
}

SiftGpuUnits *
sift_gpu_units(const SiftGpuQuery *q, const SiftGpuPlan *p, MemoryContext cx, const char **why)
{
	SiftGpuUnits *us;
	int64		code[SIFT_GPU_DICT_CMPS] = {0},
				last[SIFT_GPU_DICT_CMPS] = {0};
	bool		text = false;

	*why = NULL;
	for (int c = 0; c < q->ncols; c++)
		text |= sift_gpu_slot_is_text(q, c);
	if (!text)
		return NULL;
	us = MemoryContextAllocZero(cx, sizeof(SiftGpuUnits));
	us->text_key = gpu_has_text_key(q);
	us->unit = MemoryContextAllocZero(cx, Max(p->ndevice, 1) * sizeof(SiftGpuUnit));
	for (uint32 i = 0; i < p->ndevice; i++)
	{
		SiftGpuUnit *u = us->n > 0 ? &us->unit[us->n - 1] : NULL;
		uint32		g0,
					g1;
		bool		none = false;
		const SiftGpuDictQual *dq = q->dict;

		for (int j = 0; dq != NULL && j < dq->n; j++)
		{
			const SiftGpuDictView dv = p->ops->dict(p, i, dq->cmp[j].slot);

			code[j] = sift_rs_gpu_dict_code_in(&dv, (const uint8 *) dq->cmp[j].str, dq->cmp[j].len);
			none |= (code[j] < 0 && !dq->cmp[j].ne);
		}
		p->ops->part(p, i, &g0, &g1);
		if (u != NULL && !us->text_key && (dq == NULL || memcmp(code, last, (size_t) dq->n * sizeof(int64)) == 0))
		{
			u->g1 = g1;
			continue;
		}
		u = &us->unit[us->n++];
		u->g0 = g0;
		u->g1 = g1;
		u->part = i;
		u->skip = none;
		memcpy(last, code, sizeof(last));
		if (!none && dq != NULL && dq->where != NULL)
		{
			for (int j = 0; j < dq->n; j++)
				dq->cmp[j].code->i64 = code[j];
			if (!sift_vexpr_compile(dq->where, &u->where))
			{
				*why = "a comparison with the constant of a text does not compile for the device";
				return NULL;
			}
		}
	}
	return us;
}

const SiftAggStrIn *
sift_gpu_key_strings(const SiftGpuQuery *q, const SiftGpuPlan *p, const SiftGpuUnits *us, const SiftGpuUnit *u, uint32 nkeys, const int *key_slot, const int64 *key, uint64 nulls, SiftAggStrIn *str)
{
	if (us == NULL || !us->text_key)
		return NULL;
	memset(str, 0, SIFT_VK_MAXKEYS * sizeof(*str));
	for (uint32 i = 0; i < nkeys; i++)
		if (sift_gpu_slot_is_text(q, key_slot[i]) && !((nulls >> i) & 1))
		{
			const SiftGpuDictView d = p->ops->dict(p, u->part, key_slot[i]);

			SIFT_INVARIANT(key[i] >= 0 && key[i] < (int64) d.n,
						   "sift gpu: the code %lld of a text key is in no dictionary of its part", (long long) key[i]);
			str[i] = (SiftAggStrIn) {.p = d.bytes + d.off[key[i]], .len = d.off[key[i] + 1] - d.off[key[i]]};
		}
	return str;
}

Size
sift_agg_par_admit(SiftAggParShape *sh, Size plan_window)
{
	Size		out = 0;

	SIFT_RS_CALL(NULL, sift_rs_agg_par_admit(sh, plan_window, &out, &_sift_eb));
	return out;
}

static void
dsm_init_shared_words(SiftAggParDsmHdr *h)
{
	BarrierInit(&h->phase_barrier, 0);
	pg_atomic_init_u32(&h->next_pid, 0);
	pg_atomic_init_u32(&h->keeper, 0);
	pg_atomic_init_u32(&h->final_emitter, 0);
	pg_atomic_init_u32(&h->escalated, 0);
	pg_atomic_init_u32(&h->overflow_risk, 0);
	pg_atomic_init_u32(&h->overflow_next_part, 0);
	pg_atomic_init_u32(&h->aborted, 0);
	pg_atomic_init_u64(&h->ring.total_recs, 0);
	pg_atomic_init_u64(&h->ring.total_bytes, 0);
	if (h->strategy == SAGG_P_RADIX_UNGROUPED_DIST)
		for (uint32 i = 0; i < h->n_dist; i++)
			pg_atomic_init_u64(sift_agg_par_dist_total(h, i), 0);
}

#ifdef SIFT_TESTING
static void
dsm_admission_detach(dsm_segment *seg, Datum gate)
{
	elog(LOG, "ADMIT %d %d detach seg=%u", DatumGetInt32(gate), MyProcPid, dsm_segment_handle(seg));
}
#endif

SiftAggParDsmHdr *
sift_agg_par_dsm_init(void *raw, dsm_segment *seg, const SiftAggParShape *sh, const uint32 *granules)
{
	SiftAggParDsmHdr *h = sift_agg_par_dsm_block(raw);
	const uint32 max_chunks = sh->strategy != SAGG_P_ROWS ? Min(Max(sh->max_chunks, 1U), SIFT_RADIX_DSM_POOL_MAX_CHUNKS) : 0;

	Assert(sh->strategy != SAGG_P_SERIAL && sh->n_dist <= SIFT_PAR_MAX_DIST);
	memset(h, 0, sizeof(*h));
	sift_rs_agg_par_dsm_layout(sh, h);
	memset((char *) h + h->plain_off, 0, h->lookup_off - h->plain_off);
	h->magic = SIFT_AGG_PAR_DSM_MAGIC;
	h->strategy = (uint16) sh->strategy;
	h->nworkers_planned = (uint16) sh->nworkers;
	h->n_parts = sh->n_parts;
	h->n_staged_dead = sh->n_staged_dead;
	h->n_children = sh->n_children;
	h->n_aggs = sh->n_aggs;
	h->n_dist = sh->n_dist;
	h->radix_nparts = sh->radix_nparts;
	h->radix_max_chunks = max_chunks;
	h->plain_slot_bytes = sh->plain_slot_bytes;
	h->seg_handle = dsm_segment_handle(seg);
	h->ring.max_chunks = max_chunks;
	{
		const Size	shared = h->total_bytes + SIFT_PAR_SHM_ALIGN + sh->prefix_bytes + sh->shared_bytes;
		SiftParMemBudget *budget = &h->mem_budget;
		const Size	reserved = shared + sh->leader_bytes;
		const bool	initialized = sift_par_budget_init(budget, sh->nworkers == 0 ? Max(sh->mem_budget, reserved) : sh->mem_budget, reserved);

		SIFT_INVARIANT(initialized, "the admitted aggregate layout fits its budget");
		budget->leader_bytes = sh->leader_bytes;
		budget->slots = sh->nworkers == 0 ? 0 : sh->consumers;
		budget->slot_bytes = sh->nworkers == 0 ? 0 : sh->strategy == SAGG_P_ROWS ?
			sift_par_budget_worker_limit(budget, budget->slots, SIFT_PAR_MIN_SHARE_BYTES) : sift_agg_par_worker_budget(h);
		dsm_init_shared_words(h);
		sift_morsel_init(sift_agg_par_morsels(h), sh->n_parts, granules, (uint32) sh->nworkers + 1);
		if (sh->strategy != SAGG_P_ROWS)
		{
			SiftParCoord *coord = sift_par_coord_init_custom((char *) h + h->coord_off, seg, sh->radix_nparts,
															 max_chunks, sh->nworkers, SIFT_PAR_LOCAL_GROUPS);

			coord->stage_cap = TYPEALIGN_DOWN(8, Max(SIFT_RADIX_STAGE_MIN,
													 Min(SIFT_RADIX_STAGE, budget->slot_bytes / 16 / sh->radix_nparts)));
		}
	}
#ifdef SIFT_TESTING
	if (sift_test_phase_gate)
	{
		on_dsm_detach(seg, dsm_admission_detach, Int32GetDatum(sift_test_phase_gate));
		elog(LOG, "ADMIT %d %d layout seg=%u gen=%u plan=%u strategy=%u bound=" UINT64_FORMAT
			 " shared=%zu align=%zu header=%zu refs=%zu dead=%zu queue=%zu coord=%zu pool=" UINT64_FORMAT
			 " plain=%zu dist=%zu stats=%zu lookup=%zu",
			 sift_test_phase_gate, MyProcPid, h->seg_handle, h->rescan_gen, h->nworkers_planned, h->strategy,
			 h->mem_budget.total_budget, h->total_bytes + SIFT_PAR_SHM_ALIGN, (Size) SIFT_PAR_SHM_ALIGN,
			 h->parts_off, h->staged_dead_off - h->parts_off, h->morsel_off - h->staged_dead_off,
			 h->coord_off - h->morsel_off, h->plain_off - h->coord_off,
			 (uint64) max_chunks * SIFT_RADIX_CHUNK_SIZE, h->dist_off - h->plain_off,
			 h->stats_off - h->dist_off, h->lookup_off - h->stats_off, h->total_bytes - h->lookup_off);
	}
#endif
	return h;
}

void
sift_agg_par_dsm_reinit(SiftAggParDsmHdr *h, const uint32 *granules)
{
	SiftParMemBudget *budget = &h->mem_budget;
	const bool	reset = sift_par_budget_reset(budget);

	SIFT_INVARIANT(reset, "the previous scan released its grants");
	budget->slots = h->nworkers_planned + parallel_leader_participation;
	h->rescan_gen = budget->generation;
	memset((char *) h + h->plain_off, 0, h->lookup_off - h->plain_off);
	dsm_init_shared_words(h);
	sift_morsel_init(sift_agg_par_morsels(h), h->n_parts, granules, (uint32) h->nworkers_planned + 1);
	if (h->strategy != SAGG_P_ROWS)
		sift_par_coord_reset(sift_agg_par_coord(h));
}

void *
sift_tarena_resize(SiftTextArena *ar, void *p, Size room, Size need)
{
	ar->cap = ar->cap - room + need;
	if (need == 0)
	{
		pfree(p);
		return NULL;
	}
	if (p != NULL)
		return repalloc(p, need);
	if (ar->chunks == NULL)
		ar->chunks = AllocSetContextCreate(ar->cx, "Sift aggregate state chunks", ALLOCSET_SMALL_SIZES);
	return MemoryContextAlloc(ar->chunks, need);
}

void
sift_tarena_reset(SiftTextArena *ar)
{
	if (ar->chunks != NULL)
		MemoryContextReset(ar->chunks);
	ar->cap = 0;
}

Datum
sift_agg_scaled_numeric(SiftI128 v, int scale)
{
	int16		digits[AGG_NUMERIC_MAX_DIGITS];
	char		data[(4 + AGG_NUMERIC_MAX_DIGITS) * sizeof(uint16)];
	StringInfoData wire = {.data = data, .maxlen = sizeof(data)};
	bool		neg;
	int			weight,
				nd = sift_agg_i128_digits(v, scale, &neg, digits, &weight);

	if (nd < 0)
	{
		const unsigned __int128 raw = ((unsigned __int128) (uint64) v.hi << 64) | v.lo;
		const unsigned __int128 mag = neg ? -raw : raw;
		const uint64 words[] = {(uint64) mag, (uint64) (mag >> 64)};

		return sift_agg_numeric_from_words(words, lengthof(words), neg, scale);
	}
	pq_writeint16(&wire, nd);
	pq_writeint16(&wire, weight);
	pq_writeint16(&wire, neg ? AGG_NUMERIC_SIGN_NEG : 0);
	pq_writeint16(&wire, scale);
	for (int i = 0; i < nd; i++)
		pq_writeint16(&wire, digits[i]);
	return DirectFunctionCall3(numeric_recv, PointerGetDatum(&wire), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1));
}

Datum
group_int_datum(Oid typid, int64 x)
{
	switch (typid)
	{
		case INT2OID:
			return Int16GetDatum((int16) x);
		case INT4OID:
		case DATEOID:
			return Int32GetDatum((int32) x);
		case BOOLOID:
			return BoolGetDatum(x != 0);
		case NUMERICOID:
			return NumericGetDatum(int64_to_numeric(x));
		default:
			return Int64GetDatum(x);
	}
}

