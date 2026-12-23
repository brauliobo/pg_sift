#include "postgres.h"
#include "core/bounds.h"

#include "ctype.h"

#include "access/sysattr.h"
#include "executor/executor.h"
#include "optimizer/optimizer.h"
#include "utils/varlena.h"
#include "col/f2/agg/scan_int.h"
#include "col/f2/view.h"
#include "col/f2/scan/int.h"
#include "table/f2/tbl.h"
#include "col/f2/scope/int.h"
#include "col/f2/scope/dims.h"
#include "col/f2/scope/map_meas.h"
#include "col/f2/scope/list_meas.h"
#include "col/f2/scope/mem.h"
#include "col/f2/store/schema.h"

bool
sift_f2s_plain_leaf(const SiftColDef *d)
{
	return d->parent < 0 && d->lane == 0 && d->lanes < 2 && d->kind == SIFT_COLK_SCALAR && d->path[0] == '\0' && !(d->flags & (SIFT_COLD_DERIVED | SIFT_COLD_SCOPE));
}

/* The leaves that can be the order of a ring: the time leaves (SIFT_RING_KIND_*) and the integer columns */
int
sift_f2s_ring_kind(const SiftColDef *d)
{
	if (!sift_f2s_plain_leaf(d) || d->store != SIFT_COLS_INT)
		return 0;
	switch (d->type)
	{
		case SIFT_COLT_TIMESTAMP:
		case SIFT_COLT_TIMESTAMPTZ:
			return SIFT_RING_KIND_TIMESTAMP;
		case SIFT_COLT_DATE:
			return SIFT_RING_KIND_DATE;
		case SIFT_COLT_INT2:
		case SIFT_COLT_INT4:
		case SIFT_COLT_INT8:
			return SIFT_RING_KIND_ORDINAL;
		default:
			return 0;
	}
}

static bool
path_leaf(const SiftColDef *d)
{
	return d->parent < 0 && d->lane == 0 && d->lanes < 2 && d->kind == SIFT_COLK_SCALAR && d->path[0] != '\0' &&
		!(d->flags & (SIFT_COLD_DERIVED | SIFT_COLD_SCOPE | SIFT_COLD_LOSSY)) &&
		(d->type == SIFT_COLT_FLOAT4 || d->type == SIFT_COLT_FLOAT8 || (d->type >= SIFT_COLT_INT2 && d->type <= SIFT_COLT_INT8));
}

bool
sift_f2s_measure_leaf(const SiftColDef *d)
{
	return path_leaf(d) || (sift_f2s_plain_leaf(d) && (d->type == SIFT_COLT_INT2 || d->type == SIFT_COLT_INT4 || d->type == SIFT_COLT_INT8 || d->type == SIFT_COLT_FLOAT4 || d->type == SIFT_COLT_FLOAT8 ||
							 (d->type == SIFT_COLT_NUMERIC && d->store == SIFT_COLS_INT)));
}

static bool
is_float(const SiftColDef *d)
{
	return d->type == SIFT_COLT_FLOAT4 || d->type == SIFT_COLT_FLOAT8;
}

bool
sift_f2s_key_order_leaf(const SiftF2Store *store, int leaf)
{
	for (int k = 0; k < store->nkey; k++)
		if (store->key_cols[k] == leaf)
			return true;
	return false;
}

int
sift_f2s_nscopes(const SiftF2Store *store)
{
	return sift_f2s_is_table(store) ? store->nscopes : ((const SiftColRel *) store->host_data)->nscope;
}

/* The leaf of the member key: that of the column the declaration names, in a table; the leaf of its attribute the derived leaf of the scope stands for, in an index */
static int
member_leaf_of(const SiftF2Store *store, int ord)
{
	const SiftColRel *r = store->host_data;

	return sift_f2s_is_table(store) ? store->scopes[ord].member_leaf : store->att_first[store->schema->cols[r->scope_leaf[ord]].attno];
}

static const SiftColDef *
member_def(const SiftF2Store *store, int ord)
{
	return &store->schema->cols[member_leaf_of(store, ord)];
}

static int
time_leaf_of(const SiftF2Store *store, int ord)
{
	return sift_f2s_is_table(store) ? store->scopes[ord].time_leaf : sift_scope_time_leaf(store->schema->cols, store->ncols);
}

static bool
int_member(const SiftColDef *d)
{
	return d->store == SIFT_COLS_INT && !(d->flags & SIFT_COLD_CODED) && d->lanes <= 1 &&
		d->type >= SIFT_COLT_INT2 && d->type <= SIFT_COLT_INT8;
}

static bool
member_ok(const SiftF2Store *store, const SiftColDef *member)
{
	return int_member(member) || (!sift_f2s_is_table(store) && sift_f2s_mem_leaf(member));
}

bool
sift_f2s_supported(Relation rel, const SiftF2Store *store, int ord)
{
	return member_ok(store, member_def(store, ord));
}

bool
sift_f2s_kept(const SiftF2Store *store, const SiftScopeSpec *sp, int leaf)
{
	if (!sift_f2s_is_table(store) || sp == NULL || sp->cols == NIL)
		return true;
	foreach_ptr(char, name, sp->cols)
		if (strcmp(store->schema->cols[leaf].name, name) == 0)
			return true;
	return false;
}

#ifdef SIFT_TESTING
bool		sift_test_scope_no_dsets = false;
#endif

static void
cfg_init(Relation rel, const SiftF2Store *store, int ord, const SiftScopeSpec *sp, int member_leaf, int time_leaf, SiftF2ScopeCfg *sc)
{
	const SiftColDef *member = &store->schema->cols[member_leaf];
	const char *kind = sift_f2s_is_table(store) ? "table" : "index";

	if (!member_ok(store, member))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("scope \"%s\" of %s \"%s\" has a member key that is not an integer, text, varchar or uuid column", sp != NULL ? sp->key_name : "", kind, RelationGetRelationName(rel)),
						errhint("Declare the scope over an integer member column, or a text, varchar or uuid one of an index.")));
	*sc = (SiftF2ScopeCfg) {.ord = ord,.summary = rel->rd_locator,.spec = sp,.member_leaf = member->id,.time_leaf = time_leaf,.time_unit = 1,.dset_filter_meas = -1};
	if (sc->time_leaf >= 0 && store->schema->cols[sc->time_leaf].type == SIFT_COLT_DATE)
		sc->time_unit = USECS_PER_DAY;
	sc->shape.minmax = true;
#ifdef SIFT_TESTING
	sc->shape.ndsets = sift_test_scope_no_dsets ? 0 : 1;
#else
	sc->shape.ndsets = 1;
#endif
}

static void
cfg_measure(const SiftF2Store *store, SiftF2ScopeCfg *sc, int leaf, const double *cut)
{
	const SiftColDef *d = &store->schema->cols[leaf];
	const int m = sc->shape.nmeas;

	if (m >= SIFT_SCOPE_MEAS_CAP)
		return;
	sc->shape.nmeas++;
	if (path_leaf(d))
		sift_mm_set(&sc->path_meas, (uint32) m);
	if (is_float(d))
		sift_mm_set(&sc->shape.float_meas, (uint32) m);
	sc->meas_leaf[m] = leaf;
	if (cut != NULL)
	{
		sift_mm_set(&sc->shape.bin_meas, (uint32) m);
		memcpy(sc->bin_cut[m], cut, sizeof(sc->bin_cut[m]));
	}
}

static void
cfg_auto(const SiftF2Store *store, SiftF2ScopeCfg *sc, bool auto_dims, bool auto_meas)
{
	const SiftScopeSpec *sp = sc->spec;

	for (int i = 0; i < store->ncols; i++)
	{
		const SiftColDef *d = &store->schema->cols[i];

		if (i == sc->member_leaf || i == sc->time_leaf || sift_f2s_key_order_leaf(store, i) || !sift_f2s_kept(store, sp, i))
			continue;
		if (auto_meas && sift_f2s_plain_leaf(d) && sift_f2s_measure_leaf(d) && sc->shape.nmeas < SIFT_SCOPE_MEAS_CAP)
			cfg_measure(store, sc, i, sift_f2s_measure_cuts(sc, i));
		else if (auto_dims && sift_f2s_plain_leaf(d) && d->type == SIFT_COLT_BOOL && sc->shape.ndims < SIFT_SCOPE_DIMS_CAP)
		{
			sc->dim_desc[sc->shape.ndims] = (SiftScopeDimDesc) {.leaf = (int16) i,.kind = SIFT_SDIM_INT};
			sc->dim_leaf[sc->shape.ndims++] = i;
		}
	}
	/* Keep the measure positions of summaries built before float4 paths. */
	for (int f4 = 0; auto_meas && f4 <= 1; f4++)
		for (int i = 0; i < store->ncols && sc->shape.nmeas < SIFT_SCOPE_MEAS_CAP; i++)
		{
			const SiftColDef *d = &store->schema->cols[i];

			if (path_leaf(d) && (d->type == SIFT_COLT_FLOAT4) == f4 && sift_f2s_kept(store, sp, i))
				cfg_measure(store, sc, i, sift_f2s_measure_cuts(sc, i));
		}
}

void
sift_f2s_cfg(Relation rel, const SiftF2Store *store, int ord, SiftF2ScopeCfg *sc)
{
	cfg_init(rel, store, ord, sift_scope_specs(rel)->s[ord], member_leaf_of(store, ord), time_leaf_of(store, ord), sc);
	sc->buckets = store->spec.preagg_decl;
	cfg_auto(store, sc, true, true);
}

int
sift_f2s_fact_leaf(Relation base, const SiftF2Store *store, AttrNumber att)
{
	if (att > 0 && base->rd_index == NULL && att <= store->natts)
		return store->att_first[att];
	if (att > 0 && base->rd_index != NULL)
		for (int i = 0; i < store->natts; i++)
			if (base->rd_index->indkey.values[i] == att)
				return store->att_first[i + 1];
	return -1;
}

static bool
automatic(const char *option)
{
	return option == NULL || pg_strcasecmp(option, "auto") == 0;
}

static void
bad_option(const char *option, const char *value)
{
	ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("invalid scope %s: \"%s\"", option, value)));
}

static int
find_leaf(const SiftF2Store *store, const char *name)
{
	for (int i = 0; i < store->ncols; i++)
	{
		const SiftColDef *d = &store->schema->cols[i];

		if (d->parent < 0 && d->lane == 0 && !(d->flags & (SIFT_COLD_DERIVED | SIFT_COLD_SCOPE)) &&
			((d->name != NULL && strcmp(d->name, name) == 0) || (d->path[0] != '\0' && strcmp(d->path, name) == 0)))
			return i;
	}
	return -1;
}

static List *
scope_leaf_names(const char *option, const char *value, int limit)
{
	List *names = NIL;

	if (!automatic(value) && (!SplitIdentifierString(pstrdup(value), ',', &names) || list_length(names) > limit))
		bad_option(option, value);
	return names;
}

void
sift_scope_validate_dims(const char *value)
{
	(void) scope_leaf_names("dims", value, SIFT_SCOPE_DIMS_CAP);
}

void
sift_scope_validate_ring_cols(const char *value)
{
	(void) scope_leaf_names("ring_cols", value, SIFT_SCOPE_TOPK_RINGS_CAP - 1);
}

static bool
leaf_list(const SiftF2Store *store, const char *option, const char *value, int limit, bool missing_ok, List **leaves)
{
	List *names = scope_leaf_names(option, value, limit);

	*leaves = NIL;
	foreach_ptr(char, name, names)
	{
		const int	leaf = find_leaf(store, name);

		if (leaf < 0 && missing_ok)
			return false;
		if (leaf < 0 || list_member_int(*leaves, leaf))
			bad_option(option, name);
		*leaves = lappend_int(*leaves, leaf);
	}
	return true;
}

static int
find_element_measure(const SiftF2Store *store, const char *name)
{
	for (int v = 0; v < store->ncols; v++)
	{
		const SiftColDef *d = &store->schema->cols[v];

		if (d->parent >= 0 && d->lane == 0 && d->kind == SIFT_COLK_SCALAR && strcmp(d->path, name) == 0)
			return v;
	}
	return -1;
}

static const char *
measure_name(const char **at, bool *has_bins, double *cut)
{
	const char *end = *at + strcspn(*at, ",:");
	const char *begin = *at;

	while (begin < end && isspace((unsigned char) *begin))
		begin++;
	*at = end;
	*has_bins = *end == ':';
	while (begin < end && isspace((unsigned char) end[-1]))
		end--;
	if (begin == end)
		return NULL;
	if (*has_bins)
	{
		(*at)++;
		if (sift_preagg_cuts_parse(at, cut) != NULL)
			return NULL;
	}
	if (**at == ',')
	{
		(*at)++;
		if (**at == '\0')
			return NULL;
	}
	else if (**at != '\0')
		return NULL;
	return pnstrdup(begin, end - begin);
}

void
sift_scope_validate_measures(const char *value)
{
	const char *at = value;
	int count = 0;

	if (!automatic(value))
		while (*at != '\0')
		{
			bool has_bins;
			double cut[2];

			if (measure_name(&at, &has_bins, cut) == NULL || ++count > SIFT_SCOPE_MEAS_CAP)
				bad_option("measures", value);
		}
}

static bool
cfg_measures(const SiftF2Store *store, SiftF2ScopeCfg *sc, const char *value, bool missing_ok)
{
	const char *at = value;
	List	   *seen = NIL;

	while (*at != '\0')
	{
		double		cut[2] = {0};
		bool		has_bins;
		const char *name = measure_name(&at, &has_bins, cut);
		int			leaf;
		bool		element;

		if (name == NULL)
			bad_option("measures", value);
		leaf = find_element_measure(store, name);
		element = leaf >= 0;
		if (!element)
			leaf = find_leaf(store, name);
		if (leaf < 0 && missing_ok)
			return false;
		if (leaf < 0 || list_member_int(seen, leaf) || list_length(seen) == SIFT_SCOPE_MEAS_CAP ||
			(element ? sift_f2s_map_key_leaf(store, leaf) < 0 && !sift_f2s_list_value_leaf(store, leaf) :
			 !sift_f2s_measure_leaf(&store->schema->cols[leaf])))
			bad_option("measures", name);
		seen = lappend_int(seen, leaf);
		if (has_bins && sift_preagg_bucket_check(&store->schema->cols[leaf], name, cut) != NULL)
			bad_option("measures", value);
		if (element)
		{
			SiftScopeMeasureOption *option = palloc(sizeof(*option));

			*option = (SiftScopeMeasureOption) {.leaf = leaf,.has_bins = has_bins,.cut = {cut[0], cut[1]}};
			sc->measure_options = lappend(sc->measure_options, option);
		}
		else
			cfg_measure(store, sc, leaf, has_bins ? cut : NULL);
	}
	return true;
}

bool
sift_f2s_cfg_options(Relation base, const SiftF2Store *store, int ord, const SiftScopeOptions *options, SiftF2ScopeCfg *sc, bool missing_ok)
{
	const int	member = sift_f2s_fact_leaf(base, store, options->member);
	const int	time = sift_f2s_fact_leaf(base, store, options->time);

	if (missing_ok && (member < 0 || (options->time != 0 && time < 0)))
		return false;
	if (member < 0 || !member_ok(store, &store->schema->cols[member]))
		bad_option("member column", psprintf("%d", options->member));
	if (options->time != 0 && (time < 0 || (sift_f2s_ring_kind(&store->schema->cols[time]) == 0 ||
									  sift_f2s_ring_kind(&store->schema->cols[time]) == SIFT_RING_KIND_ORDINAL)))
		bad_option("time column", psprintf("%d", options->time));
	if (options->topk < 0 || options->topk > SIFT_SCOPE_TOPK_CAP)
		bad_option("topk", psprintf("%d", options->topk));

	cfg_init(base, store, ord, options->spec, member, time, sc);
	sc->topk = options->topk > 0 ? options->topk : SIFT_SCOPE_TOPK_CAP;
	sc->predicate = options->predicate;
	sc->store_l0 = true;
	sc->explicit_dims = !automatic(options->dims);
	sc->explicit_measures = !automatic(options->measures);
	sc->explicit_rings = !automatic(options->ring_cols);
	cfg_auto(store, sc, !sc->explicit_dims, !sc->explicit_measures);
	if (sc->explicit_dims && !leaf_list(store, "dims", options->dims, SIFT_SCOPE_DIMS_CAP, missing_ok, &sc->dims))
		return false;
	if (sc->explicit_measures && !cfg_measures(store, sc, options->measures, missing_ok))
		return false;
	if (sc->explicit_rings)
	{
		List	   *rings;

		if (!leaf_list(store, "ring_cols", options->ring_cols, SIFT_SCOPE_TOPK_RINGS_CAP - 1, missing_ok, &rings))
			return false;
		if (rings != NIL && time < 0)
			bad_option("ring_cols", options->ring_cols);
		sc->nrings = (time >= 0) + list_length(rings);
		foreach_int(leaf, rings)
		{
			const int	q = foreach_current_index(leaf);

			if (leaf == time || sift_f2s_ring_kind(&store->schema->cols[leaf]) == 0)
				bad_option("ring_cols", options->ring_cols);
			sc->ring_leaf[q] = leaf;
			sc->ring_unit[q] = store->schema->cols[leaf].type == SIFT_COLT_DATE ? USECS_PER_DAY : 1;
		}
	}
	return true;
}

static bool
scope_index_reads_leaf(const SiftF2Store *store, const SiftF2ScopeCfg *cfg, int leaf)
{
	const SiftColDef *d = &store->schema->cols[leaf];

	if (leaf == cfg->member_leaf || leaf == cfg->time_leaf ||
		(cfg->explicit_dims ? list_member_int(cfg->dims, leaf) : sift_f2s_dim_reads(store, cfg, leaf)) ||
		sift_f2s_map_reads(store, cfg, leaf) || sift_f2s_list_reads(store, cfg, leaf))
		return true;
	for (int m = 0; m < sift_f2s_base_measures(cfg); m++)
		if (cfg->meas_leaf[m] == leaf)
			return true;
	for (int r = 1; r < cfg->nrings; r++)
		if (cfg->ring_leaf[r - 1] == leaf)
			return true;
	return !cfg->explicit_rings && cfg->time_leaf >= 0 && sift_f2s_ring_kind(d) != 0;
}

static Bitmapset *
add_predicate_attrs(Relation base, const SiftF2Store *store, const SiftF2ScopeCfg *cfg, Bitmapset *attrs)
{
	foreach_ptr(Var, var, pull_var_clause((Node *) cfg->predicate, 0))
	{
		const int leaf = sift_f2s_predicate_col(base, store, var->varattno);
		const int lanes = sift_col_def_value_lanes(&store->schema->cols[leaf]);

		for (int k = 0; k < lanes; k++)
			attrs = bms_add_member(attrs, sift_f2_delta_attnum(store, leaf + k) - FirstLowInvalidHeapAttributeNumber);
	}
	return attrs;
}

Bitmapset *
sift_f2s_route_attrs(Relation base, const SiftF2Store *store, const SiftF2ScopeCfg *cfg, bool with_time)
{
	Bitmapset *attrs = add_predicate_attrs(base, store, cfg, NULL);

	if (cfg->member_leaf >= 0)
		attrs = bms_add_member(attrs, sift_f2_delta_attnum(store, cfg->member_leaf) - FirstLowInvalidHeapAttributeNumber);
	if (with_time && cfg->time_leaf >= 0)
		attrs = bms_add_member(attrs, sift_f2_delta_attnum(store, cfg->time_leaf) - FirstLowInvalidHeapAttributeNumber);
	return attrs;
}

Bitmapset *
sift_f2s_index_attrs(Relation base, const SiftF2Store *store, const SiftF2ScopeCfg *cfg)
{
	sift_phase_visit(sift_resource_id(col_derived_inputs, scope_attrs_visits, count));
	Bitmapset *attrs = add_predicate_attrs(base, store, cfg, NULL);

	for (int leaf = 0; leaf < store->ncols; leaf++)
		if (scope_index_reads_leaf(store, cfg, leaf))
			attrs = bms_add_member(attrs, sift_f2_delta_attnum(store, leaf) - FirstLowInvalidHeapAttributeNumber);
	return attrs;
}

const SiftScopeMeasureOption *
sift_f2s_measure_option(const SiftF2ScopeCfg *cfg, int leaf)
{
	foreach_ptr(SiftScopeMeasureOption, option, cfg->measure_options)
		if (option->leaf == leaf)
			return option;
	return NULL;
}

bool
sift_f2s_map_selected(const SiftF2Store *store, const SiftF2ScopeCfg *cfg, int leaf)
{
	return cfg->explicit_measures ? sift_f2s_measure_option(cfg, leaf) != NULL : sift_f2s_kept(store, cfg->spec, leaf);
}

const double *
sift_f2s_measure_cuts(const SiftF2ScopeCfg *cfg, int leaf)
{
	const SiftScopeMeasureOption *option = sift_f2s_measure_option(cfg, leaf);
	const SiftPreaggDecl *dc = cfg->buckets;

	if (option != NULL)
		return option->has_bins ? option->cut : NULL;
	for (int b = 0; dc != NULL && b < dc->nbuckets; b++)
		if (dc->bleaf[b] == leaf)
			return dc->bcut[b];
	return NULL;
}

typedef struct SiftScopePredicate
{
	MemoryContextCallback cleanup;
	EState	   *estate;
	ExprContext *ctx;
	ExprState  *qual;
	TupleTableSlot *slot;
	List	   *atts;
	int		   *leaves;
	int			null_leaf;
	bool		want_null;
} SiftScopePredicate;

static void
predicate_free(void *arg)
{
	SiftScopePredicate *pred = arg;

	ExecResetTupleTable(pred->estate->es_tupleTable, false);
	FreeExecutorState(pred->estate);
}

int
sift_f2s_predicate_col(Relation rel, const SiftF2Store *store, AttrNumber att)
{
	const int	leaf = sift_f2s_fact_leaf(rel, store, att);
	const SiftColDef *d = leaf >= 0 ? &store->schema->cols[leaf] : NULL;

	if (d == NULL || d->attno == 0 || d->path[0] != '\0' ||
		(d->flags & (SIFT_COLD_DERIVED | SIFT_COLD_SCOPE | SIFT_COLD_LOSSY | SIFT_COLD_NOIMAGE)) ||
		d->kind != SIFT_COLK_SCALAR || d->store == SIFT_COLS_VAR)
		bad_option("WHERE column", psprintf("%d", att));
	return leaf;
}

static bool
predicate_null_test(const SiftF2ScopeParts *p, SiftScopePredicate *pred)
{
	const List *quals = p->sc->predicate;
	const NullTest *test;
	int			leaf;

	if (list_length(quals) != 1 || !IsA(linitial(quals), NullTest))
		return false;
	test = linitial_node(NullTest, quals);
	if (test->argisrow || !IsA(test->arg, Var))
		return false;
	leaf = pred->leaves[((Var *) test->arg)->varattno];
	if (!sift_f2s_plain_leaf(&p->store->schema->cols[leaf]))
		return false;
	pred->null_leaf = leaf;
	pred->want_null = test->nulltesttype == IS_NULL;
	return true;
}

SiftScopePredicate *
sift_f2s_predicate_init(const SiftF2ScopeParts *p)
{
	SiftScopePredicate *pred;
	TupleDesc	desc;

	if (p->sc->predicate == NIL)
		return NULL;
	pred = palloc0(sizeof(*pred));
	desc = RelationGetDescr(p->heap);
	pred->leaves = palloc0((desc->natts + 1) * sizeof(int));
	foreach_ptr(Var, var, pull_var_clause((Node *) p->sc->predicate, 0))
	{
		const int	att = var->varattno;
		const int	leaf = sift_f2s_predicate_col(p->rel, p->store, att);

		if (!list_member_int(pred->atts, att))
			pred->atts = lappend_int(pred->atts, att);
		pred->leaves[att] = leaf;
	}
	if (predicate_null_test(p, pred))
		return pred;
	pred->null_leaf = -1;
	pred->estate = CreateExecutorState();
	MemoryContextSetParent(pred->estate->es_query_cxt, NULL);
	pred->cleanup = (MemoryContextCallback) {.func = predicate_free,.arg = pred};
	MemoryContextRegisterResetCallback(CurrentMemoryContext, &pred->cleanup);
	pred->qual = ExecPrepareQual(p->sc->predicate, pred->estate);
	pred->ctx = GetPerTupleExprContext(pred->estate);
	pred->slot = ExecInitExtraTupleSlot(pred->estate, CreateTupleDescCopy(desc), &TTSOpsVirtual);
	pred->ctx->ecxt_scantuple = pred->slot;
	return pred;
}

static int
predicate_leaf(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, int leaf)
{
	const int	phys = sift_f2s_slot_phys(p, s, leaf);

	if (phys < 0 || (s->map != NULL && s->map->mode[leaf] != SIFT_CMAP_DIRECT))
		bad_option("WHERE column", p->store->schema->cols[leaf].name);
	return phys;
}

void
sift_f2s_predicate_want(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, bool *want)
{
	SiftScopePredicate *pred = p->predicate;

	foreach_int(att, pred->atts)
	{
		const int	leaf = pred->leaves[att];
		const int	lanes = sift_col_def_value_lanes(&p->store->schema->cols[leaf]);

		for (int k = 0; k < lanes; k++)
			want[predicate_leaf(p, s, leaf + k)] = true;
	}
}

static bool
predicate_datum(SiftF2ScopeParts *p, const SiftColDef *d, Form_pg_attribute a, const ColView *cv,
				int row, const SiftGranuleView *v, int phys, Datum *value)
{
	const uint8 tag = cv->tag != NULL ? cv->tag[row] : 0;
	const bool	table = sift_f2s_is_table(p->store);
	MemoryContext cx = CurrentMemoryContext;

	if (table && tag == SIFT_COLTAG_WIDE_BLOB)
	{
		uint32		len;
		const char *ref;

		if (v != NULL)
			ref = sift_granule_exc_payload(v, phys, row, &len);
		else
			ref = cv->xpay[row], len = cv->xplen[row];
		*value = p->store->host->read_wide_blob(p->rel, ref, len, a->atttypid, a->attlen, cx);
		return true;
	}
	if (tag != 0 && d->type != SIFT_COLT_NUMERIC)
		bad_option("WHERE value in column", NameStr(a->attname));
	if (table)
		return sift_f2_table_datum(d, a->atttypid, a->attlen, p->store->headerless, cv, row, cx, value);
	if (sift_col_def_datum_ok(d, sift_col_def_value_lanes(d)))
		return sift_f2_index_datum(d, a->atttypid, a->attlen, a->attbyval, cv, row, cx, value);
	return sift_f2_view_datum(d, cv, row, value, a);
}

static bool
predicate_matches(SiftF2ScopeParts *p, const ColView *views, SiftF2ScopeSlot *s, const SiftGranuleView *v, const SiftRowBuf *rb, int row)
{
	SiftScopePredicate *pred = p->predicate;
	TupleTableSlot *slot = pred->slot;
	MemoryContext old;
	bool		matches;

	ExecClearTuple(slot);
	ResetExprContext(pred->ctx);
	old = MemoryContextSwitchTo(pred->ctx->ecxt_per_tuple_memory);
	foreach_int(att, pred->atts)
	{
		const Form_pg_attribute a = TupleDescAttr(slot->tts_tupleDescriptor, att - 1);
		const int	leaf = pred->leaves[att];
		const SiftColDef *d = &p->store->schema->cols[leaf];
		ColView		slab[SIFT_COL_MAX_LANES];
		const ColView *cv;
		int			phys = -1;

		if (rb != NULL)
		{
			for (int k = 0; k < sift_col_def_value_lanes(d); k++)
				slab[k] = sift_f2_rowbuf_view(rb, leaf + k);
			cv = slab;
		}
		else
		{
			cv = &views[leaf];
			phys = predicate_leaf(p, s, leaf);
		}
		slot->tts_isnull[att - 1] = !predicate_datum(p, d, a, cv, row, v, phys, &slot->tts_values[att - 1]);
	}
	ExecStoreVirtualTuple(slot);
#ifdef SIFT_TESTING
	sift_f2_scope_note_qual();
#endif
	matches = ExecQual(pred->qual, pred->ctx);
	MemoryContextSwitchTo(old);
	return matches;
}

/* A tagged numeric or wide datum has no inline value, but is not SQL NULL. */
static bool
null_matches(const SiftF2ScopeParts *p, bool isnull, uint8 tag)
{
	const SiftScopePredicate *pred = p->predicate;
	const SiftColDef *d = &p->store->schema->cols[pred->null_leaf];

	if (tag != 0 && d->type != SIFT_COLT_NUMERIC && !(tag == SIFT_COLTAG_WIDE_BLOB && sift_f2s_is_table(p->store)))
		bad_option("WHERE value in column", d->name);
	return (isnull && tag == 0) == pred->want_null;
}

bool
sift_f2s_predicate_slab(SiftF2ScopeParts *p, const SiftRowBuf *rb, int row)
{
	if (p->predicate == NULL)
		return true;
	if (p->predicate->null_leaf >= 0)
	{
		const ColView cv = sift_f2_rowbuf_view(rb, p->predicate->null_leaf);

		return null_matches(p, cv.isnull[row], cv.tag != NULL ? cv.tag[row] : 0);
	}
	return predicate_matches(p, NULL, NULL, NULL, rb, row);
}

static bool
filter_null(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftGranuleView *v, const uint16 *at, SiftScopeRows *r)
{
	const SiftScopePredicate *pred = p->predicate;
	const int	phys = predicate_leaf(p, s, pred->null_leaf);
	const uint16 flags = v->hdr->chunks[phys + 1].flags;
	uint8	   *excluded;
	uint8	   *tags = NULL;
	SiftChunk	chunk;
	bool		any = false;

	if (!(flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS)) &&
		(flags & (SIFT_CHUNK_ALL_NULL | SIFT_CHUNK_ALL_VALID)))
		return ((flags & SIFT_CHUNK_ALL_NULL) != 0) == pred->want_null;
	excluded = palloc(r->n);
	sift_chunk_open_col(v, phys, &chunk);
	if (chunk.exc != NULL)
	{
		const SiftVariantExcEntry *entries = sift_exc_entries(chunk.exc);

		tags = palloc0(chunk.nrows);
		for (int i = 0; i < chunk.exc->n_entries; i++)
			tags[entries[i].row_idx] = entries[i].reserved;
	}
	for (uint32 i = 0; i < r->n; i++)
	{
		const uint32 row = at != NULL ? at[i] : i;

		excluded[i] = (r->excluded != NULL && r->excluded[i]) ||
			!null_matches(p, !sift_chunk_row_valid(&chunk, row), tags != NULL ? tags[row] : 0);
		any |= !excluded[i];
	}
	sift_chunk_close(&chunk);
	r->excluded = excluded;
	return any;
}

bool
sift_f2s_predicate_filter(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftGranuleView *v, const uint16 *at, SiftScopeRows *r)
{
	SiftScopePredicate *pred = p->predicate;
	ColView    *views;
	uint8	   *excluded;

	if (pred->null_leaf >= 0)
		return filter_null(p, s, v, at, r);
	views = palloc0(p->store->ncols * sizeof(*views));
	excluded = palloc(Max(r->n, 1));
	foreach_int(att, pred->atts)
	{
		const int	leaf = pred->leaves[att];
		const int	lanes = sift_col_def_value_lanes(&p->store->schema->cols[leaf]);

		for (int k = 0; k < lanes; k++)
		{
			const int	phys = predicate_leaf(p, s, leaf + k);

			views[leaf + k] = sift_f2_decode_view(&p->store->schema->cols[leaf + k], v, phys, v->hdr->nrows, false, at, r->n);
		}
	}
	for (uint32 i = 0; i < r->n; i++)
		excluded[i] = (r->excluded != NULL && r->excluded[i]) || !predicate_matches(p, views, s, v, NULL, at != NULL ? at[i] : i);
	r->excluded = excluded;
	return true;
}
