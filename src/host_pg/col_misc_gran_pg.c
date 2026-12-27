#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "agg/ffi.h"
#include "agg/expr/pg.h"
#include "agg/ext.h"
#include "agg/fuse/ffi.h"
#include "agg/kern/kern.h"
#include "agg/scope/ffi.h"
#include "agg/star/ffi.h"
#include "agg/win/ffi.h"
#include "col/am/ffi.h"
#include "col/ffi.h"
#include "col/f1/seg/int.h"
#include "col/f2/ffi.h"
#include "col/f2/lookup/ffi.h"
#include "col/f2/part/ffi.h"
#include "col/f2/store/store.h"
#include "col/f2/tid/hash.h"
#include "col/col.h"
#include "col/granule/filter.h"
#include "col/skip/skip.h"
#include "core/cachebudget.h"
#include "core/shm/ffi.h"
#include "utils/inet.h"
#include "utils/rangetypes.h"
#include "utils/relfilenumbermap.h"

static inline uint32
sift_aux_kll_explicit_k(const SiftAuxBudget *b, uint32 spec_k)
{
	return b->level == 0 ? 0 : spec_k;
}

static inline uint32
sift_granule_tid_end(const char *rec)
{
	const SiftChunkRef *tid = &((const SiftGranuleHeader *) rec)->chunks[SIFT_COL_TID_IDX];

	return tid->off + tid->len;
}

static inline void
sift_sb_spaces(StringInfo s, int n)
{
	sift_sb_need(s, n);
	memset(s->data + s->len, ' ', n);
	s->len += n;
	s->data[s->len] = '\0';
}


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
	(void) ((eb->status = st), (eb->arg0 = gerr->arg0), (eb->arg1 = gerr->arg1),
			(gerr->code == SIFT_ERR_ARENA_FULL && sift_arena_scoped() && (gerr->arg0 || gerr->arg1)
				 ? ((sift_scope->err->arg0 = gerr->arg0), (sift_scope->err->arg1 = gerr->arg1))
				 : 0),
			memcpy(eb->msg, gerr->msg, mlen), (eb->msg[mlen] = '\0'), (eb->msg_len = (uint32_t) mlen));
	return st;
}
static SiftErrCode gran_status_to_arena(SiftStatus st, const SiftErrBuf *eb) {
	return st == SIFT_STATUS_ERR_UNSUPPORTED								 ? SIFT_ERR_UNSUPPORTED
		   : st == SIFT_STATUS_ERR_RANGE									 ? SIFT_ERR_RANGE
		   : st == SIFT_STATUS_ERR_INVALID_PARAM							 ? SIFT_ERR_INVALID_PARAM
		   : st == SIFT_STATUS_ERR_LIMIT									 ? SIFT_ERR_LIMIT
		   : (st == SIFT_STATUS_ERR_ARENA_FULL || st == SIFT_STATUS_ERR_OOM) ? SIFT_ERR_ARENA_FULL
		   : st == SIFT_STATUS_ERR_SERIAL_FALLBACK							 ? SIFT_ERR_SERIAL
		   : st == SIFT_STATUS_ERR_WORK_MEM									 ? SIFT_ERR_WORK_MEM
		   : (eb && strstr(eb->msg, "scratch arena exhausted"))				 ? SIFT_ERR_ARENA_FULL
																			 : SIFT_ERR_CORRUPT;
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
	Buffer volatile locked_buf = InvalidBuffer;
	uint32 volatile holdoff = 0;
	PG_TRY();
	{
		for (;;)
		{
			void *pb = NULL;
			Buffer buf = rs ? read_stream_next_buffer(rs, &pb) : ctx.cursor < ctx.nreqs ? ReadBufferExtended(rel, MAIN_FORKNUM, reqs[ctx.cursor].blkno, RBM_NORMAL, bas) : InvalidBuffer;
			if (!BufferIsValid(buf))
				break;
			SiftIoBufMeta m = rs ? *(SiftIoBufMeta *) pb : (SiftIoBufMeta) {.req_idx = ctx.cursor, .blkno = reqs[ctx.cursor].blkno};
			if (!rs)
				ctx.cursor++;
			holdoff = InterruptHoldoffCount;
			LockBuffer(buf, BUFFER_LOCK_SHARE);
			locked_buf = buf;
			sift_page_expect(rel, BufferGetPage(buf), m.blkno, SIFT_PT_DATA, part->hdr.part_gen, part->hdr.part_id);
			const SiftBlockReq *r = &reqs[m.req_idx];
			for (uint32 s = r->slice_first; s < r->slice_first + r->slice_count; s++)
				memcpy(dst_base + slices[s].dst_off, SiftPageGetData(BufferGetPage(buf)) + slices[s].page_off, slices[s].len);
			locked_buf = InvalidBuffer;
			UnlockReleaseBuffer(buf);
		}
	}
	PG_CATCH();
	{
		if (BufferIsValid(locked_buf))
		{
			if (!BufferIsLocal(locked_buf))
				InterruptHoldoffCount = holdoff + 1;
			UnlockReleaseBuffer(locked_buf);
		}
		if (rs)
			read_stream_end(rs);
		if (bas && bas != sift_maint_ring)
			FreeAccessStrategy(bas);
		PG_RE_THROW();
	}
	PG_END_TRY();
	if (rs)
		read_stream_end(rs);
	if (bas && bas != sift_maint_ring)
		FreeAccessStrategy(bas);
}

void sift_r3_arena_enter(void *sc, void *a, void *err) { sift_scope_enter(sc, a, err, NULL); }
void
sift_r3_arena_fill_err(void *p0, SiftStatus st, void *p1)
{
	SiftErr *err = p0;
	const SiftErrBuf *eb = p1;
	size_t n = Min(eb->msg_len, sizeof(err->msg) - 1);
	(err->code = gran_status_to_arena((SiftStatus) st, eb)),
		(eb->arg0 || eb->arg1 ? ((err->arg0 = eb->arg0), (err->arg1 = eb->arg1)) : 0), (err->hint = NULL),
		memcpy(err->msg, eb->msg, n), (err->msg[n] = '\0');
}
void sift_r3_arena_leave(void *sc) { sift_scope_leave(sc); }
bool sift_r3_arena_scoped(void) { return sift_arena_scoped(); }
void sift_r3_bytes_to_bits(const uint8 *flags, uint32 n, bool invert, uint8 *out) { sift_cck->bytes_to_bits(flags, (uint32) n, invert, out); }
void sift_r3_cfilt_shm_ensure(void) {
#ifdef SIFT_TESTING
	sift_cfilt_shm_ensure();
#endif
}
void sift_r3_cfilt_stat_add(int id, uint64 delta) { SIFT_CFSTAT_ADD((SiftCfiltStatId) id, delta); }
void * sift_cm_col_rel_rowcxt(void *r_ptr) { return GetMemoryChunkContext(r_ptr); }
uint32 sift_r3_count_nonzero_u8(const uint8 *flags, uint32 n) { return sift_cck->count_nonzero_u8(flags, n); }
void sift_cm_filter_counts(void *p0, bool b0) {
#ifdef SIFT_TESTING
	uint64 *out = p0;
	sift_cfilt_shm_ensure(), sift_cfilt_stat_read_local(out, b0);
	for (int i = 0; i < SIFT_CFSTAT_COUNT && r3_cfilt_shm; i++)
	out[i] += b0 ? pg_atomic_exchange_u64(&r3_cfilt_shm->v[i], 0) : pg_atomic_read_u64(&r3_cfilt_shm->v[i]);
#endif
}
void sift_r3_gp_cache_stats_dict(bool hit) { sift_cache_stats_note(SIFT_CACHE_CLS_DICT, hit); }
void sift_r3_gp_count_gdir_load(void) {
#ifdef SIFT_TESTING
	++sift_test_granule_dir_loads;
#endif
}
void
sift_cm_gp_phase_visit(int64 i0)
{
	if (i0)
	{
		sift_phase_visit(sift_resource_id(col_dictionary_decode, read_str_dict_visits, count));
	}
	else
	{
		sift_phase_visit(sift_resource_id(col_dictionary_decode, str_chunks_visits, count));
	}
}
uint16 sift_r3_gpw_aux_kll_explicit_k(void *aux, uint16 k) { return sift_aux_kll_explicit_k(aux, (uint16) k); }
int sift_r3_gpw_f2_granule_rows(void) { return sift_f2_granule_rows(); }
uint32 sift_r3_gpw_granule_tid_end(void *rec) { return sift_granule_tid_end(rec); }
bool
sift_r3_gpw_indexed_table(void *p0, int ncol_ids)
{
	Relation rel = p0;
	return ncol_ids > 0 && rel->rd_rel->relkind != RELKIND_INDEX && rel->rd_rel->relhasindex;
}
void * sift_cm_gpw_join_fill_fn(void) { return (void *) r3_join_fill_cb; }
uint32 sift_r3_gpw_part_zones_time_bounds(void *zones, int ng, int stride, int step, void *time_cols, void *tmin, void *tmax) { return sift_part_zones_time_bounds(zones, (int) ng, (int) stride, (int) step, time_cols, tmin, tmax); }
void
sift_cm_gpw_phase_visit(int64 i0)
{
	if (i0)
	{
		sift_phase_visit(sift_resource_id(col_derived_lineage, source_granules_match_visits, count));
	}
	else
	{
		sift_phase_visit(sift_resource_id(col_derived_lineage, write_rows_visits, count));
	}
}
void * sift_r3_gpw_tstride_check(void *pts, uint64 len, uint32 ng) { return (void *) sift_tstride_check(pts, len, (uint32) ng); }
void sift_f2d_gran_bss_decode_f8(const uint8 *planes, uint32 cnt, uint32 lo, uint32 n, void *out) { sift_cck->bss_decode_f8(planes, (uint32) cnt, (uint32) lo, (uint32) n, out); }
void sift_f2d_gran_bss_encode_f8(void *vals, uint32 cnt, uint8 *planes) { sift_cck->bss_encode_f8(vals, (uint32) cnt, planes); }
void sift_f2d_gran_cc_min_max(void *cc, int64 *min_out, int64 *max_out) { ((*min_out = sift_cc_min(cc)), (*max_out = sift_cc_max(cc))); }
void sift_f2d_gran_cfilt_blocks_skipped(void) { SIFT_CFSTAT_ADD(SIFT_CFSTAT_BLOCKS_SKIPPED, 1); }
void sift_f2d_gran_cfilt_framed_begin(void) { SIFT_CFSTAT_FRAMED_BEGIN(); }
void sift_f2d_gran_cfilt_framed_end(void) { SIFT_CFSTAT_FRAMED_END(); }
void sift_f2d_gran_dict_stat_code_u32(void) { SIFT_EXEC_DICT_STAT_INC(code_u32_decodes); }
int sift_f2d_gran_double_shortest(double v, void *out) { return double_to_shortest_decimal_bufn(v, out); }
uint32 sift_f2d_gran_part_desc_crc(const uint8 *rec, size_t len) { return sift_crc32c(rec, len); }
void * sift_cm_gran_part_dict_load_fn(void) { return (void *) sift_part_dict_load; }
void * sift_f2d_gran_part_dicts_of(void *part) { return (void *) ((const SiftPart *) part)->dicts; }
uint64
sift_cm_gran_xid_to_fxid(bool b0, uint64 u0)
{
	return b0 ? U64FromFullTransactionId(sift_xid_to_fxid((TransactionId) u0))
		   : TransactionIdIsNormal((uint32) u0)
			   ? FullTransactionIdFromAllowableAt(ReadNextFullTransactionId(), (uint32) u0).value
			   : FullTransactionIdFromEpochAndXid(0, FrozenTransactionId).value;
}
uint16 sift_r3_mask_to_sel16(uint16 *out, const uint64 *words, uint16 n) { return sift_aggk->mask_to_sel16(out, words, n); }
bool sift_r3_memo_owns(void *m, void *p) { return !((const SiftStrMemo *) m)->cx || GetMemoryChunkContext(p) == ((const SiftStrMemo *) m)->cx; }
typedef struct CmRangeAttribute
{
	bool is_index;
	uint64 type_oid;
} CmRangeAttribute;
CmRangeAttribute sift_cm_range_attribute(void *p0, int64 i1) {
	CmRangeAttribute result = {0};
	Relation rel = p0;
	((result.is_index = rel->rd_rel->relkind == RELKIND_INDEX),
	 (!result.is_index && i1 > 0 ? (result.type_oid = TupleDescAttr(RelationGetDescr(rel), (int) i1 - 1)->atttypid)
								 : 0));
	return result;
}

SiftStatus sift_cm_alloc_aligned(uint64 bytes, uint64 u1, void **result_out, SiftErrBuf *eb) { GRAN_TRY(eb, (*result_out = sift_alloc_aligned((size_t) bytes, (size_t) u1))); }
SiftStatus sift_r3_alp_put_try(void *s, void *blob, void *vals, void *keys, int nn, uint32 npatch, SiftErrBuf *err) { GRAN_TRY(err, sift_alp_put(s, blob, vals, keys, (int) nn, (uint32) npatch)); }
SiftStatus sift_r3_cc_open_rows_try(const uint8 *blob, size_t len, uint32 nrows, void **out_cc, SiftErrBuf *err) { GRAN_TRY(err, (*out_cc = sift_cc_open_rows(NULL, blob, (size_t) len, false, (uint32) nrows))); }
SiftStatus sift_r3_ctest_make_try(void *def, void *p, void *out, SiftErrBuf *err) { GRAN_TRY(err, sift_ctest_make(def, NULL, p, out)); }
SiftStatus sift_r3_ctype_is_c(uint32 collid, bool *out, SiftErrBuf *err) { GRAN_TRY(err, (*out = sift_ctype_is_c((Oid) collid))); }
SiftStatus sift_r3_f2_iin_dict_try(void *p, uint32 n, void *off, const uint8 *bytes, uint64 *bits, uint64 *maybe_bits, SiftErrBuf *err) { GRAN_TRY(err, sift_f2_iin_dict(p, (uint32) n, off, bytes, bits, maybe_bits)); }
SiftStatus sift_r3_fsst_put_table_try(void *s, void *t, SiftErrBuf *err) { GRAN_TRY(err, sift_fsst_put_table(s, t)); }
SiftStatus sift_cm_gp_visit_read_ranges(void *rel, void *part, void *reqs, uint64 nreqs, void *slices, void *dst_base, SiftErrBuf *eb) { GRAN_TRY(eb, gran_read_stream_blocks(rel, part, reqs, (uint32) nreqs, slices, dst_base)); }
SiftStatus sift_cm_gp_visit_tids_cb(void *visit, void *arg, uint64 u0, void *tids, uint64 nrows, SiftErrBuf *eb) { GRAN_TRY(eb, ((SiftGranuleTidsVisit) visit)(arg, (uint32) u0, tids, (uint16) nrows)); }
SiftStatus sift_r3_gp_zstd_create_ddict_try(void *cx, const char *bytes, uint64 len, void **out, SiftErrBuf *err) { GRAN_TRY(err, (*out = (void *) sift_colz_zstd_create_ddict((MemoryContext) cx, bytes, len))); }
SiftStatus sift_r3_gpw_agg_totals_add_try(void *at, uint32 g, int cnt, int nc, void *gcols, SiftErrBuf *err) { GRAN_TRY(err, sift_part_agg_totals_add_granule(at, (uint32) g, (int) cnt, (int) nc, gcols)); }
SiftStatus sift_r3_gpw_agg_totals_begin_try(int nc, void *cols, void **out, SiftErrBuf *err) { GRAN_TRY(err, (*out = sift_part_agg_totals_begin((int) nc, cols, 0))); }
SiftStatus sift_r3_gpw_agg_totals_finish_try(void *at, uint32 ng, uint64 *len_out, void **out, SiftErrBuf *err) { GRAN_TRY(err, (*out = sift_part_agg_totals_finish(at, (uint32) ng, len_out))); }
SiftStatus sift_r3_gpw_buf_reserve_try(void *b, uint64 cap, SiftErrBuf *err) { GRAN_TRY(err, sift_part_buf_reserve(b, cap)); }
SiftStatus sift_r3_gpw_col_stats_begin_try(uint16 nc, void **out, SiftErrBuf *err) { GRAN_TRY(err, (*out = sift_col_stats_begin((uint16) nc))); }
SiftStatus sift_cm_gpw_col_stats_finish(void *p0, int64 i0, void *p1, int64 i1, void **out_p2, uint64 *out_u0, SiftErrBuf *eb) { GRAN_TRY(eb, (*out_p2 = sift_f2_col_stats_finish(p0, (int) i0, p1, (int) i1, out_u0))); }
SiftStatus
sift_r3_gpw_col_stats_granule_try(void *cs, int col_idx, void *col, int nv, uint32 nnull, void *cref, void *dict,
								  SiftErrBuf *err)
{
	GRAN_TRY(err, sift_f2_col_stats_granule(cs, (int) col_idx, col, (int) nv, (uint32) nnull, cref, dict));
}
SiftStatus sift_r3_gpw_daymask_add_try(void *dm, void *col, int cnt, SiftErrBuf *err) { GRAN_TRY(err, sift_daymask_add_granule(dm, col, (int) cnt)); }
SiftStatus
sift_r3_gpw_daymask_begin_try(void *p0, int tcol0, void **out, SiftErrBuf *err)
{
	GRAN_TRY(err, Relation rel = p0;
	int tcol = (int) tcol0 - 1;
			 (*out = sift_daymask_begin((uint16) tcol,
										rel->rd_rel->relkind == RELKIND_INDEX
											? sift_f2_rel(rel)->time_unit[0] == 1
											: sift_f2_store_open(rel)->schema->cols[tcol].type != SIFT_COLT_DATE)));
}
SiftStatus sift_r3_gpw_derived_add_try(void *dl, int g, void *gcols, int cnt, void *dicts, uint64 gran_len, SiftErrBuf *err) { GRAN_TRY(err, sift_derived_list_add(dl, (int) g, gcols, (int) cnt, dicts, gran_len, NULL)); }
SiftStatus
sift_r3_gpw_derived_begin_try(void *rel, int nc, void *rows, void **out, SiftErrBuf *err)
{
	GRAN_TRY(err, (*out = sift_derived_list_begin(rel, (int) nc, ((const SiftRows *) rows)->preagg_decl,
												  ((const SiftRows *) rows)->derived, NULL, rows)));
}
SiftStatus sift_r3_gpw_derived_finish_try(void *dl, int ng, uint64 *len_out, void **out, SiftErrBuf *err) { GRAN_TRY(err, (*out = sift_derived_list_finish(dl, (int) ng, NULL, len_out))); }
SiftStatus sift_r3_gpw_key_marks_add_try(void *m, void *gcols, int cnt, SiftErrBuf *err) { GRAN_TRY(err, sift_f2_key_marks_add_granule(m, gcols, (int) cnt)); }
SiftStatus
sift_r3_gpw_key_marks_begin_try(void *cols, void *sc, const uint8 *sf, int ns, void *rel, bool in_mem, int tcol0,
								void **out, SiftErrBuf *err)
{
	GRAN_TRY(err, SiftF2KeyMarksStream *m = sift_f2_key_marks_begin(cols, sc, sf, (int) ns);
			 if (m && rel && !in_mem && sift_meta_resolve_minor(rel) >= SIFT_F2_FMT_2_4)
				 sift_f2_key_marks_enable_subgran(m, (uint16) tcol0);
			 *out = m);
}
SiftStatus
sift_r3_gpw_key_marks_finish_try(void *m, uint64 cap_bytes, int ng, uint64 *len_out, void **out, SiftErrBuf *err)
{
	GRAN_TRY(err, (sift_f2_key_marks_cap_subgran(m, cap_bytes),
				   (*out = sift_f2_key_marks_finish(m, (int) ng, len_out))));
}
SiftStatus sift_r3_gpw_kll_build_sec_try(void *cx, void *p1, uint64 seed, void *aux, void *p3, void *p4, SiftErrBuf *err) { GRAN_TRY(err, const SiftRows *rows = p1;
	SiftF2KllCols kcols = *rows->kll;
	int *nsec = p4, before = *nsec;
	SiftSecInput *secs = p3;
	for (int s = 0; s < kcols.n; s++)
	kcols.k[s] = (uint16) Min(kcols.k[s], sift_aux_kll_explicit_k(aux, kcols.k[s]));
	SiftF2KllBuild *kll = sift_f2_kll_begin((MemoryContext) cx, &kcols, seed);
	for (int s = 0; s < kcols.n; s++)
	sift_f2_kll_add_col(kll, s, &rows->cols[kcols.col[s]], rows->nrows);
	(void) (sift_f2_kll_add_section(kll, secs, nsec), (*nsec > before ? (int) sift_aux_charge(aux, secs[*nsec - 1].len) : 0)));
}
SiftStatus
sift_cm_gpw_meta_minor(bool b0, void *rel, bool *out_b1, uint64 *out_u0, SiftErrBuf *eb)
{
	GRAN_TRY(eb, (b0 ? (*out_b1 = (rel ? sift_meta_resolve_minor(rel) : sift_format_version) >= SIFT_F2_FMT_2_4)
					 : (*out_u0 = sift_meta_resolve_minor(rel))));
}
SiftStatus sift_r3_gpw_mstats_begin_try(uint16 nc, void **out, SiftErrBuf *err) { GRAN_TRY(err, (*out = sift_mstats_begin((uint16) nc))); }
SiftStatus sift_cm_gpw_mstats_finish(void *p0, uint64 ng, uint64 nrows, void **out_p2, uint64 *out_u2, SiftErrBuf *eb) { GRAN_TRY(eb, (*out_p2 = sift_mstats_finish(p0, (uint32) ng, nrows, out_u2))); }
SiftStatus sift_r3_gpw_mstats_granule_try(void *ms, void *gcols, int nc, int cnt, SiftErrBuf *err) { GRAN_TRY(err, sift_f2_mstats_granule(ms, gcols, (int) nc, (int) cnt)); }
SiftStatus sift_cm_gpw_preagg_add(void *p0, int64 i0, void *p1, int64 i1, void *p2, uint64 gran_len, bool *result_out, SiftErrBuf *eb) { GRAN_TRY(eb, (*result_out = sift_preagg_v2_add_granule(p0, (int) i0, p1, (int) i1, p2, gran_len))); }
SiftStatus
sift_r3_gpw_preagg_begin_for_rows_try(void *rel, void *p1, void *dicts, void *gstart, int ng, void **out,
									  SiftErrBuf *err)
{
	GRAN_TRY(
		err, SiftPreaggPlan plan;
		const SiftRows *rows = p1;
		*out = NULL;
		if (sift_preagg_v2_plan(rows, dicts, gstart, (int) ng, &plan))(plan.extrema_counts =
																		   sift_col_meta_preagg_extrema(rel)),
		(*out = sift_preagg_v2_begin(&plan, (int) ng, rows->preagg_share ? &rows->preagg_share->budget : NULL)));
}
SiftStatus sift_r3_gpw_preagg_finish_try(void *pa, uint64 *len_out, void **out, SiftErrBuf *err) { GRAN_TRY(err, (*out = sift_preagg_v2_finish(pa, len_out))); }
SiftStatus sift_r3_gpw_promo_infer_try(void *col, int nrows, void *dict, void *out, bool *matched, SiftErrBuf *err) { GRAN_TRY(err, (*matched = sift_promo_infer(col, (int) nrows, dict, out))); }
SiftStatus sift_r3_gpw_promo_zone_try(void *promo, void *col, int cnt, void *z, SiftErrBuf *err) { GRAN_TRY(err, sift_promo_zone(promo, col, (int) cnt, z)); }
SiftStatus sift_cm_gpw_put_str_dict_chunk(void *raw, void *off, void *bytes, uint64 cnt, void *pol, SiftErrBuf *eb) { GRAN_TRY(eb, sift_cc_encode_strs(raw, off, bytes, (uint32) cnt, pol, NULL)); }
SiftStatus sift_r3_gpw_range_zone_types_try(void *rel, void *rows, void **out, SiftErrBuf *err) { GRAN_TRY(err, (*out = (void *) sift_range_zone_types(rel, rows))); }
SiftStatus sift_r3_gpw_skip_join_try(void *rel, void *src, int n, void *aux, void *out_buf, bool *ok, SiftErrBuf *err) { GRAN_TRY(err, (*ok = sift_skip_join(rel, src, (int) n, aux, out_buf))); }
SiftStatus sift_r3_gpw_vers_maybe_compact_try(bool allow, void *vers, uint32 *fmt21_flags, SiftErrBuf *err) { GRAN_TRY(err, sift_vers_v2_maybe_compact(allow, vers, fmt21_flags)); }
SiftStatus sift_f2d_gran_cc_decode_try(void *cc, int64 *out, SiftErrBuf *err) { GRAN_TRY(err, sift_cc_decode(cc, out)); }
SiftStatus sift_f2d_gran_cc_decode_range_try(void *cc, uint32 from, uint32 cnt, int64 *out, SiftErrBuf *err) { GRAN_TRY(err, sift_cc_decode_range(cc, (uint32) from, (uint32) cnt, out)); }
SiftStatus sift_f2d_gran_cc_decode_sel_try(void *cc, void *idx, uint32 m, int64 *out, SiftErrBuf *err) { GRAN_TRY(err, sift_cc_decode_sel(cc, idx, (uint32) m, out)); }
SiftStatus
sift_cm_gran_cc_decode_strs_dict(void *blob, uint64 len, int64 cnt, void *off, void *bytes, void *ddict,
								 SiftErrBuf *eb)
{
	GRAN_TRY(eb, sift_cc_decode_strs_dict(NULL, blob, (uint32) len, (int) cnt, (int) cnt, 0, off, bytes, ddict));
}
SiftStatus sift_f2d_gran_cc_decode_strs_into_try(const uint8 *blob, uint32 len, int cnt, uint32 *off, void *dst, uint64 cap, SiftErrBuf *err) { GRAN_TRY(err, sift_cc_decode_strs_into(blob, (uint32) len, (int) cnt, off, dst, cap)); }
SiftStatus sift_f2d_gran_cc_decode_u32_try(void *cc, uint32 *out, SiftErrBuf *err) { GRAN_TRY(err, sift_cc_decode_u32(cc, out)); }
SiftStatus sift_f2d_gran_cc_strs_bytes_try(const uint8 *blob, uint32 len, int cnt, uint64 *out_bytes, SiftErrBuf *err) { GRAN_TRY(err, (*out_bytes = sift_cc_strs_bytes(blob, (uint32) len, (int) cnt))); }
SiftStatus sift_f2d_gran_chunk_put_tids_try(void *body, const uint64 *tids, int n, void *ref_, void *opt, SiftErrBuf *err) { GRAN_TRY(err, sift_chunk_put_tids(body, tids, (int) n, ref_, opt)); }
SiftStatus sift_f2d_gran_chunk_tids_head_try(void *ck, int nrows, int w, uint64 *out, SiftErrBuf *err) { GRAN_TRY(err, sift_chunk_tids_head(ck, (int) nrows, (int) w, out)); }
SiftStatus sift_cm_gran_part_buf_pad8(void *p0, SiftErrBuf *eb) { GRAN_TRY(eb, sift_part_buf_pad8(p0)); }
SiftStatus sift_cm_gran_part_buf_zero(void *p0, uint64 len, SiftErrBuf *eb) { GRAN_TRY(eb, sift_part_buf_zero(p0, len)); }
SiftStatus sift_f2d_gran_prefix_get_head_try(void *b, void *end, void *px, size_t *consumed, SiftErrBuf *err) { GRAN_TRY(err, (*consumed = (uint64) sift_prefix_get_head(b, end, px))); }
SiftStatus sift_f2d_gran_prefix_put_head_try(void *s, void *px, SiftErrBuf *err) { GRAN_TRY(err, sift_prefix_put_head(s, px)); }
SiftStatus sift_f2d_gran_sb_append(void *s, const uint8 *data, size_t len, SiftErrBuf *err) { GRAN_TRY(err, sift_sb_append(s, data, (size_t) len)); }
SiftStatus sift_f2d_gran_sb_init(void *s, SiftErrBuf *err) { GRAN_TRY(err, sift_sb_init(s)); }
SiftStatus sift_f2d_gran_sb_pad8(void *s, SiftErrBuf *err) { GRAN_TRY(err, sift_sb_pad8(s)); }
SiftStatus sift_f2d_gran_sb_spaces(void *s, int n, SiftErrBuf *err) { GRAN_TRY(err, sift_sb_spaces(s, (int) n)); }
SiftStatus sift_r3_granule_part_dict_try(void *v, int col, int kind, void **out_pd, SiftErrBuf *err) { GRAN_TRY(err, (*out_pd = (void *) sift_granule_part_dict(v, (int) col, (SiftDictKind) kind))); }
SiftStatus sift_cm_part_buf_append(void *p0, void *p1, uint64 len, SiftErrBuf *eb) { GRAN_TRY(eb, sift_part_buf_append(p0, p1, len)); }
SiftStatus sift_r3_sb_char(void *s, char ch, SiftErrBuf *err) { GRAN_TRY(err, sift_sb_char(s, (char) ch)); }
SiftStatus sift_r3_gpw_tid_hash_add_try(void *b, const uint64 *tids, uint16 nrows, SiftErrBuf *err) { GRAN_TRY(err, sift_tid_hash_build_add(b, tids, (uint16) nrows)); }
SiftStatus sift_r3_gpw_tid_hash_begin_try(void *b, uint64 nrows, uint32 ng, uint64 *len_out, SiftErrBuf *err) { GRAN_TRY(err, sift_tid_hash_build_begin(b, nrows, (uint32) ng, len_out)); }
SiftStatus
sift_r3_gpw_tid_hash_build_try(void *rows, uint16 level, void *gstart, int ng, bool has_rpack, uint64 *len_out,
							   void **out, SiftErrBuf *err)
{
	GRAN_TRY(err, (*out = sift_tid_hash_build(rows, (uint16) level, gstart, (int) ng, has_rpack, len_out)));
}
SiftStatus sift_r3_gpw_tid_hash_end_try(void *b, void *dir, uint32 ng, void **out, SiftErrBuf *err) { GRAN_TRY(err, (*out = sift_tid_hash_build_end(b, dir, (uint32) ng))); }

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
	*o = (CR3JsonbVal){(int) v->type, v->type == jbvBool && v->val.boolean,
					   v->type == jbvString	   ? (const void *) v->val.string.val
					   : v->type == jbvNumeric ? (const void *) v->val.numeric
					   : v->type == jbvBinary  ? (const void *) v->val.binary.data
											   : NULL,
					   v->type == jbvString	  ? v->val.string.len
					   : v->type == jbvBinary ? v->val.binary.len
											  : 0};
}
const char *sift_shred_pay_jsonb(const void *ev, uint32 *len) {
	Jsonb *jb = JsonbValueToJsonb((JsonbValue *) ev);
	*len = VARSIZE(jb);
	return (const char *) jb;
}
void sift_r3_arr_iter_end(void *it) { (it ? (array_free_iterator(it), 0) : 0); }
bool sift_cm_jsonb_desc_attr_info(uint64 typid) { return sift_shred_array_elem_ok(get_element_type((Oid) typid)); }
void
sift_cm_jsonb_present_mask(uint64 info, int64 col, bool *result_out)
{
	HeapTuple tp = SearchSysCache2(ATTNUM, ObjectIdGetDatum((Oid) info), Int16GetDatum((AttrNumber) col));
	*result_out = !HeapTupleIsValid(tp) || !((Form_pg_attribute) GETSTRUCT(tp))->attnotnull;
	if (HeapTupleIsValid(tp))
		ReleaseSysCache(tp);
}
bool sift_r3_recheck_json_null_cast_raises(void) { return SIFT_JSON_NULL_CAST_RAISES; }
void sift_cm_recheck_numeric_int8(void *p0, int64 *out_i0, bool *out_b0) { *out_i0 = sift_numeric_int8(p0, out_b0); }
uint32
sift_r3_shred_limit(int which, uint32 def)
{
	uint32 d = (uint32) def;
	return which == 0	? sift_limit_or(shred_elems, d)
		   : which == 1 ? sift_limit_or(shred_keys, d)
		   : which == 3 ? sift_limit_or(shred_spec_bytes, d)
		   : which == 4 ? sift_limit_or(shred_leaves, d)
		   : which == 5 ? sift_limit_or(shred_groups, d)
		   : which == 6 ? sift_limit_or(shred_steps, d)
		   : which == 7 ? sift_limit_or(shred_text, d)
						: sift_limit_or(shred_key_bytes, d);
}
SiftStatus
sift_r3_arr_iter_begin(void *p0, uint32 *elem_oid_out, void **it_out, SiftErrBuf *err)
{
	CF_TRY(err, ArrayType *arr = p0;
	Oid elem = ARR_ELEMTYPE(arr);
	ArrayMetaState meta = {.element_type = elem};
		   sift_rs_shred_arr_elem_meta(elem, FLOAT8PASSBYVAL, &meta.typlen, &meta.typbyval, &meta.typalign),
		   (*elem_oid_out = elem), (*it_out = array_create_iterator(arr, 0, &meta)));
}
SiftStatus sift_r3_arr_iter_next(void *it, uint32 elem_oid, void *out, bool *has_next_out, SiftErrBuf *err) {
	CF_TRY(err, Datum d;
	bool nl = false;
	if ((*has_next_out = array_iterate(it, &d, &nl))) {
	Oid eo = (Oid) elem_oid;
	text *t = !nl && !sift_rs_shred_arr_is_int(eo) ? DatumGetTextPP(d) : NULL;
	*(CR3ArrElem *) out = (CR3ArrElem){.isnull = nl,
									   .is_int = !nl && !t,
									   .ival = !nl && !t ? (eo == INT2OID	? DatumGetInt16(d)
															: eo == INT4OID ? DatumGetInt32(d)
																			: DatumGetInt64(d))
														 : 0,
									   .str_ptr = t ? VARDATA_ANY(t) : NULL,
									   .str_len = t ? (int) VARSIZE_ANY_EXHDR(t) : 0,
									   .str_free_ptr = t && (Pointer) t != DatumGetPointer(d) ? (void *) t : NULL};
	});
}
SiftStatus sift_r3_check_stack_depth(SiftErrBuf *err) { CF_TRY(err, if (unlikely(stack_is_too_deep())) check_stack_depth()); }
SiftStatus sift_r3_int8_out(int64 v, void **out, SiftErrBuf *err) { CF_TRY(err, ((*out = DatumGetCString(DirectFunctionCall1(int8out, Int64GetDatum(v)))))); }
SiftStatus
sift_cm_jb_get_key(void *cont, void *key, int64 len, void *jbv_buf, void *p3, bool *result_out, SiftErrBuf *eb)
{
	CF_TRY(eb, ((*result_out = getKeyJsonValueFromContainer((JsonbContainer *) cont, key, len, jbv_buf) != NULL),
				*result_out ? (decode_jbv(jbv_buf, p3), 0) : 0));
}
SiftStatus sift_cm_jb_iter_init(void *cont, void **result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = JsonbIteratorInit((JsonbContainer *) cont))); }
SiftStatus
sift_cm_jb_iter_next(void *it_io, void *jbv_buf, void *p2, int64 *result_out, SiftErrBuf *eb)
{
	CF_TRY(eb, JsonbIterator *it = *(void **) it_io;
	JsonbIteratorToken tok = JsonbIteratorNext(&it, jbv_buf, true);
		   (*(void **) it_io = it), (*result_out = (int) tok),
		   (tok == WJB_KEY || tok == WJB_VALUE || tok == WJB_ELEM ? (decode_jbv(jbv_buf, p2), 0) : 0));
}
SiftStatus
sift_cm_jsonb_shred_ensure(void *p1, void *p0, SiftErrBuf *eb)
{
	CF_TRY(
		eb, static bool hooked = false;
		Flip7ShredKeysCleanup *e = MemoryContextAlloc(p1, sizeof *e);
		(void) (!hooked && (hooked = true) ? (sift_shm_register_before_exit(flip7_shred_keys_at_exit, 0), 0) : 0,
				(*e = (Flip7ShredKeysCleanup){.shred = p0, .reset = {.func = flip7_shred_keys_unlink, .arg = e}}),
				dlist_push_head(&flip7_live_shred_keys, &e->link),
				MemoryContextRegisterResetCallback(p1, &e->reset)));
}
SiftStatus sift_cm_jsonb_shred_row_fill(bool b0, uint64 u0, void **result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = b0 ? (void *) DatumGetArrayTypeP((Datum) u0) : (void *) DatumGetJsonbP((Datum) u0))); }
SiftStatus sift_r3_numeric_float8(void *num, double *out, SiftErrBuf *err) { CF_TRY(err, ((*out = DatumGetFloat8(DirectFunctionCall1(numeric_float8_no_overflow, NumericGetDatum((Numeric) num)))))); }
SiftStatus sift_r3_numeric_out(void *num, void **out, SiftErrBuf *err) { CF_TRY(err, ((*out = DatumGetCString(DirectFunctionCall1(numeric_out, NumericGetDatum((Numeric) num)))))); }
SiftStatus sift_cm_numeric_scale(void *p0, int64 *result_out, SiftErrBuf *eb) { CF_TRY(eb, ((*result_out = DatumGetInt32(DirectFunctionCall1(numeric_scale, NumericGetDatum((Numeric) p0)))))); }
SiftStatus sift_r3_recheck_format_type(uint32 typid, void **out, SiftErrBuf *err) { CF_TRY(err, *out = format_type_be((Oid) typid)); }
SiftStatus
sift_r3_recheck_init_fmgr(void *mcxt, void *spec, void **err_cx_out, void **in_fns_out, SiftErrBuf *err)
{
	CF_TRY(
		err, MemoryContext old = MemoryContextSwitchTo(mcxt);
		const SiftShredSpec *sp = spec;
		FmgrInfo *fns = palloc0(Max(sp->ncols, 1) * sizeof(FmgrInfo));
		*err_cx_out = AllocSetContextCreate(mcxt, "sift shred recheck errors", ALLOCSET_SMALL_SIZES);
		for (int i = 0; i < sp->ncols; i++) if (OidIsValid(sift_rs_shred_recheck_input_fn((int) sp->cols[i].type)))
			fmgr_info(sift_rs_shred_recheck_input_fn((int) sp->cols[i].type), &fns[i]);
		(*in_fns_out = fns), MemoryContextSwitchTo(old));
}
SiftStatus sift_r3_recheck_input_call_safe(void *in_fns, int col, int shred_ty, void *err_cx, void *text, bool *ok_out, int64 *ival_out, double *fval_out, void **edata_out, SiftErrBuf *err) {
	CF_TRY(err, ErrorSaveContext esc = {T_ErrorSaveContext, .details_wanted = true};
		   MemoryContext old = MemoryContextSwitchTo(err_cx);
		   Datum d = 0;
		   bool ok = false;
		   ok = InputFunctionCallSafe(&((FmgrInfo *) in_fns)[col], text, InvalidOid, -1, (Node *) &esc, &d);
		   MemoryContextSwitchTo(old);
		   SiftShredType st = (SiftShredType) shred_ty;
		   (void) (pfree(text), (*ok_out = ok), (*edata_out = ok ? NULL : esc.error_data),
				   ok ? (st == SIFT_SHRED_FLOAT4 || st == SIFT_SHRED_FLOAT8
							 ? (*fval_out = st == SIFT_SHRED_FLOAT4 ? sift_f4_datum_wide(d) : DatumGetFloat8(d))
							 : (*ival_out = st == SIFT_SHRED_BOOL	? DatumGetBool(d)
											: st == SIFT_SHRED_INT2 ? DatumGetInt16(d)
											: st == SIFT_SHRED_INT4 ? DatumGetInt32(d)
																	: DatumGetInt64(d)))
					  : 0));
}
SiftStatus
sift_r3_recheck_save_error(void *err_cx, int code_tag, const char *msg, void **edata_out, SiftErrBuf *err)
{
	CF_TRY(err, ErrorSaveContext esc = {T_ErrorSaveContext, .details_wanted = true};
		   MemoryContext old = MemoryContextSwitchTo(err_cx);
		   errsave((Node *) &esc,
				   (errcode(sift_rs_shred_save_sqlstate((int) code_tag)), errmsg("%s", (const char *) msg)));
		   MemoryContextSwitchTo(old);
		   *edata_out = esc.error_data);
}
SiftStatus
sift_cm_recheck_value_text(void *p0, void **result_out, SiftErrBuf *eb)
{
	CF_TRY(eb, const CR3JsonbVal *v = p0;
		   *result_out = v->ty == jbvString ? pnstrdup(v->ptr, v->len)
						 : v->ty == jbvNumeric
							 ? DatumGetCString(DirectFunctionCall1(numeric_out, NumericGetDatum((Numeric) v->ptr)))
						 : v->ty == jbvBool	  ? pstrdup(v->boolean ? "true" : "false")
						 : v->ty == jbvBinary ? JsonbToCString(NULL, (JsonbContainer *) v->ptr, v->len)
											  : NULL);
}
SiftStatus
sift_cm_shred_call_pay_fn(void *p0, void *p1, void **out_p2, uint64 *out_u0, SiftErrBuf *eb)
{
	CF_TRY(eb, uint32 l = 0;
		   ((*out_p2 = (void *) ((const char *(*)(const void *, uint32 *) ) p0)(p1, &l)), (*out_u0 = l)));
}
SiftStatus
sift_cm_shred_ctx_create(bool small, void *parent, bool cached, void **result_out, SiftErrBuf *eb)
{
	CF_TRY(eb, (*result_out = small ? AllocSetContextCreate(parent ? parent : CurrentMemoryContext,
															"sift shred keys", ALLOCSET_SMALL_SIZES)
									: sift_mem_allocset_create(parent ? parent : CurrentMemoryContext,
															   cached ? "sift cache shred" : "sift shred")));
}
SiftStatus sift_cm_shred_held_int(uint64 len, SiftErrBuf *eb) { CF_TRY(eb, SIFT_FAIL_CORRUPT("sift: a kept jsonb value of %u bytes is not one", (uint32) len)); }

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
int sift_flip7_col_unit_def_shape(void *unit, int col) { return sift_col_def_shape(sift_col_def(((const SiftColUnit *) unit)->src, (int) col)); }
int sift_flip7_dc_backend_cache_kb(void) { return sift_backend_cache_kb; }
void sift_flip7_dc_dict_meta(void *d, uint32 *n_out, bool *needs_built_cb) { ((*n_out = ((SiftCDict *) d)->n), (*needs_built_cb = !((SiftCDict *) d)->slots || !((SiftCDict *) d)->sorted)); }
void sift_cm_dc_dict_set_built(void *p0, void *cb, void *p2) { (((SiftCDict *) p0)->built = (void (*)(SiftCDict *, void *)) cb), (((SiftCDict *) p0)->built_arg = p2); }
void
sift_flip7_dc_entry_key(void *index, void *entry, int col, uint32 unit, void *out)
{
	Relation idx = index;
	const SiftSegEntry *e = entry;
	*(Flip7DictKey *) out = (Flip7DictKey){idx->rd_locator.spcOid,
										   idx->rd_locator.dbOid,
										   idx->rd_locator.relNumber,
										   e->header_blk,
										   e->gen,
										   e->ndocs,
										   (int32) col,
										   (uint32) unit};
}
bool sift_flip7_dc_head_matches(void *hd, void *h) { return ((const SegHead *) hd)->hdrlen == SEG_HDRLEN((const SiftSegHeaderData *) h) && memcmp(((const SegHead *) hd)->hdr, h, ((const SegHead *) hd)->hdrlen) == 0; }
void sift_flip7_dc_index_loc(void *index, uint32 *spc, uint32 *db, uint32 *rel) { (*spc = ((Relation) index)->rd_locator.spcOid), (*db = ((Relation) index)->rd_locator.dbOid), (*rel = ((Relation) index)->rd_locator.relNumber); }
void sift_flip7_dc_note_hit(bool hit) { sift_cache_counted(&flip7_dc_counts, hit), sift_cache_stats_note(SIFT_CACHE_CLS_DICT, hit); }
void
sift_flip7_dc_seg_key(void *seg, int col, uint32 unit, void *out, void **seg_mcxt_out)
{
	SiftColSegment *segment = seg;
	sift_flip7_dc_entry_key(segment->index, &segment->entry, col, unit, out);
	*seg_mcxt_out = segment->mcxt;
}
uint64 sift_flip7_dc_snap_gen(void *snap, int idx) { return ((const SiftDirSnapshot *) snap)->segs[idx].gen; }
void sift_flip7_dc_snap_info(void *snap, uint32 *version_out, int *nsegs_out) { ((*version_out = ((const SiftDirSnapshot *) snap)->version), (*nsegs_out = ((const SiftDirSnapshot *) snap)->nsegs)); }
void
sift_cm_types_att_info(void *p0, uint64 *out_u0, int64 *out_i0, void **out_p1)
{
	Form_pg_attribute a = p0;
	int32 tm = a->atttypmod;
	*out_u0 = getBaseTypeAndTypmod(a->atttypid, &tm);
	*out_i0 = tm;
	*out_p1 = NameStr(a->attname);
}
uint8
sift_flip7_types_classify_extra(uint32 typid)
{
	return type_is_enum((Oid) typid) ? SIFT_COLT_ENUM
		   : (OidIsValid(get_element_type((Oid) typid)) || type_is_range((Oid) typid) ||
			  type_is_multirange((Oid) typid))
			   ? SIFT_COLT_VARLENA
			   : SIFT_COLT_OTHER;
}
bool
sift_flip7_types_is_array(uint32 typid)
{
	Oid e = get_element_type((Oid) typid);
	return OidIsValid(e) && get_array_type(e) == (Oid) typid;
}
SiftStatus sift_cm_col_image_numeric(uint64 len, SiftErrBuf *eb) { CF_TRY(eb, SIFT_DAMAGE_DATA(NULL, errmsg("sift_col: a numeric image of %u bytes is damaged", (uint32) len))); }
SiftStatus
sift_cm_dc_pin_register(void *mcxt, uint64 ent_id, void *unpin_cb, SiftErrBuf *eb)
{
	CF_TRY(eb, Flip7Unpin *u = MemoryContextAlloc(mcxt, sizeof(Flip7Unpin));
		   (*u = (Flip7Unpin){{flip7_unpin_tramp, u, NULL}, ent_id, unpin_cb}),
		   MemoryContextRegisterResetCallback(mcxt, &u->cb));
}
SiftStatus
sift_cm_dc_register(void *p0, void *p1, void *p2, void *p3, void *p4, void **result_out, SiftErrBuf *eb)
{
	CF_TRY(eb, (*result_out = sift_cache_create_context("sift cache dictionaries")),
		   (flip7_dc_kind = (SiftCacheKind){.name = "col_dictcache",
											.oldest = p0,
											.evict_one = p1,
											.evict_all = p2,
											.counts = &flip7_dc_counts,
											.bytes = p3}),
		   (flip7_relcache_cb = p4), sift_cache_register(&flip7_dc_kind),
		   sift_syscache_register(RELOID, flip7_relcache_tramp, 0));
}
SiftStatus
sift_cm_dc_rel_exists(uint64 spc_oid, uint64 rel_number, bool *result_out, SiftErrBuf *eb)
{
	CF_TRY(eb,
		   (*result_out = OidIsValid(RelidByRelfilenumber(
				(Oid) spc_oid == MyDatabaseTableSpace ? InvalidOid : (Oid) spc_oid, (RelFileNumber) rel_number))));
}
SiftStatus sift_cm_shape_decide(void *p2, void *p0, int64 i1, bool unary, void *fn_info, uint64 operand, bool negate, SiftErrBuf *eb) {
	CF_TRY(eb, SiftColSel *rows = p2;
	SiftColVec v;
	uint32 *idx = palloc((rows->count + SIFT_COL_IDXPAD) * sizeof(uint32)); /* check-memory: allow bounded by unit, granule, plan, or directory size */
	sift_col_read(p0, (int) i1, rows, &v), sift_col_sel_idx(rows, idx);
	for (uint32 k = 0; k < rows->count; k++) {
	uint32 len = SIFT_COL_DICT_LEN(v.dict, v.codes[k]);
	void *img = memcpy(palloc(len), SIFT_COL_DICT_STR(v.dict, v.codes[k]), len);
	if (DatumGetBool(unary ? FunctionCall1(fn_info, PointerGetDatum(img)) : FunctionCall2(fn_info, PointerGetDatum(img), (Datum) operand)) == negate)
	sift_col_bit_clear(rows->bits, idx[k]);
	pfree(img);
	}
	pfree(idx), sift_col_sel_count(rows));
}
SiftStatus sift_cm_shape_elem_key(uint64 typid, uint64 operand, int64 *result_out, SiftErrBuf *eb) { CF_TRY(eb, *result_out = shape_ekey(lookup_type_cache((Oid) typid, TYPECACHE_RANGE_INFO)->rngelemtype->type_id, (Datum) operand)); }
SiftStatus
sift_cm_shape_fmgr_init(void *mcxt, int64 shape, void **result_out, SiftErrBuf *eb)
{
	CF_TRY(eb, FmgrInfo *fn = MemoryContextAllocZero(mcxt, sizeof(FmgrInfo));
		   fmgr_info_cxt(flip7_shape_fn[shape - SIFT_COLW_SHAPE_FIRST], fn, mcxt), (*result_out = fn));
}
SiftStatus
sift_cm_shape_inet_info(uint64 u0, bool *out_b0, int64 *out_i1, uint64 *out_u1, SiftErrBuf *eb)
{
	CF_TRY(eb, inet *ip = DatumGetInetPP((Datum) u0); (*out_b0 = ip_family(ip) == PGSQL_AF_INET),
													  (*out_i1 = ip_bits(ip)),
													  memcpy(out_u1, ip_addr(ip), *out_b0 ? 4 : 8));
}
SiftStatus sift_cm_shape_range_deser(uint64 u0, bool *out_b0, bool *out_b1, bool *out_b2, bool *out_b3, int64 *out_i3, int64 *out_i1, int64 *out_i2, SiftErrBuf *eb) {
	CF_TRY(eb, static Oid tc_type = InvalidOid;
	static TypeCacheEntry *tc = NULL;
		   const RangeType *r = DatumGetRangeTypeP((Datum) u0);
		   RangeBound lo, hi;
		   if (tc_type != RangeTypeGetOid(r))(tc = lookup_type_cache(RangeTypeGetOid(r), TYPECACHE_RANGE_INFO)),
		   (tc_type = RangeTypeGetOid(r));
		   (void) (range_deserialize(tc, r, &lo, &hi, out_b0), (*out_b1 = lo.infinite), (*out_b2 = lo.inclusive),
				   (*out_b3 = hi.infinite), (*out_i3 = hi.inclusive),
				   (*out_i1 = !*out_b0 && !lo.infinite ? shape_ekey(tc->rngelemtype->type_id, lo.val) : 0),
				   (*out_i2 = !*out_b0 && !hi.infinite ? shape_ekey(tc->rngelemtype->type_id, hi.val) : 0)));
}
SiftStatus
sift_cm_shape_range_elem_oid(uint64 typid, uint64 *result_out, SiftErrBuf *eb)
{
	CF_TRY(eb, TypeCacheEntry *tc =
				   type_is_range((Oid) typid) ? lookup_type_cache((Oid) typid, TYPECACHE_RANGE_INFO) : NULL;
		   *result_out = tc && tc->rngelemtype &&
								 lookup_type_cache(tc->rngelemtype->type_id, TYPECACHE_CMP_PROC)->cmp_proc ==
									 tc->rng_cmp_proc_finfo.fn_oid
							 ? tc->rngelemtype->type_id
							 : InvalidOid);
}
SiftStatus sift_cm_types_datum_to_values(void *p0, void *p1, uint64 u0, int64 attlen, bool attbyval, SiftErrBuf *eb) {
	CF_TRY(eb, const SiftColDef *def = p0;
	SiftColValue *v = p1;
	Datum d = (Datum) u0;
	int16 al = (int16) attlen;
	if (def->type == SIFT_COLT_BYTEA || def->type == SIFT_COLT_VARLENA || (def->type != SIFT_COLT_INTERVAL && !attbyval && al == -1)) {
	struct varlena *img = pg_detoast_datum((struct varlena *) DatumGetPointer(d));
	(v->v.s = (const char *) img), (v->len = VARSIZE(img));
	if ((def->type == SIFT_COLT_BYTEA || def->type == SIFT_COLT_VARLENA) && sift_col_def_arrlen_head(def)) {
	const ArrayType *a = (const ArrayType *) img;
	(v[1].v.i = ArrayGetNItems(ARR_NDIM(a), ARR_DIMS(a))),
		(v[2].v.i = ARR_NDIM(a) > 0 && v[1].v.i > 0 ? ARR_DIMS(a)[0] : 0), (v[2].isnull = v[2].v.i == 0),
		(v->isnull |=
		 (def->flags & SIFT_COLD_NOIMAGE) && (ARR_NDIM(a) == 0 || (ARR_NDIM(a) == 1 && ARR_LBOUND(a)[0] == 1)));
	}
	} else if (def->type == SIFT_COLT_INTERVAL)
	sift_col_interval_lanes(DatumGetIntervalP(d), &v[0].v.i, &v[1].v.i, &v[2].v.i);
	else if (attbyval) {
	char *buf = palloc(al);
	store_att_byval(buf, d, al), (v->v.s = buf), (v->len = al);
	} else
	(v->v.s = al > 0 ? DatumGetPointer(d) : DatumGetCString(d)), (v->len = al > 0 ? al : (uint32) strlen(v->v.s) + 1));
}
SiftStatus sift_cm_types_format_type(uint64 typid, void **result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = format_type_be((Oid) typid))); }
SiftStatus sift_cm_types_key_numeric(int64 key, int64 scale, uint64 *result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = NumericGetDatum(int64_div_fast_to_numeric(key, (int) scale)))); }
SiftStatus
sift_cm_types_numeric_datum_detoast(uint64 u0, void **out_p0, uint64 *out_u1, uint64 *out_u2, SiftErrBuf *eb)
{
	CF_TRY(eb, Datum val = (Datum) u0;
	Numeric n = DatumGetNumeric(val);
		   (*out_p0 = n), (*out_u1 = VARSIZE(n)), (*out_u2 = NumericGetDatum(n)));
}
SiftStatus
sift_cm_types_numeric_fits(uint64 value, int64 scale, bool *result_out, SiftErrBuf *eb)
{
	CF_TRY(
		eb, Datum val = (Datum) value;
		Numeric n = DatumGetNumeric(val);
		*result_out =
			(!numeric_is_nan(n) && !numeric_is_inf(n) &&
			 DatumGetInt32(DirectFunctionCall2(
				 numeric_cmp,
				 DirectFunctionCall1(numeric_abs, DirectFunctionCall2(numeric_mul, val, flip7_pow10((int) scale))),
				 flip7_pow10(SIFT_COL_MAX_SCALE))) < 0));
}
SiftStatus
sift_cm_types_numeric_image(uint64 value, bool b0, void **out_p0, int64 *out_i1, SiftErrBuf *eb)
{
	CF_TRY(eb, Datum val = (Datum) value;
		   ((*out_p0 = DatumGetCString(DirectFunctionCall1(numeric_out, val))),
			(b0 ? (*out_i1 = DatumGetInt32(DirectFunctionCall1(numeric_scale, val))) : 0)));
}
SiftStatus
sift_cm_types_numeric_is_nan(uint64 value, bool *result_out, SiftErrBuf *eb)
{
	CF_TRY(eb, Datum val = (Datum) value;
	(*result_out = numeric_is_nan(DatumGetNumeric(val))));
}
SiftStatus
sift_cm_types_numeric_is_special_or_scale(uint64 value, int64 expected_scale, bool *result_out, SiftErrBuf *eb)
{
	CF_TRY(eb, Datum val = (Datum) value;
	Numeric n = DatumGetNumeric(val);
		   *result_out =
			   (numeric_is_nan(n) || numeric_is_inf(n) ||
				DatumGetInt32(DirectFunctionCall1(numeric_scale, NumericGetDatum(n))) != (int) expected_scale));
}
SiftStatus
sift_cm_types_numeric_key_slow(uint64 value, int64 i1, int64 round, int64 *result_out, SiftErrBuf *eb)
{
	CF_TRY(eb, Datum val = (Datum) value;
		   (*result_out = DatumGetInt64(
				DirectFunctionCall1(numeric_int8, flip7_num_scaled((int) i1, val, (SiftColRound) round)))));
}
SiftStatus
sift_cm_types_numeric_wide_key(uint64 value, int64 i1, int64 round, void **result_out, SiftErrBuf *eb)
{
	CF_TRY(eb, Datum val = (Datum) value;
		   (*result_out = DatumGetCString(
				DirectFunctionCall1(numeric_out, flip7_num_scaled((int) i1, val, (SiftColRound) round)))));
}
SiftStatus sift_cm_types_values_to_datum(void *p0, void *p1, void *cx, int64 typlen, uint64 *result_out, SiftErrBuf *eb) {
	CF_TRY(
		eb, const SiftColDef *def = p0;
		const SiftColValue *v = p1;
		MemoryContext old = MemoryContextSwitchTo(cx);
		if (def->type == SIFT_COLT_NUMERIC || def->type == SIFT_COLT_INTERVAL) *result_out =
			def->type == SIFT_COLT_INTERVAL
				? IntervalPGetDatum(sift_col_lanes_interval(v[0].v.i, v[1].v.i, v[2].v.i))
			: v->isnull					  ? sift_col_numeric_exception(v->xp, v->xplen)
			: def->store == SIFT_COLS_STR ? sift_col_image_numeric((const uint8 *) v->v.s, v->len, (int32) v[1].v.i)
			: def->lanes == 2 ? sift_col_w128_numeric(sift_col_wide_join(v[0].v.i, v[1].v.i), def->scale)
							  : sift_col_key_numeric(def->scale, v->v.i);
		else {
			int64 word = 0;
			memcpy(&word, v->v.s, (int16) typlen), (*result_out = fetch_att(&word, true, (int16) typlen));
		} MemoryContextSwitchTo(old));
}
SiftStatus sift_cm_types_w128_numeric(void *txt, uint64 *result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = DirectFunctionCall3(numeric_in, CStringGetDatum(txt), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1)))); }

/* ---- 5. Source-Fold Leaves ---- */
