#include "postgres.h"

#include "access/sysattr.h"
#include "access/table.h"
#include "commands/explain.h"
#include "catalog/pg_index.h"
#include "optimizer/optimizer.h"
#include "utils/rel.h"

#include "agg/refuse.h"
#include "agg/settings.h"
#include "utils/lsyscache.h"
#include "utils/builtins.h"
#include "core/range.h"
#include "core/opclass.h"
#include "core/limits.h"
#include "core/steps.h"
#include "core/compat.h"
#include "core/catalog.h"
#include "col/f2/derived/proj.h"
#include "col/am/format_ops.h"
#include "col/am/preds.h"
#include "agg/stats.h"
#include "agg/plan/index_advice.h"
#include "col/f2/agg/proj/plan_am.h"
#include "col/f2/proj/overlay.h"
#include "core/horizon.h"
#include "core/quarantine/quarantine.h"
#include "core/subxact.h"
#include "table/f2/col_delta/col_delta.h"

typedef struct SiftDerivedExplainMetric
{
	const char *name;
	int64       value;
} SiftDerivedExplainMetric;

static void
sift_derived_explain(Relation index, ExplainState *es, const SiftDerivedExplainMetric *metrics, int nmetrics)
{
	ExplainPropertyText("Derived Index", RelationGetRelationName(index), es);
	for (int i = 0; i < nmetrics; i++)
		ExplainPropertyInteger(metrics[i].name, NULL, metrics[i].value, es);
}

List *
sift_agg_proj_am_indexes(const RelOptInfo *rel)
{
	List       *indexes = NIL;
	Oid         am = sift_catalog()->proj_am;

	if (sift_enable_agg && sift_enable_scan && OidIsValid(am))
	{
		SIFT_LINEAR_WALK(ix_w, list_length(rel->indexlist));
		foreach_ptr(IndexOptInfo, ix, rel->indexlist)
		{
			SIFT_WALK_STEP(ix_w);
			if (ix->relam != am || ix->hypothetical)
				continue;
			if (ix->indpred == NIL || ix->predOK)
				indexes = lappend(indexes, ix);
			else if (sift_agg_arms_noted())
			{
				SiftRefusalCandidate cand = {.indexoid = ix->indexoid, .amoid = ix->relam, .cube_ordinal = -1, .coverage = -1.0, .linked_ratio = -1.0};

				sift_agg_arm_candidate_refused("sift_proj", &cand, AGG_REFUSE_PREDICATE, get_rel_name(ix->indexoid), false);
			}
		}
	}
	return indexes;
}

IndexOptInfo *
sift_agg_proj_am_base_index(const RelOptInfo *rel, Relation heap, Relation base)
{
	if (base != NULL && base != heap)
		foreach_ptr(IndexOptInfo, ix, rel->indexlist)
			if (ix->indexoid == RelationGetRelid(base) && (ix->indpred == NIL || ix->predOK))
				return ix;
	return NULL;
}

static bool
read_source(Relation index, const SiftDerivedBase *base, const SiftColMetaPageData *meta, SiftDerivedLedger *ledger, bool header_only)
{
	SiftDerivedLinkHeader identity = sift_derived_identity(base, index);

	sift_derived_ledger_read(index, meta, ledger, header_only);
	return ledger->header.derived_state == SIFT_DERIVED_READY && sift_derived_same_base(&identity, &ledger->header);
}

typedef struct ProjPickCtx
{
	Relation	index;
	const SiftDerivedBase *base;
	const SiftProjColumns *cols;
	SiftProjSpec *spec;
	double		all;
	double	   *rest;
	bool		match;
} ProjPickCtx;

static void
proj_pick_cb(void *arg)
{
	ProjPickCtx *ctx = arg;
	SiftAggProjHost host = {.rel = ctx->base->rel,.store = ctx->base->store,.derived = ctx->index};
	bool        base_guard;
	bool        derived_guard;
	SiftColMetaPageData meta;
	SiftDerivedLedger ledger = {0};

	if (ctx->base->rel->rd_rel->relkind == RELKIND_INDEX)
		host.heap = table_open(ctx->base->rel->rd_index->indrelid, NoLock);
	base_guard = sift_horizon_read_guard(ctx->base->rel);
	derived_guard = sift_horizon_read_guard(ctx->index);
	meta = sift_col_meta_read(ctx->index);
	ctx->match = meta.nderived_links != 0 && read_source(ctx->index, ctx->base, &meta, &ledger, true);
	if (ctx->match)
		*ctx->rest = sift_agg_proj_plan_rest_rows(host, RelationGetRelationName(ctx->index), ctx->all);
	else
		sift_derived_note_unusable(ctx->index, ctx->base, &ledger.header, "sift_proj");
	sift_horizon_read_unguard(ctx->index, derived_guard);
	sift_horizon_read_unguard(ctx->base->rel, base_guard);
	if (host.heap != NULL)
		table_close(host.heap, NoLock);
}

bool
sift_agg_proj_am_pick(Relation index, const SiftDerivedBase *base, const SiftProjColumns *cols, SiftProjSpec *spec, double all, double *rest)
{
	ProjPickCtx ctx = {.index = index, .base = base, .cols = cols, .spec = spec, .all = all, .rest = rest};

	if (sift_index_quarantined(index))
	{
		sift_quarantine_planned(index);
		return false;
	}
	if (!sift_derived_proj_spec(index, base, cols, spec, false))
		return false;
	if (!sift_derived_quarantine_guard(index, proj_pick_cb, &ctx, CurrentMemoryContext,
									   "could not be inspected during planning"))
		return false;
	return ctx.match;
}

static int
part_cmp(const void *a, const void *b)
{
	uint64      ga = ((const SiftPartDesc *) a)->part_gen;
	uint64      gb = ((const SiftPartDesc *) b)->part_gen;

	return (ga > gb) - (ga < gb);
}

static uint64
predicate_bloom(Relation index, const SiftDerivedBase *base)
{
	Bitmapset  *pred = NULL;
	int         bit = -1;
	uint64      bloom = 0;

	pull_varattnos((Node *) RelationGetIndexPredicate(index), 1, &pred);
	while ((bit = bms_next_member(pred, bit)) >= 0)
		bloom |= sift_cd_att_bit(base->store->leaf_attno[base->leaf[bit + FirstLowInvalidHeapAttributeNumber]]);
	return bloom;
}

static uint64
projection_bloom(Relation index, const SiftDerivedBase *base, const SiftProjSpec *spec, const SiftProjColumns *cols)
{
	bool       *used = palloc_array(bool, cols->n);
	uint64      bloom = predicate_bloom(index, base);

	sift_proj_spec_uses(spec, cols, used);
	for (int i = 0; i < cols->n; i++)
		if (used[i])
			bloom |= sift_cd_att_bit(base->store->leaf_attno[i]);
	return bloom;
}

typedef struct ProjSourceCtx
{
	Relation	index;
	const SiftDerivedBase *base;
	SiftDerivedLedger *ledger;
	bool		ready;
} ProjSourceCtx;

static void
proj_source_cb(void *arg)
{
	ProjSourceCtx *ctx = arg;
	SiftColMetaPageData meta = sift_col_meta_read(ctx->index);

	ctx->ready = meta.nderived_links != 0 && read_source(ctx->index, ctx->base, &meta, ctx->ledger, false);
}

bool
sift_agg_proj_am_source(SiftAggProjCtx *ctx, SiftAggProjSource *source)
{
	const SiftAggProjHost *host = ctx->h;
	Relation    index = host->derived;
	Relation    heap = host->heap != NULL ? host->heap : host->rel;
	SiftDerivedBase base = sift_derived_base_of(heap, index, host->rel, host->store);
	SiftDerivedLedger ledger = {0};
	ProjSourceCtx sctx = {.index = index, .base = &base, .ledger = &ledger};

	if (!sift_derived_quarantine_guard(index, proj_source_cb, &sctx, CurrentMemoryContext,
									   "could not be opened during execution") || !sctx.ready)
		return false;
	*source = (SiftAggProjSource) {.rel = index,
		.parts = {.parts = palloc_array(SiftPartDesc, ledger.n),.links = palloc_array(SiftProjLink, ledger.n)}};
	if (!sift_derived_proj_spec(index, &base, &ctx->cols, &source->spec, false))
		return false;
	strlcpy(source->name, RelationGetRelationName(index), sizeof(source->name));
	for (int i = 0; i < ledger.n; i++)
	{
		const SiftDerivedRecord *r = &ledger.records[i];

		source->parts.links[source->parts.nlinks++] = (SiftProjLink) {
			.src_gen = r->link.src_gen,.proj_gen = r->link.derived_gen,.src_dv_gen = r->link.src_dv_gen,.src_ndead = r->link.src_ndead,
			.flags = (r->link.flags & SIFT_DERIVED_HAS_WHERE_EXC) != 0 ? SIFT_PROJLINK_HAS_WHERE_EXC : 0
		};
		if (r->link.derived_gen != 0)
			source->parts.parts[source->parts.nparts++] = r->part;
	}
	qsort(source->parts.parts, source->parts.nparts, sizeof(SiftPartDesc), part_cmp);
	source->att_bloom = projection_bloom(index, &base, &source->spec, &ctx->cols);
	source->key_bloom = predicate_bloom(index, &base);
	for (int k = 0; k < source->spec.nkeys; k++)
		source->key_bloom |= sift_cd_att_bit(base.store->leaf_attno[source->spec.key[k].leaf]);
	return true;
}

void
sift_agg_proj_am_explain(Relation index, ExplainState *es, int used)
{
	if (used < 0 && sift_index_quarantined(index))
		used = 0;
	if (used < 0)
	{
		bool        guarded = sift_horizon_read_guard(index);
		SiftColMetaPageData meta = sift_col_meta_read(index);
		SiftDerivedLedger ledger;

		sift_derived_ledger_read(index, &meta, &ledger, false);
		sift_horizon_read_unguard(index, guarded);
		used = 0;
		for (int i = 0; i < ledger.n; i++)
			used += ledger.records[i].link.derived_gen != 0;
	}
	sift_derived_explain(index, es, &(SiftDerivedExplainMetric) {"Projection Parts Used", used}, 1);
}

static const char *
covering_projection_base(RelOptInfo *rel, Bitmapset *required)
{
	foreach_ptr(IndexOptInfo, ix, rel->indexlist)
	{
		Bitmapset *attrs = NULL;

		if (ix->relam != sift_catalog()->col_am || ix->indpred != NIL || ix->hypothetical ||
			sift_col_index_oid_engine(ix->indexoid) != sift_col_v2_ops.major)
			continue;
		for (int i = 0; i < ix->ncolumns; i++)
			if (ix->indexkeys[i] > 0)
				attrs = bms_add_member(attrs, ix->indexkeys[i]);
		if (bms_is_subset(required, attrs))
			return get_rel_name(ix->indexoid);
	}
	return NULL;
}

void
sift_agg_proj_index_advice(PlannerInfo *root, RelOptInfo *rel, Oid table)
{
	StringInfoData keys;
	Bitmapset *required = NULL;
	const char *base = NULL;

	if (list_length(root->query_pathkeys) > sift_limit(key_order_cols, SIFT_KEY_ORDER_MAX))
		return;
	initStringInfo(&keys);
	foreach_ptr(PathKey, pk, root->query_pathkeys)
	{
		const EquivalenceClass *ec = pk->pk_eclass;
		const EquivalenceMember *em = linitial(ec->ec_members);
		const Var *v = IsA(em->em_expr, Var) ? (const Var *) em->em_expr : NULL;
		const char *name;

		if (list_length(ec->ec_members) != 1 || v == NULL || v->varno != rel->relid || v->varattno <= 0 ||
			!sift_derived_proj_orderable(v->vartype, ec->ec_collation) ||
			pk->pk_opfamily != sift_default_btree_opfamily(v->vartype))
			return;
		name = get_attname(table, v->varattno, false);
		appendStringInfo(&keys, "%s%s", keys.len == 0 ? "" : ", ", quote_identifier(name));
		appendStringInfo(&keys, "%s NULLS %s", sift_pathkey_descending(pk) ? " DESC" : "", pk->pk_nulls_first ? "FIRST" : "LAST");
		required = bms_add_member(required, v->varattno);
	}
	if (root->query_pathkeys == NIL && root->parse->limitCount != NULL)
		foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
		{
			Oid op;
			Datum *values;
			int nvalues;
			const Var *v = sift_col_or_consts((Node *) ri->clause, &op, &values, &nvalues);

			if (v != NULL && v->varno == rel->relid && v->varattno > 0 &&
				sift_derived_proj_orderable(v->vartype, v->varcollid) &&
				get_op_opfamily_strategy(op, sift_default_btree_opfamily(v->vartype)) != 0)
			{
				const AttrNumber att = v->varattno;
				const char *candidate = covering_projection_base(rel, bms_make_singleton(att));

				if (candidate != NULL || sift_relid_relam(table) == sift_catalog()->tbl_am)
				{
					appendStringInfoString(&keys, quote_identifier(get_attname(table, att, false)));
					required = bms_add_member(required, att);
					break;
				}
			}
		}
	if (keys.len == 0)
		return;
	if (sift_relid_relam(table) != sift_catalog()->tbl_am &&
		(base = covering_projection_base(rel, required)) == NULL)
		return;
	sift_stats_index_advice(table, "sorted_projection_missing", (int64) rel->rows,
		psprintf("CREATE INDEX ON %s USING sift_proj (%s) WITH (include = 'explicit'%s)",
				 quote_qualified_identifier(get_namespace_name(get_rel_namespace(table)), get_rel_name(table)), keys.data, base ? psprintf(", base = %s", quote_literal_cstr(base)) : ""));
}
