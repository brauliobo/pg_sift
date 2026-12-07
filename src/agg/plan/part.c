/*
 * agg/plan/part.c - Sift Aggregate over a partitioned table: the partitions the planner left after pruning are each a sift_table of Format 2.0 or have a sift_col index of format major 2, and
 * the aggregate reads them one after the other into one set of groups, where an Append over one aggregate for each partition would hash every group once for each. The statement is compiled
 * against a source of the first live partition, with the columns of an index named by the attributes of the parent, and again against a source of every other: the path is made when each
 * has one that compiles to the very same plan, so that the plan names a column of the source and not of a partition. What the statement is compiled as is the caller's (SiftAggCompileFn):
 * the groups of an aggregate, the best rows, or either of those over the join of a partitioned fact to its dimensions.
 * check-memory: allow-allocs every array here follows the live partitions of one statement
 */
#include "postgres.h"

#include <math.h>

#include "access/genam.h"
#include "common/hashfn.h"
#include "lib/stringinfo.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"

#include "agg/safety.h"
#include "agg/node_hash.h"
#include "agg/plan/int.h"
#include "agg/plan/join.h"
#include "agg/plan/part.h"
#include "agg/plan/rows.h"
#include "agg/part_prune.h"
#include "agg/cost/card.h"
#include "agg/cost/cost.h"
#include "agg/cost/model.h"
#include "agg/fuse/keys.h"
#include "agg/scope/route.h"
#include "agg/source_rel.h"
#include "agg/vexpr.h"
#include "col/api/rel.h"
#include "core/memtrack.h"

/* The attribute of the parent of app that the Var of the child's attribute stands for, 0 for a column of the child that is none of the parent's (a dropped one) */
static AttrNumber
parent_attno_of(const AppendRelInfo *app, AttrNumber leaf_attno)
{
	int			attno = 0;

	foreach_ptr(Node, v, app->translated_vars)
	{
		attno++;
		if (v != NULL && IsA(v, Var) && ((Var *) v)->varattno == leaf_attno)
			return (AttrNumber) attno;
	}
	return InvalidAttrNumber;
}

/* The attribute of the top partitioned table for an attribute of one of its partitions, 0 for a column that is none of the table's */
AttrNumber
sift_agg_top_attno_of(PlannerInfo *root, const RelOptInfo *leaf, Index top, AttrNumber attno)
{
	const AppendRelInfo *app = root->append_rel_array[leaf->relid];

	attno = parent_attno_of(app, attno);
	return attno == InvalidAttrNumber || app->parent_relid == top ? attno : sift_agg_top_attno_of(root, find_base_rel(root, app->parent_relid), top, attno);
}

/* The attribute of a partition for an attribute of the top partitioned table, 0 for a dropped column of the table */
AttrNumber
sift_agg_leaf_attno_of(PlannerInfo *root, const RelOptInfo *leaf, Index top, AttrNumber attno)
{
	const AppendRelInfo *app = root->append_rel_array[leaf->relid];
	const Var  *v;

	if (app->parent_relid != top)
		attno = sift_agg_leaf_attno_of(root, find_base_rel(root, app->parent_relid), top, attno);
	v = attno == InvalidAttrNumber ? NULL : list_nth_node(Var, app->translated_vars, attno - 1);
	return v == NULL ? InvalidAttrNumber : v->varattno;
}

typedef struct ToTop
{
	PlannerInfo *root;
	const RelOptInfo *leaf;
	Index		top;
	bool		ok;
} ToTop;

/* a Var of the leaf as the Var of the top table's attribute; ok turns false for a column the table does not have */
static Node *
var_to_top(Node *n, ToTop *t)
{
	if (n != NULL && IsA(n, Var) && ((Var *) n)->varno == (int) t->leaf->relid && ((Var *) n)->varlevelsup == 0)
	{
		Var		   *v = (Var *) copyObject(n);

		v->varno = v->varnosyn = t->top;
		v->varattno = v->varattnosyn = sift_agg_top_attno_of(t->root, t->leaf, t->top, v->varattno);
		t->ok &= v->varattno != InvalidAttrNumber;
		return (Node *) v;
	}
	return expression_tree_mutator(n, var_to_top, t);
}

/* The index of a leaf as an index of the top table, its keys and predicate the attributes of the table; NULL when either reads a column that is not one of the table's */
IndexOptInfo *
sift_agg_index_as_parent(PlannerInfo *root, const RelOptInfo *leaf, Index top, const IndexOptInfo *ix)
{
	IndexOptInfo *as_parent = palloc(sizeof(IndexOptInfo));
	ToTop		t = {root, leaf, top, true};

	*as_parent = *ix;
	as_parent->indpred = (List *) var_to_top((Node *) ix->indpred, &t);
	if (t.ok && ix->indexprs != NIL)
		as_parent->indexprs = (List *) var_to_top((Node *) ix->indexprs, &t);
	if (!t.ok)
		return NULL;
	as_parent->indexkeys = palloc(sizeof(int) * ix->ncolumns);
	for (int i = 0; i < ix->ncolumns; i++)
	{
		as_parent->indexkeys[i] = sift_agg_top_attno_of(root, leaf, top, ix->indexkeys[i]);
		if (as_parent->indexkeys[i] == InvalidAttrNumber && ix->indexkeys[i] != InvalidAttrNumber)
			return NULL;
	}
	return as_parent;
}

/* A sift_table names the columns of a leaf by its own attributes: the attribute of the leaf for each of the top table's, NULL when they are the same at every level up to it */
const AttrNumber *
sift_agg_table_attnos(PlannerInfo *root, const RelOptInfo *leaf, const RelOptInfo *top)
{
	AttrNumber *att = palloc(Max(top->max_attr, 1) * sizeof(AttrNumber));
	bool		same = true;

	for (AttrNumber a = 1; a <= top->max_attr; a++)
	{
		att[a - 1] = sift_agg_leaf_attno_of(root, leaf, top->relid, a);
		same &= att[a - 1] == a;
	}
	return same ? NULL : att;
}

typedef struct LeafSources
{
	SiftAggRelSource *src;
	int			n;
} LeafSources;

/* What the plan of the parent can read of a leaf: its sift_table, by the attributes of the parent, and its indexes with their keys the attributes of the parent */
static LeafSources
leaf_sources(PlannerInfo *root, RelOptInfo *leaf, const RelOptInfo *top)
{
	LeafSources ls = {.src = sift_agg_rel_sources_alloc(root, leaf, &ls.n)};
	int			kept = 0;

	for (int i = 0; i < ls.n; i++)
	{
		SiftAggRelSource *s = &ls.src[i];

		if (s->is_table)
			s->part_att = sift_agg_table_attnos(root, leaf, top);
		else if (!sift_agg_index_usable(s->ix) || (s->ix = sift_agg_index_as_parent(root, leaf, top->relid, s->ix)) == NULL)
			continue;
		ls.src[kept++] = *s;
	}
	ls.n = kept;
	return ls;
}

/* The live partitions of the parent that this plan can read, those of its sub-partitioned partitions too: plain tables, no row security; NIL for any other partition */
static bool
add_leaves(PlannerInfo *root, const RelOptInfo *parent, List **leaves)
{
	int			i = -1;

	if (parent->part_rels == NULL)
		return false;
	while ((i = bms_next_member(parent->live_parts, i)) >= 0)
	{
		RelOptInfo *leaf = parent->part_rels[i];
		RangeTblEntry *rte;

		if (leaf == NULL || IS_DUMMY_REL(leaf))
			continue;
		rte = planner_rt_fetch(leaf->relid, root);
		if (agg_rte_has_rls(root, rte) || root->append_rel_array[leaf->relid]->parent_relid != parent->relid)
			return false;
		if (rte->relkind == RELKIND_PARTITIONED_TABLE && rte->inh)
		{
			if (!add_leaves(root, leaf, leaves))
				return false;
		}
		else if (rte->relkind == RELKIND_RELATION && !rte->inh)
			*leaves = lappend(*leaves, leaf);
		else
			return false;
	}
	return true;
}

List *
sift_agg_live_leaves(PlannerInfo *root, const RelOptInfo *parent)
{
	List	   *leaves = NIL;

	return add_leaves(root, parent, &leaves) ? leaves : NIL;
}

typedef struct PartStmt
{
	GroupPathExtraData *extra;
	List	   *group_exprs;
	uint32		topk;			/* ORDER BY .. LIMIT of the rows when above 0, else the groups */
} PartStmt;

static bool
part_compile(AggPlan *p, const void *arg)
{
	const PartStmt *stmt = arg;

	return stmt->topk > 0 ? sift_agg_rows_compile(p, stmt->topk) : sift_agg_compile_on(p, stmt->extra, stmt->group_exprs);
}

/* The attribute of each partition for each attribute of the parent: the partitions number their columns as they were made, the plan names those of the parent */
static void
leaf_attnos(PlannerInfo *root, AggPlan *first, const RelOptInfo *parent, List *leaves)
{
	int			at = 0;

	first->spec.part_ncols = parent->max_attr;
	first->spec.part_attno = palloc(sizeof(AttrNumber) * first->spec.part_ncols * list_length(leaves));
	foreach_ptr(RelOptInfo, leaf, leaves)
		for (AttrNumber attno = 1; attno <= parent->max_attr; attno++)
			first->spec.part_attno[at++] = sift_agg_leaf_attno_of(root, leaf, parent->relid, attno);
}

typedef struct PartPlan
{
	PlannerInfo *root;
	RelOptInfo *parent;
	RelOptInfo *out;
	SiftAggCompileFn compile;
	const void *stmt;
	List	   *leaves;
	bool		pg_derive;		/* the keys and arguments PostgreSQL's evaluator computes are not computed natively by the partitions that could (AggPlan.pg_derive) */
	MemoryContext attempt;		/* the plan of a template: kept when every leaf compiles like it, reset for the next template */
	MemoryContext signatures;
	HTAB	   *compiled;
	MemoryContext scratch;		/* the plan of one source of one leaf, reset after it is compared */
	int			miss;			/* the leaf the last template failed on: the next one tries it first */
} PartPlan;

typedef struct PartSignature
{
	struct PartSignature *next;
	int			len;
	bool		alike;
	List	   *indexprs;
	List	   *indpred;
	char		data[FLEXIBLE_ARRAY_MEMBER];
} PartSignature;

typedef struct PartSignatureGroup
{
	uint64		hash;
	PartSignature *entries;
} PartSignatureGroup;

static void
sig_append_str(StringInfo sig, const char *s)
{
	const int32 len = s != NULL ? (int32) strlen(s) : -1;

	appendBinaryStringInfo(sig, (const char *) &len, sizeof(len));
	if (len > 0)
		appendBinaryStringInfo(sig, s, len);
}

static void
sig_append_jsonb(const AggPlan *p, const SiftColSchema *schema, StringInfo sig)
{
	const uint8 has_first = p->sch.att_first != NULL;
	const uint8 has_nleaves = p->sch.att_nleaves != NULL;
	const uint8 has_kinds = p->sch.leaf_kinds != NULL;
	const uint8 has_hints = p->sch.leaf_hints != NULL;
	const uint8 has_leaves = p->leaves.schema != NULL;

	appendBinaryStringInfo(sig, (const char *) &p->sch.has_jsonb, sizeof(p->sch.has_jsonb));
	appendBinaryStringInfo(sig, (const char *) &p->sch.natts, sizeof(p->sch.natts));
	appendBinaryStringInfo(sig, (const char *) &has_first, sizeof(has_first));
	if (has_first && p->sch.natts > 0)
		appendBinaryStringInfo(sig, (const char *) p->sch.att_first, (p->sch.natts + 1) * sizeof(int));
	appendBinaryStringInfo(sig, (const char *) &has_nleaves, sizeof(has_nleaves));
	if (has_nleaves && p->sch.natts > 0)
		appendBinaryStringInfo(sig, (const char *) p->sch.att_nleaves, (p->sch.natts + 1) * sizeof(int));
	appendBinaryStringInfo(sig, (const char *) &has_kinds, sizeof(has_kinds));
	if (has_kinds)
		appendBinaryStringInfo(sig, (const char *) p->sch.leaf_kinds, schema->ncols * sizeof(SiftCellKind));
	appendBinaryStringInfo(sig, (const char *) &has_hints, sizeof(has_hints));
	if (has_hints)
		appendBinaryStringInfo(sig, (const char *) p->sch.leaf_hints, schema->ncols * sizeof(uint8));
	appendBinaryStringInfo(sig, (const char *) &has_leaves, sizeof(has_leaves));
	if (has_leaves)
	{
		const int	n = p->colrel != NULL ? p->colrel->natts : p->sch.natts;

		appendBinaryStringInfo(sig, (const char *) &n, sizeof(n));
		if (n > 0 && p->leaves.first != NULL && p->leaves.nleaves != NULL && p->leaves.json != NULL)
		{
			appendBinaryStringInfo(sig, (const char *) (p->leaves.first + 1), n * sizeof(int));
			appendBinaryStringInfo(sig, (const char *) (p->leaves.nleaves + 1), n * sizeof(int));
			appendBinaryStringInfo(sig, (const char *) (p->leaves.json + 1), n * sizeof(bool));
		}
	}
	for (int i = 0; i < schema->ncols; i++)
		sig_append_str(sig, schema->cols[i].name);
}

static void
sig_append_scope(const AggPlan *p, Relation rel, StringInfo sig)
{
	const SiftScopeOps *scope = p->ops != NULL ? p->ops->scope : NULL;
	const uint8 has_scope = scope != NULL;
	const uint8 readable = has_scope && scope->readable(rel);
	const int	nscopes = readable ? scope->nscopes(rel) : 0;

	appendBinaryStringInfo(sig, (const char *) &has_scope, sizeof(has_scope));
	appendBinaryStringInfo(sig, (const char *) &readable, sizeof(readable));
	appendBinaryStringInfo(sig, (const char *) &nscopes, sizeof(nscopes));
	for (int ord = 0; ord < nscopes; ord++)
	{
		SiftScopeLayout lay = {0};
		const uint8 has_lay = scope->layout(rel, ord, &lay);

		appendBinaryStringInfo(sig, (const char *) &has_lay, sizeof(has_lay));
		if (!has_lay)
			continue;
		appendBinaryStringInfo(sig, (const char *) &lay.member_col, sizeof(lay.member_col));
		appendBinaryStringInfo(sig, (const char *) &lay.time_col, sizeof(lay.time_col));
		appendBinaryStringInfo(sig, (const char *) &lay.nmeas, sizeof(lay.nmeas));
		appendBinaryStringInfo(sig, (const char *) &lay.bin_meas, sizeof(lay.bin_meas));
		for (int m = 0; m < lay.nmeas; m++)
		{
			appendBinaryStringInfo(sig, (const char *) &lay.meas_col[m], sizeof(lay.meas_col[m]));
			appendBinaryStringInfo(sig, (const char *) &lay.meas_path[m], sizeof(lay.meas_path[m]));
			appendBinaryStringInfo(sig, (const char *) &lay.meas_scale[m], sizeof(lay.meas_scale[m]));
			appendBinaryStringInfo(sig, (const char *) lay.bin_cut[m], sizeof(lay.bin_cut[m]));
			sig_append_str(sig, lay.meas_key[m]);
		}
		appendBinaryStringInfo(sig, (const char *) &lay.ndims, sizeof(lay.ndims));
		for (int d = 0; d < lay.ndims; d++)
		{
			const SiftScopeLayoutDim *dm = &lay.dims[d];

			appendBinaryStringInfo(sig, (const char *) &dm->col, sizeof(dm->col));
			appendBinaryStringInfo(sig, (const char *) &dm->path, sizeof(dm->path));
			appendBinaryStringInfo(sig, (const char *) &dm->kind, sizeof(dm->kind));
			appendBinaryStringInfo(sig, (const char *) &dm->nflags, sizeof(dm->nflags));
			for (uint8 f = 0; f < dm->nflags; f++)
				sig_append_str(sig, dm->flags[f]);
		}
		appendBinaryStringInfo(sig, (const char *) &lay.nrollups, sizeof(lay.nrollups));
		for (int r = 0; r < lay.nrollups; r++)
		{
			appendBinaryStringInfo(sig, (const char *) &lay.rollups[r].nd, sizeof(lay.rollups[r].nd));
			appendBinaryStringInfo(sig, (const char *) lay.rollups[r].dim, lay.rollups[r].nd);
		}
	}
}

static void
source_signature(const AggPlan *p, Relation rel, StringInfo sig)
{
	const IndexOptInfo *ix = p->index;
	const SiftColSchema *schema = p->sch.leaves;
	const TupleDesc desc = RelationGetDescr(rel);

	if (schema == NULL || schema->connected ||
		(p->is_table && desc->constr != NULL && desc->constr->has_generated_stored))
		return;
	initStringInfo(sig);
	appendBinaryStringInfo(sig, (const char *) &p->ops, sizeof(p->ops));
	appendBinaryStringInfo(sig, (const char *) &p->is_table, sizeof(p->is_table));
	appendBinaryStringInfo(sig, (const char *) &desc->natts, sizeof(desc->natts));
	if (ix != NULL)
	{
		const uint64 expr_h = sift_list_hash(ix->indexprs);
		const uint64 pred_h = sift_list_hash(ix->indpred);

		appendBinaryStringInfo(sig, (const char *) &ix->ncolumns, sizeof(ix->ncolumns));
		appendBinaryStringInfo(sig, (const char *) &ix->nkeycolumns, sizeof(ix->nkeycolumns));
		appendBinaryStringInfo(sig, (const char *) &ix->predOK, sizeof(ix->predOK));
		appendBinaryStringInfo(sig, (const char *) ix->indexkeys, ix->ncolumns * sizeof(int));
		appendBinaryStringInfo(sig, (const char *) ix->opfamily, ix->nkeycolumns * sizeof(Oid));
		appendBinaryStringInfo(sig, (const char *) ix->opcintype, ix->nkeycolumns * sizeof(Oid));
		appendBinaryStringInfo(sig, (const char *) ix->indexcollations, ix->nkeycolumns * sizeof(Oid));
		appendBinaryStringInfo(sig, (const char *) &expr_h, sizeof(expr_h));
		appendBinaryStringInfo(sig, (const char *) &pred_h, sizeof(pred_h));
	}
	else
	{
		const uint16 nmap = p->tab_att != NULL ? p->sch.natts : 0;

		appendBinaryStringInfo(sig, (const char *) &nmap, sizeof(nmap));
		if (nmap != 0)
			appendBinaryStringInfo(sig, (const char *) p->tab_att, nmap * sizeof(AttrNumber));
		appendBinaryStringInfo(sig, (const char *) (p->sch.att_opfamily + 1), p->sch.natts * sizeof(Oid));
	}
	for (int i = 0; i < desc->natts; i++)
	{
		const Form_pg_attribute attr = TupleDescAttr(desc, i);

		appendBinaryStringInfo(sig, (const char *) &attr->atttypid, sizeof(Oid));
		appendBinaryStringInfo(sig, (const char *) &attr->atttypmod, sizeof(int32));
	}
	sift_cschema_serialize(schema, sig);
	sig_append_jsonb(p, schema, sig);
	sig_append_scope(p, rel, sig);
	if (rel->rd_options != NULL)
		appendBinaryStringInfo(sig, (const char *) rel->rd_options, VARSIZE_ANY(rel->rd_options));
}

static PartSignature *
signature_entry(const PartPlan *pp, const StringInfoData *sig, const IndexOptInfo *ix, bool *found)
{
	PartSignatureGroup *group;
	PartSignature *entry;
	List	   *indexprs = ix != NULL ? ix->indexprs : NIL;
	List	   *indpred = ix != NULL ? ix->indpred : NIL;
	uint64		hash;

	*found = false;
	if (sig->len == 0)
		return NULL;
	hash = hash_bytes_extended((const unsigned char *) sig->data, sig->len, 0);
	group = hash_search(pp->compiled, &hash, HASH_ENTER, found);
	if (!*found)
		group->entries = NULL;
	for (entry = group->entries; entry != NULL; entry = entry->next)
		if (entry->len == sig->len && memcmp(entry->data, sig->data, entry->len) == 0 &&
			equal(entry->indexprs, indexprs) && equal(entry->indpred, indpred))
		{
			*found = true;
			return entry;
		}
	*found = false;
	{
		MemoryContext old = MemoryContextSwitchTo(pp->signatures);

		entry = palloc(offsetof(PartSignature, data) + sig->len);
		entry->next = group->entries;
		entry->len = sig->len;
		entry->indexprs = copyObject(indexprs);
		entry->indpred = copyObject(indpred);
		memcpy(entry->data, sig->data, sig->len);
		group->entries = entry;
		MemoryContextSwitchTo(old);
	}
	return entry;
}

static bool
bind_source(const PartPlan *pp, const SiftAggRelSource *s, AggPlan *p, StringInfo sig)
{
	Relation rel = sift_agg_source_open(s->reloid, s->is_table, AccessShareLock, NULL);
	bool ok;

	*p = (AggPlan) {.root = pp->root,.rel = pp->parent,.out = pp->out,.pg_derive = pp->pg_derive,.batch_ok = true};
	ok = sift_agg_plan_bind(p, s, rel);
	if (ok)
		source_signature(p, rel, sig);
	sift_agg_source_close(rel, s->is_table, NoLock);
	return ok;
}

static bool
compile_source(const PartPlan *pp, const SiftAggRelSource *s, AggPlan *p)
{
	const bool	ok = pp->compile(p, pp->stmt) && (s->part_att == NULL || sift_agg_spec_renames(&p->spec));
	p->spec.date_range_raises = false;
	p->spec.may_raise = ok && !sift_agg_fuse_plan_ok(p->root, &p->spec, &p->spec.date_range_raises);
	return ok;
}

/* What the plan is, whichever relation of a partition it reads */
static List *
layout_of(const AggPlan *p)
{
	SiftAggSpec	spec = p->spec;
	spec.relid = InvalidOid;
	spec.is_table = false;
	return list_make2(sift_agg_spec_pack(&spec), p->scan_tlist);
}

/* The index has the keys and operator families of the template's: the source that most likely compiles alike */
static bool
same_definition(const SiftAggRelSource *a, const SiftAggRelSource *b)
{
	return a->is_table == b->is_table && (a->is_table || (a->ix->ncolumns == b->ix->ncolumns && a->ix->nkeycolumns == b->ix->nkeycolumns &&
		memcmp(a->ix->indexkeys, b->ix->indexkeys, sizeof(int) * a->ix->ncolumns) == 0 && memcmp(a->ix->opfamily, b->ix->opfamily, sizeof(Oid) * a->ix->nkeycolumns) == 0));
}

static bool
compiles_alike(const PartPlan *pp, const SiftAggRelSource *s, List *layout)
{
	MemoryContext old = MemoryContextSwitchTo(pp->scratch);
	AggPlan		p;
	StringInfoData sig = {0};
	bool		ok = bind_source(pp, s, &p, &sig);

	if (ok)
	{
		bool found;
		PartSignature *entry = signature_entry(pp, &sig, p.index, &found);

		ok = found ? entry->alike : compile_source(pp, s, &p) && equal(layout_of(&p), layout);
		if (entry != NULL && !found)
			entry->alike = ok;
	}

	MemoryContextSwitchTo(old);
	MemoryContextReset(pp->scratch);
	return ok;
}

/* The source of the leaf whose plan is the layout, those of the template's definition first; NULL when it has none */
static const SiftAggRelSource *
source_alike(const PartPlan *pp, const LeafSources *ls, List *layout, const SiftAggRelSource *template)
{
	for (int pass = 0; pass < 2; pass++)
		for (int i = 0; i < ls->n; i++)
			if (same_definition(template, &ls->src[i]) == (pass == 0) && compiles_alike(pp, &ls->src[i], layout))
				return &ls->src[i];
	return NULL;
}

/* The k-th leaf to check: the one the last template failed on, then the others in order */
static int
leaf_at(const PartPlan *pp, int k)
{
	return k == 0 ? pp->miss : k <= pp->miss ? k - 1 : k;
}

/* The path when every leaf has a source that compiles like the template's, the one the first leaf compiled; the plan of the template, with the source of each partition and the capabilities
 * of the formats of them all */
static bool
compile_alike(PartPlan *pp, const LeafSources *leaves, int nleaves, const SiftAggRelSource *template, AggPlan *first)
{
	Oid		   *rels = palloc(nleaves * sizeof(Oid));
	bool	   *is_table = palloc(nleaves * sizeof(bool));
	List	   *layout;
	StringInfoData sig = {0};
	HASHCTL ctl = {.keysize = sizeof(uint64), .entrysize = sizeof(PartSignatureGroup)};
	bool found;
	PartSignature *entry;

	if (!bind_source(pp, template, first, &sig) || !compile_source(pp, template, first))
		return false;
	layout = layout_of(first);
	pp->signatures = sift_mem_allocset_create(pp->attempt, "sift partition signatures");
	ctl.hcxt = pp->signatures;
	pp->compiled = hash_create("sift partition source layouts", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	entry = signature_entry(pp, &sig, first->index, &found);
	if (entry != NULL)
		entry->alike = true;
	for (int at = 0; at < nleaves; at++)
	{
		const int	k = leaf_at(pp, at);
		const SiftAggRelSource *s = k == 0 ? template : source_alike(pp, &leaves[k], layout, template);

		if (s == NULL)
		{
			pp->miss = k;
			MemoryContextDelete(pp->signatures);
			return false;
		}
		rels[k] = s->reloid;
		is_table[k] = s->is_table;
		first->ops = sift_store_caps_intersect(first->ops, sift_store_ops_for_oid(s->reloid, s->is_table), CurrentMemoryContext);
	}
	MemoryContextDelete(pp->signatures);
	first->spec.relid = rels[0];
	first->spec.is_table = false;
	first->spec.nparts = nleaves;
	first->spec.part_index = rels;
	first->spec.part_is_table = is_table;
	leaf_attnos(pp->root, first, pp->parent, pp->leaves);
	return true;
}

/* The first template of the first leaf, compiled natively and then with PostgreSQL's evaluator, that compiles alike on every leaf, NULL when none does; each template's plan in a context of its own */
static const SiftAggRelSource *
compile_templates(PartPlan *pp, const LeafSources *ls, int n, AggPlan *first)
{
	for (int pg = 0; pg <= 1; pg++)
		for (int i = 0; i < ls[0].n; i++)
		{
			MemoryContext old = MemoryContextSwitchTo(pp->attempt);
			bool		ok;

			pp->pg_derive = pg;
			ok = compile_alike(pp, ls, n, &ls[0].src[i], first);
			MemoryContextSwitchTo(old);
			if (ok)
				return &ls[0].src[i];
			MemoryContextReset(pp->attempt);
		}
	return NULL;
}

static bool
sift_agg_compile_partitions(PlannerInfo *root, RelOptInfo *parent, RelOptInfo *out, SiftAggCompileFn compile, const void *stmt, List *leaves, AggPlan *first)
{
	PartPlan	pp = {root, parent, out, compile, stmt, leaves};
	LeafSources *ls;
	int			n = 0;
	const SiftAggRelSource *template;

	if (pp.leaves == NIL || list_length(pp.leaves) > UINT16_MAX)
		return false;
	ls = palloc(list_length(pp.leaves) * sizeof(LeafSources));
	foreach_ptr(RelOptInfo, leaf, pp.leaves)
	{
		ls[n] = leaf_sources(root, leaf, parent);
		if (ls[n++].n == 0)
			return false;
	}
	pp.attempt = sift_mem_allocset_create(CurrentMemoryContext, "sift agg partition plan");
	pp.scratch = sift_mem_allocset_create(CurrentMemoryContext, "sift agg partition leaf");
	template = compile_templates(&pp, ls, n, first);
	MemoryContextDelete(pp.scratch);
	if (template == NULL)
	{
		MemoryContextDelete(pp.attempt);
		return false;
	}
	sift_agg_part_prune_plan(root, parent, pp.leaves, &first->spec);
	return true;
}

/* Column i of the partition key (key) is a key of the group that sets rows apart no finer than the partitions: its equality is one of the key's operator family, and values equal under the
 * collation of the group are equal under the key's */
static bool
groups_by_part_key(PlannerInfo *root, const RelOptInfo *parent, int i, const Node *key)
{
	foreach_node(SortGroupClause, sgc, root->processed_groupClause)
	{
		const Node *g = (const Node *) get_sortgroupclause_expr(sgc, root->processed_tlist);

		if (equal(g, key) && op_in_opfamily(sgc->eqop, parent->part_scheme->partopfamily[i]) &&
			(exprCollation(g) == parent->part_scheme->partcollation[i] || agg_coll_det(exprCollation(g))))
			return true;
	}
	return false;
}

/* The groups of a partition end with its rows: one level of partitions and each column of the partition key a key of the group. Only the sets of a DISTINCT aggregate make the
 * table of every partition large enough for it to matter */
static bool
groups_end_with_partition(PlannerInfo *root, const RelOptInfo *parent, const SiftAggSpec *s)
{
	bool		distinct = false;

	for (int a = 0; a < s->naggs; a++)
		distinct |= sift_agg_kind_distinct(s->agg[a].kind);
	if (!distinct || s->nsets > 0 || s->topk > 0 || s->ext != NULL)
		return false;
	foreach_node(AppendRelInfo, app, root->append_rel_list)
		if (app->parent_relid == parent->relid && planner_rt_fetch(app->child_relid, root)->relkind == RELKIND_PARTITIONED_TABLE)
			return false;
	for (int i = 0; i < parent->part_scheme->partnatts; i++)
		if (list_length(parent->partexprs[i]) != 1 || !IsA(linitial(parent->partexprs[i]), Var) || !groups_by_part_key(root, parent, i, linitial(parent->partexprs[i])))
			return false;
	return true;
}

/* The price of the read of a partition: the open of its source, its open with the reads before its first row, its run, the groups it emits, the open a standalone scan of it pays and its rows */
typedef struct LeafPrice
{
	Cost		fixed;
	Cost		open;
	Cost		run;
	Cost		emit;
	Cost		alone;
	double		rows;
} LeafPrice;

typedef void (*LeafPriceFn) (const AggPlan *p, RelOptInfo *leaf, const SiftAggRelSource *s, const SiftAggSpec *spec, double groups, LeafPrice *out);

/* Past this many partitions alike, three of them are priced for all (sum_leaves) */
#define TEMPLATE_MIN_PARTS	8
#define TEMPLATE_SAMPLES	3

/* The source of the k-th partition, with the index of the leaf that is it */
static SiftAggRelSource
leaf_source(const AggPlan *p, const RelOptInfo *leaf, int k)
{
	SiftAggRelSource s = {.reloid = sift_agg_spec_part_oid(&p->spec, k),.is_table = sift_agg_spec_part_is_table(&p->spec, k)};

	foreach_ptr(IndexOptInfo, ix, leaf->indexlist)
		if (ix->indexoid == s.reloid)
			s.ix = ix;
	Assert(s.is_table == (s.ix == NULL));
	return s;
}

static void
price_leaf(const AggPlan *p, LeafPriceFn price, double groups, RelOptInfo *leaf, int k, LeafPrice *lp)
{
	SiftAggSpec spec = *sift_agg_spec_of_source(&p->spec, k);
	const SiftAggRelSource s = leaf_source(p, leaf, k);

	spec.relid = s.reloid;
	spec.is_table = s.is_table;
	price(p, leaf, &s, &spec, groups, lp);
}

typedef struct LeafSum
{
	Cost		open;
	Cost		total;
	Cost		alone;
	double		rows;
	Cost		emit;
} LeafSum;

/*
 * A partition priced for `fixed` partitions, its rows standing for `var` times its own: each is opened as a partition, the source once as a standalone scan of its dearest partition, and the
 * groups are emitted once
 */
static void
add_leaf(LeafSum *sum, const LeafPrice *lp, double fixed, double var)
{
	const Cost	open = (lp->fixed + (SIFT_OPEN_PART_OPS - SIFT_OPEN_OPS) * cpu_operator_cost) * fixed;

	sum->open += open + (lp->open - lp->fixed) * var;
	sum->total += open + (lp->run - lp->fixed - lp->emit) * var;
	sum->rows += lp->rows * var;
	sum->alone = Max(sum->alone, lp->alone);
	sum->emit = Max(sum->emit, lp->emit);
}

/* The partitions are priced alike: each reads the same kind of source of the same format, an index with the same plain keys and no predicate */
static bool
leaves_alike(const AggPlan *p)
{
	RelOptInfo *lead = linitial(p->part_leaves);
	const SiftAggRelSource first = leaf_source(p, lead, 0);
	const SiftStoreOps *ops = sift_store_ops_for_oid(first.reloid, first.is_table);

	foreach_ptr(RelOptInfo, leaf, p->part_leaves)
	{
		const SiftAggRelSource s = leaf_source(p, leaf, foreach_current_index(leaf));

		if (sift_store_ops_for_oid(s.reloid, s.is_table) != ops || s.is_table != first.is_table)
			return false;
		if (s.is_table)
			continue;
		if (s.ix->indexprs != NIL || s.ix->indpred != NIL || s.ix->ncolumns != first.ix->ncolumns || s.ix->nkeycolumns != first.ix->nkeycolumns)
			return false;
		for (int c = 0; c < s.ix->ncolumns; c++)
			if (sift_agg_top_attno_of(p->root, leaf, p->rel->relid, s.ix->indexkeys[c]) != sift_agg_top_attno_of(p->root, lead, p->rel->relid, first.ix->indexkeys[c]))
				return false;
	}
	return true;
}

static int
by_tuples(const void *a, const void *b, void *leaves)
{
	const double ta = list_nth_node(RelOptInfo, leaves, *(const int *) a)->tuples;
	const double tb = list_nth_node(RelOptInfo, leaves, *(const int *) b)->tuples;

	return ta < tb ? -1 : ta > tb;
}

/* Many partitions alike: the smallest, the median and the largest are priced, their opens for all the partitions and their reads for all the rows */
static void
sum_template(const AggPlan *p, LeafPriceFn price, double groups, LeafSum *sum)
{
	const int	n = list_length(p->part_leaves);
	int		   *at = palloc(n * sizeof(int));
	const int	pick[TEMPLATE_SAMPLES] = {0, n / 2, n - 1};
	double		tuples = 0,
				sampled = 0;

	for (int k = 0; k < n; k++)
		tuples += Max(list_nth_node(RelOptInfo, p->part_leaves, at[k] = k)->tuples, 0);
	qsort_arg(at, n, sizeof(int), by_tuples, p->part_leaves);
	for (int i = 0; i < TEMPLATE_SAMPLES; i++)
		sampled += Max(list_nth_node(RelOptInfo, p->part_leaves, at[pick[i]])->tuples, 0);
	for (int i = 0; i < TEMPLATE_SAMPLES; i++)
	{
		LeafPrice	lp;

		price_leaf(p, price, groups, list_nth(p->part_leaves, at[pick[i]]), at[pick[i]], &lp);
		add_leaf(sum, &lp, (double) n / TEMPLATE_SAMPLES, sampled > 0 ? tuples / sampled : (double) n / TEMPLATE_SAMPLES);
	}
	pfree(at);
}

/* Every partition the scan reads, and the groups the node returns once (a scan pruned to one partition is priced as the same scan of that table); one partition of the average size when the
 * parameters prune them as it starts */
static double
sum_leaves(const AggPlan *p, LeafPriceFn price, double groups, Cost *startup, Cost *total)
{
	const Cost	part_open = SIFT_OPEN_PART_OPS * cpu_operator_cost;
	const int	n = list_length(p->part_leaves);
	LeafSum		sum = {0};

	if (n > TEMPLATE_MIN_PARTS && leaves_alike(p))
		sum_template(p, price, groups, &sum);
	else
		foreach_ptr(RelOptInfo, leaf, p->part_leaves)
		{
			LeafPrice	lp;

			price_leaf(p, price, groups, leaf, foreach_current_index(leaf), &lp);
			add_leaf(&sum, &lp, 1, 1);
		}
	*startup = sum.open;
	*total = sum.total;
	if (sift_agg_part_prune_at_start(&p->spec))
	{
		const double share = sift_agg_part_prune_start_share(p->root, &p->spec, n);

		*startup *= share;
		*total *= share;
		sum.rows *= share;
	}
	*startup += sum.alone - part_open;
	*total += sum.alone - part_open + sum.emit;
	return sum.rows;
}

static void
leaf_agg_price(const AggPlan *p, RelOptInfo *leaf, const SiftAggRelSource *s, const SiftAggSpec *spec, double groups, LeafPrice *out)
{
	SiftAggSpec alone = *spec;

	alone.nparts = 0;
	if (s->is_table)
		sift_agg_table_spec_cost(p->root, leaf, s->reloid, spec, groups, &out->open, &out->run);
	else
		sift_agg_agg_cost(p->root, leaf, s->ix, spec, groups, &out->open, &out->run);
	out->fixed = s->is_table ? sift_agg_open_cost(p->root, leaf, spec, s->reloid, true) : sift_agg_agg_price(p->root, leaf, s->ix, spec, groups).open;
	out->emit = Max(groups, 1.0) * cpu_tuple_cost;
	out->alone = sift_agg_open_cost(p->root, leaf, &alone, s->reloid, s->is_table);
	out->rows = leaf->rows;
}

static void
leaf_scan_price(const AggPlan *p, RelOptInfo *leaf, const SiftAggRelSource *s, const SiftAggSpec *spec, double groups, LeafPrice *out)
{
	sift_agg_rows_source_scan_price(p->root, leaf, s, spec, &out->open, &out->run);
	out->fixed = out->open;
	out->emit = 0;
	out->alone = SIFT_OPEN_OPS * cpu_operator_cost;
	out->rows = leaf->rows;
}

/* The read of a partition for the best rows: the walk of its index in the order of the statement where its format walks one, which emits no groups */
static void
leaf_rows_price(const AggPlan *p, RelOptInfo *leaf, const SiftAggRelSource *s, const SiftAggSpec *spec, double groups, LeafPrice *out)
{
	bool		walks;

	if (s->is_table)
	{
		leaf_scan_price(p, leaf, s, spec, groups, out);
		return;
	}
	out->rows = sift_agg_rows_index_price(p->root, leaf, s->ix, spec, &out->open, &out->run, &walks);
	out->fixed = out->open;
	out->emit = 0;
	out->alone = SIFT_OPEN_OPS * cpu_operator_cost;
}

void
sift_agg_partition_cost(const AggPlan *p, double groups, Cost *startup, Cost *total)
{
	sum_leaves(p, leaf_agg_price, groups, startup, total);
}

static void
sift_agg_plan_scan_price(const AggPlan *p, Cost *open, Cost *total)
{
	const SiftAggRelSource s = {.reloid = p->relid,.is_table = p->is_table,.ix = p->index};

	if (p->part_leaves != NIL)
		sum_leaves(p, leaf_scan_price, 0, open, total);
	else
		sift_agg_rows_source_scan_price(p->root, p->rel, &s, &p->spec, open, total);
}

double
sift_agg_plan_read_share(const AggPlan *p, double join_rows)
{
	double		read = 1.0;

	if (p->spec.key_runs > 0)
	{
		const SiftCardStatsView *v = p->index != NULL ? sift_agg_rel_card_view(p->relid, p->is_table) : NULL;
		const double granules = v != NULL ? (double) Max(v->total_granules, 1) : Max(1.0, ceil(Max(p->rel->tuples, 1.0) / sift_f2_granule_rows()));

		read = Min(p->spec.key_share + p->spec.key_runs / granules, 1.0);
	}
	if (p->spec.route != NULL && (p->spec.key_runs == 0 || p->spec.route->share >= 0.0))
	{
		const double denom = Max(p->rel->rows * (p->elem_rel != NULL ? Max(p->elem_rel->tuples, 1.0) : 1.0), 1.0);

		read = Min(read, sift_agg_scope_plan_route_share(p, Min(join_rows / denom, 1.0)));
	}
	return read;
}

Cost
sift_agg_plan_rows_scan_price(const AggPlan *p, double join_rows)
{
	Cost		open,
				scan;

	sift_agg_plan_scan_price(p, &open, &scan);
	return open + (scan - open) * sift_agg_plan_read_share(p, join_rows);
}

void
sift_agg_partition_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, GroupPathExtraData *extra, List *group_exprs)
{
	List	   *leaves = sift_agg_live_leaves(root, input_rel);
	const PartStmt stmt = {.extra = extra,.group_exprs = group_exprs};
	AggPlan		first;

	if (!sift_agg_compile_partitions(root, input_rel, output_rel, part_compile, &stmt, leaves, &first))
		return;
	first.part_leaves = leaves;
	first.spec.part_finish = groups_end_with_partition(root, input_rel, &first.spec);
	sift_agg_add_group_path(&first, output_rel, group_exprs, sift_agg_having(extra));
}

bool
sift_agg_partitioned_rel_ok(PlannerInfo *root, RelOptInfo *rel)
{
	const RangeTblEntry *rte = planner_rt_fetch(rel->relid, root);

	return rel->reloptkind == RELOPT_BASEREL && rel->part_scheme != NULL && rte->inh && rte->relkind == RELKIND_PARTITIONED_TABLE && rte->tablesample == NULL &&
		rel->lateral_relids == NULL && !agg_query_has_rls(root) && agg_rel_security_ok(root, rel) && !sift_agg_reads_other_score(root, rel->relid);
}

bool
sift_agg_join_fact_ok(PlannerInfo *root, RelOptInfo *fact)
{
	return sift_agg_plan_fact_ok(root, fact) || sift_agg_partitioned_rel_ok(root, fact);
}

void
sift_agg_fact_paths(PlannerInfo *root, RelOptInfo *fact, RelOptInfo *out, SiftAggCompileFn compile, SiftAggAddFn add, const void *stmt)
{
	SiftAggRelSource *src;
	int			nsrc;

	if (sift_agg_partitioned_rel_ok(root, fact))
	{
		AggPlan		first;
		List	   *leaves = sift_agg_live_leaves(root, fact);

		if (sift_agg_compile_partitions(root, fact, out, compile, stmt, leaves, &first))
		{
			first.part_leaves = leaves;
			add(&first, stmt);
		}
		return;
	}
	src = sift_agg_rel_sources_alloc(root, fact, &nsrc);
	for (int i = 0; i < nsrc; i++)
	{
		AggPlan		p = {.root = root,.rel = fact,.out = out,.batch_ok = true};
		Relation	rel = sift_agg_source_open(src[i].reloid, src[i].is_table, AccessShareLock, NULL);

		if (sift_agg_plan_bind(&p, &src[i], rel) && compile(&p, stmt))
			add(&p, stmt);
		sift_agg_source_close(rel, src[i].is_table, NoLock);
	}
}

/* The row Top-N reads every live partition at each start, or the partitions the values of the parameters leave as it begins: one of the average size, and its share of the rows; the rows
 * of each are those of the walk of its order where its format walks one */
void
sift_agg_add_rows_partition_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, uint32 k)
{
	const PartStmt stmt = {.topk = k};
	AggPlan		first;
	Cost		open, scan;
	double		fed;
	List	   *leaves = sift_agg_live_leaves(root, input_rel);
	if (!sift_agg_compile_partitions(root, input_rel, output_rel, part_compile, &stmt, leaves, &first))
		return;
	first.part_leaves = leaves;
	fed = sum_leaves(&first, leaf_rows_price, 0, &open, &scan);
	sift_agg_rows_add(&first, k, input_rel->rows / (sift_agg_part_prune_at_start(&first.spec) ? first.spec.nparts : 1), fed, scan, NIL, 0, 0);
}
