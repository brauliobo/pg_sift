#ifndef SIFT_SPAN_H
#define SIFT_SPAN_H
extern void (*const sift_vtbl_core_host[])(void);
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#ifdef __cplusplus
extern "C" {
#endif
#define SIFT_RS_ABI_VERSION		1U
#define SIFT_RS_ERR_MSG_CAP		512U
#define SIFT_RS_ERR_DETAIL_CAP	512U
#define SIFT_RS_ERR_HINT_CAP	256U
typedef struct HostRel HostRel;
typedef struct HostMemCtx HostMemCtx;
typedef struct HostMemTracker HostMemTracker;
typedef struct HostXlog HostXlog;
typedef struct HostBufFile HostBufFile;
typedef struct HostBuf
{
	uint64_t	id;
	uint8_t    *page;			/* BLCKSZ (8192) bytes while pinned; NULL when invalid */
	uint32_t	blkno;			/* physical BlockNumber */
	uint8_t		lock_mode;		/* 0=none, 1=SHARE, 2=EXCLUSIVE */
	uint8_t		flags;			/* bit 0: dirty/registered in xlog */
	uint16_t	_pad;
} HostBuf;
#define SIFT_BUF_LOCK_NONE		0U
#define SIFT_BUF_LOCK_SHARE		1U
#define SIFT_BUF_LOCK_EXCLUSIVE	2U
typedef enum SiftStatus
{
	SIFT_STATUS_OK = 0,
	SIFT_STATUS_ERR_CORRUPT_INDEX = 1,
	SIFT_STATUS_ERR_CORRUPT_DATA = 2,
	SIFT_STATUS_ERR_CORRUPT_OTHER_DATA = 3,
	SIFT_STATUS_ERR_CORRUPT_OTHER_INDEX = 4,
	SIFT_STATUS_ERR_LIMIT = 5,
	SIFT_STATUS_ERR_UNSUPPORTED = 6,
	SIFT_STATUS_ERR_PREREQ = 7,
	SIFT_STATUS_ERR_INVALID_PARAM = 8,
	SIFT_STATUS_ERR_RANGE = 9,
	SIFT_STATUS_ERR_SYNTAX = 10,
	SIFT_STATUS_ERR_REGEX = 11,
	SIFT_STATUS_ERR_ENCODING = 12,
	SIFT_STATUS_ERR_SERIALIZATION = 13,
	SIFT_STATUS_ERR_OOM = 14,
	SIFT_STATUS_ERR_CANCELED = 15,
	SIFT_STATUS_ERR_ARENA_FULL = 16,
	SIFT_STATUS_ERR_SERIAL_FALLBACK = 17,
	SIFT_STATUS_ERR_WORK_MEM = 18,
	SIFT_STATUS_ERR_HOST_PROPAGATE = 19,
	SIFT_STATUS_ERR_INVARIANT = 20,
	SIFT_STATUS_ERR_PANIC = 21,
} SiftStatus;
typedef struct SiftErrBuf
{
	void	   *report;			/* ErrorData of a PostgreSQL error, with every field of it */
	uint32_t	status;
	uint32_t	arg0;
	uint32_t	arg1;
	uint32_t	msg_len;
	uint32_t	detail_len;
	uint32_t	hint_len;
	char		msg[SIFT_RS_ERR_MSG_CAP];
	char		detail[SIFT_RS_ERR_DETAIL_CAP];
	char		hint[SIFT_RS_ERR_HINT_CAP];
} SiftErrBuf;
typedef struct SiftRsCpu
{
	uint32_t	flags;
	uint32_t	detected;
	uint32_t	active;
} SiftRsCpu;
typedef struct SiftHostBlockRead
{
	uint32_t	blkno;
	uint8_t		lock_mode;
	uint8_t		_pad[3];
} SiftHostBlockRead;
typedef struct SiftHostSliceCopy
{
	uint32_t	blkno;
	uint16_t	page_off;
	uint16_t	len;
	uint32_t	dst_off;
	uint32_t	_pad;
} SiftHostSliceCopy;
bool		sift_host_interrupt_pending(void);
SiftStatus	sift_host_check_interrupts(SiftErrBuf *err);
void	   *sift_host_alloc(HostMemCtx *cx, HostMemTracker *tracker,
							size_t bytes, size_t align, bool zero, SiftErrBuf *err);
void	   *sift_host_realloc(void *ptr, HostMemTracker *tracker,
							  size_t new_bytes, SiftErrBuf *err);
void		sift_host_free(void *ptr);
uint8_t		sift_host_mem_pressure(HostMemTracker *tracker, bool exact);
size_t		sift_host_mem_budget_bytes(uint8_t budget_class, int32_t npart, int32_t nops);
void		sift_host_pin_heap(void);
SiftStatus sift_host_buf_read(HostRel *rel, uint32_t blkno, uint8_t lock_mode, HostBuf *out, SiftErrBuf *err);
SiftStatus sift_host_buf_read_batch(HostRel *rel, const SiftHostBlockRead *reqs, uint32_t nreqs, HostBuf *outs, SiftErrBuf *err);
void		sift_host_buf_release(HostBuf *buf);
void		sift_host_buf_release_batch(HostBuf *bufs, uint32_t nbufs);
SiftStatus	sift_host_buf_read_slices(HostRel *rel, const SiftHostSliceCopy *copies,
									  uint32_t ncopies, uint8_t *dst_base, size_t dst_cap,
									  uint8_t expect_type, uint64_t expect_gen,
									  uint32_t expect_part_id, uint8_t io_mode, SiftErrBuf *err);
SiftStatus sift_host_page_check(HostRel *rel, const HostBuf *buf, uint8_t expect_type, uint64_t expect_gen, SiftErrBuf *err);
SiftStatus	sift_host_xlog_start(HostRel *rel, HostXlog **out, SiftErrBuf *err);
SiftStatus sift_host_xlog_register(HostXlog *xlog, HostBuf *buf, uint32_t flags, uint8_t **page_out, SiftErrBuf *err);
SiftStatus	sift_host_xlog_finish(HostXlog *xlog, SiftErrBuf *err);
void		sift_host_xlog_abort(HostXlog *xlog);
SiftStatus	sift_host_buffile_create_temp(bool inter_xact, HostBufFile **out, SiftErrBuf *err);
SiftStatus	sift_host_buffile_write(HostBufFile *f, const uint8_t *data, size_t len, SiftErrBuf *err);
SiftStatus	sift_host_buffile_read_exact(HostBufFile *f, uint8_t *dst, size_t len, SiftErrBuf *err);
SiftStatus sift_host_buffile_seek(HostBufFile *f, int32_t fileno, int64_t offset, int32_t whence, SiftErrBuf *err);
void		sift_host_buffile_close(HostBufFile *f);
uint32_t	sift_host_hash_bytes(const uint8_t *data, size_t len);
uint64_t	sift_host_hash_bytes_ext(const uint8_t *data, size_t len, uint64_t seed);
uint64_t	sift_host_hash_u32_ext(uint32_t k, uint64_t seed);
bool		sift_host_colz_available(uint8_t alg);
size_t		sift_host_colz_bound(uint8_t alg, size_t len);
SiftStatus sift_host_lz4_compress(const uint8_t *src, size_t src_len, uint8_t *dst, size_t dst_cap, size_t *out_len, SiftErrBuf *err);
SiftStatus sift_host_lz4_decompress(const uint8_t *src, size_t src_len, uint8_t *dst, size_t dst_len, SiftErrBuf *err);
SiftStatus sift_host_zstd_compress(const uint8_t *src, size_t src_len, int32_t level, uint8_t *dst, size_t dst_cap, size_t *out_len, SiftErrBuf *err);
SiftStatus sift_host_zstd_decompress(const uint8_t *src, size_t src_len, uint8_t *dst, size_t dst_len, SiftErrBuf *err);
SiftStatus	sift_host_stringinfo_append(void *si, const uint8_t *data, size_t len, SiftErrBuf *err);
void		sift_host_stringinfo_reset(void *si);
int32_t		sift_host_stringinfo_len(const void *si);
int64_t		sift_host_limit_get(const char *name, int64_t def);
void		sift_host_log(uint8_t level, const uint8_t *msg, size_t len);
SiftStatus	sift_host_ts_stem(void *ts, char *w, int len, int *out_len, SiftErrBuf *err);
uint32_t	sift_rs_abi_version(void);
SiftStatus	sift_rs_init(const SiftRsCpu *cpu, SiftErrBuf *err);
void		sift_rs_cpu_rebind(const SiftRsCpu *cpu);
void		sift_rs_register_host(void);
void		sift_rs_agg_exec_install(void);
SiftStatus	sift_rs_selftest_roundtrip(uint64_t x, uint64_t *out, SiftErrBuf *err);
SiftStatus	sift_rs_selftest_panic(int32_t kind, SiftErrBuf *err);
SiftStatus	sift_rs_selftest_host_err(HostRel *rel, uint32_t bad_blkno, SiftErrBuf *err);
void	   *sift_rs_selftest_handle_new(uint64_t tag, SiftErrBuf *err);
void		sift_rs_selftest_handle_drop(void *ptr);
void		sift_rs_selftest_counts(uint64_t *live_out, uint64_t *dropped_out, uint64_t *unwind_drops_out);
#ifdef __cplusplus
}
#endif
#include <string.h>
#if defined(__GNUC__) || defined(__clang__)
#define SIFT_SPAN_NORETURN	__attribute__((noreturn))
#define SIFT_SPAN_UNLIKELY(x)	__builtin_expect(!!(x), 0)
#else
#define SIFT_SPAN_NORETURN	_Noreturn
#define SIFT_SPAN_UNLIKELY(x)	(x)
#endif
typedef struct SiftSpan
{
	const uint8_t *ptr;
	size_t		len;
} SiftSpan;
#ifdef SIFT_SPAN_ABORT
#include <stdio.h>
#include <stdlib.h>
static inline void SIFT_SPAN_NORETURN
sift_span_fail(const char *what, size_t need, size_t have)
{
	fprintf(stderr, "sift_span: %s needs %zu bytes, %zu left\n", what, need, have);
	abort();
}
#else
extern void sift_span_fail(const char *what, size_t need, size_t have) SIFT_SPAN_NORETURN;
#endif
static const uint8_t sift_span_nil_[1];
static inline SiftSpan
sift_span_make(const void *p, size_t n)
{
	SiftSpan	s = {p ? (const uint8_t *) p : sift_span_nil_, p ? n : 0};
	return s;
}
static inline size_t
sift_span_remaining(SiftSpan s)
{
	return s.len;
}
static inline bool
sift_span_empty(SiftSpan s)
{
	return s.len == 0;
}
static inline bool
sift_span_is_aligned(SiftSpan s, size_t align)
{
	return ((uintptr_t) s.ptr & (align - 1)) == 0;
}
static inline bool
sift_span_try_sub(SiftSpan s, size_t off, size_t n, SiftSpan *out)
{
	if (SIFT_SPAN_UNLIKELY(off > s.len || n > s.len - off))
		return false;
	out->ptr = s.ptr + off;
	out->len = n;
	return true;
}
static inline bool
sift_span_try_array(SiftSpan s, size_t off, size_t count, size_t stride, SiftSpan *out)
{
	if (SIFT_SPAN_UNLIKELY(stride != 0 && count > SIZE_MAX / stride))
		return false;
	return sift_span_try_sub(s, off, count * stride, out);
}
static inline bool
sift_span_try_skip(SiftSpan *s, size_t n)
{
	if (SIFT_SPAN_UNLIKELY(n > s->len))
		return false;
	s->ptr += n;
	s->len -= n;
	return true;
}
static inline bool
sift_span_try_take(SiftSpan *s, size_t n, SiftSpan *out)
{
	if (SIFT_SPAN_UNLIKELY(n > s->len))
		return false;
	out->ptr = s->ptr;
	out->len = n;
	s->ptr += n;
	s->len -= n;
	return true;
}
static inline bool
sift_span_try_u8_at(SiftSpan s, size_t off, uint8_t *v)
{
	if (SIFT_SPAN_UNLIKELY(off >= s.len))
		return false;
	*v = s.ptr[off];
	return true;
}
static inline bool
sift_span_try_u16le_at(SiftSpan s, size_t off, uint16_t *v)
{
	if (SIFT_SPAN_UNLIKELY(off > s.len || s.len - off < 2))
		return false;
	*v = (uint16_t) (s.ptr[off] | (uint16_t) s.ptr[off + 1] << 8);
	return true;
}
static inline uint32_t
sift_span_ld32le_(const uint8_t *p)
{
	return (uint32_t) p[0] | (uint32_t) p[1] << 8 | (uint32_t) p[2] << 16 | (uint32_t) p[3] << 24;
}
static inline bool
sift_span_try_u32le_at(SiftSpan s, size_t off, uint32_t *v)
{
	if (SIFT_SPAN_UNLIKELY(off > s.len || s.len - off < 4))
		return false;
	*v = sift_span_ld32le_(s.ptr + off);
	return true;
}
static inline bool
sift_span_try_u64le_at(SiftSpan s, size_t off, uint64_t *v)
{
	if (SIFT_SPAN_UNLIKELY(off > s.len || s.len - off < 8))
		return false;
	*v = (uint64_t) sift_span_ld32le_(s.ptr + off) | (uint64_t) sift_span_ld32le_(s.ptr + off + 4) << 32;
	return true;
}
static inline bool
sift_span_try_read_u8(SiftSpan *s, uint8_t *v)
{
	return sift_span_try_u8_at(*s, 0, v) && sift_span_try_skip(s, 1);
}
static inline bool
sift_span_try_read_u16le(SiftSpan *s, uint16_t *v)
{
	return sift_span_try_u16le_at(*s, 0, v) && sift_span_try_skip(s, 2);
}
static inline bool
sift_span_try_read_u32le(SiftSpan *s, uint32_t *v)
{
	return sift_span_try_u32le_at(*s, 0, v) && sift_span_try_skip(s, 4);
}
static inline bool
sift_span_try_read_u64le(SiftSpan *s, uint64_t *v)
{
	return sift_span_try_u64le_at(*s, 0, v) && sift_span_try_skip(s, 8);
}
static inline bool
sift_span_try_read_varint(SiftSpan *s, uint64_t *v)
{
	uint64_t	x = 0;
	for (size_t i = 0; i < s->len && i < 10; i++)
	{
		uint8_t		b = s->ptr[i];
		if (SIFT_SPAN_UNLIKELY(i == 9 && b > 1))
			return false;
		x |= (uint64_t) (b & 0x7f) << (7 * i);
		if (!(b & 0x80))
		{
			*v = x;
			s->ptr += i + 1;
			s->len -= i + 1;
			return true;
		}
	}
	return false;
}
static inline bool
sift_span_try_read_varint32(SiftSpan *s, uint32_t *v)
{
	SiftSpan	t = *s;
	uint64_t	x;
	if (!sift_span_try_read_varint(&t, &x) || x > UINT32_MAX)
		return false;
	*v = (uint32_t) x;
	*s = t;
	return true;
}
static inline bool
sift_span_try_read_bytes(SiftSpan *s, void *dst, size_t n)
{
	if (SIFT_SPAN_UNLIKELY(n > s->len))
		return false;
	if (n)
		memcpy(dst, s->ptr, n);
	s->ptr += n;
	s->len -= n;
	return true;
}
#define SIFT_SPAN_CHECKED(what, need, have, expr) \
	do { if (SIFT_SPAN_UNLIKELY(!(expr))) sift_span_fail((what), (need), (have)); } while (0)
static inline SiftSpan
sift_span_sub(SiftSpan s, size_t off, size_t n)
{
	SiftSpan	r;
	SIFT_SPAN_CHECKED("sub", n, off > s.len ? 0 : s.len - off, sift_span_try_sub(s, off, n, &r));
	return r;
}
static inline SiftSpan
sift_span_array(SiftSpan s, size_t off, size_t count, size_t stride)
{
	SiftSpan	r;
	SIFT_SPAN_CHECKED("array", count, off > s.len ? 0 : s.len - off, sift_span_try_array(s, off, count, stride, &r));
	return r;
}
static inline void
sift_span_skip(SiftSpan *s, size_t n)
{
	SIFT_SPAN_CHECKED("skip", n, s->len, sift_span_try_skip(s, n));
}
static inline SiftSpan
sift_span_take(SiftSpan *s, size_t n)
{
	SiftSpan	r;
	SIFT_SPAN_CHECKED("take", n, s->len, sift_span_try_take(s, n, &r));
	return r;
}
static inline void
sift_span_read_bytes(SiftSpan *s, void *dst, size_t n)
{
	SIFT_SPAN_CHECKED("read_bytes", n, s->len, sift_span_try_read_bytes(s, dst, n));
}
#define SIFT_SPAN_DEFINE_READS(name, type, size) \
static inline type \
sift_span_##name##_at(SiftSpan s, size_t off) \
{ \
	type		v; \
	SIFT_SPAN_CHECKED(#name, (size), off > s.len ? 0 : s.len - off, sift_span_try_##name##_at(s, off, &v)); \
	return v; \
} \
static inline type \
sift_span_read_##name(SiftSpan *s) \
{ \
	type		v; \
	SIFT_SPAN_CHECKED(#name, (size), s->len, sift_span_try_read_##name(s, &v)); \
	return v; \
}
SIFT_SPAN_DEFINE_READS(u8, uint8_t, 1)
SIFT_SPAN_DEFINE_READS(u16le, uint16_t, 2)
SIFT_SPAN_DEFINE_READS(u32le, uint32_t, 4)
SIFT_SPAN_DEFINE_READS(u64le, uint64_t, 8)
static inline uint64_t
sift_span_read_varint(SiftSpan *s)
{
	uint64_t	v;
	SIFT_SPAN_CHECKED("varint", 1, s->len, sift_span_try_read_varint(s, &v));
	return v;
}
static inline uint32_t
sift_span_read_varint32(SiftSpan *s)
{
	uint32_t	v;
	SIFT_SPAN_CHECKED("varint32", 1, s->len, sift_span_try_read_varint32(s, &v));
	return v;
}
#ifndef SIFT_RS_FFI_ONLY
#include "core/host.h"
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_phase_gate;
extern void sift_test_phase_wait(int phase);
extern void sift_test_phase_wait_id(int phase);
#define SIFT_PHASES(X) \
	X(SIFT_TEST_PHASE_COL_BUILD_SCAN, 2)	/* a build of sift_col scans the table (a worker of a parallel build waits, the leader does not) */ \
	X(SIFT_TEST_PHASE_COL_BUILD_WRITE, 3)	/* a build of sift_col writes its parts or segments */ \
	X(SIFT_TEST_PHASE_COL_TAIL, 4)	/* a build of either format, before the locks of its end are taken */ \
	X(SIFT_TEST_PHASE_COL_FILL, 5)	/* the stamp of the scopes of a concurrent build */ \
	X(SIFT_TEST_PHASE_COL_JOURNAL, 6)	/* the validation of the journal a build made, before it reads */ \
	X(SIFT_TEST_PHASE_TOMB, 7)	/* the rewrite of a tombstone log of Format 1 took its new generation */ \
	X(SIFT_TEST_PHASE_SRUN_WRITE, 8)	/* a writer of a sorted run writes it */ \
	X(SIFT_TEST_PHASE_SRUN_MERGE, 9)	/* a writer of sorted runs merges them */ \
	X(SIFT_F2_GATE_MANIFEST, 10)	/* a commit of the manifest, before it takes a page */ \
	X(SIFT_F2_GATE_COMPACT, 11)	/* the outputs of a compaction are written and nothing names them */ \
	X(SIFT_F2_GATE_TIER, 12)	/* a part is in the object store and the manifest does not name it */ \
	X(SIFT_F2_GATE_SCOPE, 13)	/* the summaries of the scopes are written and the manifest does not name them */ \
	X(SIFT_F2_GATE_COL_DELTA, 14)	/* the column deltas of a partition are appended and no commit has published them */ \
	X(SIFT_F2_GATE_SLAB_FLUSH, 15)	/* a flush of a slab has read nothing of the partition and holds no lock of it */ \
	X(SIFT_F2_GATE_COL_DELTA_RUN, 16)	/* the column deltas of a partition are encoded and its lock is not taken */ \
	X(SIFT_F2_GATE_BULK_INSERT, 17)	/* a bulk insert (a COPY) staged a pack of its rows: the parts its stage wrote are not committed */ \
	X(SIFT_F2_GATE_L0_SHARD, 18)	/* a writer pauses before entering the hot-shard combiner */ \
	X(SIFT_TEST_PHASE_COL_SORT_SPILL, 19)	/* an ordered scan of sift_col spills its sort */ \
	X(SIFT_TEST_PHASE_COL_JOURNAL_LOCK, 20)	/* a journal a build makes: its relation is locked, the index not made */ \
	X(SIFT_F2_GATE_SLAB_REREAD, 21)	/* a process reads again a slab of a view that it did not keep the rows of */ \
	X(SIFT_TEST_PHASE_COL_KEYSTORE_LOCK, 22)	/* a key store a scope needs: its table is locked to the end of the transaction */ \
	X(SIFT_F2_GATE_SCOPE_NEXT, 23)	/* a build wrote the summary of a scope it summarized with its parts and not the next one's */ \
	X(SIFT_F2_GATE_SCOPE_EM, 24)	/* a scope build opened the output file for entity-month spill compaction */ \
	X(SIFT_F2_GATE_TAIL_SHRINK, 25)	/* a tail pass has yet to touch the allocator or take its cut lock */ \
	X(SIFT_F2_GATE_TRUNCATE, 26)	/* a tail pass completed allocator reclamation under the cut lock */ \
	X(SIFT_F2_GATE_HOT_FLUSH_PREPARE, 27)	/* a budgeted hot slab flush reads and encodes its candidate with writers unpaused */ \
	X(SIFT_F2_GATE_VACUUM_BULK_SETTLED, 28) \
	X(SIFT_F2_GATE_PROJ_SCAN_REST, 29)	/* a projection sort scan opened its projection streams and has not started its remainder scan */ \
	X(SIFT_F2_GATE_CD_LOCATE, 30)	/* a writer found a candidate before checking its generation */ \
	X(SIFT_F2_GATE_CD_FETCH, 31)	/* a table fetch found a candidate before reading its column deltas */ \
	X(SIFT_F2_GATE_BITMAP_VIEW, 32) \
	X(SIFT_F2_GATE_LOCKED_FETCH, 33) \
	X(SIFT_F2_GATE_SCAN_VIEW, 34) \
	X(SIFT_F2_GATE_ROW_STATE, 35) \
	X(SIFT_F2_GATE_CD_WRITERS, 36) \
	X(SIFT_F2_GATE_POINT_DELETE, 37) \
	X(SIFT_F2_GATE_CD_LOG, 38) \
	X(SIFT_F2_GATE_LOCATE_META, 39) \
	X(SIFT_TEST_PHASE_QUARANTINE_NO_SNAPSHOT, 40) \
	X(SIFT_TEST_PHASE_MAINT_SLAB_SNAPSHOT, 41) \
	X(SIFT_F2_GATE_KLL_VIEW, 42)	/* a quantile reader took its view of the manifest and has not read the parts */ \
	X(SIFT_F2_GATE_SCOPE_DELTAS, 43)	/* routing has a manifest version and is about to check the deltas */ \
	X(SIFT_F2_GATE_VALIDATE_MOVED, 44)	/* a concurrent validation found no row written at a candidate's address, before it looks for one moved there */ \
	X(SIFT_TEST_PHASE_COL_DELETE, 45)	/* a delete of Format 1 found the units of its rows, before it appends their deletion records */ \
	X(SIFT_F2_GATE_COMPACT_PAR_SHARE, 46)	/* a participant of a parallel compaction has written a share and takes the next */ \
	X(SIFT_TEST_PHASE_TOMB_SWAPPED, 47)	/* the rewrite of a tombstone log of Format 1 switched the new generation in */ \
	X(SIFT_TEST_PHASE_BM25_MERGE_SPILL, 48)	/* a merge of bm25 segments spills */ \
	X(SIFT_F2_GATE_UNIQ_ABORT, 49)	/* a rolled back subtransaction left the running xids and has not let go of its unique entries */ \
	X(SIFT_TEST_PHASE_BM25_SCAN, 50)	/* a bm25 build enters its progress phase "scanning table" */ \
	X(SIFT_TEST_PHASE_BM25_SPILL, 51)	/* a bm25 build enters its progress phase "spilling runs" */ \
	X(SIFT_TEST_PHASE_BM25_MERGE, 52)	/* a bm25 build enters its progress phase "merging runs" */ \
	X(SIFT_TEST_PHASE_BM25_WRITE, 53)	/* a bm25 build enters its progress phase "writing segments" */ \
	X(SIFT_TEST_PHASE_BM25_WRITE_PROGRESS, 54)	/* a bm25 build reported the progress of its writing */ \
	X(SIFT_TEST_PHASE_BM25_ATTR_SOURCE, 55)	/* a bm25 build reads the source of an attribute */ \
	X(SIFT_TEST_PHASE_BM25_FST_PROGRESS, 56)	/* a bm25 build writes the term dictionary of a range */ \
	X(SIFT_TEST_PHASE_BM25_MERGE_PROGRESS, 57)	/* a bm25 build reported the progress of a merge of runs */ \
	X(SIFT_TEST_PHASE_BM25_MERGE_DONE, 58)	/* a bm25 build finished a merge of runs */ \
	X(SIFT_TEST_PHASE_BM25_SCAN_DONE, 59)	/* a bm25 build finished its scan */ \
	X(SIFT_F2_GATE_CIC_PROBE, 60)	/* a concurrent validation has its candidates and has not probed the heap for them */ \
	X(SIFT_F2_GATE_COMPACT_ROWS, 61) \
	X(SIFT_F2_GATE_HOT_FLUSH, 62)	/* a hot-dir flush sealed the new directory and released the partition lock while holding the slab-flush lock */ \
	X(SIFT_F2_GATE_DEL_FINISH, 63)	/* a forced delete finish loop paused between sift_del_bulk() and next_forced_slab_blocker() */ \
	X(SIFT_F2_GATE_VACUUM_COMPACTED, 64) \
	X(SIFT_F2_GATE_COMBINE, 65)	/* a combiner leader took its queue lock, before it detaches the batch */ \
	X(SIFT_F2_GATE_SCOPE_HANDOFF, 81) \
	X(SIFT_F2_GATE_SCOPE_HANDOFF_END, 110) \
	X(SIFT_F2_GATE_SCOPE_LOOKUP, 66) \
	X(SIFT_F2_GATE_HOT_SEAL, 67)	/* a hot-dir flush counted the slab it seals and has not committed the anchor that drains it */ \
	X(SIFT_TEST_PHASE_FACET_SPILL, 93) \
	X(SIFT_TEST_PHASE_TBL_LOAD, 68)	/* a participant of a load of Format 1 writes a group */ \
	X(SIFT_TEST_PHASE_TBL_PUBLISH, 69)	/* the backend of a load is about to publish the segments taken */ \
	X(SIFT_F2_GATE_REHOME_WINDOW, 108) \
	X(SIFT_F2_GATE_REHOME_FINISH, 109) \
	X(SIFT_TEST_PHASE_TBL_STOP, 70)	/* the backend of a load is about to publish the last segments */ \
	X(SIFT_F2_GATE_VALIDATE_PLAN, 82) \
	X(SIFT_F2_GATE_VALIDATE_DONE, 83) \
	X(SIFT_F2_GATE_LOCATE_PUBLISHED, 71) \
	X(SIFT_F2_GATE_LOCATE_MISS, 72) \
	X(SIFT_F2_GATE_LOCATE_VISIBLE, 73) \
	X(SIFT_F2_GATE_LOCATE_AGAIN, 74) \
	X(SIFT_TEST_PHASE_AGG_INPUT, 111) \
	X(SIFT_TEST_PHASE_AGG_HANDOFF, 112) \
	X(SIFT_TEST_PHASE_MEM_SLOTS, 113) \
	X(SIFT_TEST_PHASE_DERIVED_WORKER, 114) \
	X(SIFT_TEST_PHASE_DERIVED_PART, 115) \
	X(SIFT_TEST_PHASE_DERIVED_RANGE_DONE, 117)	/* a worker of a parallel derived refresh built a dirty range */ \
	X(SIFT_TEST_PHASE_DERIVED_COLLECT, 141)	/* the helpers of a parallel derived refresh are done and the leader has not collected their records */ \
	X(SIFT_TEST_PHASE_DERIVED_ROOT, 142)	/* a derived ledger is published in the metapage and the records it replaced are not retired */ \
	X(SIFT_TEST_PHASE_DERIVED_RETIRED, 143)	/* a derived ledger is published and the records it replaced are retired */ \
	X(SIFT_F2_GATE_DEL_PREP, 116)	/* a lock-free bulk delete finished DV prep and has not taken the partition lock to validate and publish */ \
	X(SIFT_F2_GATE_MANIFEST_BUILT, 144)	/* a manifest change took its generations and has not taken the publish lock */ \
	X(SIFT_F2_GATE_MANIFEST_CHECK_OWNERS, 145)	/* manifest check read its snapshot and is about to verify packed owners */ \
	X(SIFT_F2_GATE_VACUUM_INTERIM, 146)	/* VACUUM published an interim relfrozenxid and has more partitions to do */ \
	X(SIFT_F2_GATE_DEVICE_READ, 147)	/* the device answered for its parts and the scan of the rest has not begun */ \
	X(SIFT_F2_GATE_DEVICE_PLAN, 148)	/* a top-N has opened its scan and the device has not chosen its parts */
#define SIFT_PHASE_ALIASES(X) \
	X(SIFT_F2_GATE_BUILD_SCAN, SIFT_TEST_PHASE_COL_BUILD_SCAN) \
	X(SIFT_F2_GATE_BUILD_WRITE, SIFT_TEST_PHASE_COL_BUILD_WRITE)
#define SIFT_PHASE_ENUM(name, id) name = id,
typedef enum SiftTestPhase
{
	SIFT_PHASES(SIFT_PHASE_ENUM)
	SIFT_PHASE_ALIASES(SIFT_PHASE_ENUM)
} SiftTestPhase;
#undef SIFT_PHASE_ENUM
#else
#define sift_test_phase_wait_id(phase) ((void) 0)
#endif
#ifdef SIFT_TESTING
extern void sift_test_bm25_spool_wait(void);
#define SIFT_SPILL_GATE(phase) sift_test_phase_wait(phase)
#define SIFT_BM25_SPOOL_GATE() sift_test_bm25_spool_wait()
#else
#define SIFT_SPILL_GATE(phase) ((void) 0)
#define SIFT_BM25_SPOOL_GATE() ((void) 0)
#endif
#include "core/sift.h"
#define SIFT_TIDB_POINT_MAX		256		/* at most this many TIDs: the text scan reads them directly and skips the bounds */
#define SIFT_TIDP_ARRAY_MAX		16		/* a page of more offsets is a bitmap */
#define SIFT_TIDB_MAX_OFFSET	(SIFT_OFFMASK_WORDS * 64)
typedef enum SiftTidBridgeFlags
{
	SIFT_TBR_EXACT_QUALS = 1u << 0,		/* the producer evaluated every structured qual exactly */
	SIFT_TBR_EXACT_VIS = 1u << 1,		/* the producer evaluated the snapshot visibility exactly */
	SIFT_TBR_HAS_LOSSY = 1u << 2,		/* a page was kept lossy under the byte budget (set by the bridge) */
	SIFT_TBR_HAS_SCORES = 1u << 3,		/* a float4 score is kept for every exact TID */
	SIFT_TBR_HAS_ROWLOC = 1u << 4,		/* a SiftTidRowLoc is kept for every exact TID */
	SIFT_TBR_HAS_HOT_CHAINS = 1u << 5,	/* the heap may hold HOT chains */
	SIFT_TBR_COMPACT = 1u << 6			/* store whole-page bitmaps directly without array_pool overhead */
} SiftTidBridgeFlags;
typedef enum SiftTidPageKind
{
	SIFT_TIDP_ARRAY = 0,				/* sorted uint16 offsets, 1..SIFT_TIDP_ARRAY_MAX of them */
	SIFT_TIDP_BITMAP = 1,				/* SIFT_OFFMASK_WORDS words */
	SIFT_TIDP_LOSSY = 2					/* every offset of the page: no payload, the consumer re-checks */
} SiftTidPageKind;
typedef enum SiftTidProbe
{
	SIFT_TIDPROBE_NO = 0,
	SIFT_TIDPROBE_EXACT = 1,
	SIFT_TIDPROBE_LOSSY = 2				/* the page is kept whole: the TID may or may not have been added */
} SiftTidProbe;
typedef struct SiftTidBridgeSB
{
	uint32		sb;								/* block >> SIFT_SB_SHIFT */
	uint32		first_page_idx;					/* the first of its exact pages in SiftTidBridge.pages */
	uint64		page_mask[SIFT_PAGEMASK_WORDS];	/* pages of the superblock that hold a TID, exact or lossy */
	uint64		lossy_mask[SIFT_PAGEMASK_WORDS];	/* the pages kept whole */
	uint64		sb_blk_bloom;					/* OR of sift_tid_bloom_bit over its pages */
	uint32		active_pages;					/* popcount(page_mask) */
	uint32		pad;
} SiftTidBridgeSB;
StaticAssertDecl(sizeof(SiftTidBridgeSB) == 24 + 16 * SIFT_PAGEMASK_WORDS, "SiftTidBridgeSB: two page masks and four words");
#if SIFT_SB_SHIFT == 8
StaticAssertDecl(sizeof(SiftTidBridgeSB) == 88, "SiftTidBridgeSB must be 88 bytes");
#endif
typedef struct SiftTidRowLoc
{
	uint32		local_g;			/* granule within the partition */
	uint16		part_slot;			/* partition of the open snapshot */
	uint16		row_ord;			/* row within the granule */
} SiftTidRowLoc;
StaticAssertDecl(sizeof(SiftTidRowLoc) == 8, "SiftTidRowLoc must be 8 bytes");
typedef struct SiftTidBridgePage
{
	uint8		kind;				/* SiftTidPageKind */
	uint8		n;					/* offsets of an ARRAY page */
	uint16		page_in_sb;
	uint32		payload_off;		/* first uint16 in array_pool, or row in bm_pool */
	uint32		side_off;			/* index of its first TID in scores and rowlocs */
} SiftTidBridgePage;
StaticAssertDecl(sizeof(SiftTidBridgePage) == 12, "SiftTidBridgePage must be 12 bytes");
typedef struct SiftTidBridgePending SiftTidBridgePending;
typedef struct SiftTidBridgeMap
{
	uint32	   *key;
	uint32	   *val;
	uint32		mask;				/* slots - 1, 0 without slots */
	uint32		n;
} SiftTidBridgeMap;
typedef struct SiftTidBridge
{
	MemoryContext mcxt;
	uint32		flags;				/* SiftTidBridgeFlags */
	Size		mem_budget;
	bool		finalized;
	SiftTidBridgeSB *sbs;			/* ascending sb after finalize */
	uint32		nsbs;
	uint32		sb_cap;
	SiftTidBridgePage *pages;		/* by (sb, page_in_sb) after finalize */
	uint32		npages;
	uint32		page_cap;
	uint16	   *array_pool;			/* the offsets of the ARRAY pages: SIFT_TIDP_ARRAY_MAX slots each while building, packed after finalize */
	uint32		array_len;
	uint32		array_cap;
	uint64	  (*bm_pool)[SIFT_OFFMASK_WORDS];
	uint32		bm_len;
	uint32		bm_cap;
	float4	   *scores;				/* ntids entries after finalize, in the order of the TIDs of the superblocks */
	SiftTidRowLoc *rowlocs;
	uint64		ntids;				/* the TIDs of the exact pages: a lower bound of the TIDs added once a page is lossy */
	uint64		min_tid;			/* the smallest and largest key a TID may have (a lossy page counts whole); UINT64_MAX and 0 when empty */
	uint64		max_tid;
	uint64		blk_bloom_union;	/* OR of the sb_blk_bloom of every superblock */
	uint32	   *pblk;				/* the build: block of every page record */
	SiftTidBridgePending *pending;
	uint64		npending;
	uint64		pending_cap;
	SiftTidBridgeMap sb_map;
	SiftTidBridgeMap page_map;
	uint32		hot_sb;				/* the superblock entry and the page record of the last add */
	uint32		hot_page;
	uint32		hot_blk;
} SiftTidBridge;
static inline uint64
sift_tid_bloom_bit(BlockNumber blk)
{
	return UINT64CONST(1) << (((uint64) blk * UINT64CONST(0x9E3779B97F4A7C15)) >> 58);
}
#define sift_tidbridge_create ((SiftTidBridge *(*)(MemoryContext mcxt, Size mem_budget_bytes, uint32 flags)) sift_vtbl_core_host[121])
#define sift_tidbridge_reset ((void (*)(SiftTidBridge *br)) sift_vtbl_core_host[128])
#define sift_tidbridge_add_tid ((void (*)(SiftTidBridge *br, SiftKey key)) sift_vtbl_core_host[118])
#define sift_tidbridge_add_score ((void (*)(SiftTidBridge *br, SiftKey key, float4 score)) sift_vtbl_core_host[117])
#define sift_tidbridge_add_rowloc ((void (*)(SiftTidBridge *br, SiftKey key, SiftTidRowLoc loc)) sift_vtbl_core_host[116])
#define sift_tidbridge_finalize ((void (*)(SiftTidBridge *br)) sift_vtbl_core_host[122])
#define sift_tidbridge_bytes ((Size (*)(const SiftTidBridge *br)) sift_vtbl_core_host[120])
#define sift_tidbridge_probe_sb ((const SiftTidBridgeSB *(*)(const SiftTidBridge *br, uint32 sb)) sift_vtbl_core_host[125])
#define sift_tidbridge_probe_tid ((SiftTidProbe (*)(const SiftTidBridge *br, SiftKey key, float4 *score)) sift_vtbl_core_host[126])
#define sift_tidbridge_rowloc ((bool (*)(const SiftTidBridge *br, SiftKey key, SiftTidRowLoc *out)) sift_vtbl_core_host[129])
#define sift_tidbridge_block_mask ((uint64 (*)(const SiftTidBridge *br, const SiftTidBridgeSB *bsb, int b, uint64 (*out)[SIFT_OFFMASK_WORDS], uint64 *out_lossy_pages)) sift_vtbl_core_host[119])
static inline bool
sift_tidbridge_intersect_pages(const SiftTidBridgeSB *bsb, const uint64 *pages, uint64 *out)
{
	uint64		any = 0;
	for (int w = 0; w < SIFT_PAGEMASK_WORDS; w++)
		any |= out[w] = pages[w] & bsb->page_mask[w];
	return any != 0;
}
static inline bool
sift_tidbridge_is_point(const SiftTidBridge *br)
{
	return !(br->flags & SIFT_TBR_HAS_LOSSY) && br->ntids <= SIFT_TIDB_POINT_MAX;
}
#define sift_tidbridge_from_docids ((SiftTidBridge *(*)(MemoryContext mcxt, const uint64 *docids, int64 n, uint32 dpp)) sift_vtbl_core_host[123])
#define sift_tidbridge_granule_may_match ((bool (*)(const SiftTidBridge *br, uint64 tid_min, uint64 tid_max, uint64 blk_bloom)) sift_vtbl_core_host[124])
#define sift_tidbridge_probe_vec ((int (*)(const SiftTidBridge *br, const uint64 *tid, const uint64 *live, int n, uint64 *live_out, float4 *score_out)) sift_vtbl_core_host[127])
typedef BlockNumber (*SiftVisNext) (void *arg);
typedef struct SiftVis
{
	Relation	heap;
	Snapshot	snapshot;
	bool		use_vm;			/* MVCC snapshot: all-visible pages skip heap checks */
	Relation	index;			/* the index whose directory guards the map (sift_vis_begin) */
	uint32		dir_version;	/* the version of the directory the scan read before it read any liveness */
	bool		dir_moved;		/* the directory changed since: the map is not trusted for the rest of the scan */
	Buffer		dirbuf;			/* the directory page, pinned at the first check */
	Buffer		vmbuf;
	BlockNumber vm_nblocks;
	BlockNumber heap_nblocks;
	struct IndexFetchTableData *fetch;
	MemoryContext mcxt;
	struct SiftVisPageCache *pagevis;
	uint64		stream_offered;
	uint64		stream_consumed;
	uint64		stream_buffer_seq;
	Buffer		stream_buffer;
	bool		stream_eof;
	struct ReadStream *stream;	/* the heap pages sift_vis_filter_page reads next, in the order it asks for them (sift_vis_stream_begin) */
	SiftVisNext next;
	bool		whole;			/* the stream's pages are met again by other units: the first visit computes the whole page */
	void	   *next_arg;
	int64		heap_checks;	/* EXPLAIN counters */
	int64		heap_pages;
} SiftVis;
extern BlockNumber sift_vis_nblocks(Relation heap);
extern void sift_vis_count(Relation heap, BlockNumber nblocks, BlockNumber *visible, BlockNumber *clean);
extern void sift_vis_scope(bool on);
extern void sift_vis_begin(SiftVis *v, Relation heap, Snapshot snapshot, Relation index, uint32 dir_version);
extern void sift_vis_end(SiftVis *v);
extern void sift_vis_sb_mask(SiftVis *v, uint32 sb, uint64 *pagemask);
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_vis_pause;
extern PGDLLIMPORT int sift_test_vis_jitter_us;
extern PGDLLIMPORT int sift_test_bulkdelete_gate;
extern PGDLLIMPORT bool sift_test_count_gate;
extern PGDLLIMPORT bool sift_test_cleanup_gate;
extern PGDLLIMPORT bool sift_test_stay_gate;
extern PGDLLIMPORT bool sift_test_shrink_gate;
extern PGDLLIMPORT bool sift_test_merge_gate;
extern PGDLLIMPORT bool sift_test_worker_gate;
extern PGDLLIMPORT bool sift_test_release_gate;
extern PGDLLIMPORT bool sift_test_export_gate;
extern PGDLLIMPORT bool sift_test_drop_gate;
extern PGDLLIMPORT bool sift_test_build_gate;
extern PGDLLIMPORT bool sift_test_alter_gate;
extern PGDLLIMPORT bool sift_test_step_gate;
extern PGDLLIMPORT bool sift_test_repair_gate;
extern PGDLLIMPORT bool sift_test_check_gate;
extern PGDLLIMPORT bool sift_test_par_gate;
extern PGDLLIMPORT bool sift_test_rebuild_gate;
extern PGDLLIMPORT bool sift_test_intern_gate;
extern PGDLLIMPORT int sift_test_mutant;
extern void sift_test_wait(int key);
extern void sift_test_wait_inval(int key);
extern void sift_test_hold(int64 key);
#define SIFT_TEST_GATE(flag, key) do { if (flag) sift_test_wait(key); } while (0)
#define SIFT_BULKDELETE_GATE() sift_test_hold(sift_test_bulkdelete_gate)
#define SIFT_TEST_MUTANT(kind, action) do { if (sift_test_mutant == (kind)) action; } while (0)
#define SIFT_TEST_GATE_INVAL(flag, key) do { if (flag) sift_test_wait_inval(key); } while (0)
#else
#define SIFT_TEST_GATE(flag, key) ((void) 0)
#define SIFT_BULKDELETE_GATE() ((void) 0)
#define SIFT_TEST_MUTANT(kind, action) ((void) 0)
#define SIFT_TEST_GATE_INVAL(flag, key) ((void) 0)
#endif
extern int	sift_vis_filter_page(SiftVis *v, BlockNumber blk, uint64 *offmask);
extern void sift_vis_stream_begin(SiftVis *v, SiftVisNext next, void *arg, bool whole);
extern void sift_vis_stream_end(SiftVis *v);
typedef bool (*SiftTidTest) (void *arg, ItemPointer tid);
extern int	sift_vis_filter_mask(BlockNumber blk, uint64 *offmask, SiftTidTest test, void *arg);
extern bool sift_vis_fetch(SiftVis *v, ItemPointer tid, TupleTableSlot *slot);
#ifndef MAX_GENERIC_XLOG_PAGES
#define MAX_GENERIC_XLOG_PAGES	4
#endif
static inline const char *
sift_page_write_violation(const char *before, const char *after)
{
	const PageHeaderData *b = (const PageHeaderData *) before,
			   *a = (const PageHeaderData *) after;
	if (a->pd_special != b->pd_special || a->pd_special != BLCKSZ - MAXALIGN(sizeof(SiftPageOpaqueData)) || a->pd_upper > a->pd_special ||
		(a->pd_upper != b->pd_upper && SiftPageGetOpaque(after)->type != SIFT_PT_FSM_META))
		return "the page header's pd_special or pd_upper changed";
	if (a->pd_lower < SIFT_PAGE_DATA_OFFSET || a->pd_lower > a->pd_upper)
		return "pd_lower lies outside the payload of the page";
	if (memcmp(before + a->pd_special, after + a->pd_special, BLCKSZ - a->pd_special) != 0)
		return "a byte of the special space changed";
	if (memcmp(before + a->pd_lower, after + a->pd_lower, a->pd_upper - a->pd_lower) != 0)
		for (uint32 i = a->pd_lower; i < a->pd_upper; i++)
			if (after[i] != before[i] && after[i] != 0)
				return "a byte past pd_lower was written, which the log does not carry";
	return NULL;
}
#if !defined(SIFT_HOST_SQLITE) && !defined(SIFT_HOST_MARIADB)
extern uint64 sift_xlog_pages_written;
#endif
typedef struct SiftXlog
{
	Relation	index;
	GenericXLogState *state;
	int			n;
	Buffer		buf[MAX_GENERIC_XLOG_PAGES];
	Page		page[MAX_GENERIC_XLOG_PAGES];
	bool		full[MAX_GENERIC_XLOG_PAGES];	/* a full image: the page is built, not changed */
} SiftXlog;
static inline SiftXlog
sift_xlog_start(Relation index)
{
	return (SiftXlog) {.index = index,.state = GenericXLogStart(index)};
}
static inline Page
sift_xlog_register(SiftXlog *x, Buffer buf, int flags)
{
	Page		page;
	for (int i = 0; i < x->n; i++)
		if (x->buf[i] == buf)
			return x->page[i];
	page = GenericXLogRegisterBuffer(x->state, buf, flags);
	x->buf[x->n] = buf;
	x->page[x->n] = page;
	x->full[x->n++] = (flags & GENERIC_XLOG_FULL_IMAGE) != 0;
	return page;
}
static inline void
sift_xlog_finish(SiftXlog *x)
{
	for (int i = 0; i < x->n; i++)
	{
		const char *why = x->full[i] ? (sift_page_layout_ok(x->page[i]) ? NULL : "the page built is not laid out as a page of the index")
			: sift_page_write_violation(BufferGetPage(x->buf[i]), x->page[i]);
		if (why != NULL)
		{
			GenericXLogAbort(x->state);
			x->state = NULL;
			ereport(ERROR,	/* check-errors: allow */
					(errcode(ERRCODE_INTERNAL_ERROR),
					 errmsg("sift index \"%s\": a change of block %u was refused", RelationGetRelationName(x->index), BufferGetBlockNumber(x->buf[i])),
					 errdetail("%s.", why)));
		}
	}
	GenericXLogFinish(x->state);
#if !defined(SIFT_HOST_SQLITE) && !defined(SIFT_HOST_MARIADB)
	sift_xlog_pages_written += x->n;
#endif
	x->state = NULL;
}
static inline void
sift_xlog_abort(SiftXlog *x)
{
	if (x->state != NULL)
	{
		GenericXLogAbort(x->state);
		x->state = NULL;
	}
}
static inline void
sift_xlog_release(SiftXlog *x)
{
	for (int i = 0; i < x->n; i++)
		UnlockReleaseBuffer(x->buf[i]);
	x->n = 0;
}
static inline void
sift_xlog_abort_release(SiftXlog *x)
{
	sift_xlog_abort(x);
	sift_xlog_release(x);
}
#endif /* SIFT_RS_FFI_ONLY */
#endif /* SIFT_SPAN_H */
