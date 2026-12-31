/*
 * test/common/rs_shim_pg.c - PostgreSQL host-pg I/O, compression, hashing,
 * limits, bounds, and phase-visit weak defaults for standalone unit tests
 * (paired with test/common/rs_shim.c under SIFT_RS_SHIM_HOST_PG).
 */
#include "postgres.h"

#include <limits.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>

#include "common/hashfn.h"
#include "lib/stringinfo.h"
#include "storage/bufmgr.h"
#include "storage/buffile.h"
#include "utils/rel.h"

#include "bm25/query/query.h"
#include "col/hll.h"
#include "core/cachebudget.h"
#include "core/limits.h"
#include "core/span.h"
#include "postgres/ffi.h"
#include "test/common/pgshim.h"
#include "test/common/rs_shim.h"

/* Page / Buffer I/O (weak references dispatch to test fake buffer pools when present). */
extern Buffer ReadBuffer(Relation reln, BlockNumber blockNum) __attribute__((weak));
extern Buffer sift_blk_read(Relation reln, BlockNumber blk, int lockmode) __attribute__((weak));
extern void LockBuffer(Buffer buffer, int mode) __attribute__((weak));
extern void ReleaseBuffer(Buffer buffer) __attribute__((weak));
extern void UnlockReleaseBuffer(Buffer buffer) __attribute__((weak));

__attribute__((weak)) Buffer
ReadBufferExtended(Relation reln, ForkNumber forkNum, BlockNumber blockNum, ReadBufferMode mode, BufferAccessStrategy strategy)
{
	(void) forkNum;
	(void) mode;
	(void) strategy;
	if (ReadBuffer != NULL)
		return ReadBuffer(reln, blockNum);
	return InvalidBuffer;
}

/* Temporary Spill Files (BufFile, backed by pgshim.c) */

SiftStatus
sift_host_buffile_create_temp(bool inter_xact, HostBufFile **out, SiftErrBuf *err)
{
	SiftStatus	st;

	*out = NULL;
	RS_SHIM_TRY(err, st)
	{
		*out = (HostBufFile *) BufFileCreateTemp(inter_xact);
	}
	RS_SHIM_CATCH();
	return st;
}

SiftStatus
sift_host_buffile_write(HostBufFile *f, const uint8_t *data, size_t len, SiftErrBuf *err)
{
	SiftStatus	st;

	RS_SHIM_TRY(err, st)
	{
		BufFileWrite((BufFile *) f, data, len);
	}
	RS_SHIM_CATCH();
	return st;
}

SiftStatus
sift_host_buffile_read_exact(HostBufFile *f, uint8_t *dst, size_t len, SiftErrBuf *err)
{
	SiftStatus	st;

	RS_SHIM_TRY(err, st)
	{
		BufFileReadExact((BufFile *) f, dst, len);
	}
	RS_SHIM_CATCH();
	return st;
}

SiftStatus
sift_host_buffile_seek(HostBufFile *f, int32_t fileno, int64_t offset, int32_t whence,
					   SiftErrBuf *err)
{
	SiftStatus	st;

	RS_SHIM_TRY(err, st)
	{
		if (BufFileSeek((BufFile *) f, fileno, (off_t) offset, whence) != 0)
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not seek temporary spill file")));
	}
	RS_SHIM_CATCH();
	return st;
}

void
sift_host_buffile_close(HostBufFile *f)
{
	if (f != NULL)
		BufFileClose((BufFile *) f);
}

/* Limits */

#ifdef SIFT_TESTING
#pragma weak sift_limit_eff
#endif

int64_t
sift_host_limit_get(const char *name, int64_t def)
{
#ifdef SIFT_TESTING
	if (name != NULL && sift_limit_eff != NULL)
	{
#define X(id, macro, file, value, unit, what, behaviour, setting, hooked) \
		if (strcmp(name, #id) == 0) \
			return sift_limit_eff[SIFT_LIM_##id] != 0 ? sift_limit_eff[SIFT_LIM_##id] : def;
		SIFT_LIMITS(X)
#undef X
	}
#else
	(void) name;
#endif
	return def;
}

SiftStatus
sift_host_ts_stem(void *ts, char *w, int len, int *out_len, SiftErrBuf *err)
{
	SiftStatus	st;
	int			res = len;

	if (ts == NULL)
	{
		*out_len = len;
		return SIFT_STATUS_OK;
	}
	RS_SHIM_TRY(err, st)
	{
		res = sift_ts_stem((SiftTsStem *) ts, w, len);
	}
	RS_SHIM_CATCH();
	*out_len = res;
	return st;
}

void
sift_host_log(uint8_t level, const uint8_t *msg, size_t len)
{
	(void) level;
	(void) msg;
	(void) len;
}

__attribute__((weak)) SiftPhaseInputs
sift_phase_inputs(void)
{
	return (SiftPhaseInputs) {
		.lim_bm25_merge_inputs = sift_bound_value(64),
		.lim_drop_events = sift_bound_value(SIFT_DROP_PAGE_EVENTS),
		.lim_scope_batch_bytes = sift_bound_value(16u * 1024u * 1024u),
		.lim_scope_batch_granules = sift_bound_value(64),
		.lim_scope_pool_inline = sift_bound_value(8u * 1024u * 1024u),
		.lim_topn_frontier = sift_bound_value(4096),
		.lim_tourn_k = sift_bound_value(1048576),
	};
}

__attribute__((weak)) SiftBoundValue
sift_resource_bound(SiftResourceId id, const SiftPhaseInputs *in)
{
	switch (id)
	{
		case SIFT_RESOURCE_agg_group_hash_admit_grant_bytes:
			return sift_bound_floor_div(sift_bound_sub(sift_bound_sub(sift_bound_sub(in->budget, in->shared), in->leader), in->active), in->consumers);
		case SIFT_RESOURCE_agg_group_hash_admit_participants_admitted:
			return in->participants;
		case SIFT_RESOURCE_agg_group_hash_admit_temp_bytes:
			return sift_bound_value(0);
		case SIFT_RESOURCE_agg_topn_f2_expand_frontier_tokens:
			return in->lim_topn_frontier;
		case SIFT_RESOURCE_agg_topn_f2_expand_winners_rows:
			return sift_bound_min(in->lim_tourn_k, sift_bound_if_positive(in->limit_rows, sift_bound_add(in->limit_rows, in->offset_rows)));
		case SIFT_RESOURCE_agg_topn_f2_expand_classified_granules:
			return in->granules;
		case SIFT_RESOURCE_agg_topn_f2_expand_payload_loads:
			return in->scanned;
		case SIFT_RESOURCE_bm25_merge_step_select_inputs_segments:
			return sift_bound_min(sift_bound_mul(sift_bound_value(UINT64_C(2)), in->fanin), sift_bound_min(in->lim_bm25_merge_inputs, in->feasible_readers));
		case SIFT_RESOURCE_bm25_merge_step_select_directory_loads:
			return in->generations;
		case SIFT_RESOURCE_scope_cic_fold_payload_loads:
			return in->required_granules;
		case SIFT_RESOURCE_scope_cic_fold_payload_bytes:
			return in->projected_bytes;
		case SIFT_RESOURCE_scope_cic_fold_batch_granules:
			return sift_bound_min(in->lim_scope_batch_granules, sift_bound_sub(in->claim_end, in->cursor));
		case SIFT_RESOURCE_scope_cic_fold_batch_bytes:
			return sift_bound_min(in->lim_scope_batch_bytes, in->batch_grant);
		case SIFT_RESOURCE_scope_cic_fold_pool_bytes:
			return sift_bound_min(in->lim_scope_pool_inline, in->pool_grant);
		case SIFT_RESOURCE_col_index_drop_cleanup_page_events:
			return in->lim_drop_events;
		case SIFT_RESOURCE_col_index_drop_cleanup_owner_lookups:
			return in->drop_count;
		case SIFT_RESOURCE_col_index_drop_cleanup_heap_cleanups:
			return in->surviving_heaps;
		case SIFT_RESOURCE_col_index_drop_cleanup_temp_read:
		case SIFT_RESOURCE_col_index_drop_cleanup_temp_written:
			return sift_bound_mul(sift_bound_if_positive(in->initial_runs, sift_bound_add(sift_bound_value(UINT64_C(1)), sift_bound_ceil_log(in->initial_runs, sift_bound_value(UINT64_C(2))))), in->encoded_bytes);
		default:
			break;
	}
	return sift_bound_unknown();
}

/* Weak defaults for phase-visit and filter-telemetry hooks defined in PG bridge
 * objects that standalone unit binaries do not always link. */
__attribute__((weak)) void
sift_f2e_pg_totals_phase_visit(int which)
{
	(void) which;
}

__attribute__((weak)) void
sift_r3_cf_cc_note(uint8_t tag, bool handled)
{
	(void) tag;
	(void) handled;
}

__attribute__((weak)) void
sift_f2d_phase_visit(int which)
{
	(void) which;
}

__attribute__((weak)) void
sift_f2c_phase_visit(int which)
{
	(void) which;
}

__attribute__((weak)) void
sift_f2b_phase_visit_cow_span_index(void)
{
}

__attribute__((weak)) SiftStatus
sift_r3_raise_disk_full_try(const char *msg, SiftErrBuf *err)
{
	SiftStatus	st;

	RS_SHIM_TRY(err, st)
	{
		ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("%s", msg)));
	}
	RS_SHIM_CATCH();
	return st;
}

__attribute__((weak)) int64_t
sift_r3_f1_limit(const char *name, int64_t def)
{
	return sift_host_limit_get(name, def);
}

__attribute__((weak)) void
sift_r3_f1_log_string_overflow(int id, int attno, const char *path, int64_t budget)
{
	(void) id;
	(void) attno;
	(void) path;
	(void) budget;
}

typedef struct S1IoShim
{
	uint64_t	a[6];
	int64_t		i[4];
	double		f[4];
	uint64_t	out[4];
} S1IoShim;
extern uint64_t sift_s1_star_lazy_leaf(S1IoShim *io) __attribute__((weak));

__attribute__((weak)) SiftStatus
sift_s1_ast_leaf(uint32_t op, S1IoShim *io, SiftErrBuf *err)
{
	(void) op;
	(void) io;
	(void) err;
	return SIFT_STATUS_OK;
}

__attribute__((weak)) SiftStatus
sift_s1_exec_leaf(uint32_t op, S1IoShim *io, SiftErrBuf *err)
{
	SiftStatus	st = SIFT_STATUS_OK;

	io->out[0] = io->out[1] = io->out[2] = io->out[3] = 0;
	if (op == 22 && sift_s1_star_lazy_leaf != NULL)
	{
		RS_SHIM_TRY(err, st)
		{
			io->out[0] = sift_s1_star_lazy_leaf(io);
		}
		RS_SHIM_CATCH();
	}
	return st;
}

__attribute__((weak)) void
sift_pg_phase_visit_cow(int kind)
{
	(void) kind;
}

__attribute__((weak)) void
sift_f1_pg_query(uint32_t op, void *a)
{
	(void) op;
	(void) a;
}

__attribute__((weak)) SiftStatus
sift_f1_pg_op(uint32_t op, void *a, SiftErrBuf *err)
{
	(void) op;
	(void) a;
	(void) err;
	return SIFT_STATUS_OK;
}

__attribute__((weak)) SiftStatus
sift_core_test_pg_op(uint32_t op, void *a, SiftErrBuf *err)
{
	(void) op;
	(void) a;
	(void) err;
	return SIFT_STATUS_OK;
}

__attribute__((weak)) void *
sift_core_test_guc_var(uint32_t id)
{
	(void) id;
	return NULL;
}

typedef struct SiftPdlArgsShim
{
	void	   *p[10];
	uint64_t	u[8];
	int64_t		i[4];
} SiftPdlArgsShim;

__attribute__((weak)) SiftStatus
sift_host_try_thunk(void (*fn)(void *), void *arg, SiftErrBuf *err)
{
	SiftStatus	st;

	RS_SHIM_TRY(err, st)
	{
		fn(arg);
	}
	RS_SHIM_CATCH();
	return st;
}

__attribute__((weak)) uint64_t
sift_pdl_leaf_a_query(uint32_t op, const void *p0, const void *p1, int64_t i0)
{
	(void) p0;
	(void) p1;
	if (op == 1)
	{
		if (i0 == 12)
			return (uintptr_t) CurrentMemoryContext;
		if (i0 == 24)
			return (uint64_t) sift_host_limit_get("preagg_dims", 16);
		if (i0 == 25)
			return (uint64_t) sift_host_limit_get("preagg_meas", 16);
		if (i0 == 26)
			return (uint64_t) sift_host_limit_get("preagg_rleaves", 16);
		if (i0 == 27)
			return (uint64_t) sift_host_limit_get("preagg_off_max", (int64_t) (256ULL << 20));
	}
	return 0;
}

__attribute__((weak)) SiftStatus
sift_pdl_leaf_a_op(uint32_t op, SiftPdlArgsShim *a, SiftErrBuf *err)
{
	SiftStatus	st;

	RS_SHIM_TRY(err, st)
	{
		if (op == 2 && a->i[0] == 0)
			ereport((int) a->i[1], (errcode((int) a->u[0]), errmsg("%s", (const char *) a->p[0])));
		else if (op == 2 && (a->i[0] == 3 || a->i[0] == 4 || a->i[0] == 5))
			ereport(ERROR, (errcode(ERRCODE_INDEX_CORRUPTED), errmsg("%s", (const char *) a->p[1])));
		else if (op == 2 && a->i[0] == 6)
			ereport(ERROR, (errcode(ERRCODE_DATA_CORRUPTED), errmsg("%s", (const char *) a->p[0])));
	}
	RS_SHIM_CATCH();
	return st;
}

__attribute__((weak)) uint64_t
sift_pdl_leaf_b_query(uint32_t op, const void *p0, const void *p1, int64_t i0)
{
	if (op == 1 && i0 == 7)
		return (uintptr_t) GetMemoryChunkContext(unconstify(void *, p0));
	if (op == 1 && i0 == 8)
		return (uint64_t) hash_bytes((const unsigned char *) p0, (int) (uintptr_t) p1);
	return 0;
}

__attribute__((weak)) SiftStatus
sift_pdl_leaf_b_op(uint32_t op, SiftPdlArgsShim *a, SiftErrBuf *err)
{
	(void) err;
	if (op == 3 && a->i[0] == 5 && a->i[1] == 4)
		a->u[0] = (uint64_t) sift_host_limit_get("f2_granule_rows", 8192);
	return SIFT_STATUS_OK;
}

__attribute__((weak)) uint64_t
sift_pdl_leaf_c_query(uint32_t op, const void *p0, const void *p1, int64_t i0)
{
	(void) op;
	(void) p0;
	(void) p1;
	(void) i0;
	return 0;
}

__attribute__((weak)) SiftStatus
sift_pdl_leaf_c_op(uint32_t op, SiftPdlArgsShim *a, SiftErrBuf *err)
{
	SiftStatus	st;

	RS_SHIM_TRY(err, st)
	{
		if (op == 7 && a->i[0] == 6)
		{
			int64_t		m = a->i[1];

			if (m == 9)
				a->u[0] = (uintptr_t) (a->u[1] ? palloc0((Size) a->u[0]) : palloc((Size) a->u[0]));
			else if (m == 10)
				a->u[0] = (uintptr_t) (a->p[0] ? repalloc(a->p[0], (Size) a->u[0]) : palloc((Size) a->u[0]));
			else if (m == 11)
				pfree(a->p[0]);
			else if (m == 12)
				a->u[0] = (uintptr_t) pstrdup((const char *) a->p[0]);
			else if (m == 13)
				a->u[0] = (uintptr_t) MemoryContextAllocZero((MemoryContext) a->p[0], (Size) a->u[0]);
			else if (m == 15)
				a->u[0] = (uintptr_t) MemoryContextSwitchTo((MemoryContext) a->p[0]);
			else if (m == 16)
				MemoryContextReset((MemoryContext) a->p[0]);
			else if (m == 17)
				MemoryContextDelete((MemoryContext) a->p[0]);
		}
	}
	RS_SHIM_CATCH();
	return st;
}

__attribute__((weak)) int sift_grouped_min_df = 4;
__attribute__((weak)) void __attribute__((noreturn))
sift_codec_corrupt(const char *what) { ereport(ERROR, (errcode(ERRCODE_DATA_CORRUPTED), errmsg("sift: corrupt posting data: %s", what))); }
__attribute__((weak)) void
bm25_raise(SiftStatus st, const SiftErrBuf *err)
{
	const char *msg = (err != NULL && err->msg[0] != '\0') ? err->msg : "sift bm25 engine error";
	int			ec = st == SIFT_STATUS_ERR_SYNTAX ? ERRCODE_SYNTAX_ERROR
		: st == SIFT_STATUS_ERR_LIMIT ? ERRCODE_PROGRAM_LIMIT_EXCEEDED
		: st == SIFT_STATUS_ERR_INVALID_PARAM ? ERRCODE_INVALID_PARAMETER_VALUE
		: st == SIFT_STATUS_ERR_REGEX ? ERRCODE_INVALID_REGULAR_EXPRESSION
		: st == SIFT_STATUS_ERR_UNSUPPORTED ? ERRCODE_FEATURE_NOT_SUPPORTED
		: st == SIFT_STATUS_ERR_OOM ? ERRCODE_OUT_OF_MEMORY
		: st == SIFT_STATUS_ERR_CANCELED ? ERRCODE_QUERY_CANCELED
		: (st == SIFT_STATUS_ERR_CORRUPT_INDEX || st == SIFT_STATUS_ERR_CORRUPT_DATA) ? ERRCODE_DATA_CORRUPTED
		: ERRCODE_INTERNAL_ERROR;

	ereport(ERROR, (errcode(ec), errmsg("%s", msg)));
}

__attribute__((weak)) void
sift_bm25_raise_err(SiftStatus st, const SiftErrBuf *err)
{
	if (st == SIFT_STATUS_ERR_HOST_PROPAGATE)
		sift_pg_raise_status(NULL, st, err);
	bm25_raise(st, err);
}
__attribute__((weak)) SiftStatus sift_bm25_host_check_interrupts(SiftErrBuf *err pg_attribute_unused()) { return SIFT_STATUS_OK; }
__attribute__((weak)) SiftStatus
sift_bm25_host_try(void (*fn)(void *), void *arg, SiftErrBuf *err)
{
	SiftStatus	st;
	RS_SHIM_TRY(err, st)
	{
		fn(arg);
	}
	RS_SHIM_CATCH();
	return st;
}

typedef struct RsShimDropCb
{
	MemoryContextCallback cb;
	void	   *ptr;
	void		(*drop_fn) (void *);
} RsShimDropCb;

static void
rs_shim_drop_cb(void *arg)
{
	RsShimDropCb *slot = (RsShimDropCb *) arg;
	void	   *p = slot->ptr;

	if (p != NULL)
	{
		slot->ptr = NULL;
		slot->drop_fn(p);
	}
}

__attribute__((weak)) void *
rs_register_drop_handle(MemoryContext mcxt, void *ptr, void (*drop_fn) (void *))
{
	RsShimDropCb *slot = MemoryContextAlloc(mcxt, sizeof(RsShimDropCb));

	*slot = (RsShimDropCb) {.cb = {.func = rs_shim_drop_cb, .arg = slot}, .ptr = ptr, .drop_fn = drop_fn};
	MemoryContextRegisterResetCallback(mcxt, &slot->cb);
	return slot;
}

__attribute__((weak)) void
rs_register_drop(MemoryContext mcxt, void *ptr, void (*drop_fn) (void *))
{
	(void) rs_register_drop_handle(mcxt, ptr, drop_fn);
}

__attribute__((weak)) void
rs_drop_handle_now(void *handle)
{
	if (handle != NULL)
		rs_shim_drop_cb(handle);
}

__attribute__((weak)) void
rs_disarm_drop_handle(void *handle)
{
	if (handle != NULL)
		((RsShimDropCb *) handle)->ptr = NULL;
}

__attribute__((weak)) SiftStatus
sift_pg_try_call(void (*fn) (void *), void *arg, SiftErrBuf *err)
{
	SiftStatus	st;

	RS_SHIM_TRY(err, st)
	{
		fn(arg);
	}
	RS_SHIM_CATCH();
	return st;
}
