/*
 * core/dispatch.c - the one entry of the library at each hook point a plain statement passes, and its one callback of the ends of transactions and subtransactions.
 *
 * The hooks of the subsystems chain as PostgreSQL chains them, behind one entry a point; the callbacks of the transactions are a list of this file. In a database the catalog cache says
 * has no access method of the library there is no relation of it, so nothing to plan, run or end: the entry goes straight to what was installed before the library and the ends of the
 * transactions call nothing. A plain statement then runs a few instructions of the library on one page of its code, not the ~60 functions on ~50 pages of the subsystems, which evicted
 * the server's own code from the instruction caches and TLB of the CPU (core/oltp_hook_zero_tax: +0.8% instructions, +13% cycles).
 */
#include "postgres.h"

#include "access/transam.h"
#include "catalog/pg_class_d.h"
#include "datatype/timestamp.h"
#include "executor/executor.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/plancat.h"
#include "optimizer/planner.h"
#include "utils/inval.h"
#include "utils/syscache.h"

#include "agg/agg.h"
#include "agg/fuse/fuse.h"
#include "agg/refuse.h"
#include "core/catalog.h"
#include "core/compat.h"
#include "core/derived.h"
#include "core/dispatch.h"
#include "core/meta_peek.h"
#include "core/store/ops.h"

#ifdef SIFT_TESTING
#include "fmgr.h"
#include "utils/builtins.h"
#endif

typedef struct Hooks
{
	planner_hook_type planner;
#if PG_VERSION_NUM < 190000
	get_relation_info_hook_type rel_info;
#else
	build_simple_rel_hook_type simple_rel;
#endif
	set_rel_pathlist_hook_type rel_paths;
	set_join_pathlist_hook_type join_paths;
	create_upper_paths_hook_type upper_paths;
	ExecutorStart_hook_type start;
	ExecutorRun_hook_type run;
	ExecutorFinish_hook_type finish;
} Hooks;

/* what was installed before the library, and the chains of its subsystems */
static Hooks before,
			sift;

typedef struct Listener
{
	XactCallback xact;
	SubXactCallback sub;
	void	   *arg;
} Listener;

/* every site of the library that listens does so once a backend */
#define SIFT_XACT_LISTENERS		128
#define SIFT_XACT_WORDS			(SIFT_XACT_LISTENERS / 64)
StaticAssertDecl(SIFT_XACT_LISTENERS % 64 == 0, "SIFT_XACT_LISTENERS must be a multiple of 64");

static Listener listeners[SIFT_XACT_LISTENERS];
static int	nlisteners;
static uint64 xact_mask[SIFT_XACT_WORDS];
static uint64 subxact_mask[SIFT_XACT_WORDS];
static uint64 dirty_xact_mask[SIFT_XACT_WORDS];
static uint64 statement_xact_mask[SIFT_XACT_WORDS];
static TimestampTz statement_start;

typedef struct SyscacheListener
{
	int			cacheid;
	SyscacheCallbackFunction fn;
	Datum		arg;
} SyscacheListener;

#define SIFT_SYSCACHE_LISTENERS	64
static SyscacheListener syscache_listeners[SIFT_SYSCACHE_LISTENERS];
static int	nsyscache_listeners;

static inline void
xmask_set(uint64 m[SIFT_XACT_WORDS], int i)
{
	m[i >> 6] |= UINT64CONST(1) << (i & 63);
}

static inline bool
xmask_has(const uint64 m[SIFT_XACT_WORDS], int i)
{
	return (m[i >> 6] & (UINT64CONST(1) << (i & 63))) != 0;
}

#ifdef SIFT_TESTING
static uint64 dispatches;

PG_FUNCTION_INFO_V1(sift_test_xact_dispatches);

Datum
sift_test_xact_dispatches(PG_FUNCTION_ARGS)
{
	PG_RETURN_INT64(dispatches);
}
#endif

void
sift_xact_touch(void)
{
	for (int w = 0; w < SIFT_XACT_WORDS; w++)
		dirty_xact_mask[w] |= xact_mask[w] | subxact_mask[w];
}

void
sift_xact_touch_callback(int listener)
{
	xmask_set(dirty_xact_mask, listener);
}

#define PLAIN_CACHE_SIZE 256

typedef struct PlainRelSlot
{
	Oid			relid;
	uint64		gen;
	bool		plain;
} PlainRelSlot;

static PlainRelSlot plain_rels[PLAIN_CACHE_SIZE];
static uint64 plain_rel_gen = 1;
static bool plan_bypass;

void
sift_dispatch_invalidate(void)
{
	plain_rel_gen++;
}

static void
plain_rel_inval(Datum arg, int cacheid, uint32 hashvalue)
{
	plain_rel_gen++;
}

static bool
rel_is_plain(Oid relid)
{
	const uint64 gen = plain_rel_gen;
	PlainRelSlot *slot;
	Relation	rel;
	const SiftCatalog *cat;
	bool		plain;

	if (!OidIsValid(relid))
		return true;
	slot = &plain_rels[relid & (PLAIN_CACHE_SIZE - 1)];
	if (slot->relid == relid && slot->gen == gen)
		return slot->plain;
	rel = RelationIdGetRelation(relid);
	if (!RelationIsValid(rel))
		return false;
	cat = sift_catalog();
	plain = (rel->rd_rel->relkind == RELKIND_RELATION || rel->rd_rel->relkind == RELKIND_MATVIEW) &&
		!rel->rd_rel->relhassubclass &&
		rel->rd_rel->relam != cat->tbl_am;
	if (plain && rel->rd_rel->relhasindex)
	{
		List	   *indexes = RelationGetIndexList(rel);
		ListCell   *lc;

		foreach(lc, indexes)
		{
			Oid			relam = sift_relid_relam(lfirst_oid(lc));

			if (relam == cat->am || relam == cat->col_am)
			{
				plain = false;
				break;
			}
		}
		list_free(indexes);
	}
	RelationClose(rel);
	if (plain_rel_gen == gen)
	{
		slot->relid = relid;
		slot->gen = gen;
		slot->plain = plain;
	}
	return plain;
}

static bool
plain_walker(Node *node, void *context)
{
	if (node == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(node, false);
	switch (nodeTag(node))
	{
		case T_Var:
		case T_Const:
		case T_Param:
			return false;
		case T_FuncExpr:
			if (((const FuncExpr *) node)->funcid >= FirstNormalObjectId)
				return true;
			break;
		case T_OpExpr:
		case T_DistinctExpr:
		case T_NullIfExpr:
			if (((const OpExpr *) node)->opno >= FirstNormalObjectId)
				return true;
			break;
		case T_ScalarArrayOpExpr:
			if (((const ScalarArrayOpExpr *) node)->opno >= FirstNormalObjectId)
				return true;
			break;
		case T_Aggref:
			if (((const Aggref *) node)->aggfnoid >= FirstNormalObjectId)
				return true;
			break;
		case T_WindowFunc:
			if (((const WindowFunc *) node)->winfnoid >= FirstNormalObjectId)
				return true;
			break;
		case T_RowCompareExpr:
			foreach_oid(opno, ((const RowCompareExpr *) node)->opnos)
				if (opno >= FirstNormalObjectId)
					return true;
			break;
		case T_RangeTblEntry:
			{
				const RangeTblEntry *rte = (const RangeTblEntry *) node;

				if (rte->rtekind == RTE_RELATION)
					return !rel_is_plain(rte->relid) || rte->tablesample != NULL || rte->securityQuals != NIL;
				return false;
			}
		case T_Query:
			return query_tree_walker((Query *) node, plain_walker, context, QTW_EXAMINE_RTES_BEFORE | QTW_IGNORE_JOINALIASES);
		default:
			break;
	}
	return expression_tree_walker(node, plain_walker, context);
}

static bool
query_is_plain(Query *parse)
{
	if (sift_explain_refusals || sift_store_ops_any_am() || parse->utilityStmt != NULL)
		return false;
	return !query_tree_walker(parse, plain_walker, NULL, QTW_EXAMINE_RTES_BEFORE | QTW_IGNORE_JOINALIASES);
}

static PlannedStmt *
entry_planner(SIFT_PLANNER_PARAMS)
{
	bool		prev_bypass;
	bool		bypass;
	PlannedStmt *stmt;

	if (!sift_db_has_extension())
		return before.planner ? before.planner(SIFT_PLANNER_ARGS(parse)) : standard_planner(SIFT_PLANNER_ARGS(parse));
	bypass = query_is_plain(parse);
	prev_bypass = plan_bypass;
	plan_bypass = bypass;
	if (!bypass)
		sift_meta_plan_cache_begin();
	PG_TRY();
	{
		if (bypass)
			stmt = before.planner ? before.planner(SIFT_PLANNER_ARGS(parse)) : standard_planner(SIFT_PLANNER_ARGS(parse));
		else
			stmt = sift.planner(SIFT_PLANNER_ARGS(parse));
	}
	PG_FINALLY();
	{
		if (!bypass)
			sift_meta_plan_cache_end();
		plan_bypass = prev_bypass;
	}
	PG_END_TRY();
	return stmt;
}

#ifdef SIFT_TESTING
SiftPlanWork *sift_plan_work;
static SiftPlanWork last_work;

static PlannedStmt *
test_planner(SIFT_PLANNER_PARAMS)
{
	SiftPlanWork work = {0};
	SiftPlanWork *parent = sift_plan_work;
	PlannedStmt *stmt;

	sift_plan_work = &work;
	PG_TRY();
	{
		stmt = entry_planner(SIFT_PLANNER_ARGS(parse));
		last_work = work;
	}
	PG_FINALLY();
	{
		sift_plan_work = parent;
	}
	PG_END_TRY();
	return stmt;
}

PG_FUNCTION_INFO_V1(sift_test_plan_work);

Datum
sift_test_plan_work(PG_FUNCTION_ARGS)
{
	PG_RETURN_TEXT_P(cstring_to_text(psprintf(UINT64_FORMAT "," UINT64_FORMAT "," UINT64_FORMAT "," UINT64_FORMAT "," UINT64_FORMAT "," UINT64_FORMAT,
											 last_work.joins, last_work.specs, last_work.legs, last_work.btrees, last_work.lateral_copies, last_work.plan_passes)));
}
#endif

#if PG_VERSION_NUM < 190000
static void
entry_rel_info(PlannerInfo *root, Oid relid, bool inhparent, RelOptInfo *rel)
{
	if (!plan_bypass && sift_db_has_extension())
		sift.rel_info(root, relid, inhparent, rel);
	else if (before.rel_info)
		before.rel_info(root, relid, inhparent, rel);
}
#else
static void
entry_simple_rel(PlannerInfo *root, RelOptInfo *rel, RangeTblEntry *rte)
{
	if (!plan_bypass && sift_db_has_extension())
		sift.simple_rel(root, rel, rte);
	else if (before.simple_rel)
		before.simple_rel(root, rel, rte);
}
#endif

static void
entry_rel_paths(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte)
{
	if (!plan_bypass && sift_db_has_extension())
	{
		sift_meta_plan_cache_begin_glob(root->glob);
		PG_TRY();
		{
			sift.rel_paths(root, rel, rti, rte);
		}
		PG_FINALLY();
		{
			sift_meta_plan_cache_end_glob(true);
		}
		PG_END_TRY();
	}
	else if (before.rel_paths)
		before.rel_paths(root, rel, rti, rte);
}

static void
entry_join_paths(PlannerInfo *root, RelOptInfo *joinrel, RelOptInfo *outerrel, RelOptInfo *innerrel, JoinType jointype, JoinPathExtraData *extra)
{
	if (!plan_bypass && sift_db_has_extension())
	{
		sift_meta_plan_cache_begin_glob(root->glob);
		PG_TRY();
		{
			sift.join_paths(root, joinrel, outerrel, innerrel, jointype, extra);
		}
		PG_FINALLY();
		{
			sift_meta_plan_cache_end_glob(true);
		}
		PG_END_TRY();
	}
	else if (before.join_paths)
		before.join_paths(root, joinrel, outerrel, innerrel, jointype, extra);
}

static void
entry_upper_paths(PlannerInfo *root, UpperRelationKind stage, RelOptInfo *input, RelOptInfo *output, void *extra)
{
	if (!plan_bypass && sift_db_has_extension())
	{
		sift_meta_plan_cache_begin_glob(root->glob);
		PG_TRY();
		{
			sift.upper_paths(root, stage, input, output, extra);
		}
		PG_FINALLY();
		{
			sift_meta_plan_cache_end_glob(true);
		}
		PG_END_TRY();
	}
	else if (before.upper_paths)
		before.upper_paths(root, stage, input, output, extra);
}

/* A single IndexScan has no node for the startup hooks to prepare. */
static inline bool
index_lookup(const PlannedStmt *stmt)
{
	return stmt->commandType == CMD_SELECT && !stmt->hasModifyingCTE &&
		!stmt->parallelModeNeeded && stmt->subplans == NIL && IsA(stmt->planTree, IndexScan);
}

static void
entry_start(QueryDesc *qd, int eflags)
{
	if (sift_db_has_extension() && !index_lookup(qd->plannedstmt))
	{
		sift.start(qd, eflags);
		sift_agg_fuse_dependencies(qd->estate, qd->planstate);
	}
	else if (before.start)
		before.start(qd, eflags);
	else
		standard_ExecutorStart(qd, eflags);
}

static void
entry_run(SIFT_RUN_PARAMS)
{
	if (sift_db_has_extension())
	{
		if (count != 0 || sift_agg_fuse_run_active())
		{
			SiftAggFuseRunScope fuse_run;

			sift_agg_fuse_run_enter(&fuse_run, qd != NULL ? qd->estate : NULL, count != 0);
			PG_TRY();
			{
				sift.run(SIFT_RUN_ARGS);
			}
			PG_FINALLY();
			{
				sift_agg_fuse_run_leave(&fuse_run);
			}
			PG_END_TRY();
		}
		else
			sift.run(SIFT_RUN_ARGS);
	}
	else if (before.run)
		before.run(SIFT_RUN_ARGS);
	else
		standard_ExecutorRun(SIFT_RUN_ARGS);
}

static void
entry_finish(QueryDesc *qd)
{
	if (sift_db_has_extension())
		sift.finish(qd);
	else if (before.finish)
		before.finish(qd);
	else
		standard_ExecutorFinish(qd);
}

/* The callbacks of the sites the transaction touched, in the order PostgreSQL calls its own: the last registered first. Each runs whatever the catalog says now: a DROP EXTENSION the
 * transaction rolls back still leaves the memory and the shared locks of the sites to give back */
static void
xact_entry(XactEvent event, void *arg)
{
	uint64		pending[SIFT_XACT_WORDS];
	bool		any = false;

	if (memcmp(statement_xact_mask, (uint64[SIFT_XACT_WORDS]) {0}, sizeof(statement_xact_mask)) != 0 &&
		statement_start != GetCurrentStatementStartTimestamp())
		memset(statement_xact_mask, 0, sizeof(statement_xact_mask));
	for (int w = 0; w < SIFT_XACT_WORDS; w++)
	{
		pending[w] = (dirty_xact_mask[w] | statement_xact_mask[w]) & xact_mask[w];
		any |= pending[w] != 0;
	}
	if (any)
	{
#ifdef SIFT_TESTING
		dispatches++;
#endif
		for (int i = nlisteners - 1; i >= 0; i--)
			if (xmask_has(pending, i))
				listeners[i].xact(event, listeners[i].arg);
		if (sift_xact_is_end(event))
			memset(dirty_xact_mask, 0, sizeof(dirty_xact_mask));
	}
	if (event == XACT_EVENT_PRE_COMMIT || event == XACT_EVENT_PRE_PREPARE)
		sift_derived_flush_requests();
}

static void
subxact_entry(SubXactEvent event, SubTransactionId sub, SubTransactionId parent, void *arg)
{
	uint64		pending[SIFT_XACT_WORDS];
	bool		any = false;

	for (int w = 0; w < SIFT_XACT_WORDS; w++)
	{
		pending[w] = dirty_xact_mask[w] & subxact_mask[w];
		any |= pending[w] != 0;
	}
	if (!any)
		return;
	for (int i = nlisteners - 1; i >= 0; i--)
		if (xmask_has(pending, i))
			listeners[i].sub(event, sub, parent, listeners[i].arg);
}

static int
register_listener(Listener l)
{
	SIFT_INVARIANT(nlisteners < SIFT_XACT_LISTENERS, "more callbacks of the ends of transactions than the %d sites of the library", SIFT_XACT_LISTENERS);
	if (l.xact != NULL)
		xmask_set(xact_mask, nlisteners);
	else
		xmask_set(subxact_mask, nlisteners);
	if (IsTransactionState())
		xmask_set(dirty_xact_mask, nlisteners);
	listeners[nlisteners] = l;
	return nlisteners++;
}

int
sift_xact_callback(XactCallback fn, void *arg)
{
	return register_listener((Listener) {.xact = fn,.arg = arg});
}

void
sift_xact_keep_for_statement(XactCallback fn)
{
	TimestampTz start = GetCurrentStatementStartTimestamp();

	if (statement_start != start)
		memset(statement_xact_mask, 0, sizeof(statement_xact_mask));
	statement_start = start;
	for (int i = 0; i < nlisteners; i++)
		if (listeners[i].xact == fn)
			xmask_set(statement_xact_mask, i);
}

void
sift_subxact_callback(SubXactCallback fn, void *arg)
{
	register_listener((Listener) {.sub = fn,.arg = arg});
}

static void
syscache_entry(Datum arg pg_attribute_unused(), int cacheid, uint32 hashvalue)
{
	const int	n = nsyscache_listeners;

	for (int i = 0; i < n; i++)
		if (syscache_listeners[i].cacheid == cacheid)
			syscache_listeners[i].fn(syscache_listeners[i].arg, cacheid, hashvalue);
}

void
sift_syscache_register(int cacheid, SyscacheCallbackFunction fn, Datum arg)
{
	bool		have_cacheid = false;

	for (int i = 0; i < nsyscache_listeners; i++)
	{
		if (syscache_listeners[i].cacheid == cacheid)
		{
			have_cacheid = true;
			if (syscache_listeners[i].fn == fn && syscache_listeners[i].arg == arg)
				return;
		}
	}
	SIFT_INVARIANT(nsyscache_listeners < SIFT_SYSCACHE_LISTENERS,
				   "more syscache listeners than the %d slots of core/dispatch.c", SIFT_SYSCACHE_LISTENERS);
	if (!have_cacheid)
		CacheRegisterSyscacheCallback(cacheid, syscache_entry, (Datum) 0);
	syscache_listeners[nsyscache_listeners++] = (SyscacheListener) {cacheid, fn, arg};
}

void
sift_dispatch_begin(void)
{
	before = (Hooks) {
		.planner = planner_hook,
#if PG_VERSION_NUM < 190000
		.rel_info = get_relation_info_hook,
#else
		.simple_rel = build_simple_rel_hook,
#endif
		.rel_paths = set_rel_pathlist_hook,
		.join_paths = set_join_pathlist_hook,
		.upper_paths = create_upper_paths_hook,
		.start = ExecutorStart_hook,
		.run = ExecutorRun_hook,
		.finish = ExecutorFinish_hook,
	};
	RegisterXactCallback(xact_entry, NULL);
	RegisterSubXactCallback(subxact_entry, NULL);
}

/* A point whose hook a subsystem took gets the entry; the chain of the subsystems stays where the entry calls it */
#define TAKE(hook, field, entry) \
	do { sift.field = (hook); if ((hook) != before.field) (hook) = (entry); } while (0)

void
sift_dispatch_end(void)
{
#ifdef SIFT_TESTING
	TAKE(planner_hook, planner, test_planner);
#else
	TAKE(planner_hook, planner, entry_planner);
#endif
#if PG_VERSION_NUM < 190000
	TAKE(get_relation_info_hook, rel_info, entry_rel_info);
#else
	TAKE(build_simple_rel_hook, simple_rel, entry_simple_rel);
#endif
	TAKE(set_rel_pathlist_hook, rel_paths, entry_rel_paths);
	TAKE(set_join_pathlist_hook, join_paths, entry_join_paths);
	TAKE(create_upper_paths_hook, upper_paths, entry_upper_paths);
	TAKE(ExecutorStart_hook, start, entry_start);
	TAKE(ExecutorRun_hook, run, entry_run);
	TAKE(ExecutorFinish_hook, finish, entry_finish);
	sift_syscache_register(RELOID, plain_rel_inval, (Datum) 0);
	sift_syscache_register(INDEXRELID, plain_rel_inval, (Datum) 0);
}
