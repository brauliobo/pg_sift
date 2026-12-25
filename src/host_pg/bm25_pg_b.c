/*
 * host_pg/bm25_pg_b.c - Shared BM25 host leaf primitives (error raising,
 * MemoryContext/drop handles, R3_TRY host op dispatcher, and PG wbuf leaves).
 * Shared with SQLite/MariaDB via sqlite/host/bm25_host.c.
 */
#include "bm25/bridge/postw_int.h"
#include <math.h>
#include <stdio.h>
#ifdef PG_VERSION_NUM
#include "utils/wait_event.h"
#endif
#include "bm25/analyze/analyze.h"
#include "bm25/dict/dict.h"
#include "bm25/eval/int.h"
#include "bm25/merge/merge.h"
#include "bm25/parallel.h"
#include "bm25/prefix.h"
#include "bm25/runs.h"
#include "bm25/segment/int.h"
#include "bm25/segment/segment.h"
#include "core/bounds.h"
#include "core/cachebudget.h"
#include "core/damage.h"
#include "core/f1/live/live.h"
#include "core/f1/store/store.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "core/spool.h"
#include "core/tidbridge.h"
#include "core/visibility/visibility.h"
#ifdef SIFT_HAVE_LZ4
#include <lz4.h>
#endif
#if !defined(SIFT_HOST_SQLITE) && !defined(SIFT_HOST_MARIADB)
#include "host_pg/ffi_pg.h"
#endif

#define RANK_BATCH_MAX_LEAVES	4
#define RANK_BATCH_MAX_UNITS	65536

typedef struct Bm25HostCall
{
	void	   *p[8];
	int64		i[8];
	uint64		u[8];
	double		f[4];
	bool		b[4];
} Bm25HostCall;

extern SiftStatus sift_bm25_host_op(int32 op, Bm25HostCall *c, SiftErrBuf *err);
extern void *rs_register_drop_handle(MemoryContext mcxt, void *ptr, void (*drop_fn) (void *));
extern void rs_drop_handle_now(void *handle);
extern void rs_disarm_drop_handle(void *handle);

int			sift_grouped_min_df = SIFT_GROUPED_MIN_DF;
int			sift_prefix_gather_kb = 131072;
const char *const sift_df_class_name[SIFT_DF_CLASSES] = {
	"1", "2", "3-15", "16-127", "128-1K", "1K-8K", "8K-64K", "64K-512K", "512K+"
};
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
r3_pg_frame_push(R3PgFfiFrame *f)
{
	sift_ffi_frame_push((SiftFfiFrame *) (void *) f, NULL);
}

void
r3_pg_frame_pop(R3PgFfiFrame *f)
{
	sift_ffi_frame_pop((SiftFfiFrame *) (void *) f);
}

void
r3_pg_raise(R3PgFfiFrame *f, SiftStatus st, const SiftErrBuf *err)
{
	SiftFfiFrame *frame = (SiftFfiFrame *) (void *) f;

	if (frame != NULL && frame->saved_err != NULL)
		sift_pg_raise_status(frame, st, err);
	if ((st == SIFT_STATUS_ERR_CORRUPT_INDEX && (frame == NULL || frame->rel == NULL)) || st == SIFT_STATUS_ERR_LIMIT || (st == SIFT_STATUS_ERR_INVALID_PARAM && err != NULL && err->hint[0] != '\0'))
		bm25_raise(st, err);
	sift_pg_raise_status(frame, st, err);
}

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

static void
bm25_regex_free(void *arg)
{
	pg_regfree((regex_t *) arg);
}

static void
bm25_exec_a(int32 op, Bm25HostCall *c)
{
	int			sub = (int) c->i[0];

	if (op == 0)
	{
		if (sub == 0)
			c->p[0] = CurrentMemoryContext;
		else if (sub == 1)
			c->p[0] = MemoryContextSwitchTo((MemoryContext) c->p[0]);
		else if (sub == 2)
#if defined(SIFT_HOST_SQLITE) || defined(SIFT_HOST_MARIADB)
			c->p[0] = AllocSetContextCreate((MemoryContext) c->p[0], (const char *) c->p[1], c->b[0] ? ALLOCSET_SMALL_SIZES : ALLOCSET_DEFAULT_SIZES);
#else
			c->p[0] = AllocSetContextCreateInternal((MemoryContext) c->p[0], (const char *) c->p[1], c->b[0] ? ALLOCSET_SMALL_SIZES : ALLOCSET_DEFAULT_SIZES);
#endif
		else if (sub == 3)
			MemoryContextReset((MemoryContext) c->p[0]);
		else if (sub == 4)
			MemoryContextDelete((MemoryContext) c->p[0]);
		else if (sub == 5)
			c->p[0] = GetMemoryChunkContext(c->p[0]);
		else if (sub == 6)
#if !defined(SIFT_HOST_SQLITE) && !defined(SIFT_HOST_MARIADB)
			c->u[0] = (uint64) MemoryContextMemAllocated((MemoryContext) c->p[0], true);
#else
			c->u[0] = 0;
#endif
		else if (sub == 7)
#ifdef SIFT_TESTING
			c->u[0] = (uint64) GetMemoryChunkSpace(c->p[0]);
#else
			c->u[0] = 0;
#endif
	}
	else if (op == 1)
	{
		MemoryContext mcxt = c->p[0] != NULL ? (MemoryContext) c->p[0] : CurrentMemoryContext;

		if (sub == 0)
			c->p[0] = c->b[1] ? MemoryContextAllocExtended(mcxt, (Size) c->u[0], MCXT_ALLOC_HUGE | (c->b[0] ? MCXT_ALLOC_ZERO : 0)) : (c->b[0] ? MemoryContextAllocZero(mcxt, (Size) c->u[0]) : MemoryContextAlloc(mcxt, (Size) c->u[0]));
		else if (sub == 1)
			c->p[0] = MemoryContextAllocAligned(mcxt, (Size) c->u[0], (Size) c->u[1], c->b[0] ? MCXT_ALLOC_ZERO : 0);
		else if (sub == 2)
			c->p[0] = c->b[0] ? repalloc_huge(c->p[0], (Size) c->u[0]) : repalloc(c->p[0], (Size) c->u[0]);
		else if (sub == 3 && c->p[0] != NULL)
			pfree(c->p[0]);
	}
	else if (op == 2)
	{
#if !defined(SIFT_HOST_SQLITE) && !defined(SIFT_HOST_MARIADB)
		if (c->u[0] > 0)
		{
			Size		live = MemoryContextMemAllocated((MemoryContext) c->p[0], true) + (Size) c->u[2];

			if (add_size((Size) c->u[1], ALLOCSET_SMALL_MAXSIZE) > (Size) c->u[0] - Min(live, (Size) c->u[0]))
				ereport(ERROR, (errcode(ERRCODE_INSUFFICIENT_RESOURCES), errmsg("maintenance_work_mem is too low for the sift build postings"),
								errdetail("The participant holds %zu bytes and needs another %zu of its %zu bytes.", live, (Size) c->u[1], (Size) c->u[0]), errhint("Raise maintenance_work_mem.")));
		}
#endif
	}
	else if (op == 3)
	{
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
	}
	else if (op == 10)
		*c = (Bm25HostCall) {.p = {c->p[0], VARDATA_ANY((const text *) c->p[0])}, .i = {VARSIZE_ANY_EXHDR((const text *) c->p[0])}};
	else if (op == 11)
		float_to_shortest_decimal_buf((float4) c->f[0], (char *) c->p[0]);
	else if (op == 12)
	{
		if (sub == 0 || sub == 2)
		{
			pg_wchar	wstack[WBUF_LEN];
			int			len = (int) c->i[1];
			pg_wchar   *w = len < WBUF_LEN ? wstack : palloc((Size) (len + 1) * sizeof(pg_wchar));
			int			wl = pg_mb2wchar_with_len((const char *) c->p[sub == 0 ? 0 : 1], w, len);
			regex_t    *re = sub == 0 ? palloc0(sizeof(regex_t)) : (regex_t *) c->p[0];
			int			rc = sub == 0 ? pg_regcomp(re, w, wl, REG_ADVANCED | REG_NOSUB, C_COLLATION_OID) : pg_regexec(re, w, wl, 0, NULL, 0, NULL, 0);

			if (w != wstack)
				pfree(w);
			c->i[2] = (rc == REG_OKAY) ? 0 : ((rc == REG_NOMATCH) ? 1 : 2);
			if (sub == 0)
			{
				c->b[1] = (re->re_info & REG_UBACKREF) != 0;
				if (rc != REG_OKAY)
				{
					pg_regerror(rc, re, (char *) c->p[2], (size_t) c->u[0]);
					pfree(re);
					re = NULL;
				}
				c->p[1] = re;
			}
			else if (rc != REG_OKAY && rc != REG_NOMATCH)
				pg_regerror(rc, re, (char *) c->p[2], (size_t) c->u[0]);
		}
		else if (sub == 1)
		{
			pg_wchar   *w = NULL;
			size_t		n = 0;
			int			rc = pg_regprefix((regex_t *) c->p[0], &w, &n);

			c->b[0] = (rc == REG_PREFIX || rc == REG_EXACT);
			if (c->b[0])
			{
				char	   *buf = palloc(n * (size_t) pg_database_encoding_max_length() + 1);
				int			mlen = pg_wchar2mb_with_len(w, buf, (int) n);

				pfree(w);
				*c = (Bm25HostCall) {.p = {c->p[0], buf}, .i = {0, 0, mlen, mlen > SIFT_MAX_TERM_BYTES ? pg_mbcliplen(buf, mlen, SIFT_MAX_TERM_BYTES) : mlen}, .b = {true}};
			}
		}
		else if (sub == 3)
		{
			pg_regfree((regex_t *) c->p[0]);
			pfree(c->p[0]);
		}
		else if (sub == 4)
		{
			MemoryContextCallback *cb = palloc0(sizeof(*cb));

			*cb = (MemoryContextCallback) {.func = bm25_regex_free, .arg = c->p[0]};
			MemoryContextRegisterResetCallback(CurrentMemoryContext, cb);
		}
		else if (sub == 5)
			c->i[1] = pg_mblen((const char *) c->p[0]);
	}
	else if (op == 13)
	{
		if (sub == 0)
			c->b[0] = GetDatabaseEncoding() == PG_UTF8;
		else if (sub == 1)
			analyzer_ts_begin((SiftAnalyzer *) c->p[0]);
		else if (sub == 2)
		{
#if !defined(SIFT_HOST_SQLITE) && !defined(SIFT_HOST_MARIADB)
			if (c->p[0] != NULL)
				sift_ts_begin((SiftTsStem *) c->p[0]);
#endif
		}
		else if (sub == 3)
#if !defined(SIFT_HOST_SQLITE) && !defined(SIFT_HOST_MARIADB)
			c->p[2] = sift_ts_open((const char *) c->p[0], (MemoryContext) c->p[1]);
#else
			c->p[2] = NULL;
#endif
		else if (sub == 4)
		{
			int			enc = GetDatabaseEncoding();

			if (enc != PG_UTF8 && enc != PG_SQL_ASCII)
				ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift requires a UTF8 or SQL_ASCII database, not %s", GetDatabaseEncodingName()), errhint("Create a database with ENCODING 'UTF8' and restore the data into it.")));
			c->b[0] = (enc == PG_UTF8);
		}
		else if (sub == 5)
		{
			const SiftOptions *o = (const SiftOptions *) c->p[0];

			*c = (Bm25HostCall) {.p = {c->p[0], (void *) sift_options_stemmer(o), (void *) sift_options_fields(o)}, .i = {0, o->prefix_index, o->analyzer}, .b = {o->case_folding, o->accent_folding, o->accent_folding_set}};
		}
		else if (sub == 6)
			pg_verify_mbstr(GetDatabaseEncoding(), (const char *) c->p[0], (int) c->i[1], false);
	}
	else if (op == 14)
	{
		if (sub == 0)
			((SiftTextRead) c->p[0]) (c->p[1], (int) c->i[1], (uint8 *) c->p[2], (int) c->i[2]);
		else if (sub == 1)
			((SiftTermEmit) c->p[0]) (c->p[1], (const char *) c->p[2], (int) c->i[1], (uint32) c->u[0], c->b[0]);
		else if (sub == 2)
			c->b[0] = ((bool (*) (void *, uint64)) c->p[0]) (c->p[1], c->u[0]);
		else if (sub == 3)
			c->b[0] = ((SiftDictSkip) c->p[0]) (c->p[1], (const char *) c->p[2], (int) c->i[1], (const char **) c->p[3], (int *) c->p[4]);
		else if (sub == 4)
			((SiftDictSample) c->p[0]) (c->p[1], (const char *) c->p[2], (int) c->i[1], c->u[0], c->u[1]);
		else if (sub == 5)
			c->b[0] = ((SiftDictVisit) c->p[0]) (c->p[1], (const char *) c->p[2], (int) c->i[1], (const SiftTermInfo *) c->p[3]);
		else if (sub == 6)
			c->p[1] = (void *) ((sift_cur *) c->p[0])->seek((sift_cur *) c->p[0], (uint32_t) c->u[0]);
		else if (sub == 7)
			c->u[2] = ((sift_cur *) c->p[0])->gr.locate((sift_cur *) c->p[0], (uint32_t) c->u[0], (uint32_t) c->u[1]);
		else if (sub == 8)
			c->p[1] = (void *) ((sift_cur *) c->p[0])->group_read((sift_cur *) c->p[0], c->u[0], (uint32_t) c->u[1]);
		else if (sub == 9)
			((const sift_cur *) c->p[0])->group_peek((const sift_cur *) c->p[0], c->u[0], (uint8_t *) c->p[1]);
		else if (sub == 10)
			((SiftWalkVisit) c->p[0]) (c->p[1], (const char *) c->p[2], (int) c->i[1], (const SiftTermInfo *) c->p[3], (const SiftKey *) c->p[4], (const uint8 *) c->p[5], (const uint16 *) c->p[6], (int) c->i[2]);
		else if (sub == 11)
			c->b[0] = ((bool (*) (Relation, const SiftSegEntry *)) c->p[0]) ((Relation) c->p[1], (const SiftSegEntry *) c->p[2]);
	}
}

static void
bm25_exec_b(int32 op, Bm25HostCall *c)
{
	int			sub = (int) c->i[0];

	if (op == 20)
	{
		if (sub == 0)
			c->u[0] = sift_spool_len((const SiftSpool *) c->p[0]);
		else if (sub == 1)
			c->p[0] = sift_spool_begin();
		else if (sub == 2)
			c->p[0] = sift_spool_budget((Size) c->u[0]);
		else if (sub == 3)
			sift_spool_write((SiftSpool *) c->p[0], c->p[1], (Size) c->u[0]);
		else if (sub == 4)
			sift_spool_read((SiftSpool *) c->p[0], c->p[1], (Size) c->u[0]);
		else if (sub == 5)
			sift_spool_seek((SiftSpool *) c->p[0], c->u[0]);
		else if (sub == 6)
			sift_spool_rewind((SiftSpool *) c->p[0]);
		else if (sub == 7 && c->p[0] != NULL)
			sift_spool_close((SiftSpool *) c->p[0]);
		else if (sub == 8)
			c->u[0] = (uint64) sift_spool_arena_free((SiftSpoolArena *) c->p[0]);
		else if (sub == 9)
			c->p[3] = sift_spool_shared((SiftSpoolArena *) c->p[0], (FileSet *) c->p[1], (const char *) c->p[2]);
		else if (sub == 10)
			sift_spool_limit_resident((SiftSpool *) c->p[0], (Size) c->u[0]);
		else if (sub == 11)
			c->p[4] = sift_spool_open((SiftSpoolArena *) c->p[0], (FileSet *) c->p[1], (const char *) c->p[2], *(const SiftSpoolRef *) c->p[3]);
		else if (sub == 12)
			sift_spool_delete((SiftSpoolArena *) c->p[0], (FileSet *) c->p[1], (const char *) c->p[2], *(const SiftSpoolRef *) c->p[3]);
		else if (sub == 13)
			c->b[0] = sift_spool_spilled((const SiftSpool *) c->p[0]);
		else if (sub == 14)
			c->u[0] = (uint64) sift_spool_resident(*(const SiftSpoolRef *) c->p[0]);
		else if (sub == 15)
			c->p[1] = sift_spool_pool((SiftSpoolPool *) c->p[0]);
		else if (sub == 16)
			*(SiftSpoolRef *) c->p[1] = sift_spool_export((SiftSpool *) c->p[0]);
	}
	else if (op == 21)
	{
#ifdef SIFT_HAVE_LZ4
		c->b[0] = true;
		if (sub == 1)
			c->i[1] = LZ4_compressBound((int) c->i[1]);
		else if (sub == 2)
			c->i[3] = LZ4_compress_default((const char *) c->p[0], (char *) c->p[1], (int) c->i[1], (int) c->i[2]);
		else if (sub == 3)
			c->i[3] = LZ4_decompress_safe((const char *) c->p[0], (char *) c->p[1], (int) c->i[1], (int) c->i[2]);
#else
		c->b[0] = false;
		c->i[3] = sub == 2 ? 0 : -1;
#endif
	}
	else if (op == 22)
	{
		if (sub == 0)
			sift_sw_write_spool32((SiftStreamWriter *) c->p[0], (SiftSpool *) c->p[1]);
		else if (sub == 1)
			SIFT_BM25_SPOOL_GATE();
		else if (sub == 2)
		{
			MemoryContext old = MemoryContextSwitchTo((MemoryContext) c->p[0]);

			c->p[1] = BufFileCreateTemp(false);
			MemoryContextSwitchTo(old);
		}
		else if (sub == 3)
		{
			SIFT_INVARIANT(BufFileSeek((BufFile *) c->p[0], 0, 0, SEEK_SET) == 0, "sift: could not rewind the raw position block");
			if (c->u[0] > 0)
				BufFileWrite((BufFile *) c->p[0], c->p[1], (size_t) c->u[0]);
		}
		else if (sub == 4)
			BufFileWrite((BufFile *) c->p[0], c->p[1], (size_t) c->u[0]);
		else if (sub == 5 && c->p[0] != NULL)
			BufFileClose((BufFile *) c->p[0]);
		else if (sub == 6)
			((SiftPostingHeader) c->p[0]) (c->p[1], (SiftTermInfo *) c->p[2]);
		else if (sub == 7)
			c->u[1] = ((SiftPositionRead) c->p[0]) (c->p[1], (uint8 *) c->p[2], (size_t) c->u[0]);
	}
	else if (op == 23)
	{
		int			k = (int) c->i[1];

		if (sub == 0)
			*c = (Bm25HostCall) {
				.i = {0, sift_max_expansions, (int) sift_limit(query_leaves, SIFT_MAX_LEAVES), (int) sift_limit(plan_expansions, SIFT_PLAN_MAX_EXPANSIONS), work_mem, (int) sift_limit(rank_batch_leaves, RANK_BATCH_MAX_LEAVES), (int) sift_limit(rank_batch_units, RANK_BATCH_MAX_UNITS)},
				.u = {sift_dict_max(c->b[0]), sift_blob_max(c->b[0]), TEST_KNOB(sift_test_run_docs, PG_INT32_MAX / 2), (uint64) Max(Min(sift_prefix_gather_kb, work_mem / 2), 1) * 1024, (uint64) TEST_KNOB(sift_test_range_bytes, 65536), (uint64) sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1)},
			};
		else if (sub == 1)
#ifdef SIFT_TESTING
			*c = (Bm25HostCall) {.i = {0, sift_test_pool_blocks, sift_test_segment_postings, sift_test_segfmt, sift_test_rank_mode, sift_test_fanin}, .u = {(uint64) Min((Size) c->u[0], (Size) sift_limit_or(run_resident_bytes, (Size) c->u[0]))}, .b = {sift_test_block_tf_check}};
#else
			c->i[4] = -1;
#endif
		else if (sub == 2)
		{
			if (k == 0)
				SIFT_TEST_GATE_INVAL(sift_test_count_gate, 1);
			else if (k == 1)
				TEST_MERGE_TERM((uint32) c->u[0], c->u[1]);
#ifdef SIFT_TESTING
			else if (k == 2)
				sift_test_dead_windows++;
			else if (k == 3)
				sift_docdir_stats.bytes_read += (Size) c->u[0];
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

				if (c->u[0] < lengthof(ids))
					sift_phase_visit(ids[c->u[0]]);
			}
		}
	}
}

static void
bm25_exec_c(int32 op, Bm25HostCall *c)
{
	int			sub = (int) c->i[0];

	if (op == 30)
	{
		if (sub == 0)
			SIFT_SEG_CORRUPT((Relation) c->p[0], c->u[0], "%s", (const char *) c->p[1]);
		else if (sub == 1)
			SIFT_SEG_CORRUPT((Relation) c->p[0], c->u[0], "Header (gen %llu, %llu docs, SBs %u-%u, avgdl %g) does not match its directory entry.", ULL(c->u[1]), ULL(c->u[2]), (uint32) c->u[3], (uint32) c->u[4], c->f[0]);
		else if (sub == 2)
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift index \"%s\" uses segment format %u; this build supports up to %u", c->p[0] ? RelationGetRelationName((Relation) c->p[0]) : "sift", (uint32) c->u[0], (uint32) c->u[1]), errhint("Upgrade pg_sift to a version that reads format %u.", (uint32) c->u[0])));
	}
	else if (op == 31)
	{
		if (sub == 0)
			c->b[0] = sift_wt_bm25_f21((SiftWriteTarget *) c->p[0]);
		else if (sub == 1)
			c->p[1] = sift_sw_begin((SiftWriteTarget *) c->p[0], c->u[0]);
		else if (sub == 2)
			c->u[0] = sift_sw_tell((const SiftStreamWriter *) c->p[0]);
		else if (sub == 3)
			sift_sw_write((SiftStreamWriter *) c->p[0], c->p[1], (Size) c->u[0]);
		else if (sub == 4)
			sift_sw_write_spool((SiftStreamWriter *) c->p[0], (SiftSpool *) c->p[1]);
		else if (sub == 5)
		{
			int			n = 0;

			c->p[1] = sift_sw_finish((SiftStreamWriter *) c->p[0], &n);
			c->i[1] = n;
		}
		else if (sub == 6)
			c->u[0] = sift_wt_write_seghdr((SiftWriteTarget *) c->p[0], (const SiftSegHeaderData *) c->p[1], (const SiftExtent *) c->p[2], (int) c->i[1], NULL, 0);
		else if (sub == 7)
			c->p[2] = sift_attr_src((SiftWriteTarget *) c->p[0], (MemoryContext) c->p[1]);
	}
	else if (op == 32)
	{
		if (sub == 0)
			c->p[2] = sift_seg_read_header((Relation) c->p[0], (const SiftSegEntry *) c->p[1]);
		else if (sub == 1)
			sift_sr_init((SiftStreamReader *) c->p[0], (Relation) c->p[1], (const SiftExtent *) c->p[2], (int) c->i[1], c->u[0]);
		else if (sub == 2)
		{
			const void *src = sift_sr_get((SiftStreamReader *) c->p[0], c->u[0], (Size) c->u[1], c->p[1]);

			if (src != c->p[1])
				memcpy(c->p[1], src, (Size) c->u[1]);
			sift_sr_unlock((SiftStreamReader *) c->p[0]);
		}
		else if (sub == 3)
			sift_sr_unlock((SiftStreamReader *) c->p[0]);
		else if (sub == 4)
			sift_sr_release((SiftStreamReader *) c->p[0]);
		else if (sub == 5)
			sift_sr_prefetch_multi((const SiftMultiRange *) c->p[0], (int) c->i[1]);
	}
	else if (op == 33)
	{
		if (sub == 0)
			((SiftWriteProgress) c->p[0]) (c->p[1], c->u[0]);
		else if (sub == 1)
			((void (*) (void *, BlockNumber, const OffsetNumber *, int, int64 *, uint8 *)) c->p[0]) (c->p[1], (BlockNumber) c->u[0], (const OffsetNumber *) c->p[2], (int) c->i[1], (int64 *) c->p[3], (uint8 *) c->p[4]);
		else if (sub == 2)
			((void (*) (void *)) c->p[0]) (c->p[1]);
		else if (sub == 3)
			((SiftReadTerm) c->p[0]) (c->p[1], (uint8 *) c->p[2], (Size) c->u[0]);
		else if (sub == 4)
			c->b[0] = ((IndexBulkDeleteCallback) c->p[0]) ((ItemPointer) c->p[1], c->p[2]);
		else if (sub == 5)
			((void (*) (void *, const SiftKey *, const uint16 *, const uint16 *, int)) c->p[0]) (c->p[1], (const SiftKey *) c->p[2], (const uint16 *) c->p[3], (const uint16 *) c->p[4], (int) c->i[1]);
		else if (sub == 6)
			((void (*) (void *, const char *, int, const SiftTermInfo *)) c->p[0]) (c->p[1], (const char *) c->p[2], (int) c->i[1], (const SiftTermInfo *) c->p[3]);
		else if (sub == 7)
			((void (*) (void *, const SiftKey *, const uint8 *, const uint16 *, const uint8 *, const uint32 *, int)) c->p[0]) (c->p[1], (const SiftKey *) c->p[2], (const uint8 *) c->p[3], (const uint16 *) c->p[4], (const uint8 *) c->p[5], (const uint32 *) c->p[6], (int) c->i[1]);
		else if (sub == 8)
			((void (*) (uint64, uint64)) c->p[0]) (c->u[0], c->u[1]);
	}
	else if (op == 34)
	{
		const SiftLive *l = (const SiftLive *) c->p[0];
		const SiftLive2HeaderData *h = (const SiftLive2HeaderData *) c->p[1];

		if (sub == 0)
			sift_live_write((SiftWriteTarget *) c->p[0], c->u[0], (uint32) c->u[1], c->u[2], (BlockNumber *) c->p[1], (uint32 *) c->p[2]);
		else if (sub == 1)
			sift_live2_write((SiftWriteTarget *) c->p[0], c->u[0], (uint32) c->u[1], (uint32) c->u[2], (SiftSpool *) c->p[1], (SiftSpool *) c->p[2], c->b[0], (BlockNumber *) c->p[3], (uint32 *) c->p[4]);
		else if (sub == 2)
			sift_live_dirty(l, (uint8 *) c->p[1]);
		else if (sub == 3)
			sift_live_copy(l, c->u[0], (Size) c->u[1], (uint8 *) c->p[1]);
		else if (sub == 4)
			c->u[0] = sift_live_ndead(l);
		else if (sub == 5)
			sift_live_clear(l, (uint32) c->u[0], (const uint64 *) c->p[1], (int) c->i[1]);
		else if (sub == 6)
			sift_live2_header(l, (SiftLive2HeaderData *) c->p[1]);
		else if (sub == 7)
			sift_live2_dirty(l, h, (uint8 *) c->p[2]);
		else if (sub == 8)
			c->u[1] = sift_live2_region(l, h, (uint32) c->u[0], (uint64 *) c->p[2]);
		else if (sub == 9)
			sift_live2_clear(l, h, (uint32) c->u[0], (const uint64 *) c->p[2], (int) c->i[1], (SiftLive2Dead *) c->p[3]);
		else if (sub == 10)
			c->u[1] = sift_live2_dead(l, h, (uint32) c->u[0]);
		else if (sub == 11)
			sift_live2_set_dead(l, h, (uint32) c->u[0], (uint32) c->u[1], (const uint32 *) c->p[2]);
		else if (sub == 12)
			sift_seg_mark_dirty((Relation) c->p[0], (SiftSegEntry *) c->p[1]);
		else if (sub == 13)
			c->u[0] = sift_live2_bounds_read(l, h, (SiftLive2BoundEntry **) c->p[2], (MemoryContext) c->p[3]);
		else if (sub == 14)
			c->b[0] = sift_live2_bounds_header(l, h, (SiftLive2BoundsHdr *) c->p[2]);
		else if (sub == 15)
			sift_live2_set_bounds(l, h, (const SiftLive2BoundEntry *) c->p[2], (uint32) c->u[0], (uint32) c->u[1]);
		else if (sub == 16)
			c->b[0] = sift_live2_dead_fields(l, h, (uint64 *) c->p[2]);
		else if (sub == 17)
			sift_live2_dead_all(l, h, (uint32 *) c->p[2]);
	}
	else if (op == 35)
	{
		if (sub == 0)
			c->b[0] = sift_docdir_get((SiftSegment *) c->p[0], (uint32) c->u[0], (SiftDocSBRef **) c->p[1], (uint64 **) c->p[2], (void **) c->p[3]);
		else if (sub == 1)
			sift_docdir_ready(c->p[0]);
		else if (sub == 2)
			c->b[0] = sift_segcache_has((const SiftStreamReader *) c->p[0], (int) c->i[1], c->u[0], (Size) c->u[1]);
		else if (sub == 3)
			c->b[0] = sift_seg_cache_get((SiftSegment *) c->p[0], (int) c->i[1], c->u[0], (Size) c->u[1], (void **) c->p[1], (void **) c->p[2]);
		else if (sub == 4)
			sift_segcache_ready(c->p[0]);
		else if (sub == 5)
			c->b[0] = sift_segcache_can_keep((Size) c->u[0]);
		else if (sub == 6)
			c->b[0] = sift_segcache_get((SiftStreamReader *) c->p[0], (int) c->i[1], c->u[0], (Size) c->u[1], (MemoryContext) c->p[1], (void **) c->p[2], (void **) c->p[3]);
		else if (sub == 7)
			*c = (Bm25HostCall) {.p = {c->p[0], c->p[0] ? (void *) &((Relation) c->p[0])->rd_locator : NULL}, .u = {(uint64) sift_cache_limit_bytes(), sift_cache_tick()}, .b = {
#ifdef SIFT_TESTING
				sift_cache_stress
#else
				false
#endif
			}};
		else if (sub == 8)
			sift_host_cache_lock();
		else if (sub == 9)
			sift_host_cache_unlock();
		else if (sub == 10 && c->i[1] >= 0 && c->i[1] < 3)
		{
			bm25_cache_kinds[c->i[1]] = (SiftCacheKind) {(const char *) c->p[0], (uint64 (*) (void *)) c->p[1], (bool (*) (void *)) c->p[2], (void (*) (void *)) c->p[3], NULL, (Size (*) (void *)) c->p[4], NULL};
			sift_cache_register(&bm25_cache_kinds[c->i[1]]);
		}
	}
	else if (op == 36)
	{
		if (sub == 0)
		{
			const SiftDirSnapshot *d = (const SiftDirSnapshot *) c->p[0];

			*c = (Bm25HostCall) {.p = {c->p[0], (void *) d->segs}, .i = {0, d->nsegs}, .u = {d->version, (uint64) sift_dir_bytes(d)}, .f = {(double) (float4) d->meta.k1, (double) (float4) d->meta.b}};
		}
		else if (sub == 1)
			c->p[1] = c->b[0] ? sift_dir_copy((const SiftDirSnapshot *) c->p[0]) : (c->b[1] ? sift_dir_read_memo((Relation) c->p[0]) : sift_dir_read((Relation) c->p[0]));
		else if (sub == 2)
			*c = (Bm25HostCall) {.f = {(double) (float4) sift_index_options((Relation) c->p[0])->k1, (double) (float4) sift_index_options((Relation) c->p[0])->b}};
		else if (sub == 3)
			sift_analyzer_config_from_index((Relation) c->p[0], (SiftAnalyzerConfig *) c->p[1]);
		else if (sub == 4)
			sift_budget_check((Size) c->u[0], (int) c->i[1], (const char *) c->p[0], (const char *) c->p[1], (const char *) c->p[2]);
		else if (sub == 5)
		{
			((IndexBulkDeleteResult *) c->p[0])->num_index_tuples += c->i[1];
			((IndexBulkDeleteResult *) c->p[0])->tuples_removed += c->i[2];
		}
		else if (sub == 6 && sift_dir_layout_differs((const SiftDirSnapshot *) c->p[1], (uint32) c->u[0]))
			sift_lane_layout_error((Relation) c->p[0], "analyzer options");
	}
}

static void
bm25_exec_d(int32 op, Bm25HostCall *c)
{
	int			sub = (int) c->i[0];

	if (op == 40)
	{
		if (sub == 0)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift query exceeds the limit of %d leaves across predicates", (int) c->i[1]), errhint("Combine fewer @@> predicates or simplify the query.")));
		else if (sub == 1)
		{
			MemoryContext old = MemoryContextSwitchTo((MemoryContext) c->p[2]);

			*(List **) c->p[0] = lappend(*(List **) c->p[0], c->p[1]);
			MemoryContextSwitchTo(old);
		}
		else if (sub == 2)
			*c = (Bm25HostCall) {.p = {c->p[0], c->p[0] ? (void *) ((List *) c->p[0])->elements : NULL}, .i = {0, list_length((List *) c->p[0])}};
		else if (sub == 3)
			c->b[0] = sift_tidbridge_intersect_pages((const SiftTidBridgeSB *) c->p[0], (const uint64 *) c->p[1], (uint64 *) c->p[2]);
	}
	else if (op == 41)
	{
		if (sub == 0)
			c->b[0] = ((SiftNextRangeFn) c->p[0]) (c->p[1], (uint32 *) c->p[2], (uint32 *) c->p[3]);
		else if (sub == 1)
			sift_vis_sb_mask((SiftVis *) c->p[0], (uint32) c->u[0], (uint64 *) c->p[1]);
		else if (sub == 2)
			c->i[1] = sift_vis_filter_page((SiftVis *) c->p[0], (BlockNumber) c->u[0], (uint64 *) c->p[1]);
		else if (sub == 3)
			c->b[0] = ((SiftVerifyFn) c->p[0]) (c->p[1], (ItemPointer) c->p[2], c->b[1], (text **) c->p[3]);
		else if (sub == 4)
			c->b[0] = ((SiftGroupVerifyFn) c->p[0]) (c->p[1], (ItemPointer) c->p[2], c->b[1], (text **) c->p[3], (int64 *) c->p[4], (uint8 *) c->p[5]);
		else if (sub == 5)
			((SiftPageFn) c->p[0]) (c->p[1], (BlockNumber) c->u[0], (const uint64 *) c->p[2]);
		else if (sub == 6)
			c->b[0] = ((SiftPageStepFn) c->p[0]) (c->p[1], (BlockNumber) c->u[0], (const uint64 *) c->p[2]);
	}
	else if (op == 50)
	{
		SiftParShared *sh = (SiftParShared *) c->p[0];

		if (sub == 0)
			*c = (Bm25HostCall) {
				.p = {sh ? &sh->next : NULL, sh ? &sh->theta : NULL, sh ? &sh->filter_state : NULL, sh ? &sh->filter_cv : NULL, sh ? &sh->mutex : NULL, sh ? &sh->stream_cv : NULL, sh ? &sh->units_state : NULL, sh ? &sh->units_cv : NULL},
				.u = {offsetof(SiftParShared, slot), sizeof(SiftParSlot), offsetof(SiftParShared, filter_bm), offsetof(SiftParShared, nattached), offsetof(SiftParShared, units), offsetof(SiftParShared, bind)},
			};
		else if (sub == 1)
		{
			if (c->i[1] == 0)
				SpinLockInit((slock_t *) c->p[0]);
			else if (c->i[1] == 1)
				SpinLockAcquire((slock_t *) c->p[0]);
			else if (c->i[1] == 2)
				SpinLockRelease((slock_t *) c->p[0]);
			else if (c->i[1] == 3)
				ConditionVariableInit((ConditionVariable *) c->p[0]);
			else if (c->i[1] == 4)
				ConditionVariablePrepareToSleep((ConditionVariable *) c->p[0]);
			else if (c->i[1] == 5)
				ConditionVariableSleep((ConditionVariable *) c->p[0], WAIT_EVENT_PARALLEL_FINISH);
			else if (c->i[1] == 6)
				ConditionVariableCancelSleep();
			else if (c->i[1] == 7)
				ConditionVariableBroadcast((ConditionVariable *) c->p[0]);
		}
		else if (sub == 2)
		{
			if (c->i[1] == 0)
			{
				dsa_pointer dp = dsa_allocate_extended((dsa_area *) c->p[0], (Size) c->u[0], DSA_ALLOC_HUGE);

				c->u[1] = (uint64) dp;
				c->p[1] = dsa_get_address((dsa_area *) c->p[0], dp);
			}
			else if (c->i[1] == 1)
				c->p[1] = DsaPointerIsValid((dsa_pointer) c->u[0]) ? dsa_get_address((dsa_area *) c->p[0], (dsa_pointer) c->u[0]) : NULL;
			else if (c->i[1] == 2 && DsaPointerIsValid((dsa_pointer) c->u[0]))
				dsa_free((dsa_area *) c->p[0], (dsa_pointer) c->u[0]);
		}
		else if (sub == 3)
		{
			if (c->i[1] == 0)
				sift_bound_init((SiftAtomicBound *) c->p[0], sift_bound_key_f32((float4) c->f[0]));
			else if (c->i[1] == 1)
				c->f[0] = (double) sift_bound_f32(sift_bound_load((const SiftAtomicBound *) c->p[0]));
			else if (c->i[1] == 2)
				sift_bound_raise((SiftAtomicBound *) c->p[0], sift_bound_key_f32((float4) c->f[0]));
		}
		else if (sub == 4)
			c->i[2] = ((SiftParNextFn) c->p[0]) (c->p[1], (SiftParHit *) c->p[2], (int) c->i[1]);
		else if (sub == 5)
			c->b[0] = ((SiftParEmitFn) c->p[0]) (c->p[1], (const SiftParHit *) c->p[2]);
	}
}

SiftStatus
sift_bm25_host_op(int32 op, Bm25HostCall *c, SiftErrBuf *err)
{
	SiftStatus	st = SIFT_STATUS_OK;

	R3_TRY_BEGIN();
	if (op < 20)
		bm25_exec_a(op, c);
	else if (op < 30)
		bm25_exec_b(op, c);
	else if (op < 40)
		bm25_exec_c(op, c);
	else
		bm25_exec_d(op, c);
	R3_TRY_END(err, st);
	return st;
}
