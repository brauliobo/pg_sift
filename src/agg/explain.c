/*
 * agg/explain.c - EXPLAIN properties and execution counters shared by Sift aggregates.
 */
#include "postgres.h"

#include "catalog/index.h"
#include "catalog/pg_collation_d.h"
#include "commands/explain.h"
#include "executor/instrument.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"
#include "utils/ruleutils.h"

#include "agg/explain.h"
#include "agg/expr/num.h"
#include "agg/join/lookup.h"
#include "agg/order/cut.h"
#include "agg/par/par.h"
#include "agg/qual/bqual.h"
#include "agg/qual/step.h"
#include "agg/scope/marker.h"
#include "agg/scope/route.h"
#include "agg/topn/topn.h"
#include "core/compat.h"
#include "core/explain.h"

/* The qual of an index scan reads the columns of the index and its parameters from the executor: as the statement wrote it, it reads those of the heap and prints its parameters as $n */
static Node *
as_written(Node *n, Relation index)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Param))
	{
		Param	   *p = copyObject((Param *) n);

		p->paramkind = PARAM_EXTERN;
		return (Node *) p;
	}
	if (IsA(n, Var) && ((Var *) n)->varno == INDEX_VAR)
	{
		Var		   *v = copyObject((Var *) n);

		if (index != NULL)
			v->varattno = index->rd_index->indkey.values[v->varattno - 1];
		v->varno = v->varnosyn = 1;
		v->varattnosyn = v->varattno;
		return (Node *) v;
	}
	return expression_tree_mutator(n, as_written, index);
}

/* a qual over jsonb_typeof(doc -> 'key') reads a virtual attribute of the scan the statement has no name for */
static bool
reads_json_type(Node *n, void *context)
{
	if (n == NULL)
		return false;
	if (IsA(n, Var))
		return ((Var *) n)->varattno >= SIFT_AGG_JTYPE_VATT;
	return expression_tree_walker(n, reads_json_type, context);
}

static void
explain_filters(const SiftAggSpec *spec, Relation heap, Relation index, ExplainState *es)
{
	List	   *dpcontext = deparse_context_for(RelationGetRelationName(heap), RelationGetRelid(heap));
	StringInfoData buf;

	initStringInfo(&buf);
	foreach_ptr(Node, q, list_concat_copy(spec->indexqual, spec->vqual))
		if (!reads_json_type(q, NULL) && (spec->marker == NULL || q != (Node *) spec->marker->qual))
		{
			const int64 step = list_member_ptr(spec->vqual, q) ? sift_agg_bq_step((const Expr *) q) : 0;

			appendStringInfo(&buf, "%s%s%s", buf.len ? " AND " : "", deparse_expression(as_written(q, index), dpcontext, false, false), step > 0 ? sift_agg_step_text(step) : "");
		}
	if (buf.len)
		ExplainPropertyText("Pushed Filter", buf.data, es);
}

/* the search that keeps the rows: one query, or the arms of an OR, an arm the AND of its queries (in parentheses beside other arms) */
static char *
search_desc(const SiftAggSpec *spec)
{
	const char *index = get_rel_name(spec->text_indexoid);
	const bool	nested = list_length(spec->text_queries) > 1;
	StringInfoData buf;

	initStringInfo(&buf);
	foreach_node(List, arm, spec->text_queries)
	{
		const bool	paren = nested && list_length(arm) > 1;

		appendStringInfoString(&buf, buf.len > 0 ? " OR " : "");
		appendStringInfoString(&buf, paren ? "(" : "");
		foreach_ptr(Node, q, arm)
			appendStringInfo(&buf, "%s%s @@> %s", foreach_current_index(q) > 0 ? " AND " : "", index, deparse_expression(q, NIL, false, false));
		appendStringInfoString(&buf, paren ? ")" : "");
	}
	return buf.data;
}

/* Render PARAM_EXEC (e.g. LATERAL outer refs) as $n: synthetic PlannedStmt has no Plan tree for ruleutils.c */
static Node *
unwrap_phv(Node *n, void *cx)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, PlaceHolderVar))
		return unwrap_phv((Node *) ((PlaceHolderVar *) n)->phexpr, cx);
	if (IsA(n, Param) && ((const Param *) n)->paramkind == PARAM_EXEC)
		{ Param *p = copyObject((Param *) n); p->paramkind = PARAM_EXTERN; p->paramid += 1; return (Node *) p; }
	return expression_tree_mutator(n, unwrap_phv, cx);
}

char *
sift_agg_deparse_planning(PlannerInfo *root, Node *e, bool prefix)
{
	PlannedStmt stmt = {.type = T_PlannedStmt,.rtable = root->parse->rtable,.subplans = root->glob != NULL ? root->glob->subplans : NIL,.paramExecTypes = root->glob != NULL ? root->glob->paramExecTypes : NIL};
	List	   *names = select_rtable_names_for_explain(stmt.rtable, bms_add_range(NULL, 1, list_length(stmt.rtable)));

	return deparse_expression(unwrap_phv(e, NULL), deparse_context_for_plan_tree(&stmt, names), prefix, false);
}

void
sift_agg_explain_reads(const SiftAggSpec *spec, Relation heap, Relation index, ExplainState *es)
{
	explain_filters(spec, heap, index, es);
	sift_agg_marker_explain(spec->marker, spec->relid, es);
	sift_agg_scope_route_explain(spec->route, spec->relid, es);
	if (OidIsValid(spec->text_indexoid))
		ExplainPropertyText("Search Condition", search_desc(spec), es);
}

/* the relations a dimension plan reads: a table by its name, a sub-select by its alias (its own scans are its own) */
static bool
dimension_rels(PlanState *ps, Bitmapset **rels)
{
	const Plan *plan = ps->plan;
	const bool	scan = IsA(plan, SeqScan) || IsA(plan, IndexScan) || IsA(plan, IndexOnlyScan) || IsA(plan, BitmapHeapScan) || IsA(plan, CustomScan) || IsA(plan, FunctionScan);

	if ((scan || IsA(plan, SubqueryScan)) && ((Scan *) plan)->scanrelid > 0)
		*rels = bms_add_member(*rels, ((Scan *) plan)->scanrelid);
	return !IsA(plan, SubqueryScan) && planstate_tree_walker(ps, dimension_rels, rels);
}

static char *
dimension_name(const RangeTblEntry *rte)
{
	if (rte->rtekind == RTE_FUNCTION)
		return psprintf("%s (function)", rte->eref->aliasname);
	return rte->rtekind == RTE_SUBQUERY ? psprintf("%s (subquery)", rte->eref->aliasname) : rte->eref->aliasname;
}

static const char *
join_tag(SiftAggJoinMode mode)
{
	switch (mode)
	{
		case SAGG_J_LEFT_EQUI:
		case SAGG_J_RANGE_LEFT:
			return " (left)";
		case SAGG_J_SEMI_EQUI:
		case SAGG_J_RANGE_SEMI:
			return " (semi)";
		case SAGG_J_ANTI_EQUI:
		case SAGG_J_RANGE_ANTI:
			return " (anti)";
		case SAGG_J_RIGHT_EQUI:
		case SAGG_J_RANGE_RIGHT:
			return " (preserved)";
		case SAGG_J_FULL_EQUI:
			return " (full)";
		case SAGG_J_RIGHT_ANTI:
			return " (unmatched)";
		default:
			return "";
	}
}

/* the runs of the sub-select of a probed dimension, one for each key: the loops of its LIMIT */
static bool
probe_runs(PlanState *ps, SiftLookupReads *r)
{
	if (IsA(ps->plan, Limit) && ps->instrument != NULL)
	{
		InstrEndLoop(ps->instrument);
		r->probes += ps->instrument->nloops;
		return true;
	}
	return planstate_tree_walker(ps, probe_runs, r);
}

static void
explain_lookup_reads(CustomScanState *css, const SiftAggExt *ext, uint64 rows_shared, int first_rows, ExplainState *es)
{
	SiftLookupReads r = {0};
	SiftExplainLine ln;

	if (!es->analyze)
		return;
	for (int d = 0; d < ext->ndims; d++)
	{
		sift_lookup_reads(list_nth(css->custom_ps, d), &r);
		if (ext->dim[d].probed)
			probe_runs(list_nth(css->custom_ps, d), &r);
	}
	sift_explain_begin(&ln, es, "Lookup Work");
	sift_explain_int(&ln, "Lookup Rows Read", NULL, "rows read", (int64) r.read, SIFT_XI_KEEP);
	sift_explain_int(&ln, "Lookup Rows Loaded", NULL, "rows loaded", (int64) r.loaded, SIFT_XI_KEEP);
	sift_explain_int(&ln, "Lookup Index Scans", NULL, "index scans", (int64) r.index_scans, SIFT_XI_OPT);
	sift_explain_int(&ln, "Lookup Rows Shared", NULL, "rows shared", (int64) rows_shared, SIFT_XI_OPT);
	sift_explain_int(&ln, "First Row Lookup Tables", NULL, "first row tables", first_rows, SIFT_XI_OPT);
	sift_explain_int(&ln, "Child Direct Probes", NULL, "child direct probes", (int64) r.probes, SIFT_XI_OPT);
	sift_explain_end(&ln);
}

/* the relations the plan of a dimension reads, each with the join of the mode */
static List *
dimension_names(PlanState *ps, SiftAggJoinMode mode, ExplainState *es, List *names)
{
	Bitmapset  *rels = NULL;
	int			rti = -1;

	dimension_rels(ps, &rels);
	while ((rti = bms_next_member(rels, rti)) >= 0)
		names = lappend(names, psprintf("%s%s", dimension_name(rt_fetch(rti, es->rtable)), join_tag(mode)));
	return names;
}

void
sift_agg_explain_join_names(List *children, SiftAggJoinMode mode, ExplainState *es)
{
	List	   *names = NIL;

	foreach_ptr(PlanState, ps, children)
		names = dimension_names(ps, mode, es, names);
	if (names != NIL)
		ExplainPropertyList("Lookup Joins", names, es);
}

void
sift_agg_explain_lookup_joins(CustomScanState *css, const SiftAggExt *ext, uint64 rows_shared, ExplainState *es)
{
	List	   *names = NIL;
	int			first_rows = 0;

	for (int d = 0; d < ext->ndims; d++)
	{
		names = dimension_names(list_nth(css->custom_ps, d), ext->dim[d].mode, es, names);
		first_rows += ext->dim[d].first_row;
	}
	if (names != NIL)
		ExplainPropertyList("Lookup Joins", names, es);
	explain_lookup_reads(css, ext, rows_shared, first_rows, es);
}

/* a column of the scan that the statement names as it is, by the name of the table: derived, jsonb, joined and index expression columns have no name, and print no line rather than a made-up one */
static const char *
col_name(Oid relid, bool is_table, const SiftAggCol *c)
{
	Oid			heapoid = relid;
	AttrNumber	att = c->attno;

	if (c->src != SAGG_SRC_ATTR || c->attno <= 0 || c->jleaf != 0 || c->derive != 0)
		return NULL;
	if (!is_table)
	{
		Relation	index = index_open(relid, AccessShareLock);

		heapoid = index->rd_index->indrelid;
		att = index->rd_index->indkey.values[c->attno - 1];
		index_close(index, AccessShareLock);
	}
	return att > 0 ? get_attname(heapoid, att, false) : NULL;
}

/* a key the scan computes from a column of the relation: `column: expression`, and the step of a calendar key (agg/qual/step.h), whose value the scan takes once for each step */
static char *
computed_key(Expr *e, List *dpcontext)
{
	List	   *vars = pull_var_clause((Node *) e, 0);
	const Var  *col;
	bool		local;
	const int64 step = vars != NIL ? sift_agg_calendar_step((const Node *) e, ((const Var *) linitial(vars))->varno, &col, &local) : 0;

	return psprintf("%s%s%s%s", vars != NIL ? deparse_expression(linitial(vars), dpcontext, false, false) : "", vars != NIL ? ": " : "",
					deparse_expression((Node *) e, dpcontext, true, false), step > 0 ? sift_agg_step_text(step) : "");
}

static bool
key_computed(const SiftAggSpec *spec, int i)
{
	for (int b = 0; b < spec->nbins; b++)
		if (spec->bin[b].key == i)
			return true;
	return spec->key[i].derive > 0;
}

void
sift_agg_explain_grouping(const SiftAggSpec *spec, List *keys, ExplainState *es)
{
	StringInfoData text;

	if (spec->nsets == 0)
	{
		if (keys != NIL)
			ExplainPropertyList("Group Key", keys, es);
		return;
	}
	if (es->format == EXPLAIN_FORMAT_TEXT)
		initStringInfo(&text);
	else
		ExplainOpenGroup("Grouping Sets", "Grouping Sets", false, es);
	for (int i = 0; i < spec->nsets; i++)
	{
		List	   *set = NIL;

		foreach_ptr(char, key, keys)
			if (spec->set_mask[i] & (1U << foreach_current_index(key)))
				set = lappend(set, key);
		if (es->format == EXPLAIN_FORMAT_TEXT)
		{
			appendStringInfoString(&text, i ? ", (" : "(");
			foreach_ptr(char, key, set)
				appendStringInfo(&text, "%s%s", foreach_current_index(key) ? ", " : "", key);
			appendStringInfoChar(&text, ')');
		}
		else
			ExplainPropertyListNested("Grouping Set", set, es);
	}
	if (es->format == EXPLAIN_FORMAT_TEXT)
		ExplainPropertyText("Grouping Sets", text.data, es);
	else
		ExplainCloseGroup("Grouping Sets", "Grouping Sets", false, es);
}

void
sift_agg_explain_group_keys(CustomScanState *css, List *ancestors, const SiftAggSpec *spec, ExplainState *es)
{
	const List *tlist = ((CustomScan *) css->ss.ps.plan)->custom_scan_tlist;
	List	   *dpcontext = set_deparse_context_plan(es->deparse_cxt, css->ss.ps.plan, ancestors);
	List	   *keys = NIL;

	ExplainPropertyText("Strategy", spec->nkeys == 0 ? "Plain" : "Hashed", es);
	if (spec->affine || list_length(tlist) < spec->nkeys)
		return;
	for (int i = 0; i < spec->nkeys; i++)
	{
		Expr	   *e = ((TargetEntry *) list_nth(tlist, i))->expr;
		const char *name = col_name(sift_agg_spec_part_oid(spec, 0), sift_agg_spec_part_is_table(spec, 0), &spec->key[i]);

		if (key_computed(spec, i) && spec->ext == NULL && !IsA(e, Var) && pull_var_clause((Node *) e, 0) != NIL)
			keys = lappend(keys, computed_key(e, dpcontext));
		else if (name != NULL)
			keys = lappend(keys, (char *) quote_identifier(name));
		else
			return;
	}
	sift_agg_explain_grouping(spec, keys, es);
}

void
sift_agg_explain_sets(const SiftAggSpec *spec, ExplainState *es)
{
	if (es->analyze && sift_agg_spec_fold_set(spec) >= 0)
		ExplainPropertyInteger("Grouping Sets Derived From Finer Groups", NULL, spec->nsets - 1, es);
}

void
sift_agg_explain_rows_counted(const SiftAggSpec *spec, ExplainState *es)
{
	StringInfoData buf;
	const char *name;

	initStringInfo(&buf);
	for (int j = 0; j < spec->naggs; j++)
		if (spec->agg[j].kind == SAGG_COUNT_ROWS && (name = col_name(sift_agg_spec_part_oid(spec, 0), sift_agg_spec_part_is_table(spec, 0), &spec->agg[j].arg)) != NULL)
			appendStringInfo(&buf, "%s%s", buf.len ? ", " : "", name);
	if (buf.len)
		ExplainPropertyText("Distinct Row Key", buf.data, es);
	pfree(buf.data);
}

void
sift_agg_explain_stream_keys(const List *ints, const List *keys, ExplainState *es)
{
	const Oid	relid = (Oid) linitial_int(ints);
	const Oid	heapoid = list_nth_int(ints, 2) ? relid : IndexGetRelation(relid, false);
	List	   *dpcontext = deparse_context_for(get_rel_name(heapoid), heapoid);
	List	   *labels = NIL;

	foreach_ptr(Expr, key, keys)
	{
		Expr	   *e = copyObject(key);

		ChangeVarNodes((Node *) e, list_nth_int(ints, 1), 1, 0);
		labels = lappend(labels, IsA(e, Var) ? deparse_expression((Node *) e, dpcontext, false, false) : computed_key(e, dpcontext));
	}
	ExplainPropertyList("Group Key", labels, es);
}

static bool
collect_aggs(Node *n, List **aggs)
{
	if (n == NULL)
		return false;
	if (IsA(n, Aggref))
	{
		*aggs = lappend(*aggs, n);
		return false;
	}
	return expression_tree_walker(n, collect_aggs, aggs);
}

void
sift_agg_explain_pushed_aggs(CustomScanState *css, List *ancestors, ExplainState *es)
{
	List	   *dpcontext = set_deparse_context_plan(es->deparse_cxt, css->ss.ps.plan, ancestors);
	List	   *aggs = NIL;
	List	   *labels = NIL;

	collect_aggs(sift_vn_rewrite_aggs((Node *) ((CustomScan *) css->ss.ps.plan)->custom_scan_tlist), &aggs);
	foreach_node(Aggref, a, aggs)
	{
		StringInfoData buf;

		initStringInfo(&buf);
		appendStringInfoString(&buf, deparse_expression((Node *) a, dpcontext, true, false));
		sift_agg_cut_desc(&buf, a);
		labels = lappend(labels, buf.data);
	}
	if (labels != NIL)
		ExplainPropertyList("Aggregates", labels, es);
}

typedef struct TopNKey
{
	SiftAggCol	col;
	bool		desc;
	bool		nulls_first;
	Oid			collid;			/* a COLLATE of the sort that is not the key's own; InvalidOid: none */
} TopNKey;

static void
explain_topn(Oid relid, bool is_table, const TopNKey *keys, int nkeys, ExplainState *es)
{
	List	   *labels = NIL;
	for (int i = 0; i < nkeys; i++)
	{
		const char *name = col_name(relid, is_table, &keys[i].col);

		if (name == NULL)
			return;
		labels = lappend(labels, psprintf("%s%s%s%s", quote_identifier(name), OidIsValid(keys[i].collid) ? psprintf(" COLLATE %s", generate_collation_name(keys[i].collid)) : "",
						 keys[i].desc ? " DESC" : "",
						 keys[i].desc == keys[i].nulls_first ? "" : keys[i].nulls_first ? " NULLS FIRST" : " NULLS LAST"));
	}
	ExplainPropertyList("Sort Key", labels, es);
}

void
sift_agg_explain_topn_groups(const SiftAggSpec *spec, ExplainState *es)
{
	TopNKey		keys[SIFT_AGG_MAX_TOPK_ITEMS];

	const int64	k = spec->topk_count == NIL || es->analyze ? spec->topk :
		sift_agg_topn_bound(linitial(spec->topk_count), lsecond(spec->topk_count));

	if (k < 0)
		ExplainPropertyText("Group Bound", "runtime", es);
	else
		ExplainPropertyUInteger("Group Bound", NULL, (uint64) k, es);
	for (int i = 0; i < spec->ntopk; i++)
		if (spec->topk_item[i].pos >= spec->nkeys)
			return;
	if (spec->ntopk == 0)
		return;
	for (int i = 0; i < spec->ntopk; i++)
	{
		const SiftAggCol *k = &spec->key[spec->topk_item[i].pos];
		const Oid	collid = spec->topk_item[i].collid;
		Oid			opfamily,
					opcintype;
		SiftCmpStrategy cmptype;

		get_ordering_op_properties(spec->topk_item[i].sortop, &opfamily, &opcintype, &cmptype);
		keys[i] = (TopNKey) {.col = *k,.desc = cmptype == SIFT_CMP_GT,.nulls_first = spec->topk_item[i].nulls_first,
							 .collid = OidIsValid(collid) && collid != DEFAULT_COLLATION_OID && collid != k->collid ? collid : InvalidOid};
	}
	explain_topn(sift_agg_spec_part_oid(spec, 0), sift_agg_spec_part_is_table(spec, 0), keys, spec->ntopk, es);
}

/*
 * Format 2.0 EXPLAIN (ANALYZE): at most six lines of text, one group of structured properties for each, from the counters of SiftAggExplainStats that a run
 * collects in a struct of its own per worker and merges once at the end. A zero is left out of the text unless the line keeps it or EXPLAIN (VERBOSE); the
 * structured formats print every counter under the property named in the call.
 */
typedef struct XLine
{
	ExplainState *es;
	const char *label;
	StringInfoData buf;
} XLine;

static void
xl_begin(XLine *l, ExplainState *es, const char *label)
{
	l->es = es;
	l->label = label;
	initStringInfo(&l->buf);
	if (es->format != EXPLAIN_FORMAT_TEXT)
		ExplainOpenGroup(label, label, true, es);
}

static void
xl_item(XLine *l, const char *fmt, ...) pg_attribute_printf(2, 3);

static void
xl_item(XLine *l, const char *fmt, ...)
{
	va_list		ap;

	if (l->buf.len > 0)
		appendStringInfoString(&l->buf, ", ");
	va_start(ap, fmt);
	appendStringInfoVA(&l->buf, fmt, ap);
	va_end(ap);
}

static void
xl_int(XLine *l, const char *prop, const char *key, int64 v, bool keep)
{
	if (l->es->format != EXPLAIN_FORMAT_TEXT)
		ExplainPropertyInteger(prop, NULL, v, l->es);
	else if (v != 0 || keep || l->es->verbose)
		xl_item(l, INT64_FORMAT " %s", v, key);
}

static void
xl_pct(XLine *l, const char *prop, const char *key, double pct)
{
	if (l->es->format != EXPLAIN_FORMAT_TEXT)
		ExplainPropertyFloat(prop, "%", pct, 1, l->es);
	else
		xl_item(l, "%.1f%% %s", pct, key);
}

static void
xl_text(XLine *l, const char *prop, const char *key, const char *v)
{
	if (l->es->format != EXPLAIN_FORMAT_TEXT)
		ExplainPropertyText(prop, v, l->es);
	else
		xl_item(l, "%s: %s", key, v);
}

static void
size_text(StringInfo s, int64 bytes)
{
	if (bytes < 1024)
		appendStringInfo(s, INT64_FORMAT " bytes", bytes);
	else if (bytes >= 1024 * 1024)
		appendStringInfo(s, "%.1f MB", (double) bytes / (1024 * 1024));
	else
		appendStringInfo(s, "%.0f kB", (double) bytes / 1024);
}

static void
xl_bytes(XLine *l, const char *prop, const char *key, int64 bytes, bool keep)
{
	StringInfoData t;

	if (l->es->format != EXPLAIN_FORMAT_TEXT)
	{
		ExplainPropertyInteger(prop, "bytes", bytes, l->es);
		return;
	}
	if (bytes == 0 && !keep && !l->es->verbose)
		return;
	initStringInfo(&t);
	size_text(&t, bytes);
	xl_item(l, "%s %s", t.data, key);
	pfree(t.data);
}

static void
xl_end(XLine *l)
{
	if (l->es->format != EXPLAIN_FORMAT_TEXT)
		ExplainCloseGroup(l->label, l->label, true, l->es);
	else if (l->buf.len > 0)
		ExplainPropertyText(l->label, l->buf.data, l->es);
	pfree(l->buf.data);
}

static double
pct_of(uint64 part, uint64 whole)
{
	return whole ? 100.0 * (double) part / (double) whole : 0.0;
}

const char *
sift_agg_explain_parallel_strategy(int strategy)
{
	switch ((SiftAggParStrategy) strategy)
	{
		case SAGG_P_TWO_STAGE:
			return "Partial aggregation and merge";
		case SAGG_P_RADIX_GROUPED:
			return "Repartition groups by hash";
		case SAGG_P_RADIX_UNGROUPED_DIST:
			return "Repartition distinct values by hash";
		case SAGG_P_ROWS:
			return "Local Top-N and merge";
		case SAGG_P_SERIAL:
			return "Serial execution";
	}
	pg_unreachable();
}

static void
explain_vet(ExplainState *es, StringInfo text, uint64 blocks, uint64 dead, const uint64 *why)
{
	static const char *const names[SIFT_VET_NWHY] = {NULL, "not_all_visible_vm", "unsettled_inserts", "vm_fence_failed", "l0_slab", "col_delta"};
	const char *sep = "; ";

	if (es->format != EXPLAIN_FORMAT_TEXT)
	{
		ExplainPropertyUInteger("Heap Blocks Checked", NULL, blocks, es);
		ExplainPropertyUInteger("Heap Rows Dead", NULL, dead, es);
		for (int i = 1; i < SIFT_VET_NWHY; i++)
			ExplainPropertyUInteger(psprintf("Heap Rows Checked For %s", names[i]), NULL, why[i], es);
		return;
	}
	appendStringInfo(text, UINT64_FORMAT " heap blocks, " UINT64_FORMAT " dead", blocks, dead);
	for (int i = 1; i < SIFT_VET_NWHY; i++)
		if (why[i] > 0)
		{
			appendStringInfo(text, "%s%s=" UINT64_FORMAT, sep, names[i], why[i]);
			sep = ", ";
		}
}

void
sift_agg_explain_heap_checks(ExplainState *es, uint64 blocks, uint64 dead, const uint64 *why)
{
	StringInfoData b;

	if (es->format != EXPLAIN_FORMAT_TEXT)
	{
		explain_vet(es, NULL, blocks, dead, why);
		return;
	}
	initStringInfo(&b);
	explain_vet(es, &b, blocks, dead, why);
	ExplainPropertyText("Heap Checks", b.data, es);
	pfree(b.data);
}

static void
vet_detail(XLine *l, const SiftAggExplainStats *st)
{
	if (l->es->format == EXPLAIN_FORMAT_TEXT)
		appendStringInfoString(&l->buf, " (");
	explain_vet(l->es, &l->buf, st->heap_vet_blocks, st->heap_rows_dead, st->heap_vet_why);
	if (l->es->format == EXPLAIN_FORMAT_TEXT)
		appendStringInfoChar(&l->buf, ')');
}

void
sift_agg_explain(ExplainState *es, const SiftAggExplainStats *st, const char *simd, int workers_launched, int workers_planned)
{
	XLine		l;
	const bool	hybrid = st->bm25_hits > 0 || st->hybrid_col_grans > 0,
				scope = st->scope_l2_hits > 0 || st->scope_topk_ring_rows > 0 || st->heap_vet_rows > 0 || st->log_vet_rows > 0 ||
				es->format != EXPLAIN_FORMAT_TEXT;

	ExplainOpenGroup("Sift", "Sift", true, es);
	if (st->parts_scanned + st->parts_pruned_key + st->parts_pruned_time + st->l0_slabs_read > 0)
	{
		xl_begin(&l, es, "Storage Parts");
		xl_int(&l, "Scanned", "scanned", st->parts_scanned, true);
		xl_int(&l, "Pruned By Key", "pruned by key", st->parts_pruned_key, true);
		xl_int(&l, "Pruned By Time", "pruned by time", st->parts_pruned_time, true);
		xl_int(&l, "Write Buffer Slabs Read", (st->l0_slabs_read == 1 ? "write buffer slab read" : "write buffer slabs read"), st->l0_slabs_read, false);
		xl_end(&l);
	}
	if (st->coverage.direct || st->coverage.granules || st->coverage.residual || st->coverage.reason[0] ||
		st->coverage.inserts || OidIsValid(st->planned_preagg_oid) || OidIsValid(st->actual_preagg_oid))
	{
		const SiftDeltaStats *c = &st->coverage;

		xl_begin(&l, es, "Derived Coverage");
		if ((OidIsValid(st->planned_preagg_oid) || OidIsValid(st->actual_preagg_oid)) &&
			(sift_explain_wanted(es) || es->format != EXPLAIN_FORMAT_TEXT))
		{
			char	   *pname = OidIsValid(st->planned_preagg_oid) ? get_rel_name(st->planned_preagg_oid) : NULL;
			const Oid	aoid = st->derived_preagg_used ? (OidIsValid(st->actual_preagg_oid) ? st->actual_preagg_oid : st->planned_preagg_oid) : InvalidOid;
			char	   *aname = OidIsValid(aoid) ? get_rel_name(aoid) : NULL;

			xl_text(&l, "Planned Source", "planned source", pname != NULL ? pname : "base");
			xl_text(&l, "Actual Source", "actual source", aname != NULL ? aname : "base");
			if (st->actual_preagg_cube_set)
				xl_int(&l, "Cube", "cube", (uint64) st->actual_preagg_cube, true);
		}
		xl_int(&l, "Direct Granules", "direct granules", c->direct, true);
		xl_int(&l, "Corrected Parts", "corrected parts", c->parts, false);
		xl_int(&l, "Corrected Granules", "corrected granules", c->granules, false);
		if (c->residual > 0 || sift_explain_wanted(es))
			xl_int(&l, "Residual Granules", "residual granules", c->residual, false);
		xl_int(&l, "Column Delta Rows", "column delta rows", c->updates, false);
		xl_int(&l, "Unrelated Updates Ignored", "unrelated updates ignored", c->ignored, false);
		xl_int(&l, "Deleted Rows Subtracted", "deleted rows subtracted", c->deletes, false);
		xl_int(&l, "Inserted Rows Scanned", "inserted rows scanned", c->inserts, false);
		xl_int(&l, "Overlay Peak Bytes", "overlay peak bytes", c->peak, false);
		if (c->reason[0])
			xl_text(&l, "Fallback Reason", "fallback reason", c->reason);
		xl_end(&l);
	}
	if (st->global_rollups_used > 0)
	{
		xl_begin(&l, es, "Preaggregate Rollups");
		xl_int(&l, "Global Rollups Used", "global rollups used", st->global_rollups_used, false);
		xl_int(&l, "Unmerged Delta Parts", "unmerged delta parts", st->unmerged_delta_parts, false);
		xl_end(&l);
	}
	{
		const uint64 grans_considered = st->grans_scanned + st->grans_preagg +
			st->grans_pruned_zone + st->grans_pruned_bloom + st->grans_pruned_skip +
			st->grans_pruned_search + st->grans_pruned_dict + st->grans_pruned_tid + st->grans_pruned_router;

		if (grans_considered > 0)
		{
			xl_begin(&l, es, "Granules");
			if (sift_explain_wanted(es))
				xl_int(&l, "Considered", "considered", grans_considered, true);
			xl_int(&l, "Scanned", "scanned", st->grans_scanned, true);
			if (es->verbose)
			{
				xl_int(&l, "Folded By Threads", "folded by threads", st->grans_threaded, false);
				xl_int(&l, "Replayed After Threading", "replayed after threading", st->grans_replayed, false);
			}
			{
				const struct { const char *key; const char *label; uint64 val; bool always; bool gated; } items[] = {
					{"Pruned By Zone Map", "pruned by zone map", st->grans_pruned_zone, true, false},
					{"Pruned By Bloom Filter", "pruned by bloom filter", st->grans_pruned_bloom, false, true},
					{"Pruned By Skip Index", "pruned by skip index", st->grans_pruned_skip, true, false},
					{"Pruned By Search", "pruned by search", st->grans_pruned_search, false, false},
					{"Reread From Heap", "reread from heap", st->grans_reread, false, false},
					{"Pruned By Dictionary", "pruned by dictionary", st->grans_pruned_dict, false, false},
					{"Pruned By TID Range", "pruned by tid range", st->grans_pruned_tid, false, true},
					{"Pruned By Scope Router", "pruned by scope router", st->grans_pruned_router, false, true},
					{"Answered From Stored Aggregates", "answered from stored aggregates", st->grans_preagg, false, false},
					{"Corrected For Dead Rows", "corrected for dead rows", st->grans_preagg_delta, false, false},
				};

				for (int i = 0; i < (int) lengthof(items); i++)
					if (!items[i].gated || items[i].val > 0 || sift_explain_wanted(es))
						xl_int(&l, items[i].key, items[i].label, items[i].val, items[i].always);
			}
			if (st->grans_preagg_super + st->grans_preagg_net + st->grans_except_read > 0)
			{
				xl_int(&l, "Answered From Stored Groups", "answered from stored groups", st->grans_preagg_super, false);
				xl_int(&l, "Answered After Subtracting Exceptions", "answered after subtracting exceptions", st->grans_preagg_net, false);
				xl_int(&l, "Exceptions Read", "exceptions read", st->grans_except_read, false);
			}
			if (es->format != EXPLAIN_FORMAT_TEXT)
				ExplainPropertyUInteger("Pushed Source Filters", NULL, st->src_filters, es);
			else if (st->src_filters > 0)
				xl_item(&l, UINT64_FORMAT " pushed source filters", st->src_filters);
			if (st->point_rows > 0 && es->format != EXPLAIN_FORMAT_TEXT)
				ExplainPropertyUInteger("Rows From Point Lookups", NULL, st->point_rows, es);
			else if (st->point_rows > 0)
				xl_item(&l, UINT64_FORMAT " rows from point lookups", st->point_rows);
			xl_end(&l);
		}
	}
	if (st->sip_probes > 0)
	{
		xl_begin(&l, es, "Join Key Filter");
		xl_bytes(&l, "Filter Size", "filter size", st->sip_bytes, true);
		xl_pct(&l, "Pass Rate", "pass rate", pct_of(st->sip_passed, st->sip_probes));
		if (es->format == EXPLAIN_FORMAT_TEXT)
			xl_item(&l, UINT64_FORMAT " of " UINT64_FORMAT " rows passed", st->sip_passed, st->sip_probes);
		else
		{
			ExplainPropertyUInteger("Rows Passed", NULL, st->sip_passed, es);
			ExplainPropertyUInteger("Rows Tested", NULL, st->sip_probes, es);
		}
		xl_int(&l, "Granules Pruned", "granules pruned", st->sip_grans_pruned, true);
		xl_end(&l);
	}
	if (hybrid)
	{
		xl_begin(&l, es, "Search and Columnar Work");
		xl_int(&l, "BM25 Matches", "BM25 matches", st->bm25_hits, true);
		xl_int(&l, "Columnar Granules", "columnar granules", st->hybrid_col_grans, true);
		xl_end(&l);
	}
	if (scope)
	{
		xl_begin(&l, es, "Scope Work");
		xl_int(&l, "Stored Summary Hits", (st->scope_l2_hits == 1 ? "stored summary hit" : "stored summary hits"), st->scope_l2_hits, true);
		xl_int(&l, "Rows From Stored Top-N", "rows from stored Top-N", st->scope_topk_ring_rows, true);
		xl_int(&l, "Top-N Rows Spilled", "Top-N rows spilled", st->scope_topk_spill_rows, true);
		if (st->log_vet_rows > 0)
			xl_int(&l, "Rows Checked Against Log", "rows checked against log", st->log_vet_rows, false);
		xl_int(&l, "Rows Checked Against Heap", "rows checked against heap", st->heap_vet_rows, true);
		if (st->heap_vet_rows > 0 && sift_explain_wanted(es))
			vet_detail(&l, st);
		xl_end(&l);
	}
	xl_begin(&l, es, "Execution");
	xl_text(&l, "SIMD", "SIMD", simd);
	if (workers_planned > 0 && es->format != EXPLAIN_FORMAT_TEXT)
	{
		ExplainPropertyInteger("Workers Launched", NULL, workers_launched, es);
		ExplainPropertyInteger("Workers Planned", NULL, workers_planned, es);
	}
	else if (workers_planned > 0)
		xl_item(&l, "%d of %d workers launched", workers_launched, workers_planned);
	if (st->cfilt_grans_total > 0)
	{
		xl_pct(&l, "Compressed Filter Hit Rate", "compressed filter hit rate", pct_of(st->cfilt_grans_hit, st->cfilt_grans_total));
		if (es->verbose && es->format == EXPLAIN_FORMAT_TEXT)
		{
			XLine		b;
			const struct
			{
				const char *key;
				uint64		n;
			}			enc[] = {{"dict", st->cfilt_dict}, {"rle", st->cfilt_rle}, {"forbit", st->cfilt_forbit},
								 {"delta", st->cfilt_delta}, {"fsst", st->cfilt_fsst}, {"alp", st->cfilt_alp}};

			b.es = es;
			initStringInfo(&b.buf);
			for (int i = 0; i < lengthof(enc); i++)
				if (enc[i].n > 0)
					xl_item(&b, "%s=" UINT64_FORMAT, enc[i].key, enc[i].n);
			if (b.buf.len > 0)
				xl_item(&l, "(%s)", b.buf.data);
			pfree(b.buf.data);
		}
		else if (es->verbose)
		{
			ExplainPropertyUInteger("Compressed Filter Dictionary Granules", NULL, st->cfilt_dict, es);
			ExplainPropertyUInteger("Compressed Filter RLE Granules", NULL, st->cfilt_rle, es);
			ExplainPropertyUInteger("Compressed Filter FORBIT Granules", NULL, st->cfilt_forbit, es);
			ExplainPropertyUInteger("Compressed Filter Delta Granules", NULL, st->cfilt_delta, es);
			ExplainPropertyUInteger("Compressed Filter FSST Granules", NULL, st->cfilt_fsst, es);
			ExplainPropertyUInteger("Compressed Filter ALP Granules", NULL, st->cfilt_alp, es);
		}
	}
	xl_bytes(&l, "Bytes Saved By Deferred Decoding", "saved by deferred decoding", st->late_mat_saved_bytes, false);
	xl_int(&l, "Deferred Decoding Early Exits", "deferred decoding early exits", st->late_mat_early_exits, false);
	xl_int(&l, "Sparse Decodes", "sparse decodes", st->sparse_decodes, false);
	xl_int(&l, "Filter Reorders", "filter reorders", st->adapt_reorders, false);
	if (es->verbose && st->group_mode)
		xl_text(&l, "Grouping Method", "grouping method", st->group_mode);
	xl_end(&l);
	if (st->par_ran && st->par_strategy != NULL)
	{
		xl_begin(&l, es, "Parallel Work");
		xl_text(&l, "Strategy", "strategy", st->par_strategy);
		xl_int(&l, "Work Batches Stolen", "work batches stolen", st->par_morsels_stolen, true);
		xl_int(&l, "Hash Partitions", "hash partitions", st->par_radix_parts, st->par_radix_parts > 0 || st->par_escalated);
		xl_int(&l, "Partial Records Merged", "partial records merged", st->par_partial_recs, true);
		xl_bytes(&l, "Partial Merge Bytes", "partial merge size", st->par_partial_bytes, true);
		xl_end(&l);
	}
	xl_begin(&l, es, "I/O and Memory");
	if (es->format == EXPLAIN_FORMAT_TEXT)
	{
		StringInfoData t;

		initStringInfo(&t);
		xl_item(&l, UINT64_FORMAT " async read %s (" UINT64_FORMAT " %s)", st->aio_batches,
				st->aio_batches == 1 ? "batch" : "batches", st->aio_blocks, st->aio_blocks == 1 ? "block" : "blocks");
		size_text(&t, st->peak_mem_bytes);
		appendStringInfoString(&t, " of ");
		size_text(&t, st->budget_mem_bytes);
		xl_item(&l, "peak %s", t.data);
		if (st->spill_count > 0 || es->verbose)
		{
			resetStringInfo(&t);
			size_text(&t, st->spill_bytes);
			xl_item(&l, UINT64_FORMAT " %s (%s)", st->spill_count, st->spill_count == 1 ? "spill" : "spills", t.data);
			if (st->spill_partitions > 0)
				xl_item(&l, UINT64_FORMAT " %s", st->spill_partitions, st->spill_partitions == 1 ? "partition" : "partitions");
		}
		pfree(t.data);
	}
	else
	{
		if (st->window_granules > 0)
		{
			ExplainPropertyUInteger("Windowed Granules", NULL, st->window_granules, es);
			ExplainPropertyUInteger("Windowed Parts", NULL, st->window_parts, es);
			ExplainPropertyUInteger("Granule Read Batches", NULL, st->window_batches, es);
		}
		ExplainPropertyUInteger("Async Read Batches", NULL, st->aio_batches, es);
		ExplainPropertyUInteger("Async Read Blocks", NULL, st->aio_blocks, es);
		ExplainPropertyUInteger("Peak Memory", "bytes", st->peak_mem_bytes, es);
		ExplainPropertyUInteger("Memory Budget", "bytes", st->budget_mem_bytes, es);
		ExplainPropertyUInteger("Spill Count", NULL, st->spill_count, es);
		ExplainPropertyUInteger("Spill Bytes", "bytes", st->spill_bytes, es);
		if (st->spill_partitions > 0)
			ExplainPropertyUInteger("Spill Partitions", NULL, st->spill_partitions, es);
	}
	xl_end(&l);
	{
		static const char *const comp_keys[SIFT_AMEM_COUNT] = {"Groups Peak", "Distinct Peak", "Dimensions Peak", "Decode Peak", "Expr Cache Peak", "Spill Staging Peak"};
		static const char *const comp_labels[SIFT_AMEM_COUNT] = {"groups", "distinct", "dims", "decode", "expr", "spill"};
		uint64		any_comp = 0;

		for (int i = 0; i < SIFT_AMEM_COUNT; i++)
			any_comp |= st->mem_comp_peak[i];
		if (any_comp > 0 && (es->format != EXPLAIN_FORMAT_TEXT || es->verbose || sift_explain_wanted(es)))
		{
			xl_begin(&l, es, "Memory Components");
			for (int i = 0; i < SIFT_AMEM_COUNT; i++)
				if (st->mem_comp_peak[i] > 0)
					xl_bytes(&l, comp_keys[i], comp_labels[i], (int64) st->mem_comp_peak[i], true);
			xl_end(&l);
		}
	}
	if (sift_explain_wanted(es) || (es->format != EXPLAIN_FORMAT_TEXT && es->verbose))
	{
		xl_begin(&l, es, "Decode Bytes");
		xl_bytes(&l, "Compressed Bytes", "compressed", (int64) st->bytes_compressed, true);
		xl_bytes(&l, "Decoded Bytes", "decoded", (int64) st->bytes_decoded, true);
		xl_end(&l);
	}
	if (sift_explain_wanted(es))
	{
		static const char *const cls_names[SIFT_CACHE_CLS_COUNT] = {"Plan", "Pin", "Zone", "Dict"};
		static const char *const hit_props[SIFT_CACHE_CLS_COUNT] = {"Plan Hits", "Pin Hits", "Zone Hits", "Dict Hits"};
		static const char *const miss_props[SIFT_CACHE_CLS_COUNT] = {"Plan Misses", "Pin Misses", "Zone Misses", "Dict Misses"};

		xl_begin(&l, es, "Cache Hits");
		for (int i = 0; i < SIFT_CACHE_CLS_COUNT; i++)
		{
			if (es->format != EXPLAIN_FORMAT_TEXT)
			{
				ExplainPropertyUInteger(hit_props[i], NULL, st->cache.hits[i], es);
				ExplainPropertyUInteger(miss_props[i], NULL, st->cache.misses[i], es);
			}
			else
				xl_item(&l, "%s=" UINT64_FORMAT "/" UINT64_FORMAT, cls_names[i], st->cache.hits[i], st->cache.misses[i]);
		}
		xl_end(&l);
	}
	if (st->fallback_reason)
		ExplainPropertyText("Execution Fallback", st->fallback_reason, es);
	if (es->verbose && st->dict_shared_hits + st->dict_shared_misses > 0)
	{
		xl_begin(&l, es, "Shared Dictionary Cache");
		xl_int(&l, "Hits", "hits", st->dict_shared_hits, true);
		xl_int(&l, "Misses", "misses", st->dict_shared_misses, true);
		xl_end(&l);
	}
	if (es->verbose && (st->dict_mat_elems > 0 || st->xtest_elems_tested > 0 || st->dim_probes > 0))
	{
		xl_begin(&l, es, "Unnest Work");
		xl_int(&l, "Dict Materialized Elements", "dict materialized elements", st->dict_mat_elems, false);
		xl_int(&l, "Element Test Elements", "element test elements", st->xtest_elems_tested, false);
		xl_int(&l, "Dimension Probes", "dimension probes", st->dim_probes, false);
		xl_end(&l);
	}
	ExplainCloseGroup("Sift", "Sift", true, es);
}
