#include "postgres/ffi.h"
#include "postgres/guard.h"
#include <pthread.h>
#include <unistd.h>
#include "access/table.h"
#include "common/hashfn.h"
#include "storage/bufmgr.h"
#include "storage/buffile.h"
#include "utils/fmgroids.h"
#include "utils/rel.h"
#include "utils/backend_status.h"
#include "catalog/pg_operator_d.h"
#include "nodes/makefuncs.h"
#include "utils/lsyscache.h"
#include "utils/array.h"
#include "executor/executor.h"
#include "executor/nodeAgg.h"
#include "core/compat.h"
#include "bm25/query/query.h"
#include "col/hll.h"
#include "col/ffi.h"
#include "core/f1/page.h"
#include "core/f2/meta.h"
#include "core/limits.h"
#include "core/cachebudget.h"
#include "core/sift.h"
#include "core/runtime.h"
#include "core/span.h"

SiftFfiFrame *sift_ffi_top = NULL;
SiftFfiFrame **sift_ffi_frame_slot(void) { return &sift_ffi_top; }
void
sift_cb_raise_ed(void *ed, bool rethrow)
{
	if (rethrow)
		sift_error_rethrow((const ErrorData *) ed);
	sift_error_throw((const ErrorData *) ed);
}
static double
osa_sample_col(bool arr, double frac, int n, int z, double lo, double hi)
{
	ExprContext *ec = CreateStandaloneExprContext();
	MemoryContext old = MemoryContextSwitchTo(ec->ecxt_per_tuple_memory);
	SortGroupClause ord = {
		.type = T_SortGroupClause,
		.tleSortGroupRef = 1,
		.sortop = Float8LessOperator,
		.eqop = get_equality_op_for_ordering_op(Float8LessOperator, NULL)
	};
	TargetEntry *in = makeTargetEntry(
		(Expr *) makeConst(FLOAT8OID, -1, InvalidOid, sizeof(double), 0, true, FLOAT8PASSBYVAL),
		1, NULL, false);
	Aggref ref = {.xpr.type = T_Aggref, .args = list_make1(in), .aggorder = list_make1(&ord)};
	AggStatePerTransData pt = {.aggref = &ref};
	AggStatePerAggData pa = {.aggref = &ref};
	AggState as = {.ss.ps.type = T_AggState, .curaggcontext = ec, .curpertrans = &pt};
	FmgrInfo fn;
	LOCAL_FCINFO(fc, 3);
	Datum st = 0;
	Datum fr = Float8GetDatum(frac);
	Datum res;
	double val;

	in->ressortgroupref = 1;
	fmgr_info(F_ORDERED_SET_TRANSITION, &fn);
	InitFunctionCallInfoData(*fc, &fn, 2, InvalidOid, (Node *) &as, NULL);
	for (int i = 0; i < n; i++)
	{
		fc->args[0] = (NullableDatum) {st, i == 0};
		fc->args[1] = (NullableDatum) {Float8GetDatum(i < z ? lo : hi), false};
		st = FunctionCallInvoke(fc);
	}
	as.curpertrans = NULL;
	as.curperagg = &pa;
	fmgr_info(arr ? F_PERCENTILE_CONT_FLOAT8_MULTI_FINAL : F_PERCENTILE_CONT_FLOAT8_FINAL, &fn);
	InitFunctionCallInfoData(*fc, &fn, 3, InvalidOid, (Node *) &as, NULL);
	fc->args[0] = (NullableDatum) {st, false};
	fc->args[1] = (NullableDatum) {arr ? PointerGetDatum(sift_construct_float8_array(&fr, 1)) : fr, false};
	fc->args[2] = (NullableDatum) {0, true};
	res = FunctionCallInvoke(fc);
	val = arr ? ((const double *) ARR_DATA_PTR(DatumGetArrayTypeP(res)))[0] : DatumGetFloat8(res);
	MemoryContextSwitchTo(old);
	FreeExprContext(ec, true);
	return val;
}
SiftStatus
sift_osa_sample(bool arr, double frac, int n, int zeros, double lo, double hi, double *out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(*out = osa_sample_col(arr, frac, n, zeros, lo, hi));
}
void
sift_pg_progress_save(int *cmd, Oid *target, int64 *params)
{
	*cmd = 0;
	*target = InvalidOid;
	memset(params, 0, sizeof(int64) * PGSTAT_NUM_PROGRESS_PARAM);
	if (MyBEEntry != NULL)
	{
		*cmd = (int) MyBEEntry->st_progress_command;
		*target = MyBEEntry->st_progress_command_target;
		memcpy(params, MyBEEntry->st_progress_param, sizeof(int64) * PGSTAT_NUM_PROGRESS_PARAM);
	}
}
static pthread_t sift_ffi_backend;

void sift_ffi_bind_backend(void) { sift_ffi_backend = pthread_self(); }
void sift_ffi_check_backend(void) {
	if (unlikely(!pthread_equal(sift_ffi_backend, pthread_self())))
		sift_rs_wrong_thread();
}
/* Nested entries can share this catch until PostgreSQL installs a nearer one. */
static sigjmp_buf *frame_catch;

bool sift_ffi_frame_push(SiftFfiFrame *f, Relation rel) {
	sift_ffi_check_backend();
	f->prev = sift_ffi_top;
	f->caller_cx = CurrentMemoryContext;
	f->rel = rel;
	sift_ffi_top = f;
	return frame_catch != NULL && frame_catch == PG_exception_stack;
}
void sift_ffi_frame_pop(SiftFfiFrame *f) {
	Assert(sift_ffi_top == f);
	sift_ffi_top = f->prev;
}
void sift_ffi_frame_run(SiftFfiFrame *f, void (*body) (void *), void *arg) {
	sigjmp_buf *const saved = frame_catch;
	PG_TRY();
	{
		frame_catch = PG_exception_stack;
		body(arg);
	}
	PG_CATCH();
	{
		frame_catch = saved;
		sift_ffi_top = f->prev;
		PG_RE_THROW();
	}
	PG_END_TRY();
	frame_catch = saved;
}

static void errbuf_copy_field(char *dst, size_t cap, uint32_t *len_out, const char *src) {
	if (src != NULL) {
		strlcpy(dst, src, cap);
		*len_out = (uint32_t) strlen(dst);
	} else {
		dst[0] = '\0';
		*len_out = 0;
	}
}
static void errbuf_set(SiftErrBuf *err, SiftStatus st, const char *msg, const char *detail, const char *hint) {
	if (err == NULL)
		return;
	err->report = NULL;
	err->status = (uint32_t) st;
	err->arg0 = 0;
	err->arg1 = 0;
	errbuf_copy_field(err->msg, SIFT_RS_ERR_MSG_CAP, &err->msg_len, msg);
	errbuf_copy_field(err->detail, SIFT_RS_ERR_DETAIL_CAP, &err->detail_len, detail);
	errbuf_copy_field(err->hint, SIFT_RS_ERR_HINT_CAP, &err->hint_len, hint);
}
static SiftStatus sqlstate_to_status(int sqlerrcode) {
	switch (sqlerrcode) {
		case ERRCODE_QUERY_CANCELED:
			return SIFT_STATUS_ERR_CANCELED;
		case ERRCODE_OUT_OF_MEMORY:
			return SIFT_STATUS_ERR_OOM;
		case ERRCODE_T_R_SERIALIZATION_FAILURE:
			return SIFT_STATUS_ERR_SERIALIZATION;
		case ERRCODE_INDEX_CORRUPTED:
			return SIFT_STATUS_ERR_CORRUPT_INDEX;
		case ERRCODE_DATA_CORRUPTED:
			return SIFT_STATUS_ERR_CORRUPT_DATA;
		default:
			return SIFT_STATUS_ERR_HOST_PROPAGATE;
	}
}
static SiftStatus capture_error(SiftErrBuf *err, MemoryContext parent) {
	MemoryContext const entered = CurrentMemoryContext;
	int const	sqlstate = geterrcode();
	SiftStatus const st = sqlstate_to_status(sqlstate);
	MemoryContext volatile owner = NULL;
	ErrorData  *volatile report = NULL;
	if (err != NULL) {
		PG_TRY();
		{
			owner = AllocSetContextCreate(parent, "Sift error", ALLOCSET_SMALL_SIZES);
			MemoryContextSwitchTo(owner);
			report = CopyErrorData();
		}
		PG_CATCH();
		{
			if (owner != NULL)
				MemoryContextDelete(owner);
		}
		PG_END_TRY();
		MemoryContextSwitchTo(entered);
	}
	FlushErrorState();
	if (report != NULL)
		errbuf_set(err, st, report->message, report->detail, report->hint);
	else
		errbuf_set(err, st, "out of memory while keeping an error", NULL, NULL);
	if (err != NULL) {
		err->report = report;
		if (st == SIFT_STATUS_ERR_HOST_PROPAGATE)
			err->arg0 = (uint32_t) sqlstate;
	}
	return st;
}
static MemoryContext report_context(void) {
	return sift_ffi_top != NULL ? sift_ffi_top->caller_cx : sift_pg_backend_context();
}
SiftStatus sift_pg_capture_error(SiftErrBuf *err) {
	return capture_error(err, report_context());
}
void sift_pg_attach_report(SiftErrBuf *err, const ErrorData *report, MemoryContext parent) {
	MemoryContext const entered = CurrentMemoryContext;
	sift_ffi_check_backend();
	PG_TRY();
	{
		sift_error_rethrow(report);
	}
	PG_CATCH();
	{
		MemoryContextSwitchTo(entered);
		capture_error(err, parent != NULL ? parent : report_context());
	}
	PG_END_TRY();
}
void sift_pg_raise_status(SiftFfiFrame *frame, SiftStatus st, const SiftErrBuf *err) {
	const char *msg;
	const char *detail;
	const char *hint;
	const char *default_hint = NULL;
	int			sqlstate;
	Relation	rel = frame != NULL ? frame->rel : NULL;
	sift_ffi_check_backend();
	if (err != NULL && err->report != NULL)
		sift_error_rethrow(err->report);
	msg = (err != NULL && err->msg[0] != '\0') ? err->msg : "sift rust engine error";
	detail = (err != NULL && err->detail[0] != '\0') ? err->detail : NULL;
	hint = (err != NULL && err->hint[0] != '\0') ? err->hint : NULL;
	switch (st) {
		case SIFT_STATUS_ERR_CORRUPT_INDEX:
			if (rel != NULL) {
				if (detail != NULL && strncmp(msg, "sift index \"", 12) == 0)
					SIFT_DAMAGE_INDEX(rel,
									  errmsg("%s", msg),
									  errdetail("%s", detail),
									  errhint("REINDEX INDEX %s rebuilds it from the table.",
											  sift_index_ident(rel)));
				else if (detail != NULL)
					SIFT_CORRUPT(rel, "%s (%s)", msg, detail);
				else
					SIFT_CORRUPT(rel, "%s", msg);
			} else
				SIFT_DAMAGE_DATA(NULL, errmsg("%s", msg), detail ? errdetail("%s", detail) : 0, hint ? errhint("%s", hint) : 0);
			pg_unreachable();
		case SIFT_STATUS_ERR_CORRUPT_DATA:
			SIFT_DAMAGE_DATA(rel, errmsg("%s", msg), detail ? errdetail("%s", detail) : 0, hint ? errhint("%s", hint) : 0);
			pg_unreachable();
		case SIFT_STATUS_ERR_CORRUPT_OTHER_DATA:
			SIFT_DAMAGE_OTHER_DATA(errmsg("%s", msg), detail ? errdetail("%s", detail) : 0, hint ? errhint("%s", hint) : 0);
			pg_unreachable();
		case SIFT_STATUS_ERR_CORRUPT_OTHER_INDEX:
			SIFT_DAMAGE_OTHER_INDEX(errmsg("%s", msg), detail ? errdetail("%s", detail) : 0, hint ? errhint("%s", hint) : 0);
			pg_unreachable();
		case SIFT_STATUS_ERR_LIMIT:
			sqlstate = ERRCODE_PROGRAM_LIMIT_EXCEEDED;
			default_hint = detail ? NULL : "Raise work_mem or reduce request size.";
			break;
		case SIFT_STATUS_ERR_UNSUPPORTED:
			sqlstate = ERRCODE_FEATURE_NOT_SUPPORTED;
			break;
		case SIFT_STATUS_ERR_PREREQ:
			sqlstate = ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE;
			default_hint = "Ensure the object is initialized before this operation.";
			break;
		case SIFT_STATUS_ERR_INVALID_PARAM:
			sqlstate = ERRCODE_INVALID_PARAMETER_VALUE;
			break;
		case SIFT_STATUS_ERR_RANGE:
			sqlstate = ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE;
			break;
		case SIFT_STATUS_ERR_SYNTAX:
			sqlstate = ERRCODE_SYNTAX_ERROR;
			break;
		case SIFT_STATUS_ERR_REGEX:
			sqlstate = ERRCODE_INVALID_REGULAR_EXPRESSION;
			break;
		case SIFT_STATUS_ERR_ENCODING:
			sqlstate = ERRCODE_CHARACTER_NOT_IN_REPERTOIRE;
			break;
		case SIFT_STATUS_ERR_SERIALIZATION:
			sqlstate = ERRCODE_T_R_SERIALIZATION_FAILURE;
			break;
		case SIFT_STATUS_ERR_OOM:
			sqlstate = ERRCODE_OUT_OF_MEMORY;
			break;
		case SIFT_STATUS_ERR_CANCELED:
			sqlstate = ERRCODE_QUERY_CANCELED;
			break;
		case SIFT_STATUS_ERR_ARENA_FULL:
		case SIFT_STATUS_ERR_WORK_MEM:
			sqlstate = ERRCODE_PROGRAM_LIMIT_EXCEEDED;
			default_hint = "Raise work_mem.";
			break;
		case SIFT_STATUS_ERR_HOST_PROPAGATE:
			if (err != NULL && err->arg0 != 0) {
				sqlstate = (int) err->arg0;
				break;
			}
			SIFT_INVARIANT(false, "%s", msg);
			pg_unreachable();
		case SIFT_STATUS_ERR_PANIC:
			sqlstate = ERRCODE_INTERNAL_ERROR;
			break;
		case SIFT_STATUS_ERR_INVARIANT:
		case SIFT_STATUS_ERR_SERIAL_FALLBACK:
		case SIFT_STATUS_OK:
		default:
			SIFT_INVARIANT(false, "%s", msg);
			pg_unreachable();
	}
	ereport(ERROR,
			(errcode(sqlstate),
			 errmsg("%s", msg),
			 detail ? errdetail("%s", detail) : 0,
			 hint ? errhint("%s", hint) : default_hint ? errhint("%s", default_hint) : 0));
	pg_unreachable();
}
SiftStatus sift_host_mcxt_register_cb(MemoryContext cx, MemoryContextCallbackFunction func, void *arg, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		sift_on_reset(cx, func, arg);
	); }
SysScanDesc sift_host_oid_scan_begin(Oid relid, Oid idxid, AttrNumber attnum, Oid key_oid, Relation *cat_out) {
	ScanKeyData key;
	Relation	cat = table_open(relid, AccessShareLock);
	ScanKeyInit(&key, attnum, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(key_oid));
	*cat_out = cat;
	return systable_beginscan(cat, idxid, true, NULL, 1, &key);
}
bool sift_host_interrupt_pending(void) { return InterruptPending != 0; }
SiftStatus sift_host_check_interrupts(SiftErrBuf *err) {
	if (likely(!InterruptPending))
		return SIFT_STATUS_OK;
	SIFT_LEAF_TRY(CHECK_FOR_INTERRUPTS());
}
static bool host_alloc_check_limits(const SiftMemTracker *t, size_t bytes, bool is_realloc, SiftErrBuf *err) {
	if (bytes > MaxAllocSize) {
		errbuf_set(err, SIFT_STATUS_ERR_LIMIT,
				   is_realloc ? "requested reallocation exceeds PostgreSQL MaxAllocSize"
				   : "requested allocation exceeds PostgreSQL MaxAllocSize",
				   NULL, "Reduce batch size or raise work_mem.");
		return false;
	}
	if (t != NULL && bytes > t->budget) {
		errbuf_set(err, SIFT_STATUS_ERR_LIMIT,
				   is_realloc ? "requested reallocation exceeds memory tracker budget"
				   : "requested allocation exceeds memory tracker budget",
				   NULL, "Raise work_mem or maintenance_work_mem.");
		return false;
	}
	return true;
}
void * sift_host_alloc(HostMemCtx *cx, HostMemTracker *tracker, size_t bytes, size_t align, bool zero, SiftErrBuf *err)
{
	MemoryContext mcx = cx != NULL ? (MemoryContext) cx : CurrentMemoryContext;
	SiftMemTracker *t = (SiftMemTracker *) tracker;
	int			flags = MCXT_ALLOC_NO_OOM | (zero ? MCXT_ALLOC_ZERO : 0);
	void	   *ptr = NULL;

	if (!host_alloc_check_limits(t, bytes, false, err))
		return NULL;
	if (t != NULL && sift_max_server_memory_usage > 0 && sift_shm_mem_pressure(bytes) == SIFT_ADMIT_DENY) {
		errbuf_set(err, SIFT_STATUS_ERR_OOM,
				   "allocation exceeds sift.max_server_memory_usage",
				   NULL, "Raise sift.max_server_memory_usage or reduce concurrent query memory.");
		return NULL;
	}

	/* MCXT_ALLOC_NO_OOM + bytes <= MaxAllocSize guarantees no PG ereport. */
	if (align > MAXIMUM_ALIGNOF)
		ptr = MemoryContextAllocAligned(mcx, bytes, align, flags);
	else
		ptr = MemoryContextAllocExtended(mcx, bytes, flags);

	if (ptr == NULL)
		errbuf_set(err, SIFT_STATUS_ERR_OOM, "out of memory", NULL,
				   "Raise work_mem or reduce concurrent query memory.");
	return ptr;
}
void * sift_host_realloc(void *ptr, HostMemTracker *tracker, size_t new_bytes, SiftErrBuf *err)
{
	SiftMemTracker *t = (SiftMemTracker *) tracker;
	void	   *out = NULL;
	SiftStatus	st;
	if (!host_alloc_check_limits(t, new_bytes, true, err))
		return NULL;
	SIFT_HOST_TRY(err, st) {
		out = repalloc(ptr, new_bytes);
	}
	SIFT_HOST_CATCH();
	return st == SIFT_STATUS_OK ? out : NULL;
}
void sift_host_free(void *ptr) {
	if (ptr != NULL)
		pfree(ptr);
}
uint8_t sift_host_mem_pressure(HostMemTracker *tracker, bool exact) {
	if (tracker == NULL) {
		if (sift_max_server_memory_usage > 0) {
			SiftMemAdmitState st = sift_shm_mem_pressure(0);
			if (st == SIFT_ADMIT_DENY)
				return (uint8_t) SIFT_MEM_HARD;
			if (st == SIFT_ADMIT_SPILL)
				return (uint8_t) SIFT_MEM_SOFT;
		}
		return (uint8_t) SIFT_MEM_OK;
	}
	return (uint8_t) sift_mem_pressure((SiftMemTracker *) tracker, exact);
}
size_t sift_host_mem_budget_bytes(uint8_t budget_class, int32_t npart, int32_t nops) {
	SiftBudgetClass cls = budget_class <= (uint8_t) SIFT_BUDGET_MAINT_MEM
		? (SiftBudgetClass) budget_class
		: SIFT_BUDGET_WORK_MEM;
	return (size_t) sift_mem_budget_bytes(cls, npart, nops);
}
int64_t sift_host_limit_get(const char *name, int64_t def) {
#ifdef SIFT_TESTING
	if (name != NULL) {
#define X(id, macro, file, value, unit, what, behaviour, setting, hooked) \
		if (strcmp(name, #id) == 0) \
			return sift_limit_eff[SIFT_LIM_##id] != sift_limit_default[SIFT_LIM_##id] \
				? sift_limit_eff[SIFT_LIM_##id] : def;
		SIFT_LIMITS(X)
#undef X
	}
#else
	(void) name;
#endif
	return def;
}
void sift_host_log(uint8_t level, const uint8_t *msg, size_t len) {
	int			pg_level = level == 0 ? DEBUG1 : level == 1 ? NOTICE : WARNING;
	int			n = len > (size_t) INT_MAX ? INT_MAX : (int) len;
	ereport(pg_level, (errmsg("%.*s", n, (const char *) msg)));
}
#include "core/cpu.h"
#include "postgres/callbacks/rt.h"
#define SIFT_SIMD_AUTO (SIFT_SIMD_TOP + 1)
#if !defined(SIFT_HAVE_NEON)
static const SiftEnumEntry sift_simd_options[] = {
	{"scalar", SIFT_SIMD_SCALAR, false}, {"avx2", SIFT_SIMD_AVX2, false},
	{"avx512", SIFT_SIMD_TOP, false}, {"neon", SIFT_SIMD_TOP, true},
	{"auto", SIFT_SIMD_AUTO, false}, {NULL, 0, false}
};
#else
static const SiftEnumEntry sift_simd_options[] = {
	{"scalar", SIFT_SIMD_SCALAR, false}, {"neon", SIFT_SIMD_NEON, false},
	{"avx2", SIFT_SIMD_TOP, true}, {"avx512", SIFT_SIMD_TOP, true},
	{"auto", SIFT_SIMD_AUTO, false}, {NULL, 0, false}
};
#endif
void sift_host_register_simd_guc(int *var, int boot, void (*assign)(int, void *)) {
	(void) boot;
	sift_host_enum_option("sift.simd", "Caps the SIMD level used by sift kernels.",
						  "auto uses the best level the CPU supports; avx2 and avx512 are the levels of x86-64, neon the level of AArch64, and a level of the other architecture caps nothing.",
						  var, SIFT_SIMD_AUTO, sift_simd_options, assign);
}
SiftStatus sift_pg_try_call(void (*fn)(void *), void *arg, SiftErrBuf *err) {
	SIFT_LEAF_TRY(fn(arg));
}
#define LIMIT_NAME(id, macro, file, value, unit, what, behaviour, setting, hooked) #id,
static const char *const ap_limit_names[] = { SIFT_LIMITS(LIMIT_NAME) };
#undef LIMIT_NAME
const char *sift_agg_limit_name(int lim) { return ap_limit_names[lim]; }
