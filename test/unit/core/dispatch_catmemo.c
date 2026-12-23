/*
 * test/unit/core/dispatch_catmemo.c - unit tests for:
 *   - SiftCatMemo (core/catmemo.h): state-keyed and syscache-keyed begin/valid/inval/wrap
 *   - core/dispatch.c: sift_syscache_register() multiplexing & capacity boundary (at_limit vs over_limit),
 *     and SIFT_XACT_LISTENERS = 128 multi-word xact/subxact/statement dispatch & boundary.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "access/transam.h"
#include "access/xact.h"
#include "datatype/timestamp.h"
#include "executor/executor.h"
#include "optimizer/paths.h"
#include "optimizer/plancat.h"
#include "optimizer/planner.h"
#include "storage/sinval.h"
#include "utils/inval.h"
#include "utils/syscache.h"

#include "test/common/check.h"
#include "test/common/pgshim.h"
#include "test/common/pgtry.h"

/* Controllable backend state before including core/dispatch.c and core/catmemo.h */
static TransactionId stub_top_xid = InvalidTransactionId;
static SubTransactionId stub_sub = TopSubTransactionId;
static CommandId stub_cid = FirstCommandId;
static TimestampTz stub_stmt_start = 100;
static uint64 accept_inval_calls;

uint64		SharedInvalidMessageCounter = 10;
bool		sift_explain_refusals = false;
planner_hook_type planner_hook = NULL;
#if PG_VERSION_NUM < 190000
get_relation_info_hook_type get_relation_info_hook = NULL;
#else
build_simple_rel_hook_type build_simple_rel_hook = NULL;
#endif
set_rel_pathlist_hook_type set_rel_pathlist_hook = NULL;
set_join_pathlist_hook_type set_join_pathlist_hook = NULL;
create_upper_paths_hook_type create_upper_paths_hook = NULL;
ExecutorStart_hook_type ExecutorStart_hook = NULL;
ExecutorRun_hook_type ExecutorRun_hook = NULL;
ExecutorFinish_hook_type ExecutorFinish_hook = NULL;

TransactionId
GetTopTransactionIdIfAny(void)
{
	return stub_top_xid;
}

SubTransactionId
GetCurrentSubTransactionId(void)
{
	return stub_sub;
}

CommandId
GetCurrentCommandId(bool used)
{
	(void) used;
	return stub_cid;
}

void
AcceptInvalidationMessages(void)
{
	accept_inval_calls++;
}

TimestampTz
GetCurrentStatementStartTimestamp(void)
{
	return stub_stmt_start;
}

typedef struct PgSyscacheSlot
{
	int			cacheid;
	SyscacheCallbackFunction fn;
	Datum		arg;
} PgSyscacheSlot;

static PgSyscacheSlot pg_syscache_slots[64];
static int	pg_syscache_count;

void
CacheRegisterSyscacheCallback(int cacheid, SyscacheCallbackFunction func, Datum arg)
{
	SIFT_CHECK(pg_syscache_count < lengthof(pg_syscache_slots));
	pg_syscache_slots[pg_syscache_count++] = (PgSyscacheSlot) {cacheid, func, arg};
}

static void
fire_pg_syscache(int cacheid, uint32 hashvalue)
{
	for (int i = 0; i < pg_syscache_count; i++)
		if (pg_syscache_slots[i].cacheid == cacheid)
			pg_syscache_slots[i].fn(pg_syscache_slots[i].arg, cacheid, hashvalue);
}

static XactCallback pg_xact_cb;
static void *pg_xact_arg;
static SubXactCallback pg_subxact_cb;
static void *pg_subxact_arg;

void
RegisterXactCallback(XactCallback callback, void *arg)
{
	pg_xact_cb = callback;
	pg_xact_arg = arg;
}

void
RegisterSubXactCallback(SubXactCallback callback, void *arg)
{
	pg_subxact_cb = callback;
	pg_subxact_arg = arg;
}

/* Override weak pgshim stubs so dispatch.c's definitions link cleanly */
#define sift_xact_touch dispatch_sift_xact_touch
#define sift_xact_callback dispatch_sift_xact_callback
#define sift_subxact_callback dispatch_sift_subxact_callback
#define sift_syscache_register dispatch_sift_syscache_register

#include "core/dispatch.c"
#include "core/catmemo.h"

/* Stubs needed by core/dispatch.c */
static SiftCatalog stub_catalog;

const SiftCatalog *
sift_catalog(void)
{
	return &stub_catalog;
}

bool
sift_catalog_absent(void)
{
	return true;
}

bool
sift_store_ops_any_am(void)
{
	return false;
}

Relation
RelationIdGetRelation(Oid relationId)
{
	(void) relationId;
	return NULL;
}

void
RelationClose(Relation relation)
{
	(void) relation;
}

List *
RelationGetIndexList(Relation relation)
{
	(void) relation;
	return NIL;
}

PlannedStmt *
standard_planner(Query *parse, const char *query_string, int cursorOptions, ParamListInfo boundParams)
{
	(void) parse;
	(void) query_string;
	(void) cursorOptions;
	(void) boundParams;
	return NULL;
}

void
standard_ExecutorStart(QueryDesc *queryDesc, int eflags)
{
	(void) queryDesc;
	(void) eflags;
}

void
standard_ExecutorRun(QueryDesc *queryDesc, ScanDirection direction, uint64 count)
{
	(void) queryDesc;
	(void) direction;
	(void) count;
}

void
standard_ExecutorFinish(QueryDesc *queryDesc)
{
	(void) queryDesc;
}

bool
query_tree_walker_impl(Query *query, bool (*walker) (), void *context, int flags)
{
	(void) query;
	(void) walker;
	(void) context;
	(void) flags;
	return false;
}

bool
expression_tree_walker_impl(Node *node, bool (*walker) (), void *context)
{
	(void) node;
	(void) walker;
	(void) context;
	return false;
}

void
sift_ring_test_note(const char *site, uint32 at)
{
	(void) site;
	(void) at;
}

uint32_t	sift_ring_test_start = 0;

/* ---- SiftCatMemo tests ---- */
static void
test_catmemo_state_and_syscache(void)
{
	SiftCatMemo state_memo = {0};
	SiftCatMemo sys_memo = SIFT_CATMEMO_SYSCACHES(AMOPSTRATEGY, OPEROID);
	uint64		g;

	/* State memo: clean read without an XID */
	stub_top_xid = InvalidTransactionId;
	SharedInvalidMessageCounter = 42;
	accept_inval_calls = 0;
	g = sift_catmemo_begin(&state_memo);
	SIFT_CHECK(accept_inval_calls == 1 && sift_catmemo_valid(&state_memo, g));

	/* Sinval counter bump mid-read invalidates publish */
	SharedInvalidMessageCounter = 43;
	SIFT_CHECK(!sift_catmemo_valid(&state_memo, g));

	/* XID assigned mid-read invalidates publish */
	g = sift_catmemo_begin(&state_memo);
	stub_top_xid = 1001;
	SIFT_CHECK(!sift_catmemo_valid(&state_memo, g));

	/* With an XID the memo keeps its entries until the command or the subtransaction changes */
	g = sift_catmemo_begin(&state_memo);
	SIFT_CHECK(sift_catmemo_begin(&state_memo) == g && sift_catmemo_valid(&state_memo, g));
	stub_cid++;
	SIFT_CHECK(!sift_catmemo_valid(&state_memo, g));
	g = sift_catmemo_begin(&state_memo);
	stub_sub++;
	SIFT_CHECK(!sift_catmemo_valid(&state_memo, g));

	/* Back to an earlier state is a new generation: a rolled-back transaction leaves nothing behind */
	g = sift_catmemo_begin(&state_memo);
	stub_top_xid = InvalidTransactionId;
	stub_sub = TopSubTransactionId;
	stub_cid = FirstCommandId;
	SIFT_CHECK(!sift_catmemo_valid(&state_memo, g));

	/* Syscache memo: registers its caches once, caches inside an XID transaction, invalidated by their callbacks */
	pg_syscache_count = 0;
	nsyscache_listeners = 0;
	stub_top_xid = 1002;
	g = sift_catmemo_begin(&sys_memo);
	SIFT_CHECK(pg_syscache_count == 2 && nsyscache_listeners == 2);
	stub_cid++;
	SIFT_CHECK(sift_catmemo_begin(&sys_memo) == g && pg_syscache_count == 2 && nsyscache_listeners == 2);
	fire_pg_syscache(OPEROID, 0);
	SIFT_CHECK(!sift_catmemo_valid(&sys_memo, g));
	g = sift_catmemo_begin(&sys_memo);
	sift_catmemo_inval(PointerGetDatum(&sys_memo), AMOPSTRATEGY, 0);
	SIFT_CHECK(!sift_catmemo_valid(&sys_memo, g));
	stub_top_xid = InvalidTransactionId;

	/* Ring slot wraps cleanly at uint32 boundary */
	state_memo.ring.count = UINT32_MAX - 1;
	SIFT_CHECK(SIFT_CATMEMO_SLOT(state_memo, 8) == 6);
	SIFT_CHECK(SIFT_CATMEMO_SLOT(state_memo, 8) == 7);
	SIFT_CHECK(SIFT_CATMEMO_SLOT(state_memo, 8) == 0);
}

/* ---- Multiplexer & capacity boundary tests ---- */
static int	relo_hits[16];
static int	other_hits;
static int	xact_hits[SIFT_XACT_LISTENERS];
static int	sub_hits[SIFT_XACT_LISTENERS];

static void
on_rel_inval(Datum arg, int cacheid, uint32 hashvalue)
{
	(void) cacheid;
	(void) hashvalue;
	relo_hits[DatumGetInt32(arg)]++;
}

static void
on_other_inval(Datum arg, int cacheid, uint32 hashvalue)
{
	(void) arg;
	(void) cacheid;
	(void) hashvalue;
	other_hits++;
}

static void
on_dummy_inval(Datum arg, int cacheid, uint32 hashvalue)
{
	(void) arg;
	(void) cacheid;
	(void) hashvalue;
}

static void
on_xact_idx(XactEvent event, void *arg)
{
	(void) event;
	xact_hits[(int) (intptr_t) arg]++;
}

static void
on_sub_idx(SubXactEvent event, SubTransactionId sub, SubTransactionId parent, void *arg)
{
	(void) event;
	(void) sub;
	(void) parent;
	sub_hits[(int) (intptr_t) arg]++;
}

static void
test_syscache_multiplexer_and_xact_limits(void)
{
	pg_syscache_count = 0;
	nsyscache_listeners = 0;
	nlisteners = 0;
	memset(xact_mask, 0, sizeof(xact_mask));
	memset(subxact_mask, 0, sizeof(subxact_mask));
	memset(dirty_xact_mask, 0, sizeof(dirty_xact_mask));
	memset(statement_xact_mask, 0, sizeof(statement_xact_mask));

	sift_dispatch_begin();
	sift_dispatch_end();

	/* 12 RELOID listeners collapse onto the single RELOID PG syscache slot */
	for (int i = 0; i < 12; i++)
		sift_syscache_register(RELOID, on_rel_inval, Int32GetDatum(i));
	/* Duplicate registration is a no-op */
	sift_syscache_register(RELOID, on_rel_inval, Int32GetDatum(0));
	sift_syscache_register(AMOID, on_other_inval, (Datum) 0);

	/* Only RELOID, INDEXRELID (from dispatch_end), and AMOID took PG slots (3 total, not 15) */
	SIFT_CHECKF(pg_syscache_count == 3, "expected 3 PG syscache slots, got %d", pg_syscache_count);

	fire_pg_syscache(RELOID, 123);
	for (int i = 0; i < 12; i++)
		SIFT_CHECK(relo_hits[i] == 1);
	SIFT_CHECK(other_hits == 0);

	fire_pg_syscache(AMOID, 0);
	SIFT_CHECK(other_hits == 1);

	/* Fill syscache listeners up to SIFT_SYSCACHE_LISTENERS (at_limit) */
	while (nsyscache_listeners < SIFT_SYSCACHE_LISTENERS)
		sift_syscache_register(PROCOID, on_dummy_inval, Int32GetDatum(nsyscache_listeners));
	SIFT_CHECK(nsyscache_listeners == SIFT_SYSCACHE_LISTENERS);

#ifndef USE_ASSERT_CHECKING
	{
		volatile bool over_sys = false;

		PG_TRY();
		{
			sift_syscache_register(PROCOID, on_dummy_inval, Int32GetDatum(9999));
		}
		PG_CATCH();
		{
			over_sys = true;
		}
		PG_END_TRY();
		SIFT_CHECKF(over_sys, "over_limit: expected syscache registration past %d to fail", SIFT_SYSCACHE_LISTENERS);
	}
#endif

	/* Fill xact/subxact listeners up to SIFT_XACT_LISTENERS = 128 (at_limit, spanning both 64-bit mask words) */
	for (int i = 0; i < SIFT_XACT_LISTENERS - 1; i++)
		sift_xact_callback(on_xact_idx, (void *) (intptr_t) i);
	sift_subxact_callback(on_sub_idx, (void *) (intptr_t) (SIFT_XACT_LISTENERS - 1));
	SIFT_CHECK(nlisteners == SIFT_XACT_LISTENERS);

	sift_xact_touch();
	pg_subxact_cb(SUBXACT_EVENT_COMMIT_SUB, 2, 1, pg_subxact_arg);
	SIFT_CHECK(sub_hits[SIFT_XACT_LISTENERS - 1] == 1);
	pg_xact_cb(XACT_EVENT_COMMIT, pg_xact_arg);
	SIFT_CHECK(xact_hits[0] == 1 && xact_hits[64] == 1 && xact_hits[SIFT_XACT_LISTENERS - 2] == 1);

	/* Keep-for-statement in second 64-bit word works across internal commits */
	sift_xact_keep_for_statement(on_xact_idx);
	pg_xact_cb(XACT_EVENT_COMMIT, pg_xact_arg);
	SIFT_CHECK(xact_hits[64] == 2 && xact_hits[SIFT_XACT_LISTENERS - 2] == 2);

#ifndef USE_ASSERT_CHECKING
	{
		volatile bool over_xact = false;

		PG_TRY();
		{
			sift_xact_callback(on_xact_idx, NULL);
		}
		PG_CATCH();
		{
			over_xact = true;
		}
		PG_END_TRY();
		SIFT_CHECKF(over_xact, "over_limit: expected xact listener past %d to fail", SIFT_XACT_LISTENERS);
	}
#endif
}

int
main(void)
{
	pgshim_error_hook = pgtry_throw;
	test_catmemo_state_and_syscache();
	test_syscache_multiplexer_and_xact_limits();
	pgshim_error_hook = NULL;
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
void sift_agg_two_input_states(void) { pgshim_unreached("sift_agg_two_input_states"); }
bool sift_am_oid_is_derived(Oid am) { pgshim_unreached("sift_am_oid_is_derived"); }
Oid sift_derived_base_oid(Relation heap, Oid indexoid) { pgshim_unreached("sift_derived_base_oid"); }
void sift_derived_kind(void) { pgshim_unreached("sift_derived_kind"); }
void sift_derived_ledger_first(void) { pgshim_unreached("sift_derived_ledger_first"); }
void sift_f2_maint_wake(void) { pgshim_unreached("sift_f2_maint_wake"); }
void sift_f2_queue_refresh(void) { pgshim_unreached("sift_f2_queue_refresh"); }
void sift_f2_queue_refresh_wake(void) { pgshim_unreached("sift_f2_queue_refresh_wake"); }
void sift_horizon_read_guard(void) { pgshim_unreached("sift_horizon_read_guard"); }
void sift_horizon_read_unguard(void) { pgshim_unreached("sift_horizon_read_unguard"); }
bool sift_is_agg_scan(const CustomScan *cs) { pgshim_unreached("sift_is_agg_scan"); }
void sift_maint_rel_obs_note_trigger(Oid db, Oid rel, SiftDerivedTrigger trigger) { pgshim_unreached("sift_maint_rel_obs_note_trigger"); }
void sift_maint_rel_purge(SiftMaintShmem *m, Oid db, Oid rel) { pgshim_unreached("sift_maint_rel_purge"); }
SiftMaintShmem *sift_maint_table(void) { pgshim_unreached("sift_maint_table"); }
void sift_preagg_request_lookup(void) { pgshim_unreached("sift_preagg_request_lookup"); }
void sift_run_in_subxact(void) { pgshim_unreached("sift_run_in_subxact"); }
void sift_struct_read_active(void) { pgshim_unreached("sift_struct_read_active"); }
void sift_struct_read_end(void) { pgshim_unreached("sift_struct_read_end"); }
void sift_struct_read_lock(void) { pgshim_unreached("sift_struct_read_lock"); }
void sift_subxact_warn_free(void) { pgshim_unreached("sift_subxact_warn_free"); }
void sift_try_index_open_nowait(void) { pgshim_unreached("sift_try_index_open_nowait"); }
