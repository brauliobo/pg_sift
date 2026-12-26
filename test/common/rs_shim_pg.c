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

#ifdef SIFT_HAVE_LZ4
#include <lz4.h>
#endif
#ifdef SIFT_HAVE_ZSTD
#include <zstd.h>
#endif

#include "bm25/analyze/analyze.h"
#include "col/codec/codec.h"
#include "core/bounds.h"
#include "core/limits.h"
#include "core/sift_rs_ffi.h"
#include "test/common/pgshim.h"
#include "test/common/rs_shim.h"

/* Page / Buffer I/O (weak references dispatch to test fake buffer pools when present). */
extern Buffer ReadBuffer(Relation reln, BlockNumber blockNum) __attribute__((weak));
extern Buffer sift_blk_read(Relation reln, BlockNumber blk, int lockmode) __attribute__((weak));
extern void LockBuffer(Buffer buffer, int mode) __attribute__((weak));
extern void ReleaseBuffer(Buffer buffer) __attribute__((weak));
extern void UnlockReleaseBuffer(Buffer buffer) __attribute__((weak));

static int
rs_lock_mode_to_pg(uint8_t mode)
{
	return mode == SIFT_BUF_LOCK_EXCLUSIVE ? BUFFER_LOCK_EXCLUSIVE : BUFFER_LOCK_SHARE;
}

static uint8_t *
rs_buf_page_ptr(Buffer b)
{
	if (b <= 0 || BufferBlocks == NULL)
		return NULL;
	return (uint8_t *) (BufferBlocks + ((size_t) (b - 1)) * BLCKSZ);
}

SiftStatus
sift_host_buf_read(HostRel *rel, uint32_t blkno, uint8_t lock_mode, HostBuf *out, SiftErrBuf *err)
{
	SiftStatus	st;

	memset(out, 0, sizeof(*out));
	if (ReadBuffer == NULL && sift_blk_read == NULL)
	{
		sift_rs_errbuf_set(err, SIFT_STATUS_ERR_UNSUPPORTED,
						   "sift_host_buf_read: no buffer pool linked in unit harness", NULL, NULL);
		return SIFT_STATUS_ERR_UNSUPPORTED;
	}
	RS_SHIM_TRY(err, st)
	{
		Buffer		b;

		if (ReadBuffer != NULL)
		{
			b = ReadBuffer((Relation) rel, (BlockNumber) blkno);
			if (lock_mode != SIFT_BUF_LOCK_NONE && LockBuffer != NULL)
				LockBuffer(b, rs_lock_mode_to_pg(lock_mode));
		}
		else
			b = sift_blk_read((Relation) rel, (BlockNumber) blkno,
							  lock_mode == SIFT_BUF_LOCK_NONE ? BUFFER_LOCK_SHARE : rs_lock_mode_to_pg(lock_mode));
		out->id = (uint64_t) (int64_t) b;
		out->page = rs_buf_page_ptr(b);
		out->blkno = blkno;
		out->lock_mode = lock_mode;
	}
	RS_SHIM_CATCH();
	return st;
}

SiftStatus
sift_host_buf_read_batch(HostRel *rel, const SiftHostBlockRead *reqs,
						 uint32_t nreqs, HostBuf *outs, SiftErrBuf *err)
{
	for (uint32_t i = 0; i < nreqs; i++)
		memset(&outs[i], 0, sizeof(outs[i]));
	for (uint32_t i = 0; i < nreqs; i++)
	{
		SiftStatus	st = sift_host_buf_read(rel, reqs[i].blkno, reqs[i].lock_mode, &outs[i], err);

		if (st != SIFT_STATUS_OK)
		{
			sift_host_buf_release_batch(outs, i);
			return st;
		}
	}
	return SIFT_STATUS_OK;
}

void
sift_host_buf_release(HostBuf *buf)
{
	Buffer		b;
	uint8_t		mode;

	if (buf == NULL || buf->id == 0)
		return;
	b = (Buffer) (int64_t) buf->id;
	mode = buf->lock_mode;
	memset(buf, 0, sizeof(*buf));
	if (mode != SIFT_BUF_LOCK_NONE && UnlockReleaseBuffer != NULL)
		UnlockReleaseBuffer(b);
	else if (ReleaseBuffer != NULL)
		ReleaseBuffer(b);
}

void
sift_host_buf_release_batch(HostBuf *bufs, uint32_t nbufs)
{
	for (uint32_t i = nbufs; i > 0; i--)
		sift_host_buf_release(&bufs[i - 1]);
}

SiftStatus
sift_host_buf_read_slices(HostRel *rel, const SiftHostSliceCopy *copies,
						  uint32_t ncopies, uint8_t *dst_base, size_t dst_cap,
						  uint8_t expect_type, uint64_t expect_gen,
						  uint32_t expect_part_id, uint8_t io_mode, SiftErrBuf *err)
{
	(void) rel;
	(void) copies;
	(void) dst_base;
	(void) dst_cap;
	(void) expect_type;
	(void) expect_gen;
	(void) expect_part_id;
	(void) io_mode;
	if (ncopies == 0)
		return SIFT_STATUS_OK;
	sift_rs_errbuf_set(err, SIFT_STATUS_ERR_UNSUPPORTED,
					   "sift_host_buf_read_slices: no storage layer linked in unit harness", NULL, NULL);
	return SIFT_STATUS_ERR_UNSUPPORTED;
}

SiftStatus
sift_host_page_check(HostRel *rel, const HostBuf *buf,
					 uint8_t expect_type, uint64_t expect_gen, SiftErrBuf *err)
{
	(void) rel;
	(void) buf;
	(void) expect_type;
	(void) expect_gen;
	(void) err;
	return SIFT_STATUS_OK;
}

/* Generic XLog */

SiftStatus
sift_host_xlog_start(HostRel *rel, HostXlog **out, SiftErrBuf *err)
{
	(void) rel;
	*out = NULL;
	sift_rs_errbuf_set(err, SIFT_STATUS_ERR_UNSUPPORTED,
					   "sift_host_xlog_start: no WAL layer linked in unit harness", NULL, NULL);
	return SIFT_STATUS_ERR_UNSUPPORTED;
}

SiftStatus
sift_host_xlog_register(HostXlog *xlog, HostBuf *buf, uint32_t flags,
						uint8_t **page_out, SiftErrBuf *err)
{
	(void) xlog;
	(void) buf;
	(void) flags;
	*page_out = NULL;
	sift_rs_errbuf_set(err, SIFT_STATUS_ERR_UNSUPPORTED,
					   "sift_host_xlog_register: no WAL layer linked in unit harness", NULL, NULL);
	return SIFT_STATUS_ERR_UNSUPPORTED;
}

SiftStatus
sift_host_xlog_finish(HostXlog *xlog, SiftErrBuf *err)
{
	(void) xlog;
	(void) err;
	return SIFT_STATUS_OK;
}

void
sift_host_xlog_abort(HostXlog *xlog)
{
	(void) xlog;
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

/* Hashing & Compression */

uint32_t
sift_host_hash_bytes(const uint8_t *data, size_t len)
{
	return (uint32_t) DatumGetUInt32(hash_bytes((const unsigned char *) data, (int) len));
}

uint64_t
sift_host_hash_bytes_ext(const uint8_t *data, size_t len, uint64_t seed)
{
	return (uint64_t) DatumGetUInt64(hash_bytes_extended((const unsigned char *) data, (int) len, seed));
}

uint64_t
sift_host_hash_u32_ext(uint32_t k, uint64_t seed)
{
	return (uint64_t) DatumGetUInt64(hash_bytes_uint32_extended(k, seed));
}

bool
sift_host_colz_available(uint8_t alg)
{
#ifdef SIFT_HAVE_LZ4
	if (alg == SIFT_CC_ALG_LZ4)
		return true;
#endif
#ifdef SIFT_HAVE_ZSTD
	if (alg == SIFT_CC_ALG_ZSTD)
		return true;
#endif
	(void) alg;
	return false;
}

size_t
sift_host_colz_bound(uint8_t alg, size_t len)
{
#ifdef SIFT_HAVE_LZ4
	if (alg == SIFT_CC_ALG_LZ4)
		return len <= (size_t) LZ4_MAX_INPUT_SIZE ? (size_t) LZ4_compressBound((int) len) : 0;
#endif
#ifdef SIFT_HAVE_ZSTD
	if (alg == SIFT_CC_ALG_ZSTD)
		return ZSTD_compressBound(len);
#endif
	(void) alg;
	return len + 64;
}

SiftStatus
sift_host_lz4_compress(const uint8_t *src, size_t src_len,
					   uint8_t *dst, size_t dst_cap, size_t *out_len, SiftErrBuf *err)
{
	*out_len = 0;
#ifdef SIFT_HAVE_LZ4
	if (src_len > (size_t) LZ4_MAX_INPUT_SIZE)
	{
		sift_rs_errbuf_set(err, SIFT_STATUS_ERR_LIMIT, "LZ4 input exceeds LZ4_MAX_INPUT_SIZE", NULL, NULL);
		return SIFT_STATUS_ERR_LIMIT;
	}
	{
		int			cap = dst_cap > (size_t) INT_MAX ? INT_MAX : (int) dst_cap;
		int			r = LZ4_compress_default((const char *) src, (char *) dst, (int) src_len, cap);

		if (r <= 0)
		{
			sift_rs_errbuf_set(err, SIFT_STATUS_ERR_LIMIT, "LZ4 compressed output did not fit destination buffer", NULL, NULL);
			return SIFT_STATUS_ERR_LIMIT;
		}
		*out_len = (size_t) r;
		return SIFT_STATUS_OK;
	}
#else
	(void) src;
	(void) src_len;
	(void) dst;
	(void) dst_cap;
	sift_rs_errbuf_set(err, SIFT_STATUS_ERR_UNSUPPORTED, "LZ4 not available", NULL, NULL);
	return SIFT_STATUS_ERR_UNSUPPORTED;
#endif
}

SiftStatus
sift_host_lz4_decompress(const uint8_t *src, size_t src_len,
						 uint8_t *dst, size_t dst_len, SiftErrBuf *err)
{
#ifdef SIFT_HAVE_LZ4
	int			r;

	if (src_len > (size_t) INT_MAX || dst_len > (size_t) INT_MAX)
	{
		sift_rs_errbuf_set(err, SIFT_STATUS_ERR_CORRUPT_DATA, "LZ4 decompress size out of range", NULL, NULL);
		return SIFT_STATUS_ERR_CORRUPT_DATA;
	}
	r = LZ4_decompress_safe((const char *) src, (char *) dst, (int) src_len, (int) dst_len);
	if (r < 0 || (size_t) r != dst_len)
	{
		sift_rs_errbuf_set(err, SIFT_STATUS_ERR_CORRUPT_DATA, "LZ4 decompression failed", NULL, NULL);
		return SIFT_STATUS_ERR_CORRUPT_DATA;
	}
	return SIFT_STATUS_OK;
#else
	(void) src;
	(void) src_len;
	(void) dst;
	(void) dst_len;
	sift_rs_errbuf_set(err, SIFT_STATUS_ERR_UNSUPPORTED, "LZ4 not available", NULL, NULL);
	return SIFT_STATUS_ERR_UNSUPPORTED;
#endif
}

SiftStatus
sift_host_zstd_compress(const uint8_t *src, size_t src_len, int32_t level,
						uint8_t *dst, size_t dst_cap, size_t *out_len, SiftErrBuf *err)
{
	*out_len = 0;
#ifdef SIFT_HAVE_ZSTD
	{
		size_t		r = ZSTD_compress(dst, dst_cap, src, src_len, level != 0 ? (int) level : 3);

		if (ZSTD_isError(r))
		{
			sift_rs_errbuf_set(err, SIFT_STATUS_ERR_LIMIT, ZSTD_getErrorName(r), NULL, NULL);
			return SIFT_STATUS_ERR_LIMIT;
		}
		*out_len = r;
		return SIFT_STATUS_OK;
	}
#else
	(void) src;
	(void) src_len;
	(void) level;
	(void) dst;
	(void) dst_cap;
	sift_rs_errbuf_set(err, SIFT_STATUS_ERR_UNSUPPORTED, "zstd not available", NULL, NULL);
	return SIFT_STATUS_ERR_UNSUPPORTED;
#endif
}

SiftStatus
sift_host_zstd_decompress(const uint8_t *src, size_t src_len,
						  uint8_t *dst, size_t dst_len, SiftErrBuf *err)
{
#ifdef SIFT_HAVE_ZSTD
	size_t		r = ZSTD_decompress(dst, dst_len, src, src_len);

	if (ZSTD_isError(r) || r != dst_len)
	{
		sift_rs_errbuf_set(err, SIFT_STATUS_ERR_CORRUPT_DATA, "zstd decompression failed", NULL, NULL);
		return SIFT_STATUS_ERR_CORRUPT_DATA;
	}
	return SIFT_STATUS_OK;
#else
	(void) src;
	(void) src_len;
	(void) dst;
	(void) dst_len;
	sift_rs_errbuf_set(err, SIFT_STATUS_ERR_UNSUPPORTED, "zstd not available", NULL, NULL);
	return SIFT_STATUS_ERR_UNSUPPORTED;
#endif
}

/* StringInfo & Limits */

SiftStatus
sift_host_stringinfo_append(void *si, const uint8_t *data, size_t len, SiftErrBuf *err)
{
	SiftStatus	st;

	if (si == NULL || len == 0)
		return SIFT_STATUS_OK;
	RS_SHIM_TRY(err, st)
	{
		appendBinaryStringInfo((StringInfo) si, (const char *) data, (int) len);
	}
	RS_SHIM_CATCH();
	return st;
}

void
sift_host_stringinfo_reset(void *si)
{
	if (si != NULL)
		resetStringInfo((StringInfo) si);
}

int32_t
sift_host_stringinfo_len(const void *si)
{
	return si != NULL ? ((const StringInfoData *) si)->len : 0;
}

int64_t
sift_host_limit_get(const char *name, int64_t def)
{
#ifdef SIFT_TESTING
	if (name != NULL)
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

/* Weak trapping fallbacks for Slice 1 leaf-referenced PG hooks in standalone unit tests
 * that link only a subset of src/ (overridden by strong definitions whenever linked). */
#define S1_WEAK_TRAP_V(ret, name, params) \
	__attribute__((weak)) ret name params; \
	__attribute__((weak)) ret name params { pgshim_unreached(#name); }

S1_WEAK_TRAP_V(bool, agg_node_may_raise, (const void *n))
S1_WEAK_TRAP_V(bool, agg_node_quiet, (const void *n))
S1_WEAK_TRAP_V(bool, agg_query_has_extern_param, (const void *n))
S1_WEAK_TRAP_V(bool, agg_type_equal_image, (uint32_t t))
S1_WEAK_TRAP_V(bool, agg_lookup_skip_unsafe, (const void *n))
S1_WEAK_TRAP_V(bool, initplan_ok, (const void *r, const void *p))
S1_WEAK_TRAP_V(bool, lut_subplan_ok, (const void *r, const void *s))
S1_WEAK_TRAP_V(const void *, osa_round, (bool arr))
S1_WEAK_TRAP_V(void *, sift_agg_collapse_offset_sums, (void *n))
S1_WEAK_TRAP_V(void, sift_agg_exec_detach_bypassed, (void *c))
S1_WEAK_TRAP_V(bool, sift_agg_key_generic, (const void *s, const void *c))
S1_WEAK_TRAP_V(uint64_t, sift_agg_native_datum, (const void *v, uint16_t r, uint32_t t, int s))
S1_WEAK_TRAP_V(uint64_t, sift_agg_numeric_nan, (void))
S1_WEAK_TRAP_V(bool, sift_agg_param_value, (const void *p, const void *pi, uint64_t *v, bool *nu))
S1_WEAK_TRAP_V(void, sift_agg_result_put, (uint32_t t, void *d, uint16_t r, uint64_t v))
S1_WEAK_TRAP_V(int, sift_agg_result_vec_type, (uint32_t t))
S1_WEAK_TRAP_V(void *, sift_agg_route_keys, (void *r))
S1_WEAK_TRAP_V(bool, sift_agg_step_open, (MemoryContext cx, const void *n, uint32_t rel, void *s, const void **c))
S1_WEAK_TRAP_V(void, sift_agg_step_runs, (void *s, const void *v, const void *bs, void *h, uint16_t *ho))
S1_WEAK_TRAP_V(bool, sift_agg_type_native, (uint32_t t))
S1_WEAK_TRAP_V(uint64_t, sift_agg_vec_datum, (const void *v, uint16_t r, uint32_t t, int s, bool *nu))
S1_WEAK_TRAP_V(int64_t, sift_col_numeric_key, (int sc, uint64_t d, int mode))
S1_WEAK_TRAP_V(bool, sift_flip7_types_numeric_fits, (int sc, uint64_t d))
S1_WEAK_TRAP_V(bool, sift_has_agg_spec, (const void *p))
S1_WEAK_TRAP_V(MemoryContext, sift_mem_allocset_create, (MemoryContext p, const char *n))
S1_WEAK_TRAP_V(void, sift_star_read_of, (const void *a, void *b, void *c))
S1_WEAK_TRAP_V(bool, sift_star_lazy_match_const_col, (void *a, void *b, void *c, void *d, void *e, void *f))
S1_WEAK_TRAP_V(bool, sift_star_lazy_match_index_keys_at, (void *a, void *b, int c, void *d, void *e, void *f, void *g))
S1_WEAK_TRAP_V(const void *, sift_star_lazy_resolve_ios_var, (void *a, const void *b))
S1_WEAK_TRAP_V(void *, sift_star_lazy_rewrite_ios_expr, (void *a, void *b))
S1_WEAK_TRAP_V(void, sift_star_lazy_set_index, (void *a, void *b, void *c, void *d, void *e))
S1_WEAK_TRAP_V(bool, sift_text_bytes_equal, (uint32_t c))
S1_WEAK_TRAP_V(SiftStatus, sift_agg_pg_host_op, (void *a, uint32_t op, uint64_t x, uint64_t y, int64_t z, uint64_t *o, SiftErrBuf *e))
S1_WEAK_TRAP_V(SiftStatus, sift_agg_pg_host_slice, (void *a, uint32_t op, uint64_t x, uint64_t y, int64_t z, const uint64_t *s1, int n1, const uint64_t *s2, int n2, uint64_t *o, SiftErrBuf *e))
S1_WEAK_TRAP_V(SiftStatus, sift_agg_pg_children, (uint64_t n, uint32_t f, uint32_t r, bool b, uint64_t *o, int c, int *l, SiftErrBuf *e))
#undef S1_WEAK_TRAP_V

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
		return (uintptr_t) CurrentMemoryContext;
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

__attribute__((weak)) void r3_raise_err(SiftStatus st, const SiftErrBuf *err) { bm25_raise(st, err); }
__attribute__((weak)) SiftStatus r3_host_check_interrupts(SiftErrBuf *err pg_attribute_unused()) { return SIFT_STATUS_OK; }
__attribute__((weak)) SiftStatus
r3_host_try(void (*fn)(void *), void *arg, SiftErrBuf *err)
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

typedef struct Bm25ShimCall
{
	void	   *p[8];
	int64_t		i[8];
	uint64_t	u[8];
	double		f[4];
	bool		b[4];
} Bm25ShimCall;

__attribute__((weak)) SiftStatus
sift_bm25_host_op(int32_t op, Bm25ShimCall *c, SiftErrBuf *err)
{
	SiftStatus	st;
	int			sub = (int) c->i[0];

	RS_SHIM_TRY(err, st)
	{
		if (op == 0)
		{
			if (sub == 0)
				c->p[0] = CurrentMemoryContext;
			else if (sub == 1)
				c->p[0] = MemoryContextSwitchTo((MemoryContext) c->p[0]);
			else if (sub == 2)
				c->p[0] = AllocSetContextCreateInternal((MemoryContext) c->p[0], (const char *) c->p[1], c->b[0] ? ALLOCSET_SMALL_SIZES : ALLOCSET_DEFAULT_SIZES);
			else if (sub == 3)
				MemoryContextReset((MemoryContext) c->p[0]);
			else if (sub == 4)
				MemoryContextDelete((MemoryContext) c->p[0]);
			else if (sub == 5)
				c->p[0] = GetMemoryChunkContext(c->p[0]);
			else if (sub == 6 || sub == 7)
				c->u[0] = 0;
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
	}
	RS_SHIM_CATCH();
	return st;
}
