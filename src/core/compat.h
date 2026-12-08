/*
 * core/compat.h - the PostgreSQL 17..19 differences, in one place.
 *
 * PostgreSQL 18 is the reference. Older servers get a stand-in for what they
 * lack; newer ones get an adapter for what changed. Included by core/sift.h.
 */
#ifndef SIFT_COMPAT_H
#define SIFT_COMPAT_H

#include <math.h>

#include "access/genam.h"
#include "access/tableam.h"
#include "nodes/miscnodes.h"
#include "nodes/pathnodes.h"
#include "nodes/plannodes.h"
#include "nodes/tidbitmap.h"
#include "optimizer/cost.h"
#include "pgtime.h"
#include "storage/read_stream.h"
#include "storage/spin.h"
#include "utils/date.h"
#include "utils/guc.h"
#include "utils/injection_point.h"
#include "utils/jsonb.h"
#include "utils/lsyscache.h"
#include "utils/numeric.h"
#include "utils/pg_locale.h"
#include "utils/rel.h"
#include "utils/timestamp.h"
#include "utils/tuplestore.h"

#if PG_VERSION_NUM >= 180000
#include "catalog/pg_constraint.h"
#include "commands/explain_format.h"
#include "commands/explain_state.h"
#endif

/*
 * Is the file of this index finished, so that a page of it may be read? An index that CREATE INDEX CONCURRENTLY, REINDEX CONCURRENTLY or pg_repack --only-indexes is still building
 * is in the catalog and not ready for inserts. Its build writes the file past shared buffers, data pages first and the metapage last, so a page read before the end (the layout of the index
 * a statement asks for, its log) stays cached as the hole it was, and the build and every later reader fail with a corrupted index. Only the owner of the build reads it until it is ready.
 */
static inline bool
sift_index_ready(Relation index)
{
	return index->rd_index->indisready;
}

/* The cut of forks of a relation from their old sizes: 17 names it smgrtruncate2 */
#if PG_VERSION_NUM >= 180000
#define sift_smgrtruncate(reln, forks, n, old, nblocks)	smgrtruncate(reln, forks, n, old, nblocks)
#else
#define sift_smgrtruncate(reln, forks, n, old, nblocks)	smgrtruncate2(reln, forks, n, old, nblocks)
#endif

/* A named point of the code where a test of an injection-points build stops a backend (test/t/maint/lock_order.sh); nothing in a server built without them */
#if PG_VERSION_NUM >= 180000
#define SIFT_POINT(name)	INJECTION_POINT(name, NULL)
#else
#define SIFT_POINT(name)	INJECTION_POINT(name)
#endif

/* Does the CHECK constraint hold for the rows? 18 adds NOT ENFORCED constraints; 17 enforces every one it has */
#if PG_VERSION_NUM >= 180000
#define sift_check_enforced(c)	((c)->ccenforced)

static inline bool
sift_att_notnull_validated(Oid relid, AttrNumber att)
{
	HeapTuple	tup = findNotNullConstraintAttnum(relid, att);
	bool		valid;

	if (!HeapTupleIsValid(tup))
		return false;
	valid = ((Form_pg_constraint) GETSTRUCT(tup))->convalidated;
	heap_freetuple(tup);
	return valid;
}
#else
#define sift_check_enforced(c)	true
#define sift_att_notnull_validated(relid, att)	true
#endif

/*
 * The nodes of a plan that an enable_ setting disabled, and its cost, so that plans are ranked alike on every major: 18 counts the nodes apart from the cost. 17 has
 * disable_cost in the cost of each, which a nested loop multiplies by the rows of its outer side, so the nodes are counted in the tree: a leaf that carries the penalty in
 * its startup cost (a scan whose enable_ is off, or a path made to lose), a bitmap heap scan (it has the index scan below), a join or a sort whose enable_ is off. The cost of 17 is the plan's own, as PostgreSQL ranks it.
 */
#if PG_VERSION_NUM >= 180000
static inline int
sift_plan_disabled(const Plan *plan, double *cost)
{
	*cost = plan->total_cost;
	return plan->disabled_nodes;
}
#else
/* The plans below a node besides its left and right trees */
static inline List *
sift_plan_kids(const Plan *plan)
{
	switch (nodeTag(plan))
	{
		case T_Append:
			return ((const Append *) plan)->appendplans;
		case T_MergeAppend:
			return ((const MergeAppend *) plan)->mergeplans;
		case T_BitmapAnd:
			return ((const BitmapAnd *) plan)->bitmapplans;
		case T_BitmapOr:
			return ((const BitmapOr *) plan)->bitmapplans;
		case T_CustomScan:
			return ((const CustomScan *) plan)->custom_plans;
		case T_SubqueryScan:
			return list_make1(((const SubqueryScan *) plan)->subplan);
		default:
			return NIL;
	}
}

static inline bool
sift_node_disabled(const Plan *plan, const List *kids)
{
	switch (nodeTag(plan))
	{
		case T_NestLoop:
			return !enable_nestloop;
		case T_MergeJoin:
			return !enable_mergejoin;
		case T_HashJoin:
			return !enable_hashjoin;
		case T_Sort:
			return !enable_sort && plan->startup_cost >= disable_cost;
		case T_IncrementalSort:
			return !enable_incremental_sort || (!enable_sort && plan->startup_cost >= disable_cost);
		case T_BitmapHeapScan:
			return !enable_bitmapscan;
		default:
			return plan->lefttree == NULL && plan->righttree == NULL && kids == NIL && plan->startup_cost >= disable_cost;
	}
}

static inline int
sift_nodes_disabled(const Plan *plan)
{
	List	   *kids = sift_plan_kids(plan);
	int			nodes = sift_node_disabled(plan, kids);
	ListCell   *lc;

	if (plan->lefttree)
		nodes += sift_nodes_disabled(plan->lefttree);
	if (plan->righttree)
		nodes += sift_nodes_disabled(plan->righttree);
	foreach(lc, kids)
		nodes += sift_nodes_disabled((const Plan *) lfirst(lc));
	return nodes;
}

static inline int
sift_plan_disabled(const Plan *plan, double *cost)
{
	*cost = plan->total_cost;
	return sift_nodes_disabled(plan);
}
#endif

/* A unique index's NULLS NOT DISTINCT, which the planner sees from 18 on: before it the NULLs of the index count as distinct, which proves fewer keys */
static inline bool
sift_index_nulls_not_distinct(const IndexOptInfo *ix)
{
#if PG_VERSION_NUM >= 180000
	return ix->nullsnotdistinct;
#else
	return false;
#endif
}

/* A path an enable_ setting disabled: 18 counts its disabled nodes, 17 adds disable_cost to its startup cost */
#if PG_VERSION_NUM >= 180000
#define sift_path_disabled(p)						((p)->disabled_nodes > 0)
#define sift_path_copy_disabled(dst, src)			((dst)->disabled_nodes = (src)->disabled_nodes)
#define sift_path_adjust_disabled(dst, add, sub)	((dst)->disabled_nodes += (add)->disabled_nodes - (sub)->disabled_nodes)
#define sift_strip_disable_cost(cost)				(cost)
#define sift_merge_outer_presorted(m)				((m)->outer_presorted_keys)
#define sift_phv_outer_nulling(root, phv)			bms_del_member(bms_copy((phv)->phnullingrels), (root)->group_rtindex)
#else
#define sift_path_disabled(p)						((p)->startup_cost >= disable_cost)
#define sift_path_copy_disabled(dst, src)			((void) 0)
#define sift_path_adjust_disabled(dst, add, sub)	((void) 0)
#define sift_merge_outer_presorted(m)				0
#define sift_phv_outer_nulling(root, phv)			((phv)->phnullingrels)

static inline Cost
sift_strip_disable_cost(Cost cost)
{
	return cost >= disable_cost ? cost - floor(cost / disable_cost) * disable_cost : cost;
}
#endif

/* The penalty in the cost of a Sort path an enable_sort that is off adds: 17 adds disable_cost to its startup cost, 18 counts it in disabled_nodes */
#if PG_VERSION_NUM >= 180000
#define sift_sort_disabled_cost()	0.0
#else
#define sift_sort_disabled_cost()	(enable_sort ? 0.0 : disable_cost)
#endif

/* A minimal tuple of values (18 gives it room for extra bytes before the tuple) */
#if PG_VERSION_NUM >= 180000
#define sift_form_minimal_tuple(desc, values, isnull)	heap_form_minimal_tuple(desc, values, isnull, 0)
#else
#define sift_form_minimal_tuple(desc, values, isnull)	heap_form_minimal_tuple(desc, values, isnull)
#endif

/* A deliberate case fall-through: 19 builds with -Wimplicit-fallthrough=5, which ignores the comment form (its own is pg_fallthrough, absent in 17 and 18) */
#if PG_VERSION_NUM >= 190000
#define sift_fallthrough	pg_fallthrough
#else
#define sift_fallthrough	__attribute__((fallthrough))
#endif

/* A jsonb value built token by token (19 keeps the parse state and the result in a JsonbInState): zero it, push each token, and the last push returns the whole value */
#if PG_VERSION_NUM >= 190000
typedef JsonbInState SiftJsonbBuild;

static inline JsonbValue *
sift_jsonb_push(SiftJsonbBuild *st, JsonbIteratorToken seq, JsonbValue *v)
{
	pushJsonbValue(st, seq, v);
	return st->result;
}
#else
typedef JsonbParseState *SiftJsonbBuild;
#define sift_jsonb_push(st, seq, v)	pushJsonbValue(st, seq, v)
#endif

/* Whether the domain has constraints (19 also tells whether one of them is volatile, which NULL leaves untold) */
#if PG_VERSION_NUM >= 190000
#define sift_domain_has_constraints(typid)	DomainHasConstraints(typid, NULL)
#else
#define sift_domain_has_constraints(typid)	DomainHasConstraints(typid)
#endif

/* The per-node runtime counters of a PlanState (19 split them from Instrumentation into NodeInstrumentation) */
#if PG_VERSION_NUM >= 190000
#define SiftNodeInstr	NodeInstrumentation
#else
#define SiftNodeInstr	Instrumentation
#endif

/* DefineIndex of an IndexStmt that CREATE INDEX would run, for a relation the caller has open (so no check that it is not in use): the build is made (19 takes the parse state first) */
#if PG_VERSION_NUM >= 190000
#define sift_define_index(relid, stmt)	DefineIndex(make_parsestate(NULL), relid, stmt, InvalidOid, InvalidOid, InvalidOid, -1, false, true, false, false, true)
#else
#define sift_define_index(relid, stmt)	DefineIndex(relid, stmt, InvalidOid, InvalidOid, InvalidOid, -1, false, true, false, false, true)
#endif

/* Equalities of the relation's own restrictions bind every column of one of its unique indexes: at most one row (19 dropped the operator lists) */
#if PG_VERSION_NUM >= 190000
#define sift_rel_unique_bound(root, rel)	relation_has_unique_index_for(root, rel, NIL, NULL)
#else
#define sift_rel_unique_bound(root, rel)	relation_has_unique_index_for(root, rel, NIL, NIL, NIL)
#endif

/* The checksum of a page about to be written to the file (19 renamed the in-place form) */
#if PG_VERSION_NUM >= 190000
#define sift_page_set_checksum	PageSetChecksum
#else
#define sift_page_set_checksum	PageSetChecksumInplace
#endif

/* The cost delay point of a VACUUM pass (18 tells it from the one of ANALYZE) */
#if PG_VERSION_NUM >= 180000
#define sift_vacuum_delay_point()	vacuum_delay_point(false)
#else
#define sift_vacuum_delay_point()	vacuum_delay_point()
#endif

/* Table AM scan flags (19): the plain heap scan options */
#if PG_VERSION_NUM >= 190000
#define sift_table_beginscan(rel, snapshot, nkeys, key)	table_beginscan(rel, snapshot, nkeys, key, SO_NONE)
#define sift_table_beginscan_parallel(rel, pscan)	table_beginscan_parallel(rel, pscan, SO_NONE)
#define sift_table_index_fetch_begin(rel)			table_index_fetch_begin(rel, SO_NONE)
#define sift_table_beginscan_tidrange(rel, snapshot, lo, hi)	table_beginscan_tidrange(rel, snapshot, lo, hi, SO_NONE)
#else
#define sift_table_beginscan(rel, snapshot, nkeys, key)	table_beginscan(rel, snapshot, nkeys, key)
#define sift_table_beginscan_parallel(rel, pscan)	table_beginscan_parallel(rel, pscan)
#define sift_table_index_fetch_begin(rel)			table_index_fetch_begin(rel)
#define sift_table_beginscan_tidrange(rel, snapshot, lo, hi)	table_beginscan_tidrange(rel, snapshot, lo, hi)
#endif

/* index_beginscan takes the scan's instrumentation (18) and its flags (19) */
#if PG_VERSION_NUM >= 190000
#define sift_index_beginscan(heap, index, snapshot, nkeys)	index_beginscan(heap, index, snapshot, NULL, nkeys, 0, SO_NONE)
#elif PG_VERSION_NUM >= 180000
#define sift_index_beginscan(heap, index, snapshot, nkeys)	index_beginscan(heap, index, snapshot, NULL, nkeys, 0)
#else
#define sift_index_beginscan(heap, index, snapshot, nkeys)	index_beginscan(heap, index, snapshot, nkeys, 0)
#endif

/*
 * The table AM callbacks of 19: the insert options are unsigned, a delete and an update get them after the command id (a delete that
 * moves the row to another partition is TABLE_DELETE_CHANGING_PARTITION in them, not an argument), the index fetch gets the scan
 * flags, a CLUSTER copy gets the snapshot of its scan, an ANALYZE tuple no horizon and a VACUUM constant parameters. The callbacks
 * keep the 17/18 shape; SIFT_TAM_*_ADAPTER defines the 19 one in front of them and SIFT_TAM_* names what goes in the routine.
 */
#if PG_VERSION_NUM >= 190000
typedef uint32 SiftTamOptions;

#define SIFT_TAM_FLAGS_PARAM			, uint32 flags
#define SIFT_TAM_FLAGS_ARG				, flags
#define SIFT_TAM_CLUSTER_SNAPSHOT_ARG	cluster_snapshot,
#define SIFT_TAM_ANALYZE_XMIN_ARG		/* none */
#define SIFT_TAM_CLUSTER_SNAPSHOT		Snapshot cluster_snapshot,
#define SIFT_TAM_ANALYZE_XMIN			/* none */
#define SIFT_TAM_VACUUM_PARAMS			const struct VacuumParams *params

#define SIFT_TAM_DELETE_ADAPTER(fn) \
	static TM_Result fn##_tam(Relation rel, ItemPointer tid, CommandId cid, uint32 options, Snapshot snapshot, Snapshot crosscheck, \
							  bool wait, TM_FailureData *tmfd) \
	{ return fn(rel, tid, cid, snapshot, crosscheck, wait, tmfd, (options & TABLE_DELETE_CHANGING_PARTITION) != 0); }
#define SIFT_TAM_UPDATE_ADAPTER(fn) \
	static TM_Result fn##_tam(Relation rel, ItemPointer otid, TupleTableSlot *slot, CommandId cid, uint32 options, Snapshot snapshot, \
							  Snapshot crosscheck, bool wait, TM_FailureData *tmfd, LockTupleMode *lockmode, \
							  TU_UpdateIndexes *update_indexes) \
	{ return fn(rel, otid, slot, cid, snapshot, crosscheck, wait, tmfd, lockmode, update_indexes); }
#define SIFT_TAM(fn)	fn##_tam
#else
typedef int SiftTamOptions;

#define SIFT_TAM_FLAGS_PARAM			/* none */
#define SIFT_TAM_FLAGS_ARG				/* none */
#define SIFT_TAM_CLUSTER_SNAPSHOT_ARG	/* none */
#define SIFT_TAM_ANALYZE_XMIN_ARG		OldestXmin,
#define SIFT_TAM_CLUSTER_SNAPSHOT		/* none */
#define SIFT_TAM_ANALYZE_XMIN			TransactionId OldestXmin,
#define SIFT_TAM_VACUUM_PARAMS			struct VacuumParams *params

#define SIFT_TAM_DELETE_ADAPTER(fn)
#define SIFT_TAM_UPDATE_ADAPTER(fn)
#define SIFT_TAM(fn)	fn
#endif

/* The path of a DISTINCT or GROUP BY over sorted input: UpperUniquePath in 17 and 18, UniquePath in 19, which dropped the semi-join form of that name */
#if PG_VERSION_NUM >= 190000
typedef UniquePath SiftSortedUniquePath;
#define sift_is_sorted_unique_path(p)	IsA(p, UniquePath)
#define sift_create_sorted_unique_path(root, rel, subpath, ncols, ngroups)	create_unique_path((root), (rel), (subpath), (ncols), (ngroups))
#else
typedef UpperUniquePath SiftSortedUniquePath;
#define sift_is_sorted_unique_path(p)	IsA(p, UpperUniquePath)
#define sift_create_sorted_unique_path(root, rel, subpath, ncols, ngroups)	create_upper_unique_path((root), (rel), (subpath), (ncols), (ngroups))
#endif

/* A virtual generated column (18) stores nothing: the planner replaces each reference to it by its expression, so only a read of the tuples themselves finds its NULL */
#if PG_VERSION_NUM >= 180000
#define sift_attr_is_virtual(att)	((att)->attgenerated == ATTRIBUTE_GENERATED_VIRTUAL)
#else
#define sift_attr_is_virtual(att)	false
#endif

/* A tuple descriptor built by hand is finalized before its first use (19) */
#if PG_VERSION_NUM >= 190000
#define sift_tupdesc_finalize(desc)	TupleDescFinalize(desc)
#else
#define sift_tupdesc_finalize(desc)	((void) (desc))
#endif

/* An InitPlan as the deparser prints the generator of a Param: 19 flags it and prints "InitPlan <name>", 17 and 18 print the name as it is */
#if PG_VERSION_NUM >= 190000
#define sift_initplan_named(sp, name)	((sp)->isInitPlan = true, (sp)->plan_name = (name))
#else
#define sift_initplan_named(sp, name)	((sp)->plan_name = "InitPlan " name)
#endif

/* ExecutorRun and its hook lost execute_once (18) */
#if PG_VERSION_NUM >= 180000
#define SIFT_RUN_PARAMS			QueryDesc *qd, ScanDirection dir, uint64 count
#define SIFT_RUN_ARGS			qd, dir, count
#else
#define SIFT_RUN_PARAMS			QueryDesc *qd, ScanDirection dir, uint64 count, bool once
#define SIFT_RUN_ARGS			qd, dir, count, once
#endif

/* The planner hook and standard_planner take the EXPLAIN state too (19) */
#if PG_VERSION_NUM >= 190000
#define SIFT_PLANNER_PARAMS		Query *parse, const char *query_string, int cursorOptions, ParamListInfo boundParams, ExplainState *es
#define SIFT_PLANNER_ARGS(q)	(q), query_string, cursorOptions, boundParams, es
#else
#define SIFT_PLANNER_PARAMS		Query *parse, const char *query_string, int cursorOptions, ParamListInfo boundParams
#define SIFT_PLANNER_ARGS(q)	(q), query_string, cursorOptions, boundParams
#endif

static inline void
sift_cost_internal_sort(Path *path, PlannerInfo *root, Cost cost, double rows, int width, Cost cmp, int mem, double limit)
{
#if PG_VERSION_NUM >= 180000
	cost_sort(path, root, NIL, 0, cost, rows, width, cmp, mem, limit);
#else
	cost_sort(path, root, NIL, cost, rows, width, cmp, mem, limit);
	path->startup_cost -= sift_sort_disabled_cost();
	path->total_cost -= sift_sort_disabled_cost();
#endif
}

/* subquery_planner names its plan and takes an alternative root (19); the name is the sub-select's alias, as PostgreSQL's own call of it makes it */
#if PG_VERSION_NUM >= 190000
#define sift_subquery_planner(glob, query, parent, name) \
	subquery_planner((glob), (query), choose_plan_name((glob), (name), false), (parent), NULL, false, 0.0, NULL)
#else
#define sift_subquery_planner(glob, query, parent, name)	subquery_planner((glob), (query), (parent), false, 0.0, NULL)
#endif

/* GlobalVisTestIsRemovableXid may update its bounds (19) */
#if PG_VERSION_NUM >= 190000
#define sift_vis_removable_xid(state, xid)	GlobalVisTestIsRemovableXid((state), (xid), true)
#else
#define sift_vis_removable_xid(state, xid)	GlobalVisTestIsRemovableXid((state), (xid))
#endif

/* finish_heap_swap takes whether it rebuilds the indexes of the new heap (19), which 17 and 18 always do */
#if PG_VERSION_NUM >= 190000
#define SIFT_HEAP_SWAP_REINDEX_ARG	true,
#else
#define SIFT_HEAP_SWAP_REINDEX_ARG
#endif

/* The field of VacuumParams that holds the minimum duration of a VACUUM log line (renamed in 19) */
#if PG_VERSION_NUM >= 190000
#define SIFT_VACPARAM_LOG_MIN_DURATION	log_vacuum_min_duration
#else
#define SIFT_VACPARAM_LOG_MIN_DURATION	log_min_duration
#endif

/* The int8 value of a numeric and whether it did not fit (19 reports it through an error-saving context) */
#if PG_VERSION_NUM >= 190000
static inline int64
sift_numeric_int8(Numeric num, bool *err)
{
	ErrorSaveContext esc = {T_ErrorSaveContext};
	int64		v = numeric_int8_safe(num, (Node *) &esc);

	*err = esc.error_occurred;
	return v;
}

static inline Numeric
sift_numeric_mul(Numeric a, Numeric b, bool *err)
{
	ErrorSaveContext esc = {T_ErrorSaveContext};
	Numeric		v = numeric_mul_safe(a, b, (Node *) &esc);

	*err = esc.error_occurred;
	return v;
}
#else
#define sift_numeric_int8(num, err)	numeric_int8_opt_error((num), (err))
#define sift_numeric_mul(a, b, err)	numeric_mul_opt_error((a), (b), (err))
#endif

/* pg_stat's report of a VACUUM: the relation (19) or its oid and whether it is shared, and the dead rows only from 18 */
#if PG_VERSION_NUM >= 190000
#define sift_pgstat_report_vacuum(rel, live, dead, start)	pgstat_report_vacuum((rel), (live), (dead), (start))
#elif PG_VERSION_NUM >= 180000
#define sift_pgstat_report_vacuum(rel, live, dead, start) \
	pgstat_report_vacuum(RelationGetRelid(rel), (rel)->rd_rel->relisshared, (live), (dead), (start))
#else
#define sift_pgstat_report_vacuum(rel, live, dead, start) \
	pgstat_report_vacuum(RelationGetRelid(rel), (rel)->rd_rel->relisshared, (live), (dead))
#endif

/* Plain and index-only scans off while create_index_paths builds the bitmap paths: 19 reads them from the rel, not the GUCs */
#if PG_VERSION_NUM >= 190000

static inline uint64
sift_plain_index_scans_off(RelOptInfo *rel)
{
	uint64		saved = rel->pgs_mask;

	rel->pgs_mask &= ~(PGS_INDEXSCAN | PGS_INDEXONLYSCAN);
	return saved;
}

static inline void
sift_plain_index_scans_restore(RelOptInfo *rel, uint64 saved)
{
	rel->pgs_mask = saved;
}

#else

static inline uint64
sift_plain_index_scans_off(RelOptInfo *rel pg_attribute_unused())
{
	int			nest = NewGUCNestLevel();

	set_config_option("enable_indexscan", "off", PGC_USERSET, PGC_S_SESSION, GUC_ACTION_SAVE, true, 0, false);
	set_config_option("enable_indexonlyscan", "off", PGC_USERSET, PGC_S_SESSION, GUC_ACTION_SAVE, true, 0, false);
	return nest;
}

static inline void
sift_plain_index_scans_restore(RelOptInfo *rel pg_attribute_unused(), uint64 saved)
{
	AtEOXact_GUC(true, (int) saved);
}

#endif

/* PostgreSQL 19 prices plain and materialized nested loops against their own planner strategy bits. */
#if PG_VERSION_NUM >= 190000
#define sift_nestloop_allowed(joinrel)	(((joinrel)->pgs_mask & PGS_NESTLOOP_PLAIN) != 0)
#define sift_initial_cost_nestloop(root, ws, joinrel, outer, inner, extra) \
	((extra)->pgs_mask = (joinrel)->pgs_mask, initial_cost_nestloop((root), (ws), JOIN_INNER, PGS_NESTLOOP_PLAIN | PGS_CONSIDER_NONPARTIAL, (outer), (inner), (extra)))
#define SIFT_NESTLOOP_MATERIALIZE_MASK	(PGS_NESTLOOP_MATERIALIZE | PGS_CONSIDER_NONPARTIAL)
#define sift_nestloop_materialize_allowed(extra)	(((extra)->pgs_mask & SIFT_NESTLOOP_MATERIALIZE_MASK) == SIFT_NESTLOOP_MATERIALIZE_MASK)
#define sift_create_material_path(rel, subpath)	create_material_path((rel), (subpath), true)
#define sift_initial_cost_materialized_nestloop(root, ws, jointype, outer, inner, extra) \
	initial_cost_nestloop((root), (ws), (jointype), SIFT_NESTLOOP_MATERIALIZE_MASK, (outer), (inner), (extra))
#else
#define sift_nestloop_allowed(joinrel)	enable_nestloop
#define sift_initial_cost_nestloop(root, ws, joinrel, outer, inner, extra)	initial_cost_nestloop((root), (ws), JOIN_INNER, (outer), (inner), (extra))
#define sift_nestloop_materialize_allowed(extra)	enable_material
#define sift_create_material_path(rel, subpath)	create_material_path((rel), (subpath))
#define sift_initial_cost_materialized_nestloop(root, ws, jointype, outer, inner, extra)	initial_cost_nestloop((root), (ws), (jointype), (outer), (inner), (extra))
#endif

#if PG_VERSION_NUM >= 180000

/* EXPLAIN "Index Searches" of a bitmap index scan */
#define sift_count_search(scan)	do { if ((scan)->instrument) (scan)->instrument->nsearches++; } while (0)

#define sift_pathkey_descending(pk)	((pk)->pk_cmptype == COMPARE_GT)
/* SortGroupClause.reverse_sort is PostgreSQL 18's: before it the direction is the sort operator's own (> for descending) */
#define sift_sortclause_reverse(sgc, pk)	((sgc)->reverse_sort = sift_pathkey_descending(pk))

/*
 * A zone name in date_trunc(unit, timestamptz, name) and AT TIME ZONE is read as an abbreviation of the session's zone first (the POSIX zone UTC+3 has the abbreviation
 * UTC, at -03), so UTC or GMT is the UTC clock only where the session zone does not define it with another meaning. PostgreSQL 17 reads the abbreviations table alone.
 */
static inline bool
sift_session_abbrev_not_utc(const char *name)
{
	char		up[TZ_STRLEN_MAX + 1];
	bool		fixed;
	long int	gmtoff;
	int			isdst;

	strlcpy(up, name, sizeof(up));
	for (char *p = up; *p; p++)
		*p = pg_toupper((unsigned char) *p);
	return session_timezone != NULL && pg_timezone_abbrev_is_known(up, &fixed, &gmtoff, &isdst, session_timezone) && !(fixed && gmtoff == 0);
}

/* The operator that orders values of type typ as the pathkey does (make_sort_from_pathkeys) */
#define sift_pathkey_sortop(pk, typ)	get_opfamily_member_for_cmptype((pk)->pk_opfamily, (typ), (typ), (pk)->pk_cmptype)

/* The strategy get_ordering_op_properties returns, and the two of it that decide min/max and descending */
typedef CompareType SiftCmpStrategy;
#define SIFT_CMP_LT		COMPARE_LT
#define SIFT_CMP_GT		COMPARE_GT

/* The columns of a range table entry as names and Vars (expandRTE of the entry's own level, no dropped columns) */
#define sift_expand_rte(rte, rti, names, vars) \
	expandRTE((rte), (rti), 0, VAR_RETURNING_DEFAULT, -1, false, (names), (vars))

/* The same with a NULL constant for each dropped column, so that the list is indexed by attribute number */
#define sift_expand_rte_dropped(rte, rti, names, vars) \
	expandRTE((rte), (rti), 0, VAR_RETURNING_DEFAULT, -1, true, (names), (vars))

/* One page of a TIDBitmap: block, lossy, and the offsets of an exact page */
typedef TBMPrivateIterator SiftTbmIter;

#define sift_tbm_begin	tbm_begin_private_iterate
#define sift_tbm_end	tbm_end_private_iterate

static inline bool
sift_tbm_next(SiftTbmIter *it, BlockNumber *blockno, bool *lossy, OffsetNumber *offs, int *n)
{
	TBMIterateResult res;

	if (!tbm_private_iterate(it, &res))
		return false;
	*blockno = res.blockno;
	*lossy = res.lossy;
	*n = res.lossy ? 0 : tbm_extract_page_tuple(&res, offs, MaxHeapTuplesPerPage);
	return true;
}

#else							/* PostgreSQL 17 */

#define PG_MODULE_MAGIC_EXT(...)	PG_MODULE_MAGIC

#define sift_count_search(scan)		((void) 0)
#define sift_session_abbrev_not_utc(name)	false
#define sift_pathkey_descending(pk)	((pk)->pk_strategy == BTGreaterStrategyNumber)
#define sift_sortclause_reverse(sgc, pk)	((void) 0)
#define sift_pathkey_sortop(pk, typ)	get_opfamily_member((pk)->pk_opfamily, (typ), (typ), (pk)->pk_strategy)

typedef int16 SiftCmpStrategy;
#define SIFT_CMP_LT		BTLessStrategyNumber
#define SIFT_CMP_GT		BTGreaterStrategyNumber

#define sift_expand_rte(rte, rti, names, vars) \
	expandRTE((rte), (rti), 0, -1, false, (names), (vars))

#define sift_expand_rte_dropped(rte, rti, names, vars) \
	expandRTE((rte), (rti), 0, -1, true, (names), (vars))

typedef TBMIterator SiftTbmIter;

#define sift_tbm_begin	tbm_begin_iterate
#define sift_tbm_end	tbm_end_iterate

static inline bool
sift_tbm_next(SiftTbmIter *it, BlockNumber *blockno, bool *lossy, OffsetNumber *offs, int *n)
{
	TBMIterateResult *res = tbm_iterate(it);

	if (res == NULL)
		return false;
	*blockno = res->blockno;
	*lossy = res->ntuples < 0;
	*n = Max(res->ntuples, 0);
	memcpy(offs, res->offsets, *n * sizeof(OffsetNumber));
	return true;
}

/* The equivalence members of a class that may be about relids (18 keeps child members apart) */
typedef struct EquivalenceMemberIterator
{
	List	   *members;
	int			next;
	Relids		relids;
} EquivalenceMemberIterator;

static inline void
setup_eclass_member_iterator(EquivalenceMemberIterator *it, EquivalenceClass *ec, Relids relids)
{
	*it = (EquivalenceMemberIterator) {ec->ec_members, 0, relids};
}

static inline EquivalenceMember *
eclass_member_iterator_next(EquivalenceMemberIterator *it)
{
	while (it->next < list_length(it->members))
	{
		EquivalenceMember *em = list_nth_node(EquivalenceMember, it->members, it->next++);

		if (!em->em_is_child || bms_is_subset(em->em_relids, it->relids))
			return em;
	}
	return NULL;
}

#endif

/* The members of a class that are no member of a child of an appendrel (17 keeps those among them, 18 apart) */
#if PG_VERSION_NUM >= 180000
#define sift_ec_parent_members(ec)	((ec)->ec_members)
#else
static inline List *
sift_ec_parent_members(const EquivalenceClass *ec)
{
	List	   *res = NIL;

	foreach_node(EquivalenceMember, em, ec->ec_members)
		if (!em->em_is_child)
			res = lappend(res, em);
	return res;
}
#endif

#if PG_VERSION_NUM >= 180000
StaticAssertDecl((int) COMPARE_LT == BTLessStrategyNumber && (int) COMPARE_GT == BTGreaterStrategyNumber, "the comparison types of an operator are the strategies of a btree");
#endif

/* The btree strategies (BTLessStrategyNumber .. BTGreaterStrategyNumber) an operator makes, one for each family it is a member of (18 also lists the other index methods' comparisons: CompareType has the strategy numbers) */
static inline List *
sift_op_strategies(Oid opno)
{
	List	   *res = NIL;

#if PG_VERSION_NUM >= 180000
	foreach_ptr(OpIndexInterpretation, oi, get_op_index_interpretation(opno))
		res = lappend_int(res, oi->cmptype);
#else
	foreach_ptr(OpBtreeInterpretation, oi, get_op_btree_interpretation(opno))
		res = lappend_int(res, oi->strategy);
#endif
	return res;
}

/* Does the collation order by bytes (C, POSIX)? 17 has a function for it, 18 and later a flag of the locale */
#if PG_VERSION_NUM >= 180000
#define sift_collate_is_c(collid) (pg_newlocale_from_collation(collid)->collate_is_c)
#else
#define sift_collate_is_c(collid) lc_collate_is_c(collid)
#endif

/* Does the collation fold case as C does (lower() and ILIKE change the ASCII capitals and no other character)? The builtin C.UTF-8 orders by bytes and folds every letter */
#if PG_VERSION_NUM >= 180000
#define sift_ctype_is_c(collid) (pg_newlocale_from_collation(collid)->ctype_is_c)
#else
#define sift_ctype_is_c(collid) lc_ctype_is_c(collid)
#endif

/* Is the collation deterministic? 17 gives no locale (NULL) for the default collation of the libc provider, 18 and later always one */
static inline bool
sift_collation_deterministic(Oid collid)
{
	pg_locale_t loc = pg_newlocale_from_collation(collid);

	return loc == NULL || loc->deterministic;
}

/* ReplaceVarsFromTargetList takes the result relation (18) */
#if PG_VERSION_NUM >= 180000
#define sift_replace_vars_from_targetlist(n, varno, rte, tlist) \
	ReplaceVarsFromTargetList(n, varno, 0, rte, tlist, 0, REPLACEVARS_REPORT_ERROR, 0, NULL)
#else
#define sift_replace_vars_from_targetlist(n, varno, rte, tlist) \
	ReplaceVarsFromTargetList(n, varno, 0, rte, tlist, REPLACEVARS_REPORT_ERROR, 0, NULL)
#endif

/* A replace_rte_variables callback gets a const Var (19) */
#if PG_VERSION_NUM >= 190000
#define SIFT_CALLBACK_VAR	const Var
#else
#define SIFT_CALLBACK_VAR	Var
#endif

/* The result relations of a PlannedStmt are a set of relids (19), a list of range table indexes before */
#if PG_VERSION_NUM >= 190000
#define sift_clear_result_relations(ps)	((ps)->resultRelationRelids = NULL)
#define sift_result_rel_count(ps)		bms_num_members((ps)->resultRelationRelids)
#define sift_result_rel_collect(ps, rels, n) \
	do { \
		for (int _rti = -1; (_rti = bms_next_member((ps)->resultRelationRelids, _rti)) >= 0;) \
			(rels)[(n)++] = rt_fetch(_rti, (ps)->rtable)->relid; \
	} while (0)
#else
#define sift_clear_result_relations(ps)	((ps)->resultRelations = NIL)
#define sift_result_rel_count(ps)		list_length((ps)->resultRelations)
#define sift_result_rel_collect(ps, rels, n) \
	do { \
		foreach_int(_rti, (ps)->resultRelations) \
			(rels)[(n)++] = rt_fetch(_rti, (ps)->rtable)->relid; \
	} while (0)
#endif

/* The leader reads the error queues of its workers now (18 renamed the function) */
#if PG_VERSION_NUM >= 180000
#define sift_read_parallel_messages()	ProcessParallelMessages()
#else
#define sift_read_parallel_messages()	HandleParallelMessages()
#endif

/* The semi join that keeps the rows of its inner side exists from 18; a case label, empty before */
#if PG_VERSION_NUM >= 180000
#define SIFT_CASE_JOIN_RIGHT_SEMI	case JOIN_RIGHT_SEMI:
#else
#define SIFT_CASE_JOIN_RIGHT_SEMI
#endif

/* The comparison a RowCompareExpr makes: a CompareType (18), a RowCompareType before */
#if PG_VERSION_NUM >= 180000
#define ROWCMP_KIND(rc)	((rc)->cmptype)
#define ROWCMP_EQ	COMPARE_EQ
#define ROWCMP_LT	COMPARE_LT
#define ROWCMP_LE	COMPARE_LE
#define ROWCMP_GT	COMPARE_GT
#define ROWCMP_GE	COMPARE_GE
#else
#define ROWCMP_KIND(rc)	((rc)->rctype)
#define ROWCMP_EQ	ROWCOMPARE_EQ
#define ROWCMP_LT	ROWCOMPARE_LT
#define ROWCMP_LE	ROWCOMPARE_LE
#define ROWCMP_GT	ROWCOMPARE_GT
#define ROWCMP_GE	ROWCOMPARE_GE
#endif

/* make_partition_pruneinfo adds its info to root->partPruneInfos and gives its index from 18 on (-1: none), and gives the info itself before (NULL: none) */
#if PG_VERSION_NUM >= 180000
static inline PartitionPruneInfo *
sift_pruneinfo_at(PlannerInfo *root, int at)
{
	return at < 0 ? NULL : list_nth_node(PartitionPruneInfo, root->partPruneInfos, at);
}
#define sift_make_partition_pruneinfo(root, parent, subpaths, quals)	sift_pruneinfo_at(root, make_partition_pruneinfo(root, parent, subpaths, quals))
#define SIFT_APPEND_HAS_PART_PRUNE(node)		((node)->part_prune_index >= 0)
#define SIFT_MERGEAPPEND_HAS_PART_PRUNE(node)	((node)->part_prune_index >= 0)
#else
#define sift_make_partition_pruneinfo(root, parent, subpaths, quals)	make_partition_pruneinfo(root, parent, subpaths, quals)
#define SIFT_APPEND_HAS_PART_PRUNE(node)		((node)->part_prune_info != NULL)
#define SIFT_MERGEAPPEND_HAS_PART_PRUNE(node)	((node)->part_prune_info != NULL)
#endif

/* The cast of a JSON null to a number or a boolean is NULL from 18 and an error before */
#define SIFT_JSON_NULL_CAST_RAISES	(PG_VERSION_NUM < 180000)

/*
 * READ_STREAM_USE_BATCHING (18 and later) submits the reads a stream queued in batches (one io_uring submission, one hand-over to the workers); it is safe only when the stream's
 * callback does arithmetic on memory and nothing else (core/io_stream.c does). 17 has no such flag: its stream issues each combined read with StartReadBuffers.
 */
#if PG_VERSION_NUM >= 180000
#define SIFT_READ_STREAM_BATCHING	READ_STREAM_USE_BATCHING
static inline BlockNumber
sift_read_stream_next_block(ReadStream *stream)
{
	BufferAccessStrategy strategy = NULL;

	return read_stream_next_block(stream, &strategy);
}
#else
#define SIFT_READ_STREAM_BATCHING	0
static inline BlockNumber
sift_read_stream_next_block(ReadStream *stream)
{
	Buffer		buf = read_stream_next_buffer(stream, NULL);
	BlockNumber blk;

	if (!BufferIsValid(buf))
		return InvalidBlockNumber;
	blk = BufferGetBlockNumber(buf);
	ReleaseBuffer(buf);
	return blk;
}
#endif

/* The executor builds the scan keys of a row comparison (a, b) > ($1, $2) for any access method that orders from 18 on; before it, for btree only ("bogus RowCompare index qualification") */
#define SIFT_ROWCOMPARE_INDEX_QUALS	(PG_VERSION_NUM >= 180000)

/* construct_array_builtin and deconstruct_array_builtin know float8 from 18 on */
#if PG_VERSION_NUM >= 180000
#define sift_construct_float8_array(elems, n)	construct_array_builtin((elems), (n), FLOAT8OID)
#define sift_deconstruct_float8_array(a, elems, n)	deconstruct_array_builtin((a), FLOAT8OID, (elems), NULL, (n))
#else
#define sift_construct_float8_array(elems, n)	construct_array((elems), (n), FLOAT8OID, sizeof(float8), FLOAT8PASSBYVAL, TYPALIGN_DOUBLE)
#define sift_deconstruct_float8_array(a, elems, n)	deconstruct_array((a), FLOAT8OID, sizeof(float8), FLOAT8PASSBYVAL, TYPALIGN_DOUBLE, (elems), NULL, (n))
#endif

/* ExecInsertIndexTuples takes flags and puts estate before slot (19), replacing the three booleans (update, noDupErr, onlySummarizing) */
#if PG_VERSION_NUM >= 190000
#define sift_exec_insert_index_tuples(rri, slot, estate, update, no_dup_err, spec_conflict, arbiter_indexes, only_summarizing) \
	ExecInsertIndexTuples((rri), (estate), \
						  ((update) ? EIIT_IS_UPDATE : 0U) | ((no_dup_err) ? EIIT_NO_DUPE_ERROR : 0U) | ((only_summarizing) ? EIIT_ONLY_SUMMARIZING : 0U), \
						  (slot), (arbiter_indexes), (spec_conflict))
#else
#define sift_exec_insert_index_tuples(rri, slot, estate, update, no_dup_err, spec_conflict, arbiter_indexes, only_summarizing) \
	ExecInsertIndexTuples((rri), (slot), (estate), (update), (no_dup_err), (spec_conflict), (arbiter_indexes), (only_summarizing))
#endif

/* Parallel table scan relation identity (18 switched from relid to locator) */
static inline void
sift_set_phs_rel(ParallelTableScanDesc pscan, Relation rel)
{
#if PG_VERSION_NUM >= 180000
	pscan->phs_locator = rel->rd_locator;
#else
	pscan->phs_relid = RelationGetRelid(rel);
#endif
}

/* Bitmap heap scan iterator lives in TableScanDesc from 18 on and ends itself when exhausted */
static inline void
sift_end_bitmap_scan(TableScanDesc scan)
{
#if PG_VERSION_NUM >= 180000
	if ((scan->rs_flags & SO_TYPE_BITMAPSCAN) != 0 && !tbm_exhausted(&scan->st.rs_tbmiterator))
		tbm_end_iterate(&scan->st.rs_tbmiterator);
#endif
}

/* relallfrozen is stored in pg_class from 18 on */
#if PG_VERSION_NUM >= 180000
#define sift_vac_update_relstats(rel, num_pages, num_tuples, num_all_visible, num_all_frozen, hasindex, frozenxid, minmulti, frozenxid_updated, minmulti_updated, in_outer_xact) \
	vac_update_relstats((rel), (num_pages), (num_tuples), (num_all_visible), (num_all_frozen), (hasindex), (frozenxid), (minmulti), (frozenxid_updated), (minmulti_updated), (in_outer_xact))
#else
#define sift_vac_update_relstats(rel, num_pages, num_tuples, num_all_visible, num_all_frozen, hasindex, frozenxid, minmulti, frozenxid_updated, minmulti_updated, in_outer_xact) \
	vac_update_relstats((rel), (num_pages), (num_tuples), (num_all_visible), (hasindex), (frozenxid), (minmulti), (frozenxid_updated), (minmulti_updated), (in_outer_xact))
#endif

/* PostgreSQL 19 replaced get_relation_info_hook with build_simple_rel_hook */
#if PG_VERSION_NUM < 190000
#define SIFT_REL_INFO_HOOK(name, cb) \
	static get_relation_info_hook_type name##_prev_hook; \
	static void name##_hook(PlannerInfo *root, Oid relid, bool inhparent, RelOptInfo *rel) \
	{ \
		if (name##_prev_hook) \
			name##_prev_hook(root, relid, inhparent, rel); \
		(cb)(root, relid, rel); \
	} \
	static void name##_install(void) \
	{ \
		name##_prev_hook = get_relation_info_hook; \
		get_relation_info_hook = name##_hook; \
	}
#else
#define SIFT_REL_INFO_HOOK(name, cb) \
	static build_simple_rel_hook_type name##_prev_hook; \
	static void name##_hook(PlannerInfo *root, RelOptInfo *rel, RangeTblEntry *rte) \
	{ \
		if (name##_prev_hook) \
			name##_prev_hook(root, rel, rte); \
		if (rte->rtekind == RTE_RELATION) \
			(cb)(root, rte->relid, rel); \
	} \
	static void name##_install(void) \
	{ \
		name##_prev_hook = build_simple_rel_hook; \
		build_simple_rel_hook = name##_hook; \
	}
#endif

/* Overflow-safe date/timestamp conversions (19 replaced *_opt_overflow with *_safe) */
#if PG_VERSION_NUM >= 190000
static inline int64
sift_date_to_ts(DateADT d, int *ovf)
{
	ErrorSaveContext esc = {T_ErrorSaveContext};
	Timestamp	t = date2timestamp_safe(d, (Node *) &esc);

	*ovf = esc.error_occurred ? (d < 0 ? -1 : 1) : 0;
	return t;
}

static inline int64
sift_date_to_tz(DateADT d, int *ovf)
{
	ErrorSaveContext esc = {T_ErrorSaveContext};
	TimestampTz t = date2timestamptz_safe(d, (Node *) &esc);

	*ovf = esc.error_occurred ? (d < 0 ? -1 : 1) : 0;
	return t;
}

static inline int64
sift_ts_to_tz(Timestamp ts, int *ovf)
{
	ErrorSaveContext esc = {T_ErrorSaveContext};
	TimestampTz t = timestamp2timestamptz_safe(ts, (Node *) &esc);

	*ovf = esc.error_occurred ? (ts < 0 ? -1 : 1) : 0;
	return t;
}
#else
#define sift_date_to_ts(d, ovf)	date2timestamp_opt_overflow((d), (ovf))
#define sift_date_to_tz(d, ovf)	date2timestamptz_opt_overflow((d), (ovf))
#define sift_ts_to_tz(ts, ovf)	timestamp2timestamptz_opt_overflow((ts), (ovf))
#endif

/* Named DSM segment creation and init callback signature (19 added an extra argument) */
#if PG_VERSION_NUM >= 190000
#define sift_get_named_dsm_segment(name, size, init, found)	GetNamedDSMSegment((name), (size), (init), (found), NULL)
#define SIFT_DSM_INIT_ARGS									void *ptr, void *arg
#define SIFT_DSM_INIT_CALL(init, ptr)						(init) ((ptr), NULL)
#define sift_tranche_new(name)								LWLockNewTrancheId(name)
#define sift_tranche_register(tranche, name)				((void) 0)
#else
#define sift_get_named_dsm_segment(name, size, init, found)	GetNamedDSMSegment((name), (size), (init), (found))
#define SIFT_DSM_INIT_ARGS									void *ptr
#define SIFT_DSM_INIT_CALL(init, ptr)						(init) (ptr)
#define sift_tranche_new(name)								LWLockNewTrancheId()
#define sift_tranche_register(tranche, name)				LWLockRegisterTranche((tranche), (name))
#endif

/* Table AM bitmap tuple scan callback and TupleTableSlotOps.copy_minimal_tuple extra arg (18+) */
#if PG_VERSION_NUM >= 180000
#define SIFT_TAM_BITMAP_TUPLE(fn)	.scan_bitmap_next_tuple = (fn),
#define SIFT_SLOT_COPY_EXTRA_PARAM	, Size extra
#define SIFT_SLOT_COPY_EXTRA_ARG	, extra
#else
#define SIFT_TAM_BITMAP_TUPLE(fn)
#define SIFT_SLOT_COPY_EXTRA_PARAM
#define SIFT_SLOT_COPY_EXTRA_ARG
#endif

/* PostgreSQL 18 renamed SetOp dupColIdx/dupOperators to cmpColIdx/cmpOperators */
#if PG_VERSION_NUM >= 180000
#define SIFT_SETOP_COL_IDX(so)		((so)->cmpColIdx)
#define SIFT_SETOP_OPERATORS(so)	((so)->cmpOperators)
#else
#define SIFT_SETOP_COL_IDX(so)		((so)->dupColIdx)
#define SIFT_SETOP_OPERATORS(so)	((so)->dupOperators)
#endif

/* PostgreSQL 18 renamed the reorder buffer allocators */
#if PG_VERSION_NUM < 180000
#define ReorderBufferAllocChange(rb)		ReorderBufferGetChange(rb)
#define ReorderBufferAllocTupleBuf(rb, len)	ReorderBufferGetTupleBuf(rb, len)
#endif

/* PostgreSQL 18 adds RTE_GROUP for GROUP BY expressions */
#if PG_VERSION_NUM >= 180000
#define sift_rte_groupexprs(rte)	((rte)->rtekind == RTE_GROUP ? (rte)->groupexprs : NIL)
#else
#define sift_rte_groupexprs(rte)	NIL
#endif

#endif							/* SIFT_COMPAT_H */
