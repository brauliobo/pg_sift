#include "postgres.h"

#include "access/sysattr.h"
#include "access/table.h"
#include "catalog/pg_index.h"
#include "optimizer/optimizer.h"
#include "utils/rel.h"

#include "agg/settings.h"
#include "utils/lsyscache.h"
#include "utils/builtins.h"
#include "core/range.h"
#include "core/opclass.h"
#include "core/limits.h"
#include "core/compat.h"
#include "core/catalog.h"
#include "col/f2/derived/proj.h"
#include "col/am/format_ops.h"
#include "agg/stats.h"
#include "agg/plan/index_advice.h"
#include "col/f2/agg/proj/plan_am.h"
#include "col/f2/derived/explain.h"
#include "col/f2/proj/overlay.h"
#include "core/horizon.h"
#include "table/f2/col_delta/col_delta.h"

bool
sift_agg_proj_legacy_pick(const SiftAggProjHost *host, const SiftProjColumns *cols,
						const SiftAggProjQuery *q, char *name, double all, double *rest)
{
	SiftColMetaPageData meta = sift_col_meta_read(host->rel);
	int         nrefs;
	int         ndefs;
	int         n = 0;
	SiftManifestProjRef *refs = sift_manifest_read_projs(host->rel, &meta, &nrefs);
	SiftProjDef *defs = sift_proj_defs_load(host->rel, cols, &ndefs);
	const SiftProjSpec **spec = palloc_array(const SiftProjSpec *, Max(ndefs, 1));
	const SiftProjDef **def = palloc_array(const SiftProjDef *, Max(ndefs, 1));
	int         best;

	for (int i = 0; i < ndefs; i++)
	{
		const SiftManifestProjRef *ref = defs[i].spec_ok && defs[i].spec.kind == SIFT_PROJ_SORT ? sift_proj_find(refs, nrefs, defs[i].name) : NULL;

		if (ref != NULL && ref->state == SIFT_PROJ_READY && ref->spec_hash == defs[i].hash)
		{
			spec[n] = &defs[i].spec;
			def[n++] = &defs[i];
		}
	}
	best = sift_agg_proj_pick_sort(spec, n, cols, q);
	if (best < 0)
		return false;
	strlcpy(name, def[best]->name, SIFT_PROJ_NAME_LEN);
	*rest = sift_agg_proj_plan_rest_rows(*host, name, all);
	return true;
}

List *
sift_agg_proj_am_indexes(const RelOptInfo *rel)
{
	List       *indexes = NIL;
	Oid         am = sift_catalog()->proj_am;

	if (sift_enable_agg && sift_enable_scan && OidIsValid(am))
		foreach_ptr(IndexOptInfo, ix, rel->indexlist)
			if (ix->relam == am && !ix->hypothetical && (ix->indpred == NIL || ix->predOK))
				indexes = lappend(indexes, ix);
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

bool
sift_agg_proj_am_pick(Relation index, const SiftDerivedBase *base, const SiftProjColumns *cols, SiftProjSpec *spec, double all, double *rest)
{
	SiftAggProjHost host = {.rel = base->rel,.store = base->store,.derived = index};
	bool        base_guard;
	bool        derived_guard;
	SiftColMetaPageData meta;
	SiftDerivedLedger ledger;
	bool        match;

	if (!sift_derived_proj_spec(index, base, cols, spec, false))
		return false;
	if (base->rel->rd_rel->relkind == RELKIND_INDEX)
		host.heap = table_open(base->rel->rd_index->indrelid, NoLock);
	base_guard = sift_horizon_read_guard(base->rel);
	derived_guard = sift_horizon_read_guard(index);
	meta = sift_col_meta_read(index);
	match = meta.nderived_links != 0 && read_source(index, base, &meta, &ledger, true);
	if (match)
		*rest = sift_agg_proj_plan_rest_rows(host, RelationGetRelationName(index), all);
	sift_horizon_read_unguard(index, derived_guard);
	sift_horizon_read_unguard(base->rel, base_guard);
	if (host.heap != NULL)
		table_close(host.heap, NoLock);
	return match;
}

static int
part_cmp(const void *a, const void *b)
{
	uint64      ga = ((const SiftPartDesc *) a)->part_gen;
	uint64      gb = ((const SiftPartDesc *) b)->part_gen;

	return (ga > gb) - (ga < gb);
}

static uint64
projection_bloom(Relation index, const SiftDerivedBase *base, const SiftProjSpec *spec, const SiftProjColumns *cols)
{
	bool       *used = palloc_array(bool, cols->n);
	Bitmapset  *pred = NULL;
	int         bit = -1;
	uint64      bloom = 0;

	sift_proj_spec_uses(spec, cols, used);
	pull_varattnos((Node *) RelationGetIndexPredicate(index), 1, &pred);
	while ((bit = bms_next_member(pred, bit)) >= 0)
		used[base->leaf[bit + FirstLowInvalidHeapAttributeNumber]] = true;
	for (int i = 0; i < cols->n; i++)
		if (used[i])
			bloom |= sift_cd_att_bit(base->store->leaf_attno[i]);
	return bloom;
}

bool
sift_agg_proj_am_source(SiftAggProjCtx *ctx, SiftAggProjSource *source)
{
	const SiftAggProjHost *host = ctx->h;
	Relation    index = host->derived;
	Relation    heap = host->heap != NULL ? host->heap : host->rel;
	SiftDerivedBase base = sift_derived_base_of(heap, host->rel, host->store);
	SiftColMetaPageData meta = sift_col_meta_read(index);
	SiftDerivedLedger ledger;
	SiftProjDef *def;
	SiftManifestProjRef *ref;

	if (meta.nderived_links == 0 || !read_source(index, &base, &meta, &ledger, false))
		return false;
	def = palloc0(sizeof(*def));
	ref = palloc0(sizeof(*ref));
	if (!sift_derived_proj_spec(index, &base, &ctx->cols, &def->spec, false))
		return false;
	ref->kind = SIFT_PROJ_SORT;
	ref->state = SIFT_PROJ_READY;
	strlcpy(ref->name, RelationGetRelationName(index), sizeof(ref->name));
	*source = (SiftAggProjSource) {.ref = ref,.def = def,.rel = index,
		.parts = {.parts = palloc_array(SiftPartDesc, ledger.n),.links = palloc_array(SiftProjLink, ledger.n)}};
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
	source->att_bloom = projection_bloom(index, &base, &def->spec, &ctx->cols);
	return true;
}

void
sift_agg_proj_am_explain(Relation index, ExplainState *es, int used)
{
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

	if (root->query_pathkeys == NIL || list_length(root->query_pathkeys) > sift_limit(key_order_cols, SIFT_KEY_ORDER_MAX))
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
	if (sift_relid_relam(table) != sift_catalog()->tbl_am &&
		(base = covering_projection_base(rel, required)) == NULL)
		return;
	sift_stats_index_advice(table, "sorted_projection_missing", (int64) rel->rows,
		psprintf("CREATE INDEX ON %s USING sift_proj (%s) WITH (include = 'explicit'%s)",
				 quote_qualified_identifier(get_namespace_name(get_rel_namespace(table)), get_rel_name(table)), keys.data, base ? psprintf(", base = %s", quote_literal_cstr(base)) : ""));
}
