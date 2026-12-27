/*
 * host_pg/bm25_pg_runtime.c - Shared BM25 host leaf primitives (error raising,
 * MemoryContext/drop handles, R3_TRY guard, and header/macro host ops).
 * Shared with SQLite/MariaDB via sqlite/host/bm25_host.c.
 */
#include "core/host.h"

#include "core/limits.h"
#include "core/sift_rs_ffi.h"

#include "bm25/analyze/analyze.h"
#include "bm25/query/query.h"

#include "bm25/bitmap/bitmap.h"
#include "core/sift.h"
#include "core/test_phase.h"
#include <math.h>
#include <stdio.h>
#ifdef PG_VERSION_NUM
#include "utils/wait_event.h"
#endif
#include "bm25/dict/dict.h"
#include "bm25/eval/int.h"
#include "bm25/merge/merge.h"
#include "bm25/parallel.h"
#include "bm25/segment/segment.h"
#include "bm25/runs.h"
#include "core/bounds.h"
#include "core/cachebudget.h"
#include "core/damage.h"
#include "core/f1/store/store.h"
#include "core/memtrack.h"
#include "core/spool.h"
#include "core/tidbridge.h"
#ifdef SIFT_HAVE_LZ4
#include <lz4.h>
#endif
#if !defined(SIFT_HOST_SQLITE) && !defined(SIFT_HOST_MARIADB)
#include "host_pg/ffi_pg.h"
#endif

#define ULL(x)			((unsigned long long) (x))
#define WBUF_LEN		(SIFT_MAX_TERM_BYTES + 1)

extern void *sift_rs_analyzer_ts(const SiftAnalyzer *a);

extern void bm25_raise(SiftStatus st, const SiftErrBuf *err) __attribute__((noreturn));

extern void rs_register_drop(MemoryContext mcxt, void *ptr, void (*drop_fn) (void *));

static inline void
analyzer_ts_begin(SiftAnalyzer *a)
{
#if !defined(SIFT_HOST_SQLITE) && !defined(SIFT_HOST_MARIADB)
	void	   *ts = sift_rs_analyzer_ts(a);

	if (ts != NULL)
		sift_ts_begin((SiftTsStem *) ts);
#else
	(void) a;
#endif
}

extern void r3_clear_saved_err(void);
extern SiftStatus r3_capture_err(SiftErrBuf *err);
extern void r3_raise_err(SiftStatus st, const SiftErrBuf *err) __attribute__((noreturn));

extern SiftStatus r3_host_check_interrupts(SiftErrBuf *err);

#if defined(SIFT_HOST_SQLITE) || defined(SIFT_HOST_MARIADB)

#define R3_TRY_BEGIN() \
	do { \
		MemoryContext r3_saved_cx_ = CurrentMemoryContext; \
		PG_TRY(); \
		{

#define R3_TRY_END(errbuf, st_var) \
		} \
		PG_CATCH(); \
		{ \
			MemoryContextSwitchTo(r3_saved_cx_); \
			(st_var) = r3_capture_err((errbuf)); \
		} \
		PG_END_TRY(); \
	} while (0)

#else

typedef struct R3PgFfiFrame
{
	void	   *slots[4];
} R3PgFfiFrame;

#define R3_TRY_BEGIN() \
	do { \
		SIFT_PG_TRY_QUIET(); \
		{

#define R3_TRY_END(errbuf, st_var) \
		} \
		SIFT_PG_CATCH_QUIET(); \
		{ \
			(st_var) = r3_capture_err((errbuf)); \
		} \
		SIFT_PG_END_TRY_QUIET(); \
	} while (0)

#endif

#define BM25_TRY_RET(err, ...) \
	do { \
		SiftStatus _bm25_st = SIFT_STATUS_OK; \
		R3_TRY_BEGIN(); \
		__VA_ARGS__; \
		R3_TRY_END((err), _bm25_st); \
		return _bm25_st; \
	} while (0)

#define RANK_BATCH_MAX_LEAVES	4
#define RANK_BATCH_MAX_UNITS	65536

extern SiftStatus sift_bm25_mcxt_create(MemoryContext cx, const char *name, bool small, void **out, SiftErrBuf *err);
extern SiftStatus sift_bm25_alloc(MemoryContext cx, Size bytes, bool zero, bool huge, void **out, SiftErrBuf *err);
extern SiftStatus sift_bm25_alloc_aligned(MemoryContext cx, Size bytes, Size align, bool zero, void **out, SiftErrBuf *err);
extern SiftStatus sift_bm25_repalloc(void *ptr, Size bytes, bool huge, void **out, SiftErrBuf *err);
extern SiftStatus r3_host_try(void (*cb) (void *), void *ctx, SiftErrBuf *err);
extern void bm25_budget_check(Size b, int kb, const char *w, const char *s, const char *h);
extern void *rs_register_drop_handle(MemoryContext mcxt, void *ptr, void (*drop_fn) (void *));
extern void rs_drop_handle_now(void *handle);
extern void rs_disarm_drop_handle(void *handle);

int			sift_grouped_min_df = SIFT_GROUPED_MIN_DF;
int			sift_prefix_gather_kb = 131072;
#ifdef SIFT_TESTING
int			sift_test_dict_max = 0, sift_test_blob_max = 0, sift_test_segfmt = 0, sift_test_dead_windows = 0;
int			sift_test_rank_mode = -1, sift_test_run_docs = 0, sift_test_fanin = 0;
int			sift_test_segment_postings = 0, sift_test_pool_blocks = 0, sift_test_range_bytes = 0;
bool		sift_test_block_tf_check = true;
void		(*sift_test_merge_term) (uint32 nterms, uint64 df) = NULL;
#endif
static SiftCacheKind bm25_cache_kinds[3];

void
bm25_raise(SiftStatus st, const SiftErrBuf *err)
{
	const char *msg = (err != NULL && err->msg[0] != '\0') ? err->msg : "sift bm25 engine error";
	const char *detail = (err != NULL && err->detail[0] != '\0') ? err->detail : NULL;
	const char *hint = (err != NULL && err->hint[0] != '\0') ? err->hint : NULL;
	static const int codes[] = {
		0, ERRCODE_SYNTAX_ERROR, ERRCODE_PROGRAM_LIMIT_EXCEEDED, ERRCODE_INVALID_PARAMETER_VALUE,
		ERRCODE_INVALID_REGULAR_EXPRESSION, ERRCODE_FEATURE_NOT_SUPPORTED, ERRCODE_OUT_OF_MEMORY, ERRCODE_QUERY_CANCELED
	};
	static const SiftStatus sts[] = {
		SIFT_STATUS_OK, SIFT_STATUS_ERR_SYNTAX, SIFT_STATUS_ERR_LIMIT, SIFT_STATUS_ERR_INVALID_PARAM,
		SIFT_STATUS_ERR_REGEX, SIFT_STATUS_ERR_UNSUPPORTED, SIFT_STATUS_ERR_OOM, SIFT_STATUS_ERR_CANCELED
	};

	if (st == SIFT_STATUS_ERR_CORRUPT_INDEX)
		SIFT_DAMAGE_INDEX(NULL, errmsg("%s", msg), detail ? errdetail("%s", detail) : 0);
	if (st == SIFT_STATUS_ERR_CORRUPT_DATA)
		SIFT_DAMAGE_OTHER_DATA(errmsg("%s", msg), detail ? errdetail("%s", detail) : 0, hint ? errhint("%s", hint) : 0);
	for (size_t i = 1; i < lengthof(sts); i++)
		if (sts[i] == st)
			ereport(ERROR, (errcode(codes[i]), errmsg("%s", msg), detail ? errdetail("%s", detail) : 0, hint ? errhint("%s", hint) : 0));
	SIFT_INVARIANT(false, "%s", msg);
	pg_unreachable();
}

void
sift_codec_corrupt(const char *what)
{
	SIFT_DAMAGE_DATA(NULL, errmsg("sift: corrupt posting data: %s", what));
}

#if defined(SIFT_HOST_SQLITE) || defined(SIFT_HOST_MARIADB)
static _Thread_local struct
{
	bool		has;
	int			code;
	char		msg[SIFT_RS_ERR_MSG_CAP];
}			r3_saved_err;

void
r3_clear_saved_err(void)
{
	r3_saved_err.has = false;
}

SiftStatus
r3_capture_err(SiftErrBuf *err)
{
	const char *msg = sq_errmsg();

	r3_saved_err.has = true;
	r3_saved_err.code = sq_errcode();
	strlcpy(r3_saved_err.msg, msg ? msg : "sift error", sizeof(r3_saved_err.msg));
	if (err != NULL)
	{
		memset(err, 0, sizeof(*err));
		err->status = (uint32_t) SIFT_STATUS_ERR_HOST_PROPAGATE;
		strlcpy(err->msg, r3_saved_err.msg, SIFT_RS_ERR_MSG_CAP);
		err->msg_len = (uint32_t) strlen(err->msg);
	}
	return SIFT_STATUS_ERR_HOST_PROPAGATE;
}

void
r3_raise_err(SiftStatus st, const SiftErrBuf *err)
{
	if (st == SIFT_STATUS_ERR_HOST_PROPAGATE && r3_saved_err.has)
	{
		int			code = r3_saved_err.code;
		char		msg[SIFT_RS_ERR_MSG_CAP];

		strlcpy(msg, r3_saved_err.msg, sizeof(msg));
		r3_saved_err.has = false;
		sq_error_set(code, "%s", msg);
		sq_error_rethrow();
	}
	r3_saved_err.has = false;
	bm25_raise(st, err);
}
#else
_Static_assert(sizeof(R3PgFfiFrame) == sizeof(SiftFfiFrame), "R3PgFfiFrame size mismatch");
_Static_assert(_Alignof(R3PgFfiFrame) >= _Alignof(SiftFfiFrame), "R3PgFfiFrame align mismatch");
static _Thread_local SiftFfiFrame r3_unframed_frame;

void
r3_clear_saved_err(void)
{
	if (r3_unframed_frame.saved_err != NULL)
	{
		FreeErrorData(r3_unframed_frame.saved_err);
		r3_unframed_frame.saved_err = NULL;
	}
}

SiftStatus
r3_capture_err(SiftErrBuf *err)
{
	SiftStatus	st;

	if (sift_ffi_top != NULL)
		return sift_pg_capture_error(err);
	r3_clear_saved_err();
	sift_ffi_frame_push(&r3_unframed_frame, NULL);
	r3_unframed_frame.caller_cx = TopMemoryContext;
	st = sift_pg_capture_error(err);
	sift_ffi_frame_pop(&r3_unframed_frame);
	return st;
}

void
r3_raise_err(SiftStatus st, const SiftErrBuf *err)
{
	if (sift_ffi_top != NULL && sift_ffi_top->saved_err != NULL)
		sift_pg_raise_status(sift_ffi_top, st, err);
	if (r3_unframed_frame.saved_err != NULL)
		sift_pg_raise_status(&r3_unframed_frame, st, err);
	if (st == SIFT_STATUS_ERR_CORRUPT_INDEX || st == SIFT_STATUS_ERR_LIMIT || (st == SIFT_STATUS_ERR_INVALID_PARAM && err != NULL && err->hint[0] != '\0'))
		bm25_raise(st, err);
	sift_pg_raise_status(NULL, st, err);
}
#endif

typedef struct RsDropCb
{
	MemoryContextCallback cb;
	void	   *ptr;
	void		(*drop_fn) (void *);
} RsDropCb;

static void
rs_drop_cb(void *arg)
{
	RsDropCb   *slot = (RsDropCb *) arg;
	void	   *p = slot->ptr;

	if (p != NULL)
	{
		slot->ptr = NULL;
		slot->drop_fn(p);
	}
}

void *
rs_register_drop_handle(MemoryContext mcxt, void *ptr, void (*drop_fn) (void *))
{
	RsDropCb   *slot = MemoryContextAlloc(mcxt, sizeof(RsDropCb));

	*slot = (RsDropCb) {.cb = {.func = rs_drop_cb, .arg = slot}, .ptr = ptr, .drop_fn = drop_fn};
	MemoryContextRegisterResetCallback(mcxt, &slot->cb);
	return slot;
}

void
rs_register_drop(MemoryContext mcxt, void *ptr, void (*drop_fn) (void *))
{
	(void) rs_register_drop_handle(mcxt, ptr, drop_fn);
}

void
rs_drop_handle_now(void *handle)
{
	if (handle != NULL)
		rs_drop_cb(handle);
}

void
rs_disarm_drop_handle(void *handle)
{
	if (handle != NULL)
		((RsDropCb *) handle)->ptr = NULL;
}

SiftStatus
r3_host_check_interrupts(SiftErrBuf *err)
{
	BM25_TRY_RET(err, CHECK_FOR_INTERRUPTS());
}

void bm25_budget_check(Size b, int kb, const char *w, const char *s, const char *h) { sift_budget_check(b, kb, w, s, h); }

SiftStatus
r3_host_try(void (*cb) (void *), void *ctx, SiftErrBuf *err)
{
	SiftStatus	st = SIFT_STATUS_OK;

	R3_TRY_BEGIN();
	cb(ctx);
	R3_TRY_END(err, st);
	return st;
}

static void
bm25_regex_free(void *arg)
{
	pg_regfree((regex_t *) arg);
}

SiftStatus
sift_bm25_mcxt_create(MemoryContext cx, const char *name, bool small, void **out, SiftErrBuf *err)
{
#if defined(SIFT_HOST_SQLITE) || defined(SIFT_HOST_MARIADB)
	BM25_TRY_RET(err, *out = small ? AllocSetContextCreate(cx, name, ALLOCSET_SMALL_SIZES) : AllocSetContextCreate(cx, name, ALLOCSET_DEFAULT_SIZES));
#else
	BM25_TRY_RET(err, *out = small ? AllocSetContextCreateInternal(cx, name, ALLOCSET_SMALL_SIZES) : AllocSetContextCreateInternal(cx, name, ALLOCSET_DEFAULT_SIZES));
#endif
}

SiftStatus
sift_bm25_alloc(MemoryContext cx, Size bytes, bool zero, bool huge, void **out, SiftErrBuf *err)
{
	MemoryContext context = cx ? cx : CurrentMemoryContext;

	BM25_TRY_RET(err, *out = huge ? MemoryContextAllocExtended(context, bytes, MCXT_ALLOC_HUGE | (zero ? MCXT_ALLOC_ZERO : 0)) :
				 (zero ? MemoryContextAllocZero(context, bytes) : MemoryContextAlloc(context, bytes)));
}

SiftStatus
sift_bm25_alloc_aligned(MemoryContext cx, Size bytes, Size align, bool zero, void **out, SiftErrBuf *err)
{
	BM25_TRY_RET(err, *out = MemoryContextAllocAligned(cx ? cx : CurrentMemoryContext, bytes, align, zero ? MCXT_ALLOC_ZERO : 0));
}

SiftStatus
sift_bm25_repalloc(void *ptr, Size bytes, bool huge, void **out, SiftErrBuf *err)
{
	BM25_TRY_RET(err, *out = huge ? repalloc_huge(ptr, bytes) : repalloc(ptr, bytes));
}

extern void *sift_bm25_mcxt_current(void);
extern void *sift_bm25_mcxt_switch(void *cx);

void *
sift_bm25_mcxt_current(void)
{
	return CurrentMemoryContext;
}

void *
sift_bm25_mcxt_switch(void *cx)
{
	return MemoryContextSwitchTo((MemoryContext) cx);
}

#define BM25_RUNTIME_LEAF(name, args) \
	extern SiftStatus name args; \
	SiftStatus name args { SiftStatus status = SIFT_STATUS_OK; R3_TRY_BEGIN();
#define BM25_RUNTIME_END R3_TRY_END(err, status); return status; }

BM25_RUNTIME_LEAF(sift_bm25_pg_context, (int64 arg_i0, void **arg_p0, uint64 *arg_u0, SiftErrBuf *err)) {
	int sub = (int) arg_i0;
	if (sub == 3)
		MemoryContextReset((MemoryContext) (*arg_p0));
	else if (sub == 4)
		MemoryContextDelete((MemoryContext) (*arg_p0));
	else if (sub == 5)
		(*arg_p0) = GetMemoryChunkContext((*arg_p0));
	else if (sub == 6)
#if !defined(SIFT_HOST_SQLITE) && !defined(SIFT_HOST_MARIADB)
		(*arg_u0) = (uint64) MemoryContextMemAllocated((MemoryContext) (*arg_p0), true);
#else
		(*arg_u0) = 0;
#endif
	else if (sub == 7)
#ifdef SIFT_TESTING
		(*arg_u0) = (uint64) GetMemoryChunkSpace((*arg_p0));
#else
		(*arg_u0) = 0;
#endif
} BM25_RUNTIME_END
BM25_RUNTIME_LEAF(sift_bm25_pg_free, (void *arg_p0, SiftErrBuf *err)) {
	if (arg_p0 != NULL)
		pfree(arg_p0);
} BM25_RUNTIME_END
BM25_RUNTIME_LEAF(sift_bm25_pg_budget, (uint64 arg_u0, void *arg_p0, uint64 arg_u2, uint64 arg_u1, SiftErrBuf *err)) {
#if !defined(SIFT_HOST_SQLITE) && !defined(SIFT_HOST_MARIADB)
	if (arg_u0 > 0)
	{
		Size		live = MemoryContextMemAllocated((MemoryContext) arg_p0, true) + (Size) arg_u2;

		if (add_size((Size) arg_u1, ALLOCSET_SMALL_MAXSIZE) > (Size) arg_u0 - Min(live, (Size) arg_u0))
			ereport(ERROR, (errcode(ERRCODE_INSUFFICIENT_RESOURCES), errmsg("maintenance_work_mem is too low for the sift build postings"),
							errdetail("The participant holds %zu bytes and needs another %zu of its %zu bytes.", live, (Size) arg_u1, (Size) arg_u0), errhint("Raise maintenance_work_mem.")));
	}
#endif
} BM25_RUNTIME_END
BM25_RUNTIME_LEAF(sift_bm25_pg_stack, (int64 arg_i0, SiftErrBuf *err)) {
	int sub = (int) arg_i0;
	if (sub == 0)
		check_stack_depth();
	else if (sub == 1)
	{
#ifdef SIFT_TESTING
		extern void mem_sample(void);

		mem_sample();
#endif
	}
	else if (sub == 2)
		CHECK_FOR_INTERRUPTS();
} BM25_RUNTIME_END
BM25_RUNTIME_LEAF(sift_bm25_pg_text, (void **arg_p1, void *arg_p0, int64 *arg_i0, SiftErrBuf *err)) {
	(*arg_p1) = VARDATA_ANY((const text *) arg_p0);
	(*arg_i0) = VARSIZE_ANY_EXHDR((const text *) arg_p0);
} BM25_RUNTIME_END
BM25_RUNTIME_LEAF(sift_bm25_pg_float, (double arg_f0, void *arg_p0, SiftErrBuf *err)) {
	float_to_shortest_decimal_buf((float4) arg_f0, (char *) arg_p0);
} BM25_RUNTIME_END
BM25_RUNTIME_LEAF(sift_bm25_pg_regex, (int64 arg_i0, int64 *arg_i1, void *arg_p0, void **arg_p1, int64 *arg_i2, bool *arg_b1, void *arg_p2, uint64 arg_u0, bool *arg_b0, int64 *arg_i3, SiftErrBuf *err)) {
	int sub = (int) arg_i0;
	if (sub == 0 || sub == 2)
	{
		pg_wchar	wstack[WBUF_LEN];
		int			len = (int) (*arg_i1);
		pg_wchar   *w = len < WBUF_LEN ? wstack : palloc((Size) (len + 1) * sizeof(pg_wchar));
		int			wl = pg_mb2wchar_with_len((const char *) (sub == 0 ? arg_p0 : (*arg_p1)), w, len);
		regex_t    *re = sub == 0 ? palloc0(sizeof(regex_t)) : (regex_t *) arg_p0;
		int			rc = sub == 0 ? pg_regcomp(re, w, wl, REG_ADVANCED | REG_NOSUB, C_COLLATION_OID) : pg_regexec(re, w, wl, 0, NULL, 0, NULL, 0);

		if (w != wstack)
			pfree(w);
		(*arg_i2) = (rc == REG_OKAY) ? 0 : ((rc == REG_NOMATCH) ? 1 : 2);
		if (sub == 0)
		{
			(*arg_b1) = (re->re_info & REG_UBACKREF) != 0;
			if (rc != REG_OKAY)
			{
				pg_regerror(rc, re, (char *) arg_p2, (size_t) arg_u0);
				pfree(re);
				re = NULL;
			}
			(*arg_p1) = re;
		}
		else if (rc != REG_OKAY && rc != REG_NOMATCH)
			pg_regerror(rc, re, (char *) arg_p2, (size_t) arg_u0);
	}
	else if (sub == 1)
	{
		pg_wchar   *w = NULL;
		size_t		n = 0;
		int			rc = pg_regprefix((regex_t *) arg_p0, &w, &n);

		(*arg_b0) = (rc == REG_PREFIX || rc == REG_EXACT);
		if ((*arg_b0))
		{
			char	   *buf = palloc(n * (size_t) pg_database_encoding_max_length() + 1);
			int			mlen = pg_wchar2mb_with_len(w, buf, (int) n);

			pfree(w);
			(*arg_p1) = buf;
			(*arg_i2) = mlen;
			(*arg_i3) = mlen > SIFT_MAX_TERM_BYTES ? pg_mbcliplen(buf, mlen, SIFT_MAX_TERM_BYTES) : mlen;
			(*arg_b0) = true;
		}
	}
	else if (sub == 3)
	{
		pg_regfree((regex_t *) arg_p0);
		pfree(arg_p0);
	}
	else if (sub == 4)
	{
		MemoryContextCallback *cb = palloc0(sizeof(*cb));

		*cb = (MemoryContextCallback) {.func = bm25_regex_free, .arg = arg_p0};
		MemoryContextRegisterResetCallback(CurrentMemoryContext, cb);
	}
	else if (sub == 5)
		(*arg_i1) = pg_mblen((const char *) arg_p0);
} BM25_RUNTIME_END
BM25_RUNTIME_LEAF(sift_bm25_pg_encoding, (int64 arg_i0, bool *arg_b0, void *arg_p0, void **arg_p2, void **arg_p1, int64 *arg_i1, int64 *arg_i2, bool *arg_b1, bool *arg_b2, SiftErrBuf *err)) {
	int sub = (int) arg_i0;
	if (sub == 0)
		(*arg_b0) = GetDatabaseEncoding() == PG_UTF8;
	else if (sub == 1)
		analyzer_ts_begin((SiftAnalyzer *) arg_p0);
	else if (sub == 2)
	{
#if !defined(SIFT_HOST_SQLITE) && !defined(SIFT_HOST_MARIADB)
		if (arg_p0 != NULL)
			sift_ts_begin((SiftTsStem *) arg_p0);
#endif
	}
	else if (sub == 3)
#if !defined(SIFT_HOST_SQLITE) && !defined(SIFT_HOST_MARIADB)
		(*arg_p2) = sift_ts_open((const char *) arg_p0, (MemoryContext) (*arg_p1));
#else
		(*arg_p2) = NULL;
#endif
	else if (sub == 4)
	{
		int			enc = GetDatabaseEncoding();

		if (enc != PG_UTF8 && enc != PG_SQL_ASCII)
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift requires a UTF8 or SQL_ASCII database, not %s", GetDatabaseEncodingName()), errhint("Create a database with ENCODING 'UTF8' and restore the data into it.")));
		(*arg_b0) = (enc == PG_UTF8);
	}
	else if (sub == 5)
	{
		const SiftOptions *o = (const SiftOptions *) arg_p0;

		(*arg_p1) = (void *) sift_options_stemmer(o);
		(*arg_p2) = (void *) sift_options_fields(o);
		(*arg_i1) = o->prefix_index;
		(*arg_i2) = o->analyzer;
		(*arg_b0) = o->case_folding;
		(*arg_b1) = o->accent_folding;
		(*arg_b2) = o->accent_folding_set;
	}
	else if (sub == 6)
		pg_verify_mbstr(GetDatabaseEncoding(), (const char *) arg_p0, (int) (*arg_i1), false);
} BM25_RUNTIME_END

BM25_RUNTIME_LEAF(sift_bm25_pg_lz4, (int64 arg_i0, bool *arg_b0, int64 *arg_i1, int64 *arg_i3, void *arg_p0, void *arg_p1, int64 arg_i2, SiftErrBuf *err)) {
	int sub = (int) arg_i0;
#ifdef SIFT_HAVE_LZ4
	(*arg_b0) = true;
	if (sub == 1)
		(*arg_i1) = LZ4_compressBound((int) (*arg_i1));
	else if (sub == 2)
		(*arg_i3) = LZ4_compress_default((const char *) arg_p0, (char *) arg_p1, (int) (*arg_i1), (int) arg_i2);
	else if (sub == 3)
		(*arg_i3) = LZ4_decompress_safe((const char *) arg_p0, (char *) arg_p1, (int) (*arg_i1), (int) arg_i2);
#else
	(*arg_b0) = false;
	(*arg_i3) = sub == 2 ? 0 : -1;
#endif
} BM25_RUNTIME_END
BM25_RUNTIME_LEAF(sift_bm25_pg_spool, (int64 arg_i0, void *arg_p0, void **arg_p1, uint64 arg_u0, void *arg_p2, uint64 *arg_u1, SiftErrBuf *err)) {
	int sub = (int) arg_i0;
	if (sub == 0)
		sift_sw_write_spool32((SiftStreamWriter *) arg_p0, (SiftSpool *) (*arg_p1));
	else if (sub == 1)
		SIFT_BM25_SPOOL_GATE();
	else if (sub == 2)
	{
		MemoryContext old = MemoryContextSwitchTo((MemoryContext) arg_p0);

		(*arg_p1) = BufFileCreateTemp(false);
		MemoryContextSwitchTo(old);
	}
	else if (sub == 3)
	{
		SIFT_INVARIANT(BufFileSeek((BufFile *) arg_p0, 0, 0, SEEK_SET) == 0, "sift: could not rewind the raw position block");
		if (arg_u0 > 0)
			BufFileWrite((BufFile *) arg_p0, (*arg_p1), (size_t) arg_u0);
	}
	else if (sub == 4)
		BufFileWrite((BufFile *) arg_p0, (*arg_p1), (size_t) arg_u0);
	else if (sub == 5 && arg_p0 != NULL)
		BufFileClose((BufFile *) arg_p0);
	else if (sub == 6)
		((SiftPostingHeader) arg_p0) ((*arg_p1), (SiftTermInfo *) arg_p2);
	else if (sub == 7)
		(*arg_u1) = ((SiftPositionRead) arg_p0) ((*arg_p1), (uint8 *) arg_p2, (size_t) arg_u0);
} BM25_RUNTIME_END
BM25_RUNTIME_LEAF(sift_bm25_pg_limits,
				  (int64 arg_i0, int64 *arg_i1, int64 *arg_i2, int64 *arg_i3, int64 *arg_i4, int64 *arg_i5,
				   int64 *arg_i6, uint64 *arg_u0, bool *arg_b0, uint64 *arg_u1, uint64 *arg_u2, uint64 *arg_u3,
				   uint64 *arg_u4, uint64 *arg_u5, SiftErrBuf *err))
{
	int sub = (int) arg_i0;
	int			k = (int) (*arg_i1);

	if (sub == 0)
	{
		(*arg_i1) = sift_max_expansions;
		(*arg_i2) = (int) sift_limit(query_leaves, SIFT_MAX_LEAVES);
		(*arg_i3) = (int) sift_limit(plan_expansions, SIFT_PLAN_MAX_EXPANSIONS);
		(*arg_i4) = work_mem;
		(*arg_i5) = (int) sift_limit(rank_batch_leaves, RANK_BATCH_MAX_LEAVES);
		(*arg_i6) = (int) sift_limit(rank_batch_units, RANK_BATCH_MAX_UNITS);
		(*arg_u0) = sift_dict_max((*arg_b0));
		(*arg_u1) = sift_blob_max((*arg_b0));
		(*arg_u2) = TEST_KNOB(sift_test_run_docs, PG_INT32_MAX / 2);
		(*arg_u3) = (uint64) Max(Min(sift_prefix_gather_kb, work_mem / 2), 1) * 1024;
		(*arg_u4) = (uint64) TEST_KNOB(sift_test_range_bytes, 65536);
		(*arg_u5) = (uint64) sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1);
	}
	else if (sub == 1)
#ifdef SIFT_TESTING
	{
		(*arg_i1) = sift_test_pool_blocks;
		(*arg_i2) = sift_test_segment_postings;
		(*arg_i3) = sift_test_segfmt;
		(*arg_i4) = sift_test_rank_mode;
		(*arg_i5) = sift_test_fanin;
		(*arg_u0) = (uint64) Min((Size) (*arg_u0), (Size) sift_limit_or(run_resident_bytes, (Size) (*arg_u0)));
		(*arg_b0) = sift_test_block_tf_check;
	}
#else
		(*arg_i4) = -1;
#endif
	else if (sub == 2)
	{
		if (k == 0)
			SIFT_TEST_GATE_INVAL(sift_test_count_gate, 1);
		else if (k == 1)
			TEST_MERGE_TERM((uint32) (*arg_u0), (*arg_u1));
#ifdef SIFT_TESTING
		else if (k == 2)
			sift_test_dead_windows++;
		else if (k == 3)
			sift_docdir_stats.bytes_read += (Size) (*arg_u0);
#endif
		else if (k == 4)
		{
			static const SiftResourceId ids[] = {
				sift_resource_id(bm25_rank_stream, window_scores_visits, count), sift_resource_id(bm25_rank_stream, stream_scores_visits, count),
				sift_resource_id(bm25_rank_stream, window_seek_visits, count), sift_resource_id(bm25_rank_stream, expand_bounds_visits, count),
				sift_resource_id(bm25_rank_stream, post_window_seek_visits, count), sift_resource_id(bm25_rank_stream, post_open_stream_visits, count),
				sift_resource_id(bm25_rank_stream, post_bounds_visits, count), sift_resource_id(bm25_rank_stream, rank_units_streamed_visits, count),
				sift_resource_id(bm25_rank_stream, unit_stream_batch_visits, count), sift_resource_id(bm25_build_partition, run_finish_visits, count),
				sift_resource_id(bm25_merge_choose, immutables_visits, count), sift_resource_id(bm25_merge_choose, merge_replace_visits, count),
				sift_resource_id(bm25_merge_choose, merge_pick_visits, count),
			};

			if ((*arg_u0) < lengthof(ids))
				sift_phase_visit(ids[(*arg_u0)]);
		}
	}
}
BM25_RUNTIME_END
BM25_RUNTIME_LEAF(sift_bm25_pg_corrupt, (int64 arg_i0, void *arg_p0, uint64 arg_u0, void *arg_p1, uint64 arg_u1, uint64 arg_u2, uint64 arg_u3, uint64 arg_u4, double arg_f0, SiftErrBuf *err)) {
	int sub = (int) arg_i0;
	if (sub == 0)
		SIFT_SEG_CORRUPT((Relation) arg_p0, arg_u0, "%s", (const char *) arg_p1);
	else if (sub == 1)
		SIFT_SEG_CORRUPT((Relation) arg_p0, arg_u0, "Header (gen %llu, %llu docs, SBs %u-%u, avgdl %g) does not match its directory entry.", ULL(arg_u1), ULL(arg_u2), (uint32) arg_u3, (uint32) arg_u4, arg_f0);
	else if (sub == 2)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift index \"%s\" uses segment format %u; this build supports up to %u", arg_p0 ? RelationGetRelationName((Relation) arg_p0) : "sift", (uint32) arg_u0, (uint32) arg_u1), errhint("Upgrade pg_sift to a version that reads format %u.", (uint32) arg_u0)));
} BM25_RUNTIME_END
BM25_RUNTIME_LEAF(sift_bm25_pg_cache, (int64 arg_i0, void **arg_p1, void *arg_p0, uint64 *arg_u0, uint64 *arg_u1, bool *arg_b0, int64 arg_i1, void *arg_p2, void *arg_p3, void *arg_p4, SiftErrBuf *err)) {
	int sub = (int) arg_i0;
	if (sub == 7)
	{
		(*arg_p1) = arg_p0 ? (void *) &((Relation) arg_p0)->rd_locator : NULL;
		(*arg_u0) = (uint64) sift_cache_limit_bytes();
		(*arg_u1) = sift_cache_tick();
#ifdef SIFT_TESTING
		*arg_b0 = sift_cache_stress;
#else
		*arg_b0 = false;
#endif
	}
	else if (sub == 10 && arg_i1 >= 0 && arg_i1 < 3)
	{
		bm25_cache_kinds[arg_i1] = (SiftCacheKind) {(const char *) arg_p0, (uint64 (*) (void *)) (*arg_p1), (bool (*) (void *)) arg_p2, (void (*) (void *)) arg_p3, NULL, (Size (*) (void *)) arg_p4, NULL};
		sift_cache_register(&bm25_cache_kinds[arg_i1]);
	}
} BM25_RUNTIME_END
BM25_RUNTIME_LEAF(sift_bm25_pg_directory, (int64 arg_i0, void *arg_p0, void **arg_p1, int64 *arg_i1, uint64 *arg_u0, uint64 *arg_u1, double *arg_f0, double *arg_f1, int64 arg_i2, SiftErrBuf *err)) {
	int sub = (int) arg_i0;
	if (sub == 0)
	{
		const SiftDirSnapshot *d = (const SiftDirSnapshot *) arg_p0;

		(*arg_p1) = (void *) d->segs;
		(*arg_i1) = d->nsegs;
		(*arg_u0) = d->version;
		(*arg_u1) = (uint64) sift_dir_bytes(d);
		(*arg_f0) = (double) (float4) d->meta.k1;
		(*arg_f1) = (double) (float4) d->meta.b;
	}
	else if (sub == 2)
	{
		(*arg_f0) = (double) (float4) sift_index_options((Relation) arg_p0)->k1;
		(*arg_f1) = (double) (float4) sift_index_options((Relation) arg_p0)->b;
	}
	else if (sub == 5)
	{
		((IndexBulkDeleteResult *) arg_p0)->num_index_tuples += (*arg_i1);
		((IndexBulkDeleteResult *) arg_p0)->tuples_removed += arg_i2;
	}
	else if (sub == 6 && sift_dir_layout_differs((const SiftDirSnapshot *) (*arg_p1), (uint32) (*arg_u0)))
		sift_lane_layout_error((Relation) arg_p0, "analyzer options");
} BM25_RUNTIME_END
BM25_RUNTIME_LEAF(sift_bm25_pg_query, (int64 arg_i0, int64 *arg_i1, void *arg_p2, void **arg_p0, void **arg_p1, bool *arg_b0, SiftErrBuf *err)) {
	int sub = (int) arg_i0;
	if (sub == 0)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift query exceeds the limit of %d leaves across predicates", (int) (*arg_i1)), errhint("Combine fewer @@> predicates or simplify the query.")));
	else if (sub == 1)
	{
		MemoryContext old = MemoryContextSwitchTo((MemoryContext) arg_p2);

		*(List **) (*arg_p0) = lappend(*(List **) (*arg_p0), (*arg_p1));
		MemoryContextSwitchTo(old);
	}
	else if (sub == 2)
	{
		(*arg_p1) = (*arg_p0) ? (void *) ((List *) (*arg_p0))->elements : NULL;
		(*arg_i1) = list_length((List *) (*arg_p0));
	}
	else if (sub == 3)
		(*arg_b0) = sift_tidbridge_intersect_pages((const SiftTidBridgeSB *) (*arg_p0), (const uint64 *) (*arg_p1), (uint64 *) arg_p2);
} BM25_RUNTIME_END
BM25_RUNTIME_LEAF(sift_bm25_pg_parallel,
				  (int64 arg_i0, void **arg_p0, void **arg_p1, void **arg_p2, void **arg_p3, void **arg_p4,
				   void **arg_p5, void **arg_p6, void **arg_p7, uint64 *arg_u0, uint64 *arg_u1, uint64 *arg_u2,
				   uint64 *arg_u3, uint64 *arg_u4, uint64 *arg_u5, int64 arg_i1, double *arg_f0, SiftErrBuf *err))
{
	int sub = (int) arg_i0;
	SiftParShared *sh = (SiftParShared *) (*arg_p0);

	if (sub == 0)
	{
		(*arg_p0) = sh ? &sh->next : NULL;
		(*arg_p1) = sh ? &sh->theta : NULL;
		(*arg_p2) = sh ? &sh->filter_state : NULL;
		(*arg_p3) = sh ? &sh->filter_cv : NULL;
		(*arg_p4) = sh ? &sh->mutex : NULL;
		(*arg_p5) = sh ? &sh->stream_cv : NULL;
		(*arg_p6) = sh ? &sh->units_state : NULL;
		(*arg_p7) = sh ? &sh->units_cv : NULL;
		(*arg_u0) = offsetof(SiftParShared, slot);
		(*arg_u1) = sizeof(SiftParSlot);
		(*arg_u2) = offsetof(SiftParShared, filter_bm);
		(*arg_u3) = offsetof(SiftParShared, nattached);
		(*arg_u4) = offsetof(SiftParShared, units);
		(*arg_u5) = offsetof(SiftParShared, bind);
	}
	else if (sub == 1)
	{
		switch (arg_i1)
		{
			case 0:
				SpinLockInit((slock_t *) (*arg_p0));
				break;
			case 1:
				SpinLockAcquire((slock_t *) (*arg_p0));
				break;
			case 2:
				SpinLockRelease((slock_t *) (*arg_p0));
				break;
			case 3:
				ConditionVariableInit((ConditionVariable *) (*arg_p0));
				break;
			case 4:
				ConditionVariablePrepareToSleep((ConditionVariable *) (*arg_p0));
				break;
			case 5:
				ConditionVariableSleep((ConditionVariable *) (*arg_p0), WAIT_EVENT_PARALLEL_FINISH);
				break;
			case 6:
				ConditionVariableCancelSleep();
				break;
			case 7:
				ConditionVariableBroadcast((ConditionVariable *) (*arg_p0));
				break;
		}
	}
	else if (sub == 2)
	{
		if (arg_i1 == 0)
		{
			dsa_pointer dp = dsa_allocate_extended((dsa_area *) (*arg_p0), (Size) (*arg_u0), DSA_ALLOC_HUGE);

			(*arg_u1) = (uint64) dp;
			(*arg_p1) = dsa_get_address((dsa_area *) (*arg_p0), dp);
		}
		else if (arg_i1 == 1)
			(*arg_p1) = DsaPointerIsValid((dsa_pointer) (*arg_u0)) ? dsa_get_address((dsa_area *) (*arg_p0), (dsa_pointer) (*arg_u0)) : NULL;
		else if (arg_i1 == 2 && DsaPointerIsValid((dsa_pointer) (*arg_u0)))
			dsa_free((dsa_area *) (*arg_p0), (dsa_pointer) (*arg_u0));
	}
	else if (sub == 3)
	{
		if (arg_i1 == 0)
			sift_bound_init((SiftAtomicBound *) (*arg_p0), sift_bound_key_f32((float4) (*arg_f0)));
		else if (arg_i1 == 1)
			(*arg_f0) = (double) sift_bound_f32(sift_bound_load((const SiftAtomicBound *) (*arg_p0)));
		else if (arg_i1 == 2)
			sift_bound_raise((SiftAtomicBound *) (*arg_p0), sift_bound_key_f32((float4) (*arg_f0)));
	}
}
BM25_RUNTIME_END
