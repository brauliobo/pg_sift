/*
 * src/host_pg/col_misc_gran_pg.c - Flat SIFT_HOST_TRY PG/arena leaf dispatchers for
 * granule/part, JSONB/array shredding, datum/type/dictcache/shape hooks, and shm notes.
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "agg/datum.h"
#include "agg/expr/num.h"
#include "agg/expr/pg.h"
#include "agg/filter/pg.h"
#include "agg/fuse/fuse.h"
#include "agg/kern/kern.h"
#include "agg/scope/scope.h"
#include "agg/star/run.h"
#include "agg/text_qual.h"
#include "agg/win/datebin_pg.h"
#include "col/am/preds.h"
#include "col/compress.h"
#include "col/dict_stats.h"
#include "col/f1/seg/int.h"
#include "col/f2/daymask.h"
#include "col/f2/lookup/build.h"
#include "col/f2/marks.h"
#include "col/f2/part/agg_totals.h"
#include "col/f2/pred/ext.h"
#include "col/f2/store/store.h"
#include "col/f2/tid/hash.h"
#include "col/fsst.h"
#include "col/granule/cfilt/cc.h"
#include "col/granule/cfilt/str_simd.h"
#include "col/granule/part/range_zone.h"
#include "col/granule/part/vers_codec.h"
#include "col/skip/skip.h"
#include "col/source_fold.h"
#include "core/cachebudget.h"
#include "core/shm/dsmreg.h"
#include "utils/inet.h"
#include "utils/rangetypes.h"
#include "utils/relfilenumbermap.h"

/* ---- 1. Shm notes (used by bm25 unit tests and admin) ---- */
#define NOTES_NAME "sift_shm_notes_1"
#define NOTES_MAX 24
typedef struct ShmNotes {
	slock_t mutex;
	int n;
	char note[NOTES_MAX][SIFT_DSM_NAME_LEN + 200];
} ShmNotes;
static void notes_init(SIFT_DSM_INIT_ARGS) { SpinLockInit(&((ShmNotes *) memset(ptr, 0, sizeof(ShmNotes)))->mutex); }
bool sift_shm_first(const char *name, const char *reason) {
	ShmNotes *s = sift_dsm_try(NOTES_NAME, sizeof(ShmNotes), notes_init);
	bool first = true;
	int i = 0;
	if (!s)
		return true;
	SpinLockAcquire(&s->mutex);
	while (i < s->n && strcmp(s->note[i], name) != 0)
		i++;
	first = i >= s->n || strcmp(s->note[i] + SIFT_DSM_NAME_LEN, reason) != 0;
	if (i < NOTES_MAX)
		(void) (strlcpy(s->note[i], name, SIFT_DSM_NAME_LEN), strlcpy(s->note[i] + SIFT_DSM_NAME_LEN, reason, 200), (s->n = Max(s->n, i + 1)));
	SpinLockRelease(&s->mutex);
	return first;
}
int sift_shm_notes_snapshot(void *dst) {
	ShmNotes *notes = sift_dsm_find(NOTES_NAME, NULL);
	int n = 0;
	if (notes) {
		SpinLockAcquire(&notes->mutex);
		(void) ((n = notes->n), memcpy(dst, notes->note, n * sizeof(notes->note[0])));
		SpinLockRelease(&notes->mutex);
	}
	return n;
}

/* ---- 2. Granule arena/PG error bridge, memo, ReadStream, flat dispatchers ---- */
static SiftStatus gran_capture_err(const SiftErr *gerr, SiftErrBuf *eb) {
	static const SiftStatus map[] = {
		[SIFT_ERR_CORRUPT] = SIFT_STATUS_ERR_CORRUPT_DATA, [SIFT_ERR_UNSUPPORTED] = SIFT_STATUS_ERR_UNSUPPORTED,
		[SIFT_ERR_RANGE] = SIFT_STATUS_ERR_RANGE, [SIFT_ERR_INVALID_PARAM] = SIFT_STATUS_ERR_INVALID_PARAM,
		[SIFT_ERR_LIMIT] = SIFT_STATUS_ERR_LIMIT, [SIFT_ERR_ARENA_FULL] = SIFT_STATUS_ERR_ARENA_FULL,
		[SIFT_ERR_SERIAL] = SIFT_STATUS_ERR_SERIAL_FALLBACK, [SIFT_ERR_WORK_MEM] = SIFT_STATUS_ERR_WORK_MEM,
	};
	SiftStatus st = (size_t) gerr->code < lengthof(map) && map[gerr->code] ? map[gerr->code] : SIFT_STATUS_ERR_CORRUPT_DATA;
	size_t mlen = Min(strnlen(gerr->msg, sizeof(gerr->msg)), sizeof(eb->msg) - 1);
	(void) ((eb->status = st), (eb->arg0 = gerr->arg0), (eb->arg1 = gerr->arg1), (gerr->code == SIFT_ERR_ARENA_FULL && sift_arena_scoped() && (gerr->arg0 || gerr->arg1) ? ((sift_scope->err->arg0 = gerr->arg0), (sift_scope->err->arg1 = gerr->arg1)) : 0), memcpy(eb->msg, gerr->msg, mlen), (eb->msg[mlen] = '\0'), (eb->msg_len = (uint32_t) mlen));
	return st;
}
static SiftErrCode gran_status_to_arena(SiftStatus st, const SiftErrBuf *eb) {
	return st == SIFT_STATUS_ERR_UNSUPPORTED ? SIFT_ERR_UNSUPPORTED : st == SIFT_STATUS_ERR_RANGE ? SIFT_ERR_RANGE : st == SIFT_STATUS_ERR_INVALID_PARAM ? SIFT_ERR_INVALID_PARAM : st == SIFT_STATUS_ERR_LIMIT ? SIFT_ERR_LIMIT : (st == SIFT_STATUS_ERR_ARENA_FULL || st == SIFT_STATUS_ERR_OOM) ? SIFT_ERR_ARENA_FULL : st == SIFT_STATUS_ERR_SERIAL_FALLBACK ? SIFT_ERR_SERIAL : st == SIFT_STATUS_ERR_WORK_MEM ? SIFT_ERR_WORK_MEM : (eb && strstr(eb->msg, "scratch arena exhausted")) ? SIFT_ERR_ARENA_FULL : SIFT_ERR_CORRUPT;
}
bool sift_gran_is_scoped(void) { return sift_arena_scoped(); }
MemoryContext sift_r3_mcxt_current(void) { return CurrentMemoryContext; }
void __attribute__((noreturn)) sift_gran_raise(Relation rel, SiftFfiFrame *frame, SiftStatus st, const SiftErrBuf *eb) {
	if (sift_arena_scoped()) {
		if (eb->arg0 || eb->arg1)
			(void) ((sift_scope->err->arg0 = eb->arg0), (sift_scope->err->arg1 = eb->arg1));
		sift_throw(gran_status_to_arena(st, eb), NULL, "%s", eb->msg[0] ? eb->msg : "granule error");
	}
	sift_pg_raise_status(frame, !rel && st == SIFT_STATUS_ERR_CORRUPT_INDEX ? SIFT_STATUS_ERR_CORRUPT_DATA : st, eb);
}
#define GRAN_TRY(err, ...) \
	do { \
		SiftStatus _gst = SIFT_STATUS_OK; \
		if (sift_arena_scoped()) { \
			SiftErr _gerr = {0}; \
			SiftScope _gsc; \
			jmp_buf _gjmp; \
			sift_scope_enter(&_gsc, sift_scope->arena, &_gerr, &_gjmp); \
			if (_setjmp(_gjmp) == 0) { __VA_ARGS__; sift_scope_leave(&_gsc); } \
			else { sift_scope_leave(&_gsc); _gst = gran_capture_err(&_gerr, (err)); } \
		} else { \
			SIFT_HOST_TRY((err), _gst) { __VA_ARGS__; } \
			SIFT_HOST_CATCH(); \
		} \
		return _gst; \
	} while (0)

void *sift_f2d_scope_alloc(size_t bytes, bool zero, SiftErrBuf *err) {
	size_t n = bytes > 0 ? bytes : 1;
	if (!sift_arena_scoped())
		return sift_host_alloc(NULL, NULL, n, 8, zero, err);
	SiftErr gerr = {0};
	SiftScope sc;
	jmp_buf jmp;
	void *p = NULL;
	sift_scope_enter(&sc, sift_scope->arena, &gerr, &jmp);
	if (_setjmp(jmp) == 0) {
		p = zero ? sift_alloc0(n) : sift_alloc(n);
		sift_scope_leave(&sc);
	} else {
		sift_scope_leave(&sc);
		(void) gran_capture_err(&gerr, err);
	}
	return p;
}
void *sift_f2d_scope_alloc_huge(size_t bytes, SiftErrBuf *err) {
	size_t n = bytes > 0 ? bytes : 1;
	if (sift_arena_scoped())
		return sift_f2d_scope_alloc(n, false, err);
	void *p = NULL;
	SiftStatus st;
	SIFT_HOST_TRY(err, st) { p = MemoryContextAllocHuge(CurrentMemoryContext, n); }
	SIFT_HOST_CATCH();
	return st == SIFT_STATUS_OK ? p : NULL;
}
void sift_f2d_scope_free(void *ptr) {
	if (ptr)
		sift_free(ptr);
}

typedef struct R3PgMemo {
	MemoryContextCallback gone;
	SiftStrMemo m;
} R3PgMemo;
static R3PgMemo *r3_memo_active;
static void r3_memo_gone(void *arg) {
	if (r3_memo_active == arg)
		r3_memo_active = NULL;
}
void sift_cfstr_memo_open(MemoryContext cx) {
	R3PgMemo *pm = MemoryContextAllocZero(cx, sizeof(R3PgMemo));
	(void) ((pm->m.cx = cx), (pm->gone = (MemoryContextCallback) {.func = r3_memo_gone, .arg = pm}), MemoryContextRegisterResetCallback(cx, &pm->gone), (r3_memo_active = pm));
}
SiftStrMemo *sift_cfstr_memo_active(void) { return r3_memo_active ? &r3_memo_active->m : NULL; }

#ifdef SIFT_TESTING
uint64 sift_test_granule_dir_loads = 0;
typedef struct R3CfiltShm {
	pg_atomic_uint64 v[SIFT_CFSTAT_COUNT];
} R3CfiltShm;
static R3CfiltShm *r3_cfilt_shm;
static bool r3_cfilt_shm_tried;
static void r3_cfilt_shm_init(SIFT_DSM_INIT_ARGS) {
	for (int i = 0; i < SIFT_CFSTAT_COUNT; i++)
		pg_atomic_init_u64(&((R3CfiltShm *) ptr)->v[i], 0);
}
static void r3_cfilt_shm_hook(SiftCfiltStatId id, uint64 d) {
	if (r3_cfilt_shm && (uint32) id < SIFT_CFSTAT_COUNT)
		pg_atomic_fetch_add_u64(&r3_cfilt_shm->v[id], d);
}
void sift_cfilt_shm_ensure(void) {
	if (r3_cfilt_shm || r3_cfilt_shm_tried || sift_arena_scoped())
		return;
	r3_cfilt_shm_tried = true;
	if ((r3_cfilt_shm = sift_dsm_try("sift_cfilt_test_1", sizeof(R3CfiltShm), r3_cfilt_shm_init)) != NULL)
		sift_cfilt_stat_set_hook(r3_cfilt_shm_hook);
}
#endif

typedef struct R3VisitStreamCtx {
	const SiftBlockReq *reqs;
	uint32 nreqs, cursor;
} R3VisitStreamCtx;
static BlockNumber r3_visit_stream_cb(ReadStream *s pg_attribute_unused(), void *d, void *p) {
	R3VisitStreamCtx *st = d;
	if (st->cursor >= st->nreqs)
		return InvalidBlockNumber;
	*(SiftIoBufMeta *) p = (SiftIoBufMeta) {.req_idx = st->cursor, .blkno = st->reqs[st->cursor].blkno};
	return st->reqs[st->cursor++].blkno;
}
extern SiftStatus sift_r3_join_fill(void *arg, uint64 off, uint64 n, char *out, SiftErrBuf *err);
static void r3_join_fill_cb(void *arg, uint64 off, uint64 n, char *out) { CF_CALL(*(Relation *) arg, sift_r3_join_fill(arg, off, n, out, &_sift_eb)); }

static void gran_read_stream_blocks(Relation rel, const SiftPart *part, const SiftBlockReq *reqs, uint32 nreqs, const SiftCopySlice *slices, char *dst_base) {
#ifdef SIFT_TESTING
	bool use_stream = sift_test_io_read_stream;
#else
	bool use_stream = true;
#endif
	BufferAccessStrategy bas = sift_maint_ring ? sift_maint_ring : GetAccessStrategyWithSize(BAS_BULKREAD, 2048);
	R3VisitStreamCtx ctx = {reqs, nreqs, 0};
	ReadStream *rs = use_stream ? read_stream_begin_relation(READ_STREAM_FULL | READ_STREAM_MAINTENANCE | READ_STREAM_SEQUENTIAL | SIFT_READ_STREAM_BATCHING, bas, rel, MAIN_FORKNUM, r3_visit_stream_cb, &ctx, sizeof(SiftIoBufMeta)) : NULL;
	for (;;) {
		void *pb = NULL;
		Buffer buf = rs ? read_stream_next_buffer(rs, &pb) : ctx.cursor < ctx.nreqs ? ReadBufferExtended(rel, MAIN_FORKNUM, reqs[ctx.cursor].blkno, RBM_NORMAL, bas) : InvalidBuffer;
		if (!BufferIsValid(buf))
			break;
		SiftIoBufMeta m = rs ? *(SiftIoBufMeta *) pb : (SiftIoBufMeta) {.req_idx = ctx.cursor, .blkno = reqs[ctx.cursor].blkno};
		if (!rs)
			ctx.cursor++;
		LockBuffer(buf, BUFFER_LOCK_SHARE);
		sift_page_expect(rel, BufferGetPage(buf), m.blkno, SIFT_PT_DATA, part->hdr.part_gen, part->hdr.part_id);
		const SiftBlockReq *r = &reqs[m.req_idx];
		for (uint32 s = r->slice_first; s < r->slice_first + r->slice_count; s++)
			memcpy(dst_base + slices[s].dst_off, SiftPageGetData(BufferGetPage(buf)) + slices[s].page_off, slices[s].len);
		UnlockReleaseBuffer(buf);
	}
	if (rs)
		read_stream_end(rs);
	if (bas && bas != sift_maint_ring)
		FreeAccessStrategy(bas);
}

void sift_cm_gran_q(int32 op, CpgCall *c) {
	int w = (int) c->i[0];
	if (op == 10) {
		if (w <= 4)
			(void) (w == 0 ? (SIFT_EXEC_DICT_STAT_INC(code_u32_decodes), 0) : w == 1 ? (SIFT_CFSTAT_FRAMED_BEGIN(), 0) : w == 2 ? (SIFT_CFSTAT_FRAMED_END(), 0) : (SIFT_CFSTAT_ADD(w == 3 ? SIFT_CFSTAT_BLOCKS_SKIPPED : (SiftCfiltStatId) c->i[1], w == 3 ? 1 : c->u[0]), 0));
		else if (w == 5)
			sift_cache_stats_note(SIFT_CACHE_CLS_DICT, c->b[0]);
		else if (w >= 6 && w <= 9) {
			static const SiftResourceId rids[4] = {sift_resource_id(col_dictionary_decode, str_chunks_visits, count), sift_resource_id(col_dictionary_decode, read_str_dict_visits, count), sift_resource_id(col_derived_lineage, write_rows_visits, count), sift_resource_id(col_derived_lineage, source_granules_match_visits, count)};
			(void) rids;
			sift_phase_visit(rids[w - 6]);
		}
#ifdef SIFT_TESTING
		else if (w == 10 || w == 11)
			(void) (w == 10 ? (sift_cfilt_shm_ensure(), 0) : (int) (++sift_test_granule_dir_loads));
		else if (w == 12) {
			uint64 *out = c->p[0];
			(void) (sift_cfilt_shm_ensure(), sift_cfilt_stat_read_local(out, c->b[0]));
			for (int i = 0; i < SIFT_CFSTAT_COUNT && r3_cfilt_shm; i++)
				out[i] += c->b[0] ? pg_atomic_exchange_u64(&r3_cfilt_shm->v[i], 0) : pg_atomic_read_u64(&r3_cfilt_shm->v[i]);
		}
#endif
	} else if (op == 12) {
		if (w <= 2)
			(void) (w == 0 ? (c->b[0] = sift_arena_scoped()) : w == 1 ? (sift_scope_enter(c->p[0], c->p[1], c->p[2], NULL), 0) : (sift_scope_leave(c->p[0]), 0));
		else {
			SiftErr *err = c->p[0];
			const SiftErrBuf *eb = c->p[1];
			size_t n = Min(eb->msg_len, sizeof(err->msg) - 1);
			(void) ((err->code = gran_status_to_arena((SiftStatus) c->i[1], eb)), (eb->arg0 || eb->arg1 ? ((err->arg0 = eb->arg0), (err->arg1 = eb->arg1)) : 0), (err->hint = NULL), memcpy(err->msg, eb->msg, n), (err->msg[n] = '\0'));
		}
	} else if (op == 18) {
		Relation rel = c->p[0];
		(void) (w == 0 ? (c->i[1] = sift_f2_granule_rows()) : w == 1 ? (int64) (c->u[0] = sift_granule_tid_end(c->p[0])) : w == 2 ? (int64) (c->u[0] = sift_part_zones_time_bounds(c->p[0], (int) c->i[1], (int) c->i[2], (int) c->i[3], c->p[1], c->p[2], c->p[3])) : w == 3 ? (int64) (c->u[1] = sift_aux_kll_explicit_k(c->p[0], (uint16) c->u[0])) : w == 4 ? (int64) (uintptr_t) (c->p[1] = (void *) sift_tstride_check(c->p[0], c->u[0], (uint32) c->u[1])) : w == 6 ? (c->b[0] = c->i[1] > 0 && rel->rd_rel->relkind != RELKIND_INDEX && rel->rd_rel->relhasindex) : w == 7 ? (int64) (uintptr_t) (c->p[0] = (void *) r3_join_fill_cb) : ((c->b[0] = rel->rd_rel->relkind == RELKIND_INDEX), (!c->b[0] && c->i[1] > 0 ? (int64) (c->u[0] = TupleDescAttr(RelationGetDescr(rel), (int) c->i[1] - 1)->atttypid) : 0)));
	} else
		(void) (op == 2 ? ((c->i[0] = sift_cc_min(c->p[0])), (c->i[1] = sift_cc_max(c->p[0]))) : op == 3 ? (sift_cck->bss_encode_f8(c->p[0], (uint32) c->u[0], c->p[1]), 0) : op == 4 ? (sift_cck->bss_decode_f8(c->p[0], (uint32) c->u[0], (uint32) c->u[1], (uint32) c->u[2], c->p[1]), 0) : op == 5 ? (c->i[0] = double_to_shortest_decimal_bufn(c->d[0], c->p[0])) : op == 6 ? (int64) (uintptr_t) (c->p[0] = (void *) sift_part_dict_load) : op == 7 ? (int64) (uintptr_t) (c->p[1] = (void *) ((const SiftPart *) c->p[0])->dicts) : op == 8 ? (int64) (c->u[1] = c->b[0] ? U64FromFullTransactionId(sift_xid_to_fxid((TransactionId) c->u[0])) : TransactionIdIsNormal((uint32) c->u[0]) ? FullTransactionIdFromAllowableAt(ReadNextFullTransactionId(), (uint32) c->u[0]).value : FullTransactionIdFromEpochAndXid(0, FrozenTransactionId).value) : op == 11 ? (int64) (c->u[0] = sift_crc32c(c->p[0], (size_t) c->u[0])) : op == 13 ? (c->b[0] = !((const SiftStrMemo *) c->p[0])->cx || GetMemoryChunkContext(c->p[1]) == ((const SiftStrMemo *) c->p[0])->cx) : op == 14 ? (int64) (c->u[0] = sift_aggk->mask_to_sel16(c->p[0], c->p[1], (uint16) c->u[0])) : op == 15 ? (sift_cck->bytes_to_bits(c->p[0], (uint32) c->u[0], c->b[0], c->p[1]), 0) : op == 16 ? (int64) (c->u[0] = sift_cck->count_nonzero_u8(c->p[0], (uint32) c->u[0])) : (int64) (uintptr_t) (c->p[1] = GetMemoryChunkContext(c->p[0])));
}

static void gran_op_body(int32 op, CpgCall *c) {
	if (op <= 10)
		(void) (op == 1 ? (sift_sb_init(c->p[0]), 0) : op == 2 ? (sift_sb_append(c->p[0], c->p[1], (size_t) c->u[0]), 0) : op == 3 ? (sift_sb_spaces(c->p[0], (int) c->i[0]), 0) : op == 4 ? (sift_sb_pad8(c->p[0]), 0) : op == 5 ? (sift_sb_char(c->p[0], (char) c->i[0]), 0) : op == 6 ? (sift_part_buf_zero(c->p[0], c->u[0]), 0) : op == 7 ? (sift_part_buf_pad8(c->p[0]), 0) : op == 8 ? (sift_part_buf_append(c->p[0], c->p[1], c->u[0]), 0) : op == 9 ? (sift_part_buf_reserve(c->p[0], c->u[0]), 0) : (int) (uintptr_t) (c->p[0] = sift_alloc_aligned((size_t) c->u[0], (size_t) c->u[1])));
	else if (op <= 31)
		(void) (op == 20 ? (sift_chunk_tids_head(c->p[0], (int) c->i[0], (int) c->i[1], c->p[1]), 0) : op == 21 ? (sift_chunk_put_tids(c->p[0], c->p[1], (int) c->i[0], c->p[2], c->p[3]), 0) : op == 22 ? (sift_cc_decode(c->p[0], c->p[1]), 0) : op == 23 ? (sift_cc_decode_u32(c->p[0], c->p[1]), 0) : op == 24 ? (sift_cc_decode_range(c->p[0], (uint32) c->u[0], (uint32) c->u[1], c->p[1]), 0) : op == 25 ? (sift_cc_decode_sel(c->p[0], c->p[1], (uint32) c->u[0], c->p[2]), 0) : op == 26 ? (sift_cc_decode_strs_dict(NULL, c->p[0], (uint32) c->u[0], (int) c->i[0], (int) c->i[0], 0, c->p[1], c->p[2], c->p[3]), 0) : op == 27 ? (int) (c->u[1] = sift_cc_strs_bytes(c->p[0], (uint32) c->u[0], (int) c->i[0])) : op == 28 ? (sift_cc_decode_strs_into(c->p[0], (uint32) c->u[0], (int) c->i[0], c->p[1], c->p[2], c->u[1]), 0) : op == 29 ? (int) (uintptr_t) (c->p[1] = sift_cc_open_rows(NULL, c->p[0], (size_t) c->u[0], false, (uint32) c->u[1])) : op == 30 ? (sift_prefix_put_head(c->p[0], c->p[1]), 0) : (int) (c->u[0] = (uint64) sift_prefix_get_head(c->p[0], c->p[1], c->p[2])));
	else if (op <= 54)
		(void) (op == 32 ? (int) (uintptr_t) (c->p[1] = (void *) sift_granule_part_dict(c->p[0], (int) c->i[0], (SiftDictKind) c->i[1])) : op == 33 ? (c->b[0] = sift_ctype_is_c((Oid) c->u[0])) : op == 37 ? (sift_f2_iin_dict(c->p[0], (uint32) c->u[0], c->p[1], c->p[2], c->p[3], c->p[4]), 0) : op == 38 ? (sift_ctest_make(c->p[0], NULL, c->p[1], c->p[2]), 0) : op == 39 ? (sift_alp_put(c->p[0], c->p[1], c->p[2], c->p[3], (int) c->i[0], (uint32) c->u[0]), 0) : op == 40 ? (sift_fsst_put_table(c->p[0], c->p[1]), 0) : op == 51 ? (int) (uintptr_t) (c->p[2] = (void *) sift_colz_zstd_create_ddict((MemoryContext) c->p[0], c->p[1], c->u[0])) : op == 52 ? (((SiftGranuleTidsVisit) c->p[0])(c->p[1], (uint32) c->u[0], c->p[2], (uint16) c->u[1]), 0) : op == 53 ? (gran_read_stream_blocks(c->p[0], c->p[1], c->p[2], (uint32) c->u[0], c->p[3], c->p[4]), 0) : (sift_cc_encode_strs(c->p[0], c->p[1], c->p[2], (uint32) c->u[0], c->p[3], NULL), 0));
	else if (op <= 74)
		(void) (op == 60 ? (c->b[0] = sift_promo_infer(c->p[0], (int) c->i[0], c->p[1], c->p[2])) : op == 61 ? (sift_promo_zone(c->p[0], c->p[1], (int) c->i[0], c->p[2]), 0) : op == 62 ? (int) (uintptr_t) (c->p[0] = sift_col_stats_begin((uint16) c->u[0])) : op == 63 ? (sift_f2_col_stats_granule(c->p[0], (int) c->i[0], c->p[1], (int) c->i[1], (uint32) c->u[0], c->p[2], c->p[3]), 0) : op == 64 ? (int) (uintptr_t) (c->p[2] = sift_f2_col_stats_finish(c->p[0], (int) c->i[0], c->p[1], (int) c->i[1], &c->u[0])) : op == 65 ? (int) (uintptr_t) (c->p[0] = sift_mstats_begin((uint16) c->u[0])) : op == 66 ? (sift_f2_mstats_granule(c->p[0], c->p[1], (int) c->i[0], (int) c->i[1]), 0) : op == 67 ? (int) (uintptr_t) (c->p[2] = sift_mstats_finish(c->p[0], (uint32) c->u[0], c->u[1], &c->u[2])) : op == 68 ? (int) (uintptr_t) (c->p[1] = sift_part_agg_totals_begin((int) c->i[0], c->p[0], 0)) : op == 69 ? (sift_part_agg_totals_add_granule(c->p[0], (uint32) c->u[0], (int) c->i[0], (int) c->i[1], c->p[1]), 0) : op == 70 ? (int) (uintptr_t) (c->p[1] = sift_part_agg_totals_finish(c->p[0], (uint32) c->u[0], &c->u[1])) : op == 71 ? (int) (uintptr_t) (c->p[2] = (void *) sift_range_zone_types(c->p[0], c->p[1])) : op == 72 ? (int) (uintptr_t) (c->p[2] = sift_derived_list_begin(c->p[0], (int) c->i[0], ((const SiftRows *) c->p[1])->preagg_decl, ((const SiftRows *) c->p[1])->derived, NULL, c->p[1])) : op == 73 ? (sift_derived_list_add(c->p[0], (int) c->i[0], c->p[1], (int) c->i[1], c->p[2], c->u[0], NULL), 0) : (int) (uintptr_t) (c->p[1] = sift_derived_list_finish(c->p[0], (int) c->i[0], NULL, &c->u[0])));
	else if (op == 75) {
		SiftPreaggPlan plan;
		const SiftRows *rows = c->p[1];
		c->p[4] = NULL;
		if (sift_preagg_v2_plan(rows, c->p[2], c->p[3], (int) c->i[0], &plan))
			(void) ((plan.extrema_counts = sift_col_meta_preagg_extrema(c->p[0])), (c->p[4] = sift_preagg_v2_begin(&plan, (int) c->i[0], rows->preagg_share ? &rows->preagg_share->budget : NULL)));
	} else if (op == 78) {
		SiftF2KeyMarksStream *m = sift_f2_key_marks_begin(c->p[0], c->p[1], c->p[2], (int) c->i[0]);
		if (m && c->p[3] && !c->b[0] && sift_meta_resolve_minor(c->p[3]) >= SIFT_F2_FMT_2_4)
			sift_f2_key_marks_enable_subgran(m, (uint16) c->i[1]);
		c->p[4] = m;
	} else if (op == 89) {
		const SiftRows *rows = c->p[1];
		SiftF2KllCols kcols = *rows->kll;
		int *nsec = c->p[4], before = *nsec;
		SiftSecInput *secs = c->p[3];
		for (int s = 0; s < kcols.n; s++)
			kcols.k[s] = (uint16) Min(kcols.k[s], sift_aux_kll_explicit_k(c->p[2], kcols.k[s]));
		SiftF2KllBuild *kll = sift_f2_kll_begin((MemoryContext) c->p[0], &kcols, c->u[0]);
		for (int s = 0; s < kcols.n; s++)
			sift_f2_kll_add_col(kll, s, &rows->cols[kcols.col[s]], rows->nrows);
		(void) (sift_f2_kll_add_section(kll, secs, nsec), (*nsec > before ? (int) sift_aux_charge(c->p[2], secs[*nsec - 1].len) : 0));
	} else {
		Relation rel = c->p[0];
		int tcol = (int) c->i[0] - 1;
		(void) (op == 76 ? (c->b[0] = sift_preagg_v2_add_granule(c->p[0], (int) c->i[0], c->p[1], (int) c->i[1], c->p[2], c->u[0])) : op == 77 ? (int) (uintptr_t) (c->p[1] = sift_preagg_v2_finish(c->p[0], &c->u[0])) : op == 79 ? (sift_f2_key_marks_add_granule(c->p[0], c->p[1], (int) c->i[0]), 0) : op == 80 ? (sift_f2_key_marks_cap_subgran(c->p[0], c->u[0]), (int) (uintptr_t) (c->p[1] = sift_f2_key_marks_finish(c->p[0], (int) c->i[0], &c->u[1]))) : op == 81 ? (int) (uintptr_t) (c->p[1] = sift_daymask_begin((uint16) tcol, rel->rd_rel->relkind == RELKIND_INDEX ? sift_f2_rel(rel)->time_unit[0] == 1 : sift_f2_store_open(rel)->schema->cols[tcol].type != SIFT_COLT_DATE)) : op == 82 ? (sift_daymask_add_granule(c->p[0], c->p[1], (int) c->i[0]), 0) : op == 84 ? (c->b[0] ? (c->b[1] = (c->p[0] ? sift_meta_resolve_minor(c->p[0]) : sift_format_version) >= SIFT_F2_FMT_2_4) : (int) (c->u[0] = sift_meta_resolve_minor(c->p[0]))) : op == 85 ? (sift_vers_v2_maybe_compact(c->b[0], c->p[0], c->p[1]), 0) : op == 86 ? (c->b[0] = sift_skip_join(c->p[0], c->p[1], (int) c->i[0], c->p[2], c->p[3])) : c->i[2] == 0 ? (int) (uintptr_t) (c->p[2] = sift_tid_hash_build(c->p[0], (uint16) c->u[0], c->p[1], (int) c->i[0], c->b[0], &c->u[1])) : c->i[2] == 1 ? (sift_tid_hash_build_begin(c->p[0], c->u[0], (uint32) c->u[1], &c->u[2]), 0) : c->i[2] == 2 ? (sift_tid_hash_build_add(c->p[0], c->p[1], (uint16) c->u[0]), 0) : (int) (uintptr_t) (c->p[2] = sift_tid_hash_build_end(c->p[0], c->p[1], (uint32) c->u[0])));
	}
}
SiftStatus sift_cm_gran_op(int32 op, CpgCall *c, SiftErrBuf *eb) { GRAN_TRY(eb, gran_op_body(op, c)); }

/* ---- 3. JSONB / Array Shredding PG Fallback Leaves ---- */
typedef struct CR3JsonbVal {
	int ty;
	bool boolean;
	const void *ptr;
	int len;
} CR3JsonbVal;
typedef struct CR3ArrElem {
	bool isnull, is_int;
	int64 ival;
	const char *str_ptr;
	int str_len;
	void *str_free_ptr;
} CR3ArrElem;
typedef struct Flip7ShredKeysCleanup {
	dlist_node link;
	MemoryContextCallback reset;
	SiftShred *shred;
} Flip7ShredKeysCleanup;
static dlist_head flip7_live_shred_keys = DLIST_STATIC_INIT(flip7_live_shred_keys);
static void flip7_shred_keys_unlink(void *a) { dlist_delete(&((Flip7ShredKeysCleanup *) a)->link); }
static void flip7_shred_keys_at_exit(int c, Datum a) {
	dlist_iter it;
	dlist_foreach(it, &flip7_live_shred_keys)
		sift_shred_reset_keys(dlist_container(Flip7ShredKeysCleanup, link, it.cur)->shred);
}
static void decode_jbv(const JsonbValue *v, CR3JsonbVal *o) {
	*o = (CR3JsonbVal) {(int) v->type, v->type == jbvBool && v->val.boolean, v->type == jbvString ? (const void *) v->val.string.val : v->type == jbvNumeric ? (const void *) v->val.numeric : v->type == jbvBinary ? (const void *) v->val.binary.data : NULL, v->type == jbvString ? v->val.string.len : v->type == jbvBinary ? v->val.binary.len : 0};
}
const char *sift_shred_pay_jsonb(const void *ev, uint32 *len) {
	Jsonb *jb = JsonbValueToJsonb((JsonbValue *) ev);
	*len = VARSIZE(jb);
	return (const char *) jb;
}
void sift_cm_shred_q(int32 op, CpgCall *c) {
	int w = (int) c->i[0];
	uint32 d = (uint32) c->u[0];
	if (op == 11) {
		HeapTuple tp = SearchSysCache2(ATTNUM, ObjectIdGetDatum((Oid) c->u[0]), Int16GetDatum((AttrNumber) c->i[0]));
		c->b[0] = !HeapTupleIsValid(tp) || !((Form_pg_attribute) GETSTRUCT(tp))->attnotnull;
		if (HeapTupleIsValid(tp))
			ReleaseSysCache(tp);
	} else
		(void) (op == 2 ? (c->u[1] = w == 0 ? sift_limit_or(shred_elems, d) : w == 1 ? sift_limit_or(shred_keys, d) : w == 3 ? sift_limit_or(shred_spec_bytes, d) : w == 4 ? sift_limit_or(shred_leaves, d) : w == 5 ? sift_limit_or(shred_groups, d) : w == 6 ? sift_limit_or(shred_steps, d) : w == 7 ? sift_limit_or(shred_text, d) : sift_limit_or(shred_key_bytes, d))
			: op == 7 ? (c->p[0] ? (array_free_iterator(c->p[0]), 0) : 0)
			: op == 8 ? (uint64) (c->i[0] = sift_numeric_int8(c->p[0], &c->b[0]))
			: op == 9 ? (c->b[0] = SIFT_JSON_NULL_CAST_RAISES)
			: (c->b[0] = sift_shred_array_elem_ok(get_element_type((Oid) c->u[0]))));
}
static void shred_op_body(int32 op, CpgCall *c) {
	int w = (int) c->i[0];
	if (op == 3) {
		if (unlikely(stack_is_too_deep()))
			check_stack_depth();
	} else if (op == 6) {
		JsonbIterator *it = *(void **) c->p[0];
		JsonbIteratorToken tok = JsonbIteratorNext(&it, c->p[1], true);
		(void) ((*(void **) c->p[0] = it), (c->i[0] = (int) tok), (tok == WJB_KEY || tok == WJB_VALUE || tok == WJB_ELEM ? (decode_jbv(c->p[1], c->p[2]), 0) : 0));
	} else if (op == 8) {
		if (w == 0) {
			ArrayType *arr = c->p[0];
			Oid elem = ARR_ELEMTYPE(arr);
			ArrayMetaState meta = {.element_type = elem};
			(void) (sift_rs_shred_arr_elem_meta(elem, FLOAT8PASSBYVAL, &meta.typlen, &meta.typbyval, &meta.typalign), (c->u[0] = elem), (c->p[1] = array_create_iterator(arr, 0, &meta)));
		} else {
			Datum d;
			bool nl = false;
			if ((c->b[0] = array_iterate(c->p[0], &d, &nl))) {
				Oid eo = (Oid) c->u[0];
				text *t = !nl && !sift_rs_shred_arr_is_int(eo) ? DatumGetTextPP(d) : NULL;
				*(CR3ArrElem *) c->p[1] = (CR3ArrElem) {.isnull = nl, .is_int = !nl && !t, .ival = !nl && !t ? (eo == INT2OID ? DatumGetInt16(d) : eo == INT4OID ? DatumGetInt32(d) : DatumGetInt64(d)) : 0, .str_ptr = t ? VARDATA_ANY(t) : NULL, .str_len = t ? (int) VARSIZE_ANY_EXHDR(t) : 0, .str_free_ptr = t && (Pointer) t != DatumGetPointer(d) ? (void *) t : NULL};
			}
		}
	} else if (op == 9) {
		if (w == 0) {
			MemoryContext old = MemoryContextSwitchTo(c->p[0]);
			const SiftShredSpec *sp = c->p[1];
			FmgrInfo *fns = palloc0(Max(sp->ncols, 1) * sizeof(FmgrInfo));
			c->p[2] = AllocSetContextCreate(c->p[0], "sift shred recheck errors", ALLOCSET_SMALL_SIZES);
			for (int i = 0; i < sp->ncols; i++)
				if (OidIsValid(sift_rs_shred_recheck_input_fn((int) sp->cols[i].type)))
					fmgr_info(sift_rs_shred_recheck_input_fn((int) sp->cols[i].type), &fns[i]);
			(void) ((c->p[3] = fns), MemoryContextSwitchTo(old));
		} else if (w == 1 || w == 2) {
			ErrorSaveContext esc = {T_ErrorSaveContext, .details_wanted = true};
			MemoryContext old = MemoryContextSwitchTo(c->p[w == 1 ? 0 : 1]);
			Datum d = 0;
			bool ok = false;
			if (w == 2)
				ok = InputFunctionCallSafe(&((FmgrInfo *) c->p[0])[c->i[1]], c->p[2], InvalidOid, -1, (Node *) &esc, &d);
			else
				errsave((Node *) &esc, (errcode(sift_rs_shred_save_sqlstate((int) c->i[1])), errmsg("%s", (const char *) c->p[1])));
			MemoryContextSwitchTo(old);
			if (w == 1)
				c->p[2] = esc.error_data;
			else {
				SiftShredType st = (SiftShredType) c->i[2];
				(void) (pfree(c->p[2]), (c->b[0] = ok), (c->p[3] = ok ? NULL : esc.error_data), ok ? (st == SIFT_SHRED_FLOAT4 || st == SIFT_SHRED_FLOAT8 ? (int) (c->d[0] = st == SIFT_SHRED_FLOAT4 ? sift_f4_datum_wide(d) : DatumGetFloat8(d)) : (int) (c->i[3] = st == SIFT_SHRED_BOOL ? DatumGetBool(d) : st == SIFT_SHRED_INT2 ? DatumGetInt16(d) : st == SIFT_SHRED_INT4 ? DatumGetInt32(d) : DatumGetInt64(d))) : 0);
			}
		} else if (w == 3) {
			const CR3JsonbVal *v = c->p[0];
			c->p[1] = v->ty == jbvString ? pnstrdup(v->ptr, v->len) : v->ty == jbvNumeric ? DatumGetCString(DirectFunctionCall1(numeric_out, NumericGetDatum((Numeric) v->ptr))) : v->ty == jbvBool ? pstrdup(v->boolean ? "true" : "false") : v->ty == jbvBinary ? JsonbToCString(NULL, (JsonbContainer *) v->ptr, v->len) : NULL;
		} else
			c->p[1] = format_type_be((Oid) c->u[0]);
	} else if (op == 10) {
		static bool hooked = false;
		Flip7ShredKeysCleanup *e = MemoryContextAlloc(c->p[1], sizeof(*e));
		(void) (!hooked && (hooked = true) ? (sift_shm_register_before_exit(flip7_shred_keys_at_exit, 0), 0) : 0, (*e = (Flip7ShredKeysCleanup) {.shred = c->p[0], .reset = {.func = flip7_shred_keys_unlink, .arg = e}}), dlist_push_head(&flip7_live_shred_keys, &e->link), MemoryContextRegisterResetCallback(c->p[1], &e->reset));
	} else if (op == 12)
		SIFT_FAIL_CORRUPT("sift: a kept jsonb value of %u bytes is not one", (uint32) c->u[0]);
	else {
		uint32 l = 0;
		(void) (op == 1 ? (int) (uintptr_t) (c->p[1] = c->b[1] ? AllocSetContextCreate(c->p[0] ? c->p[0] : CurrentMemoryContext, "sift shred keys", ALLOCSET_SMALL_SIZES) : sift_mem_allocset_create(c->p[0] ? c->p[0] : CurrentMemoryContext, c->b[0] ? "sift cache shred" : "sift shred")) : op == 2 ? ((c->p[2] = (void *) ((const char *(*)(const void *, uint32 *)) c->p[0])(c->p[1], &l)), (int) (c->u[0] = l)) : op == 4 ? ((c->b[0] = getKeyJsonValueFromContainer((JsonbContainer *) c->p[0], c->p[1], w, c->p[2]) != NULL), c->b[0] ? (decode_jbv(c->p[2], c->p[3]), 0) : 0) : op == 5 ? (int) (uintptr_t) (c->p[1] = JsonbIteratorInit((JsonbContainer *) c->p[0])) : op == 7 ? (w == 0 ? (int) (c->i[1] = DatumGetInt32(DirectFunctionCall1(numeric_scale, NumericGetDatum((Numeric) c->p[0])))) : w == 1 ? (int) (c->d[0] = DatumGetFloat8(DirectFunctionCall1(numeric_float8_no_overflow, NumericGetDatum((Numeric) c->p[0])))) : (int) (uintptr_t) (c->p[1] = DatumGetCString(w == 2 ? DirectFunctionCall1(numeric_out, NumericGetDatum((Numeric) c->p[0])) : DirectFunctionCall1(int8out, Int64GetDatum(c->i[1]))))) : (int) (uintptr_t) (c->p[0] = c->b[0] ? (void *) DatumGetArrayTypeP((Datum) c->u[0]) : (void *) DatumGetJsonbP((Datum) c->u[0])));
	}
}
SiftStatus sift_cm_shred_op(int32 op, CpgCall *c, SiftErrBuf *eb) { CF_TRY(eb, shred_op_body(op, c)); }

/* ---- 4. Types / Numeric / DictCache / Shape Leaves ---- */
typedef struct Flip7DictKey {
	Oid spc_oid, db_oid;
	RelFileNumber rel_number;
	BlockNumber header_blk;
	uint64 gen_id, ndocs;
	int32 col;
	uint32 unit;
} Flip7DictKey;
typedef struct Flip7Unpin {
	MemoryContextCallback cb;
	uint64 ent_id;
	void (*unpin_cb)(uint64);
} Flip7Unpin;
static SiftCacheCounts flip7_dc_counts;
static SiftCacheKind flip7_dc_kind;
static void (*flip7_relcache_cb)(void);
static void flip7_relcache_tramp(Datum a, int c, uint32 h) {
	if (flip7_relcache_cb)
		flip7_relcache_cb();
}
static void flip7_unpin_tramp(void *a) {
	Flip7Unpin *u = a;
	if (u->unpin_cb)
		u->unpin_cb(u->ent_id);
}
static Datum flip7_pow10(int scale) {
	static Datum pow10[SIFT_COL_MAX_WIDE_SCALE + 1];
	if (pow10[scale] == (Datum) 0) {
		MemoryContext old = MemoryContextSwitchTo(TopMemoryContext);
		char txt[SIFT_COL_MAX_WIDE_SCALE + 2] = "1";
		memset(txt + 1, '0', scale);
		txt[scale + 1] = '\0';
		pow10[scale] = DirectFunctionCall3(numeric_in, CStringGetDatum(txt), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1));
		MemoryContextSwitchTo(old);
	}
	return pow10[scale];
}
static Datum flip7_num_scaled(int scale, Datum val, SiftColRound round) {
	Datum sc = DirectFunctionCall2(numeric_mul, val, flip7_pow10(scale));
	return round == SIFT_COL_ROUND_DOWN ? DirectFunctionCall1(numeric_floor, sc) : round == SIFT_COL_ROUND_UP ? DirectFunctionCall1(numeric_ceil, sc) : DirectFunctionCall2(numeric_round, sc, Int32GetDatum(0));
}
static int64 shape_ekey(Oid sub, Datum d) { return sub == INT4OID ? DatumGetInt32(d) : sub == DATEOID ? DatumGetDateADT(d) : DatumGetInt64(d); }
static const Oid flip7_shape_fn[] = {
	[SIFT_COLW_R_CONTAINS - SIFT_COLW_SHAPE_FIRST] = F_RANGE_CONTAINS, [SIFT_COLW_R_CONTAINED - SIFT_COLW_SHAPE_FIRST] = F_RANGE_CONTAINED_BY, [SIFT_COLW_R_OVERLAPS - SIFT_COLW_SHAPE_FIRST] = F_RANGE_OVERLAPS,
	[SIFT_COLW_R_BEFORE - SIFT_COLW_SHAPE_FIRST] = F_RANGE_BEFORE, [SIFT_COLW_R_AFTER - SIFT_COLW_SHAPE_FIRST] = F_RANGE_AFTER, [SIFT_COLW_R_OVERLEFT - SIFT_COLW_SHAPE_FIRST] = F_RANGE_OVERLEFT,
	[SIFT_COLW_R_OVERRIGHT - SIFT_COLW_SHAPE_FIRST] = F_RANGE_OVERRIGHT, [SIFT_COLW_R_ADJACENT - SIFT_COLW_SHAPE_FIRST] = F_RANGE_ADJACENT, [SIFT_COLW_R_ELEM - SIFT_COLW_SHAPE_FIRST] = F_RANGE_CONTAINS_ELEM,
	[SIFT_COLW_N_SUB - SIFT_COLW_SHAPE_FIRST] = F_NETWORK_SUB, [SIFT_COLW_N_SUBEQ - SIFT_COLW_SHAPE_FIRST] = F_NETWORK_SUBEQ, [SIFT_COLW_N_SUP - SIFT_COLW_SHAPE_FIRST] = F_NETWORK_SUP,
	[SIFT_COLW_N_SUPEQ - SIFT_COLW_SHAPE_FIRST] = F_NETWORK_SUPEQ, [SIFT_COLW_N_OVERLAP - SIFT_COLW_SHAPE_FIRST] = F_NETWORK_OVERLAP, [SIFT_COLW_R_EQ - SIFT_COLW_SHAPE_FIRST] = F_RANGE_EQ,
	[SIFT_COLW_N_EQ - SIFT_COLW_SHAPE_FIRST] = F_NETWORK_EQ, [SIFT_COLW_R_EMPTY - SIFT_COLW_SHAPE_FIRST] = F_ISEMPTY_ANYRANGE, [SIFT_COLW_R_NONEMPTY - SIFT_COLW_SHAPE_FIRST] = F_ISEMPTY_ANYRANGE,
	[SIFT_COLW_R_LOWER_INF - SIFT_COLW_SHAPE_FIRST] = F_LOWER_INF_ANYRANGE, [SIFT_COLW_R_LOWER_FIN - SIFT_COLW_SHAPE_FIRST] = F_LOWER_INF_ANYRANGE, [SIFT_COLW_R_UPPER_INF - SIFT_COLW_SHAPE_FIRST] = F_UPPER_INF_ANYRANGE,
	[SIFT_COLW_R_UPPER_FIN - SIFT_COLW_SHAPE_FIRST] = F_UPPER_INF_ANYRANGE, [SIFT_COLW_R_LOWER_INC - SIFT_COLW_SHAPE_FIRST] = F_LOWER_INC_ANYRANGE, [SIFT_COLW_R_LOWER_EXC - SIFT_COLW_SHAPE_FIRST] = F_LOWER_INC_ANYRANGE,
	[SIFT_COLW_R_UPPER_INC - SIFT_COLW_SHAPE_FIRST] = F_UPPER_INC_ANYRANGE, [SIFT_COLW_R_UPPER_EXC - SIFT_COLW_SHAPE_FIRST] = F_UPPER_INC_ANYRANGE,
};
void sift_cm_types_q(int32 op, CpgCall *c) {
	if (op == 1)
		c->u[1] = type_is_enum((Oid) c->u[0]) ? SIFT_COLT_ENUM : (OidIsValid(get_element_type((Oid) c->u[0])) || type_is_range((Oid) c->u[0]) || type_is_multirange((Oid) c->u[0])) ? SIFT_COLT_VARLENA : SIFT_COLT_OTHER;
	else if (op == 2) {
		Form_pg_attribute a = c->p[0];
		int32 tm = a->atttypmod;
		c->u[0] = getBaseTypeAndTypmod(a->atttypid, &tm);
		c->i[0] = tm;
		c->p[1] = NameStr(a->attname);
	} else if (op == 3) {
		Oid e = get_element_type((Oid) c->u[0]);
		c->b[0] = OidIsValid(e) && get_array_type(e) == (Oid) c->u[0];
	} else if (op == 8 || op == 9) {
		Relation idx = op == 8 ? c->p[0] : ((SiftColSegment *) c->p[0])->index;
		const SiftSegEntry *e = op == 8 ? c->p[1] : &((SiftColSegment *) c->p[0])->entry;
		*(Flip7DictKey *) c->p[2] = (Flip7DictKey) {idx->rd_locator.spcOid, idx->rd_locator.dbOid, idx->rd_locator.relNumber, e->header_blk, e->gen, e->ndocs, (int32) c->i[0], (uint32) c->u[0]};
		if (op == 9)
			c->p[3] = ((SiftColSegment *) c->p[0])->mcxt;
	} else
		(void) (op == 5 ? (c->i[0] = sift_backend_cache_kb)
			: op == 6 ? (sift_cache_counted(&flip7_dc_counts, c->b[0]), sift_cache_stats_note(SIFT_CACHE_CLS_DICT, c->b[0]), 0)
			: op == 7 ? ((c->u[0] = ((Relation) c->p[0])->rd_locator.spcOid), (c->u[1] = ((Relation) c->p[0])->rd_locator.dbOid), (c->u[2] = ((Relation) c->p[0])->rd_locator.relNumber), 0)
			: op == 10 ? (c->b[0] = ((const SegHead *) c->p[0])->hdrlen == SEG_HDRLEN((const SiftSegHeaderData *) c->p[1]) && memcmp(((const SegHead *) c->p[0])->hdr, c->p[1], ((const SegHead *) c->p[0])->hdrlen) == 0)
			: op == 11 ? ((c->u[0] = ((const SiftDirSnapshot *) c->p[0])->version), (c->i[0] = ((const SiftDirSnapshot *) c->p[0])->nsegs))
			: op == 12 ? (int64) (c->u[0] = ((const SiftDirSnapshot *) c->p[0])->segs[c->i[0]].gen)
			: op == 13 ? ((c->u[0] = ((SiftCDict *) c->p[0])->n), (c->b[0] = !((SiftCDict *) c->p[0])->slots || !((SiftCDict *) c->p[0])->sorted))
			: op == 14 ? ((((SiftCDict *) c->p[0])->built = (void (*)(SiftCDict *, void *)) c->p[1]), (((SiftCDict *) c->p[0])->built_arg = c->p[2]), 0)
			: (c->i[1] = sift_col_def_shape(sift_col_def(((const SiftColUnit *) c->p[0])->src, (int) c->i[0]))));
}
static void types_op_body(int32 op, CpgCall *c) {
	int w = (int) c->i[0];
	if (op == 2) {
		Datum val = (Datum) c->u[0];
		if (w == 0 || w == 2) {
			Numeric n = DatumGetNumeric(val);
			c->b[0] = w == 0 ? (!numeric_is_nan(n) && !numeric_is_inf(n) && DatumGetInt32(DirectFunctionCall2(numeric_cmp, DirectFunctionCall1(numeric_abs, DirectFunctionCall2(numeric_mul, val, flip7_pow10((int) c->i[1]))), flip7_pow10(SIFT_COL_MAX_SCALE))) < 0) : (numeric_is_nan(n) || numeric_is_inf(n) || DatumGetInt32(DirectFunctionCall1(numeric_scale, NumericGetDatum(n))) != (int) c->i[1]);
		} else if (w == 8)
			SIFT_DAMAGE_DATA(NULL, errmsg("sift_col: a numeric image of %u bytes is damaged", (uint32) c->u[0]));
		else if (w == 9) {
			Numeric n = DatumGetNumeric(val);
			(void) ((c->p[0] = n), (c->u[1] = VARSIZE(n)), (c->u[2] = NumericGetDatum(n)));
		} else
			(void) (w == 1 ? (c->b[0] = numeric_is_nan(DatumGetNumeric(val))) : w == 3 ? (c->i[3] = DatumGetInt64(DirectFunctionCall1(numeric_int8, flip7_num_scaled((int) c->i[1], val, (SiftColRound) c->i[2])))) : w == 4 ? (int64) (c->u[1] = NumericGetDatum(int64_div_fast_to_numeric(c->i[2], (int) c->i[1]))) : w == 5 ? (int64) (uintptr_t) (c->p[0] = DatumGetCString(DirectFunctionCall1(numeric_out, flip7_num_scaled((int) c->i[1], val, (SiftColRound) c->i[2])))) : w == 6 ? (int64) (c->u[1] = DirectFunctionCall3(numeric_in, CStringGetDatum(c->p[0]), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1))) : ((c->p[0] = DatumGetCString(DirectFunctionCall1(numeric_out, val))), (c->b[0] ? (c->i[1] = DatumGetInt32(DirectFunctionCall1(numeric_scale, val))) : 0)));
	} else if (op == 3) {
		const SiftColDef *def = c->p[0];
		SiftColValue *v = c->p[1];
		Datum d = (Datum) c->u[0];
		int16 al = (int16) c->i[0];
		if (def->type == SIFT_COLT_BYTEA || def->type == SIFT_COLT_VARLENA || (def->type != SIFT_COLT_INTERVAL && !c->b[0] && al == -1)) {
			struct varlena *img = pg_detoast_datum((struct varlena *) DatumGetPointer(d));
			(void) ((v->v.s = (const char *) img), (v->len = VARSIZE(img)));
			if ((def->type == SIFT_COLT_BYTEA || def->type == SIFT_COLT_VARLENA) && sift_col_def_arrlen_head(def)) {
				const ArrayType *a = (const ArrayType *) img;
				(void) ((v[1].v.i = ArrayGetNItems(ARR_NDIM(a), ARR_DIMS(a))), (v[2].v.i = ARR_NDIM(a) > 0 && v[1].v.i > 0 ? ARR_DIMS(a)[0] : 0), (v[2].isnull = v[2].v.i == 0), (v->isnull |= (def->flags & SIFT_COLD_NOIMAGE) && (ARR_NDIM(a) == 0 || (ARR_NDIM(a) == 1 && ARR_LBOUND(a)[0] == 1))));
			}
		} else if (def->type == SIFT_COLT_INTERVAL)
			sift_col_interval_lanes(DatumGetIntervalP(d), &v[0].v.i, &v[1].v.i, &v[2].v.i);
		else if (c->b[0]) {
			char *buf = palloc(al);
			(void) (store_att_byval(buf, d, al), (v->v.s = buf), (v->len = al));
		} else
			(void) ((v->v.s = al > 0 ? DatumGetPointer(d) : DatumGetCString(d)), (v->len = al > 0 ? al : (uint32) strlen(v->v.s) + 1));
	} else if (op == 4) {
		const SiftColDef *def = c->p[0];
		const SiftColValue *v = c->p[1];
		MemoryContext old = MemoryContextSwitchTo(c->p[2]);
		if (def->type == SIFT_COLT_NUMERIC || def->type == SIFT_COLT_INTERVAL)
			c->u[1] = def->type == SIFT_COLT_INTERVAL ? IntervalPGetDatum(sift_col_lanes_interval(v[0].v.i, v[1].v.i, v[2].v.i)) : v->isnull ? sift_col_numeric_exception(v->xp, v->xplen) : def->store == SIFT_COLS_STR ? sift_col_image_numeric((const uint8 *) v->v.s, v->len, (int32) v[1].v.i) : def->lanes == 2 ? sift_col_w128_numeric(sift_col_wide_join(v[0].v.i, v[1].v.i), def->scale) : sift_col_key_numeric(def->scale, v->v.i);
		else {
			int64 word = 0;
			(void) (memcpy(&word, v->v.s, (int16) c->i[0]), (c->u[1] = fetch_att(&word, true, (int16) c->i[0])));
		}
		MemoryContextSwitchTo(old);
	} else if (op == 9) {
		if (w == 0) {
			TypeCacheEntry *tc = type_is_range((Oid) c->u[0]) ? lookup_type_cache((Oid) c->u[0], TYPECACHE_RANGE_INFO) : NULL;
			c->u[1] = tc && tc->rngelemtype && lookup_type_cache(tc->rngelemtype->type_id, TYPECACHE_CMP_PROC)->cmp_proc == tc->rng_cmp_proc_finfo.fn_oid ? tc->rngelemtype->type_id : InvalidOid;
		} else if (w == 1) {
			static Oid tc_type = InvalidOid;
			static TypeCacheEntry *tc = NULL;
			const RangeType *r = DatumGetRangeTypeP((Datum) c->u[0]);
			RangeBound lo, hi;
			if (tc_type != RangeTypeGetOid(r))
				(void) ((tc = lookup_type_cache(RangeTypeGetOid(r), TYPECACHE_RANGE_INFO)), (tc_type = RangeTypeGetOid(r)));
			(void) (range_deserialize(tc, r, &lo, &hi, &c->b[0]), (c->b[1] = lo.infinite), (c->b[2] = lo.inclusive), (c->b[3] = hi.infinite), (c->i[3] = hi.inclusive), (c->i[1] = !c->b[0] && !lo.infinite ? shape_ekey(tc->rngelemtype->type_id, lo.val) : 0), (c->i[2] = !c->b[0] && !hi.infinite ? shape_ekey(tc->rngelemtype->type_id, hi.val) : 0));
		} else if (w == 2) {
			inet *ip = DatumGetInetPP((Datum) c->u[0]);
			(void) ((c->b[0] = ip_family(ip) == PGSQL_AF_INET), (c->i[1] = ip_bits(ip)), memcpy(&c->u[1], ip_addr(ip), c->b[0] ? 4 : 8));
		} else if (w == 5) {
			SiftColSel *rows = c->p[2];
			SiftColVec v;
			uint32 *idx = palloc((rows->count + SIFT_COL_IDXPAD) * sizeof(uint32)); /* check-memory: allow bounded by unit, granule, plan, or directory size */
			(void) (sift_col_read(c->p[0], (int) c->i[1], rows, &v), sift_col_sel_idx(rows, idx));
			for (uint32 k = 0; k < rows->count; k++) {
				uint32 len = SIFT_COL_DICT_LEN(v.dict, v.codes[k]);
				void *img = memcpy(palloc(len), SIFT_COL_DICT_STR(v.dict, v.codes[k]), len);
				if (DatumGetBool(c->b[0] ? FunctionCall1(c->p[1], PointerGetDatum(img)) : FunctionCall2(c->p[1], PointerGetDatum(img), (Datum) c->u[0])) == c->b[1])
					sift_col_bit_clear(rows->bits, idx[k]);
				pfree(img);
			}
			(void) (pfree(idx), sift_col_sel_count(rows));
		} else if (w == 4) {
			FmgrInfo *fn = MemoryContextAllocZero(c->p[0], sizeof(FmgrInfo));
			(void) (fmgr_info_cxt(flip7_shape_fn[c->i[1] - SIFT_COLW_SHAPE_FIRST], fn, c->p[0]), (c->p[1] = fn));
		} else
			c->i[1] = shape_ekey(lookup_type_cache((Oid) c->u[0], TYPECACHE_RANGE_INFO)->rngelemtype->type_id, (Datum) c->u[1]);
	} else if (op == 6) {
		Flip7Unpin *u = MemoryContextAlloc(c->p[0], sizeof(Flip7Unpin));
		(void) ((*u = (Flip7Unpin) {{flip7_unpin_tramp, u, NULL}, c->u[0], c->p[1]}), MemoryContextRegisterResetCallback(c->p[0], &u->cb));
	} else
		(void) (op == 1 ? (int) (uintptr_t) (c->p[0] = format_type_be((Oid) c->u[0])) : op == 5 ? ((c->p[5] = sift_cache_create_context("sift cache dictionaries")), (flip7_dc_kind = (SiftCacheKind) {.name = "col_dictcache", .oldest = c->p[0], .evict_one = c->p[1], .evict_all = c->p[2], .counts = &flip7_dc_counts, .bytes = c->p[3]}), (flip7_relcache_cb = c->p[4]), sift_cache_register(&flip7_dc_kind), sift_syscache_register(RELOID, flip7_relcache_tramp, 0), 0) : (c->b[0] = OidIsValid(RelidByRelfilenumber((Oid) c->u[0] == MyDatabaseTableSpace ? InvalidOid : (Oid) c->u[0], (RelFileNumber) c->u[1]))));
}
SiftStatus sift_cm_types_op(int32 op, CpgCall *c, SiftErrBuf *eb) { CF_TRY(eb, types_op_body(op, c)); }

/* ---- 5. Source-Fold Leaves ---- */
typedef struct FoldBin {
	int key;
	SiftDateBin bin;
	const SiftVec *src;
	int64 *out;
	SiftVec vec;
} FoldBin;
struct SiftSrcFold {
	SiftSrcFoldArgs a;
	MemoryContext cx;
	SiftAggInput in;
	SiftAggVexpr *quals;
	List *residual;
	SiftVec vec[SIFT_AGG_MAX_COLS], tidvec;
	const SiftVec *scope_member;
	SiftVec **keyvec, **argvec, **fact;
	int nbins, nderived;
	FoldBin *bins;
	SiftAggDerived *derived;
	SiftAggBq *bq, *bq_prefix, *bq_uncast;
	SiftClause *gate_clause;
	SiftAggPipe *pipe;
	SiftBatchSel bs;
	const uint64 *tag;
	SiftAggSource *src;
	bool count_only;
	SiftAggGroup *into;
	uint64 gated_scratch[SIFT_VEC_WORDS];
	void *rs;
	SiftRsOwned *own;
};
static bool fold_reads_vatt(Node *n, void *vatt) { return n && ((IsA(n, Var) && ((const Var *) n)->varattno == *(const int *) vatt) || expression_tree_walker(n, fold_reads_vatt, vatt)); }
static bool fold_sl(const SiftAggSpec *s, SiftAggCol c) { return c.derive > 0 && sift_agg_pgexpr_sourceless(s, &s->derive[c.derive - 1]); }
static int fold_col_for(SiftSrcFold *f, SiftAggCol c, bool takes_nan, int gate) {
	if (c.derive > 0)
		c = f->a.spec->derive[c.derive - 1].src;
	SiftAggClass cls = sift_agg_col_class(&c);
	int attno = sift_agg_col_batch_attno(&c), vatt = sift_agg_col_input_attno(&c), slot = 0;
	bool is_new = false;
	SIFT_INVARIANT((c.attno > 0 || c.attno == SIFT_AGG_SCORE_ATTNO || sift_agg_attno_found(c.attno) >= 0) && cls != SAGG_C_NONE, "column %d of relation %s is not one the source fold reads", c.attno, sift_rel_label(f->a.spec->relid));
	bool reads_vatt = fold_reads_vatt((Node *) f->a.spec->vqual, &vatt);
	SIFT_RS_CALL(NULL, sift_rs_srcfold_add_col(f->rs, attno, c.jmember, (int) cls, takes_nan, gate, vatt, c.jsonb_cast, c.jint, sift_agg_vatt_raises(vatt), reads_vatt, f->in.ncols, &slot, &is_new, &_sift_eb));
	if (is_new)
		f->in.col[f->in.ncols++] = (SiftAggInCol) {.attno = attno, .typid = c.typid, .scale = c.scale, .path = c.jmember > 0 ? sift_agg_member_path(f->a.spec, c.jmember) : NIL, .numeric_match = c.jmember > 0 ? sift_agg_member_numeric_match(f->a.spec, c.jmember) : NULL, .type = cls == SAGG_C_F64 ? SVEC_F64 : cls == SAGG_C_TEXT ? SVEC_STRVIEW : cls == SAGG_C_DATUM ? SVEC_DATUM : SVEC_I64, .jsonb_cast = c.jsonb_cast, .jint = c.jint};
	return slot;
}
static int fold_slot_of(SiftSrcFold *f, const SiftAggCol *c, bool tn) { return c->derive > 0 ? f->in.ncols + c->derive - 1 : c->src == SAGG_SRC_DIM ? sift_agg_pipe_dim_slot(f->pipe, c->dim, c->slot) : fold_col_for(f, *c, tn, 0); }
static const SiftVec *fold_bq_col(void *arg, const SiftAggInCol *c) {
	SiftSrcFold *f = arg;
	return &f->vec[fold_col_for(f, sift_agg_vatt_is_json(c->attno) ? sift_agg_spec_vatt_col(f->a.spec, c->attno, c->typid, c->scale) : (SiftAggCol) {.attno = c->attno, .typid = c->typid, .scale = c->scale}, false, 0)];
}
static void fold_setup_quals(SiftSrcFold *f) {
	List *source = NIL;
	ParamListInfo pli = f->a.estate ? f->a.estate->es_param_list_info : NULL;
	(void) (f->a.is_table ? (sift_agg_input_init_table(&f->in, f->a.host), 0) : (sift_agg_input_init_rel(&f->in, f->a.host), 0), f->a.estate ? (sift_agg_input_bind(&f->in, f->a.estate), 0) : 0);
	foreach_ptr(Node, cl, f->a.quals) {
		SiftAggInput sc = f->in;
		SiftAggVexpr pr;
		SiftTextQual tq;
		const Var *col;
		MemoryContext tr = AllocSetContextCreate(f->cx, "sift source fold trial", ALLOCSET_SMALL_SIZES), old = MemoryContextSwitchTo(tr);
		bool ok = !sift_text_qual_of(cl, 1, &tq, &col) && sift_agg_vexpr_quals(tr, list_make1(cl), 1, pli, &sc, &pr);
		(void) (MemoryContextSwitchTo(old), MemoryContextDelete(tr), (*(ok ? &source : &f->residual) = lappend(ok ? source : f->residual, cl)));
	}
	if (source != NIL && !sift_agg_vexpr_quals(f->cx, source, 1, pli, &f->in, f->quals = palloc0(sizeof(SiftAggVexpr))))
		SIFT_INVARIANT(false, "the quals of the aggregate scan of %s compiled when each was tried alone", sift_rel_label(f->a.spec->relid));
	for (int i = 0; i < f->a.spec->vqual_prune_n; i++) {
		SiftAggRangeSet set;
		if (!sift_agg_ranges_of(f->cx, list_nth(f->a.spec->vqual, i), 1, pli, &f->in, &set))
			continue;
		if (!f->quals)
			f->quals = palloc0(sizeof(SiftAggVexpr));
		if (f->quals->nsets == SIFT_AGG_MAX_SETS)
			return;
		(void) ((f->quals->set[f->quals->nsets++] = set), (f->a.stats->src_filters += set.periodic));
	}
}
static void fold_bind_cols(SiftSrcFold *f) {
	const SiftAggSpec *spec = f->a.spec;
	const SiftAggExt *x = spec->ext;
	int nvec = sift_agg_spec_nvec(spec);
	SiftAggCol flag;
	for (int i = 0; i < spec->nkeys; i++)
		if (spec->key[i].src != SAGG_SRC_DIM && !fold_sl(spec, spec->key[i]))
			f->keyvec[i] = &f->vec[fold_col_for(f, spec->key[i], sift_agg_key_takes_nan(spec, i), 0)];
	for (int v = 0; v < nvec; v++)
		if (sift_agg_vec_col(spec, v) && sift_agg_vec_col(spec, v)->src != SAGG_SRC_DIM && !fold_sl(spec, *sift_agg_vec_col(spec, v)))
			f->argvec[v] = &f->vec[fold_col_for(f, *sift_agg_vec_col(spec, v), sift_agg_vec_takes_nan(spec, v), sift_agg_vec_fclause(spec, v))];
	for (int d = 0; x && d < x->ndims; d++) {
		for (int k = 0; k < x->dim[d].nkeys; k++)
			if (sift_agg_xdim_key_is_col(&x->dim[d], k) && x->dim[d].fsrc[k] == SAGG_SRC_ATTR)
				fold_col_for(f, sift_agg_xdim_key_col(&x->dim[d], k), false, 0);
		if (sift_agg_star_found_col(f->a.star, d, &flag))
			fold_col_for(f, flag, false, 0);
	}
	for (int i = 0; x && i < x->nrcol; i++)
		if (x->rcol[i].src == SAGG_SRC_ATTR && x->rcol[i].derive == 0)
			fold_col_for(f, x->rcol[i], false, 0);
	(void) (spec->scope_weights ? (f->scope_member = &f->vec[fold_col_for(f, spec->scope_weights->col, false, 0)]) : NULL, (f->derived = palloc0(Max(spec->nderive, 1) * sizeof(SiftAggDerived))), (f->nderived = spec->nderive));
	for (int k = 0; k < spec->nderive; k++) {
		SiftAggDerived *dv = &f->derived[k];
		const SiftAggDerive *sd = &spec->derive[k];
		(void) ((dv->d = sd), sift_vx_out_init(&dv->out, f->cx));
		for (int j = 0; j < k && !dv->prefix; j++)
			if (sift_vn_prefix_of(&spec->derive[j], sd))
				dv->prefix = &f->derived[j];
		if (!sift_agg_pgexpr_sourceless(spec, sd))
			dv->src = &f->vec[fold_col_for(f, sd->src, sd->kind == SVD_PG_EXPR || sift_vn_carries_nan(sd), 0)];
		for (int i = 0; i < sd->ncond; i++)
			dv->cond[i] = &f->vec[fold_col_for(f, sd->cond[i], sift_vn_carries_nan(sd), 0)];
	}
	for (int i = 0; i < spec->nkeys; i++)
		if (spec->key[i].derive > 0)
			f->keyvec[i] = &f->derived[spec->key[i].derive - 1].out.vec;
	for (int j = 0; j < spec->naggs; j++)
		if (spec->agg[j].arg.derive > 0)
			f->argvec[j] = &f->derived[spec->agg[j].arg.derive - 1].out.vec;
	for (int i = 0; i < spec->nfcols; i++)
		if (spec->fcol[i].derive > 0)
			f->argvec[sift_agg_spec_fvec(spec) + i] = &f->derived[spec->fcol[i].derive - 1].out.vec;
	if (spec->vqual != NIL || f->residual != NIL) {
		SiftAggInput in;
		(void) (f->a.is_table ? (sift_agg_input_init_table(&in, f->a.host), 0) : (sift_agg_input_init_rel(&in, f->a.host), 0), f->residual != NIL ? (f->bq_prefix = sift_agg_bq_open(f->cx, f->residual, &in, fold_bq_col, f, NULL, false)) : NULL, spec->vqual != NIL ? ((f->bq = sift_agg_bq_open(f->cx, spec->vqual, &in, fold_bq_col, f, spec->exec, spec->vqual_ordered)), sift_agg_bq_limit_text_pruning(f->bq, spec->vqual_prune_n, list_length(spec->vqual)), (f->bq_uncast = sift_agg_bq_open_uncast(f->cx, spec->vqual, &in, fold_bq_col, f, spec->exec, spec->vqual_ordered))) : NULL);
	}
	for (int k = 0; k < f->nderived; k++)
		if (f->derived[k].d->kind == SVD_PG_EXPR)
			f->derived[k].pg = sift_agg_pgexpr_bind(f->cx, spec, f->derived[k].d, fold_bq_col, f, f->derived[k].pgin);
	f->bins = palloc0(Max(spec->nbins, 1) * sizeof(FoldBin));
	for (int b = 0; b < spec->nbins; b++)
		(void) ((f->bins[f->nbins] = (FoldBin) {.key = spec->bin[b].key, .bin = sift_agg_datebin(&spec->bin[b]), .src = f->keyvec[spec->bin[b].key], .out = MemoryContextAllocAligned(f->cx, SIFT_VEC_LEN * sizeof(int64) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0)}), (f->keyvec[spec->bin[b].key] = &f->bins[f->nbins++].vec));
	if (sift_agg_ext_piped(x)) {
		int nbin = f->in.ncols + f->nderived, nfact = nbin + f->nbins + (f->a.rows != NULL);
		SiftVecType *type = palloc(Max(nfact, 1) * sizeof(SiftVecType));
		f->fact = palloc(Max(nfact, 1) * sizeof(SiftVec *));
		for (int i = 0; i < f->in.ncols; i++)
			(void) ((type[i] = f->in.col[i].type), (f->fact[i] = &f->vec[i]));
		for (int k = 0; k < f->nderived; k++)
			(void) ((type[f->in.ncols + k] = sift_agg_derive_vec_type(spec, f->derived[k].d)), (f->fact[f->in.ncols + k] = &f->derived[k].out.vec));
		for (int b = 0; b < f->nbins; b++)
			(void) ((type[nbin + b] = SVEC_I64), (f->fact[nbin + b] = &f->bins[b].vec));
		(void) (f->a.rows ? ((type[nfact - 1] = SVEC_I64), (f->tidvec = (SiftVec) {.type = SVEC_I64, .all_valid = true, .dense = true, .data = MemoryContextAllocAligned(f->cx, SIFT_VEC_LEN * sizeof(uint64) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0)}), (f->fact[nfact - 1] = &f->tidvec)) : NULL, (f->pipe = sift_agg_pipe_new(f->cx, spec, f->a.group, f->a.rows, nfact, type)), sift_agg_pipe_take_emit(f->pipe, &f->a.emit, &f->a.emit_arg), sift_agg_star_attach(f->a.star, f->pipe));
		for (int d = 0; d < x->ndims; d++) {
			for (int k = 0; k < x->dim[d].nkeys; k++)
				if (sift_agg_xdim_key_is_col(&x->dim[d], k)) {
					SiftAggCol key = sift_agg_xdim_key_col(&x->dim[d], k);
					f->pipe->fslot[d][k] = fold_slot_of(f, &key, key.scale == SIFT_AGG_SCALE_DATUM);
				}
			f->pipe->found_slot[d] = sift_agg_star_found_col(f->a.star, d, &flag) ? fold_slot_of(f, &flag, false) : -1;
		}
		for (int i = 0; i < x->nrcol; i++)
			f->pipe->rslot[i] = fold_slot_of(f, &x->rcol[i], true);
		for (int i = 0; i < spec->nkeys; i++)
			f->pipe->key_slot[i] = fold_slot_of(f, &spec->key[i], sift_agg_key_takes_nan(spec, i));
		for (int b = 0; b < f->nbins; b++)
			f->pipe->key_slot[f->bins[b].key] = nbin + b;
		for (int v = 0; v < nvec; v++)
			f->pipe->arg_slot[v] = sift_agg_vec_col(spec, v) ? fold_slot_of(f, sift_agg_vec_col(spec, v), sift_agg_vec_takes_nan(spec, v)) : -1;
	}
}
static Var *fold_heap_var(Relation index, int att) {
	AttrNumber ha = index->rd_index->indkey.values[att - 1];
	Oid tid, coll;
	int32 tm;
	if (ha == 0)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a scan key of index \"%s\" is on an expression the stored columns do not give", RelationGetRelationName(index)), errhint("Run the statement with sift.enable_agg = off.")));
	return get_atttypetypmodcoll(index->rd_index->indrelid, ha, &tid, &tm, &coll), makeVar(1, ha, getBaseType(tid), tm, coll, 0);
}
static Node *fold_key_clause(Relation index, const ScanKeyData *k) {
	Var *var = fold_heap_var(index, k->sk_attno);
	int a = k->sk_attno - 1, base = k->sk_strategy == COL_STRAT_NE ? BTEqualStrategyNumber : k->sk_strategy == COL_STRAT_NOT_LIKE ? COL_STRAT_LIKE : k->sk_strategy;
	Oid right = OidIsValid(k->sk_subtype) ? k->sk_subtype : var->vartype;
	int16 tl;
	bool bv;
	if (k->sk_flags & (SK_SEARCHNULL | SK_SEARCHNOTNULL)) {
		NullTest *nt = makeNode(NullTest);
		Var *arg = var;
		if (var->vartype == JSONBOID) {
			const SiftColSchema *sch = sift_col_rel_private(index, CurrentMemoryContext)->schema;
			arg = NULL;
			for (int c = 0; c < sch->ncols && !arg; c++)
				if (sch->cols[c].attno == k->sk_attno && sift_col_def_is_present(&sch->cols[c]))
					arg = makeVar(1, SIFT_AGG_JHELD_VATT + c, INT8OID, -1, InvalidOid, 0);
			if (!arg)
				ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a scan key of index \"%s\" tests a document that has no presence leaf", RelationGetRelationName(index)), errhint("Run the statement with sift.enable_agg = off.")));
		}
		return (nt->arg = (Expr *) arg), (nt->nulltesttype = (k->sk_flags & SK_SEARCHNULL) ? IS_NULL : IS_NOT_NULL), (Node *) nt;
	}
	Oid opno = get_opfamily_member(index->rd_opfamily[a], var->vartype, right, base);
	if (!OidIsValid(opno) && index->rd_opcintype[a] != var->vartype)
		opno = get_opfamily_member(index->rd_opfamily[a], index->rd_opcintype[a], right, base);
	if (base != k->sk_strategy && OidIsValid(opno))
		opno = get_negator(opno);
	if (!OidIsValid(opno))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a scan key of index \"%s\" is not one the stored columns decide", RelationGetRelationName(index)), errhint("Run the statement with sift.enable_agg = off.")));
	if (k->sk_flags & SK_SEARCHARRAY) {
		ScalarArrayOpExpr *sa = makeNode(ScalarArrayOpExpr);
		Oid arr = get_array_type(right);
		return get_typlenbyval(arr, &tl, &bv), (sa->opno = opno), (sa->opfuncid = get_opcode(opno)), (sa->useOr = true), (sa->inputcollid = k->sk_collation), (sa->args = list_make2(var, makeConst(arr, -1, InvalidOid, tl, k->sk_argument, (k->sk_flags & SK_ISNULL) != 0, bv))), (Node *) sa;
	}
	return get_typlenbyval(right, &tl, &bv), (Node *) make_opclause(opno, BOOLOID, false, (Expr *) var, (Expr *) makeConst(right, -1, k->sk_collation, tl, k->sk_argument, (k->sk_flags & SK_ISNULL) != 0, bv), InvalidOid, k->sk_collation);
}
static Node *fold_heap_vars_mut(Node *node, Relation host) {
	if (!node || IsA(node, RestrictInfo))
		return node ? fold_heap_vars_mut((Node *) ((RestrictInfo *) node)->clause, host) : NULL;
	if (IsA(node, Var) && ((Var *) node)->varno == INDEX_VAR) {
		Var *v = copyObject((Var *) node);
		return (v->varno = v->varnosyn = 1), (host->rd_index ? (v->varattno = v->varattnosyn = fold_heap_var(host, v->varattno)->varattno) : 0), (Node *) v;
	}
	return expression_tree_mutator(node, fold_heap_vars_mut, host);
}
void sift_cm_fold_q(int32 op, CpgCall *c) {
	if (op == 4 || op == 7) {
		const SiftAggVexpr *q = c->p[0];
		const SiftAggRange *r = op == 7 ? &q->set[c->i[0]].range[c->i[1]] : NULL;
		SiftSrcBound *o = c->p[1];
		int nb = op == 4 ? q->nbounds : r->nbounds;
		for (int i = 0; i < nb; i++) {
			const SiftAggBound *b = op == 4 ? &q->bound[i] : &r->bound[i];
			o[i] = (SiftSrcBound) {.slot = b->slot, .has_lo = b->has_lo, .has_hi = b->has_hi, .lo = b->lo, .hi = b->hi, .isnull = op == 7 && b->isnull};
		}
		for (int i = 0; op == 4 && i < q->ninsets; i++)
			o[nb + i] = (SiftSrcBound) {.slot = q->inset[i].slot, .has_lo = true, .lo = q->inset[i].vmin, .has_hi = true, .hi = q->inset[i].vmax, .nvals = q->inset[i].n, .vals = q->inset[i].vals};
		c->i[op == 4 ? 0 : 2] = op == 4 ? nb + q->ninsets : nb;
	} else
		(void) (op == 0 ? (int) (uintptr_t) (c->p[1] = &((SiftSrcFold *) c->p[0])->in) : op == 1 ? (int) (uintptr_t) (c->p[1] = (void *) ((const SiftSrcFold *) c->p[0])->tag) : op == 2 ? (int) (uintptr_t) (((SiftSrcFold *) c->p[0])->into = c->p[1]) : op == 3 ? (c->b[0] = ((const SiftSrcFold *) c->p[0])->pipe && sift_agg_star_joins_none(((const SiftSrcFold *) c->p[0])->a.star)) : op == 5 ? (int) (c->i[0] = ((const SiftAggVexpr *) c->p[0])->nsets) : op == 6 ? (int) (c->i[1] = ((const SiftAggVexpr *) c->p[0])->set[c->i[0]].nranges) : (((SiftAggScanStats *) c->p[0])->chunks++, (int) (((SiftAggScanStats *) c->p[0])->bridge_tids += ((const SiftTidBridge *) c->p[1])->ntids)));
}
static void fold_op_body(int32 op, CpgCall *c) {
	SiftSrcFold *f = c->p[0];
	if (op == 0) {
		const SiftSrcFoldArgs *a = c->p[0];
		MemoryContext cx = c->p[1], old = MemoryContextSwitchTo(cx);
		f = sift_palloc0_aligned(SiftSrcFold, 1);
		(void) ((f->a = *a), (f->cx = cx), (f->rs = c->p[2]), (f->own = sift_rs_own(cx, f->rs, (void (*)(void *)) c->p[3])), fold_setup_quals(f), (f->count_only = !a->gate && !a->spec->scope_weights && !a->emit && !a->spec->rows && !a->spec->ext && a->spec->vqual == NIL && f->residual == NIL && sift_agg_spec_count_only(a->spec)), (f->keyvec = palloc0(Max(a->spec->nkeys, 1) * sizeof(SiftVec *))), (f->argvec = palloc0(Max(sift_agg_spec_nvec(a->spec), 1) * sizeof(SiftVec *))), (c->p[4] = f), (c->p[5] = old), (c->b[0] = f->count_only)); /* check-memory: allow bounded by unit, granule, plan, or directory size */
	} else if (op == 2) {
		f->gate_clause = palloc(sizeof(SiftClause) * f->a.spec->nfilters); /* check-memory: allow bounded by unit, granule, plan, or directory size */
		for (int g = 0; g < f->a.spec->nfilters; g++)
			if (!sift_agg_clause_bind(f->cx, list_nth(f->a.spec->filter, g), f->a.spec, &f->gate_clause[g]))
				SIFT_INVARIANT(false, "the FILTER clause %d of the aggregate scan of %s is not compiled", g, sift_rel_label(f->a.spec->relid));
	} else if (op == 3) {
		for (int i = 0; i < f->in.ncols; i++) {
			f->vec[i].type = f->in.col[i].type;
			SIFT_INVARIANT(f->in.col[i].path == NIL || f->residual == NIL, "a member of a document of %s is read for rows a qual of the fold leaves out", sift_rel_label(f->a.spec->relid));
		}
		MemoryContextSwitchTo(c->p[1]);
	} else if (op == 10) {
		for (int i = 0; i < f->nbins; i++) {
			FoldBin *bn = &f->bins[i];
			uint32 er;
			(void) (sift_datebin_raise(sift_datebin_batch(&bn->bin, &f->bs, bn->src, bn->out, &er)), (bn->vec = *bn->src), (bn->vec.data = bn->out));
		}
		(void) (f->a.emit && f->scope_member ? (sift_agg_scope_emit(f->a.spec->scope_weights, f->scope_member, &f->bs, f->keyvec, f->argvec, f->a.emit, f->a.emit_arg), 0) : f->a.emit ? (f->a.emit(f->a.emit_arg, &f->bs, f->keyvec, f->argvec), 0) : f->pipe ? ((f->a.rows ? (memcpy(f->tidvec.data, f->tag, (size_t) c->u[0] * sizeof(uint64)), (f->tidvec.len = (uint16) c->u[0])) : 0), sift_agg_pipe_run(f->pipe, f->fact, &f->bs), 0) : f->scope_member ? (sift_agg_scope_fold(f->a.spec->scope_weights, f->scope_member, f->a.group, &f->bs, f->keyvec, f->argvec), 0) : (sift_agg_group_update(f->a.group, &f->bs, f->keyvec, f->argvec), 0));
	} else if (op == 14) {
		SiftAggSource *src = c->p[1];
		if (c->b[0])
			src->raise(src, (int) c->i[0], c->u[0]);
		if ((c->b[1] = src->granules != NULL)) {
			SiftAggGranCounts g = {0};
			SiftAggScanStats *s = f->a.stats;
			uint64 st[10] = {s->grans, s->grans_pruned_zone, s->grans_pruned_skip, s->grans_pruned_search, s->bridge_rows, s->rows, s->heap_vet_rows, s->log_vet_rows, s->heap_reread_rows, s->point_rows};
			src->granules(src, &g);
			uint64 cu[10] = {g.read, g.pruned_zone, g.pruned_skip, g.pruned_search, g.bridge_rows, g.rows, g.vetted, g.log_vetted, g.reread, g.point_rows};
			(void) (memcpy(c->p[2], st, sizeof(st)), memcpy(c->p[3], cu, sizeof(cu)));
		}
	} else if (op == 18) {
		const SiftAggScanArm *arm = &((const SiftAggScanArm *) c->p[0])[(int) c->i[0]];
		const SiftSrcFoldArgs *cm = c->p[1];
		SiftSrcFoldArgs a = *cm;
		(void) ((a.spec = arm->spec), (a.group = arm->group), (a.stats = arm->stats), (a.gate = cm->is_table ? NULL : arm->gate), (a.star = arm->star), (cm->is_table ? (a.quals = sift_srcfold_heap_quals(cm->host, arm->spec->indexqual)) : NIL));
		SiftSrcFold *af = sift_srcfold_new(&a, sift_mem_allocset_create(CurrentMemoryContext, "sift source fold arm"));
		(void) (sift_srcfold_run(af, (SiftSrcOpen) c->p[2], c->p[3]), sift_srcfold_finish(af), MemoryContextDelete(af->cx));
	} else if (op == 19) {
		SiftAggSource *src = c->p[1];
		SiftAggBatch b;
		SiftErrCtx ctx;
		sift_errctx_push(&ctx, RelationGetRelid(f->a.host));
		PG_TRY();
		{
			while (src->next(src, &b))
				sift_srcfold_batch(f, &b);
		}
		PG_FINALLY();
		{
			sift_errctx_pop(&ctx);
		}
		PG_END_TRY();
	} else if (op == 23 || op == 24) {
		List *q = NIL;
		if (op == 23) {
			for (int i = 0; i < (int) c->i[0]; i++)
				if (((ScanKey) c->p[1])[i].sk_strategy != COL_STRAT_JSONB_EXISTS && ((ScanKey) c->p[1])[i].sk_strategy != COL_STRAT_JSONB_TYPE)
					q = lappend(q, fold_key_clause(c->p[0], &((ScanKey) c->p[1])[i]));
		} else {
			foreach_ptr(Node, n, (const List *) c->p[1])
				q = lappend(q, fold_heap_vars_mut(n, c->p[0]));
		}
		c->p[2] = q;
	} else if (op == 17) {
		c->i[0] = ((const SiftAggFuseCohort *) c->p[0])->narms;
	} else if (op == 20) {
		((SiftAggSource *) c->p[0])->close(c->p[0]);
	} else {
		const SiftAggBatch *b = c->p[1];
		const uint64 *a = c->p[1];
		SiftAggScanStats *s = f->a.stats;
		(void) (op == 1 ? (fold_bind_cols(f), (c->b[0] = f->bq != NULL)) : op == 4 ? (f->a.stats->batches++, (f->tag = b->tag), (c->p[2] = &f->bs), (c->p[3] = (void *) b->mask), (c->p[4] = f->rs), (c->p[5] = f->vec), (c->u[0] = b->n), (c->i[0] = f->in.ncols), (c->b[0] = f->count_only), (c->b[1] = f->bq_prefix != NULL), (c->b[2] = f->bq != NULL), (c->b[3] = f->a.gate != NULL)) : op == 5 ? (sift_agg_group_add_rows(f->a.group, (uint16) c->u[0]), 0) : op == 6 ? ((c->p[2] = (void *) b->col), (c->p[3] = (void *) b->raises), (c->p[4] = (void *) f->tag), (c->p[5] = f->gated_scratch), (c->b[0] = f->bq_uncast != NULL)) : op == 7 ? (sift_agg_bq_filter(c->i[0] == 0 ? f->bq_prefix : c->i[0] == 1 ? f->bq_uncast : f->bq, c->i[0] == 1 ? c->p[1] : &f->bs), 0) : op == 8 ? (sift_clause_eval(f->a.gate, f->argvec + sift_agg_spec_fvec(f->a.spec), f->bs.n_raw, NULL, c->p[1]), 0) : op == 9 ? (sift_agg_derive_batch(f->pipe ? NULL : !f->a.emit ? f->a.group : f->into, f->derived, f->nderived, &f->bs, f->argvec), (f->a.spec->affine ? (sift_vx_affine_check(f->a.spec, f->keyvec[0], &f->bs), 0) : 0)) : op == 11 ? (int) (uintptr_t) (c->p[4] = f->rs) : op == 12 ? (int) (uintptr_t) (c->p[3] = f->src = ((SiftSrcOpen) c->p[1])(c->p[2], &f->in, f->quals, f->bq_prefix ? f->bq_prefix : f->bq)) : op == 13 ? ((c->b[0] = f->pipe && sift_agg_star_joins_none(f->a.star)), (int) (uintptr_t) (c->p[2] = f->rs)) : op == 15 ? ((s->grans = a[0]), (s->grans_pruned_zone = a[1]), (s->grans_pruned_skip = a[2]), (s->grans_pruned_search = a[3]), (s->bridge_rows = a[4]), (s->rows = a[5]), (s->heap_vet_rows = a[6]), (s->log_vet_rows = a[7]), (s->heap_reread_rows = a[8]), (int) (s->point_rows = a[9])) : op == 21 ? (f->pipe ? (sift_agg_star_scan_end(f->a.star, f->pipe), 0) : 0) : op == 22 ? (sift_agg_pipe_finish(f->pipe), 0) : c->i[0] == 1 ? (sift_clause_union_rows(f->gate_clause, f->argvec + sift_agg_spec_fvec(f->a.spec), f->bs.n_raw, f->bs.mask, c->u[0], 0, f->gated_scratch), 0) : c->i[0] == 2 ? (sift_agg_refuse_nan(&f->vec[(int) c->u[0]], &f->bs), 0) : 0);
	}
}
SiftStatus sift_cpg_fold_op(int32 op, CpgCall *c, SiftErrBuf *eb) { CF_TRY(eb, fold_op_body(op, c)); }
