/* agg/two/cost.c - generic-agg memory-fit and stored-cohort pricing */
#include "postgres.h"
#include <math.h>
#include "access/relation.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_statistic.h"
#include "catalog/pg_type_d.h"
#include "executor/nodeHash.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "parser/parse_agg.h"
#include "port/pg_bitutils.h"
#include "utils/lsyscache.h"
#include "utils/selfuncs.h"
#include "utils/syscache.h"
#include "agg/datum.h"
#include "agg/gen/gen.h"
#include "agg/ht/generic.h"
#include "agg/ht/ht.h"
#include "agg/safety.h"
#include "agg/two/plan_int.h"
#include "core/store/ops.h"

static bool
two_gen_can_spill(const SiftAggSpec *spec)
{
	if (spec->nkeys == 0)
		return false;
	for (int s = 0; s < spec->nsets; s++)
		if (spec->set_mask[s] == 0)
			return false;
	foreach_node(Aggref, a, spec->genref)
	{
		HeapTuple	tup;
		Form_pg_aggregate ag;
		Oid			input_types[FUNC_MAX_ARGS], transtype;
		bool		ok;

		if (a->aggdistinct != NIL || a->aggorder != NIL || a->aggkind != AGGKIND_NORMAL)
			return false;
		tup = SearchSysCache1(AGGFNOID, ObjectIdGetDatum(a->aggfnoid));
		SIFT_INVARIANT(HeapTupleIsValid(tup), "cache lookup failed for aggregate %u", a->aggfnoid);
		ag = (Form_pg_aggregate) GETSTRUCT(tup);
		transtype = resolve_aggregate_transtype(a->aggfnoid, ag->aggtranstype, input_types, get_aggregate_argtypes(a, input_types));
		ok = OidIsValid(ag->aggcombinefn) &&
			(transtype != INTERNALOID || (OidIsValid(ag->aggserialfn) && OidIsValid(ag->aggdeserialfn)));
		ReleaseSysCache(tup);
		if (!ok)
			return false;
	}
	return true;
}

static int32
var_rel_width(const PlannerInfo *root, const Node *e, int32 fallback)
{
	const Var  *v;
	const RelOptInfo *rel;

	while (IsA(e, RelabelType))
		e = (const Node *) ((const RelabelType *) e)->arg;
	if (!IsA(e, Var))
		return fallback;
	v = (const Var *) e;
	rel = v->varno > 0 && v->varno < root->simple_rel_array_size ? root->simple_rel_array[v->varno] : NULL;
	if (rel != NULL && v->varattno >= rel->min_attr && v->varattno <= rel->max_attr &&
		rel->attr_widths[v->varattno - rel->min_attr] > 0)
		return Max(fallback, rel->attr_widths[v->varattno - rel->min_attr]);
	return fallback;
}

static int32
input_avg_width(const TwoPlan *t, const Expr *e, Oid typid)
{
	int32		w = var_rel_width(t->root, (const Node *) e, get_typavgwidth(typid, exprTypmod((Node *) e)));
	const Node *n = (const Node *) e;

	while (IsA(n, RelabelType))
		n = (const Node *) ((const RelabelType *) n)->arg;
	if (IsA(n, Var) && ((const Var *) n)->varno == t->srti)
	{
		const int	att = ((const Var *) n)->varattno;

		for (int i = 0; i < t->narms; i++)
			if (att >= 1 && att <= list_length(t->arm[i].cols))
				w = var_rel_width(t->arm[i].sub, list_nth(t->arm[i].cols, att - 1), w);
	}
	return w;
}

/* Whether the non-spillable generic aggregates of a two-level plan fit the hash memory limit without hitting ERROR 54000 */
bool
sift_two_gen_fits(const TwoPlan *t, double cells, double groups)
{
	const SiftAggSpec *spec = t->spec;
	int			keyed_sets = 0;
	bool		has_gen_key = false, has_dist = false;
	double		budget, avail, g_set, bytes;

	if (two_gen_can_spill(spec))
		return true;
	if (spec->nsets == 0)
		keyed_sets = spec->nkeys > 0 ? 1 : 0;
	else
		for (int s = 0; s < spec->nsets; s++)
			keyed_sets += spec->set_mask[s] != 0;
	for (int i = 0; i < spec->nkeys; i++)
		has_gen_key |= sift_agg_key_generic(spec, &spec->key[i]);
	for (int j = 0; j < spec->naggs; j++)
		has_dist |= sift_agg_kind_distinct(spec->agg[j].kind);
	budget = (double) get_hash_memory_limit();
	avail = budget - (has_dist ? Min(budget / 2.0, (double) work_mem * 1024.0) : 0.0);
	if (keyed_sets == 0)
		return 1024.0 + (double) list_length(spec->genref) * 8192.0 + (double) Max(spec->nsets, 1) * 128.0 <= avail &&
			sift_agg_gen_fits(spec, (double) Max(spec->nsets, 1));
	if (!has_gen_key)
		return sift_agg_gen_fits(spec, Max(groups, estimate_num_groups(t->root, t->group_exprs, Max(cells, 1.0), NULL, NULL) * Max(spec->nsets, 1)));
	g_set = Max(Max(cells, 1.0), groups / keyed_sets);
	if (g_set >= (double) (1ULL << 30))
		return false;
	{
		const uint64 need_slots = Max((uint64) ceil(g_set * SIFT_HT_MAX_LOAD_DEN / SIFT_HT_MAX_LOAD_NUM), (uint64) SIFT_HT_MIN_SLOTS);
		const uint64 ht_cap = pg_nextpower2_64(need_slots);
		const uint64 grow_at = ht_cap * SIFT_HT_MAX_LOAD_NUM / SIFT_HT_MAX_LOAD_DEN;
		const uint64 ext_cap = spec->naggs > 1 ? pg_nextpower2_64(Max((uint64) ceil(g_set), (uint64) SIFT_HT_MIN_SLOTS)) : 0;
		const double ht_mult = ((uint64) ceil(g_set) + SIFT_VEC_LEN > grow_at) ? 3.0 : 1.0;
		const double set_bytes = ht_mult * (double) ht_cap * (sizeof(SiftAggSlot64) + 1) +
			(double) ext_cap * (double) spec->naggs * sizeof(AggAcc);
		const uint64 vcap = pg_nextpower2_64(Max((uint64) ceil(g_set), 64));
		const uint64 tslots = pg_nextpower2_64(Max((uint64) ceil(g_set * 2.0) + 1, 64));
		double		wide_per_group = 0;

		if (spec->nkeys > 1)
			for (int i = 0; i < spec->nkeys; i++)
			{
				const Expr *e = (const Expr *) list_nth(t->inputs, spec->key[i].attno - 1);
				const Oid	typid = getBaseType(exprType((Node *) e));

				wide_per_group += !sift_agg_key_generic(spec, &spec->key[i]) && sift_agg_class(typid) == SAGG_C_TEXT
					? 4.0 + (double) Max(input_avg_width(t, e, typid), 16)
					: (double) sizeof(int64);
			}
		bytes = (double) keyed_sets * (set_bytes + (spec->nkeys > 1 ? g_set * wide_per_group : 0.0));
		for (int i = 0; i < spec->nkeys; i++)
		{
			const Expr *e;
			Oid			typid;
			int16		typlen;
			bool		typbyval;
			int32		avgw;
			double		w, raw_w;

			if (!sift_agg_key_generic(spec, &spec->key[i]))
				continue;
			e = (const Expr *) list_nth(t->inputs, spec->key[i].attno - 1);
			typid = getBaseType(exprType((Node *) e));
			get_typlenbyval(typid, &typlen, &typbyval);
			avgw = input_avg_width(t, e, typid);
			w = typbyval ? 0.0 : (double) Max(avgw, 24);
			raw_w = (double) Max(avgw, 8);
			bytes += (double) SIFT_VEC_LEN * sizeof(int64) +
				g_set * w + (double) vcap * (sizeof(Datum) + sizeof(uint32)) + (double) tslots * sizeof(uint32) +
				(raw_w > 8.0 ? g_set * raw_w : 0.0) + (double) vcap * 24.0 + (double) tslots * sizeof(uint32);
		}
		bytes += 1024.0 + (double) list_length(spec->genref) * 8192.0 + g_set * (double) keyed_sets * 128.0;
	}
	return bytes <= avail;
}

static double
two_arm_star_sel(const CustomPath *g, const SiftAggSpec *spec)
{
	Relation	base, heap;
	Oid			heap_oid;
	double		base_rows, star_sel = 1.0;

	if (g == NULL || spec == NULL || spec->ext == NULL || g->custom_paths == NIL)
		return 1.0;
	base = relation_open(spec->relid, AccessShareLock);
	heap = spec->is_table ? base : relation_open(base->rd_index->indrelid, AccessShareLock);
	heap_oid = RelationGetRelid(heap);
	base_rows = Max((double) heap->rd_rel->reltuples, 1.0);
	for (int d = 0; d < spec->ext->ndims && d < list_length(g->custom_paths); d++)
	{
		const SiftAggXDim *xd = &spec->ext->dim[d];
		const Path *child = (const Path *) list_nth(g->custom_paths, d);
		HeapTuple	tp;

		if (sift_star_keeps_fact(xd->mode) || xd->mode == SAGG_J_RANGE_SMALL ||
			xd->nkeys != 1 || xd->fsrc[0] != SAGG_SRC_ATTR || child == NULL)
			continue;
		tp = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(heap_oid), Int16GetDatum(xd->fatt[0]), BoolGetDatum(false));
		if (HeapTupleIsValid(tp))
		{
			const float4 sd = ((Form_pg_statistic) GETSTRUCT(tp))->stadistinct;
			const double ndv = sd > 0.0f ? (double) sd : (sd < 0.0f ? -(double) sd * base_rows : 0.0);

			if (ndv > 0.0)
				star_sel = Min(star_sel, Min(1.0, Max(0.0, child->rows / ndv)));
			ReleaseSysCache(tp);
		}
	}
	if (heap != base)
		relation_close(heap, AccessShareLock);
	relation_close(base, AccessShareLock);
	return star_sel;
}

static double
index_probe_cost(PlannerInfo *root, const Path *path)
{
	while (path != NULL)
	{
		if (IsA(path, SubqueryScanPath))
			path = ((const SubqueryScanPath *) path)->subpath;
		else if (IsA(path, LimitPath))
			path = ((const LimitPath *) path)->subpath;
		else
			break;
	}
	if (path == NULL)
		return 0.0;
	if (IsA(path, IndexPath))
	{
		IndexPath  *ip = (IndexPath *) path;
		Cost		startup = 0.0,
					total = 0.0;
		Selectivity sel = 0.0;
		double		correlation = 0.0,
					pages = 0.0;

		if (ip->indexinfo != NULL && ip->indexinfo->amcostestimate != NULL)
		{
			ip->indexinfo->amcostestimate(root, ip, 1.0,
										  &startup, &total, &sel, &correlation, &pages);
			return total;
		}
	}
	return 0.0;
}

static double
dead_lookup_probe_cost(PlannerInfo *root, const CustomPath *g, const SiftAggSpec *const *specs, int nspecs)
{
	double		best = 0.0;

	if (g == NULL || g->custom_paths == NIL)
		return 0.0;
	for (int i = 0; i < nspecs; i++)
	{
		const int	d = specs[i]->derived_dead_left_dim1 - 1;
		const Path *child;
		double		probe;

		if (d < 0 || d >= list_length(g->custom_paths))
			continue;
		child = (const Path *) list_nth(g->custom_paths, d);
		probe = index_probe_cost(root, child);
		if (probe > best)
			best = probe;
	}
	return best;
}

bool
sift_two_cohort_worth_stored(const TwoPlan *t, const List *stored_arms)
{
	const SiftAggSpec *stored_specs[64];
	const CustomPath *first_group = NULL;
	const SiftStoreOps *ops;
	double		star_sel,
				probe_cost;
	int			nstored = 0;

	foreach_int(si, stored_arms)
	{
		const CustomPath *g;
		SiftAggSpec *sp;

		if (nstored < lengthof(stored_specs) &&
			sift_two_arm_read(t->arm[si].path, t->arm[si].id != NIL, &g, &sp) == TWO_ARM_STORED &&
			sp != NULL)
		{
			if (first_group == NULL)
				first_group = g;
			stored_specs[nstored++] = sp;
		}
	}
	if (nstored <= 0)
		return true;
	ops = sift_store_ops_for_oid(stored_specs[0]->relid, stored_specs[0]->is_table);
	if (ops == NULL || ops->preagg == NULL || ops->preagg->cohort_worth_stored == NULL)
		return true;
	star_sel = two_arm_star_sel(first_group, stored_specs[0]);
	probe_cost = dead_lookup_probe_cost(t->root, first_group, stored_specs, nstored);
	return ops->preagg->cohort_worth_stored(t->spec, stored_specs, nstored, star_sel, probe_cost);
}
