#ifndef SIFT_RS_FFI_H
#define SIFT_RS_FFI_H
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
/* -------------------------------------------------------------------------
 * 4. Batched Block Read Request (matches core/f2/meta.h SiftBlockReq)
 * ------------------------------------------------------------------------- */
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
void		sift_host_mem_note_rust_delta(int64_t delta_bytes);
void		sift_host_pin_heap(void);
SiftStatus	sift_host_buf_read(HostRel *rel, uint32_t blkno, uint8_t lock_mode,
							   HostBuf *out, SiftErrBuf *err);
SiftStatus	sift_host_buf_read_batch(HostRel *rel, const SiftHostBlockRead *reqs,
									 uint32_t nreqs, HostBuf *outs, SiftErrBuf *err);
void		sift_host_buf_release(HostBuf *buf);
void		sift_host_buf_release_batch(HostBuf *bufs, uint32_t nbufs);
SiftStatus	sift_host_buf_read_slices(HostRel *rel, const SiftHostSliceCopy *copies,
									  uint32_t ncopies, uint8_t *dst_base, size_t dst_cap,
									  uint8_t expect_type, uint64_t expect_gen,
									  uint32_t expect_part_id, uint8_t io_mode, SiftErrBuf *err);
SiftStatus	sift_host_page_check(HostRel *rel, const HostBuf *buf,
								 uint8_t expect_type, uint64_t expect_gen, SiftErrBuf *err);
SiftStatus	sift_host_xlog_start(HostRel *rel, HostXlog **out, SiftErrBuf *err);
SiftStatus	sift_host_xlog_register(HostXlog *xlog, HostBuf *buf, uint32_t flags,
									uint8_t **page_out, SiftErrBuf *err);
SiftStatus	sift_host_xlog_finish(HostXlog *xlog, SiftErrBuf *err);
void		sift_host_xlog_abort(HostXlog *xlog);
SiftStatus	sift_host_buffile_create_temp(bool inter_xact, HostBufFile **out, SiftErrBuf *err);
SiftStatus	sift_host_buffile_write(HostBufFile *f, const uint8_t *data, size_t len, SiftErrBuf *err);
SiftStatus	sift_host_buffile_read_exact(HostBufFile *f, uint8_t *dst, size_t len, SiftErrBuf *err);
SiftStatus	sift_host_buffile_seek(HostBufFile *f, int32_t fileno, int64_t offset, int32_t whence,
								   SiftErrBuf *err);
void		sift_host_buffile_close(HostBufFile *f);
uint32_t	sift_host_hash_bytes(const uint8_t *data, size_t len);
uint64_t	sift_host_hash_bytes_ext(const uint8_t *data, size_t len, uint64_t seed);
uint64_t	sift_host_hash_u32_ext(uint32_t k, uint64_t seed);
bool		sift_host_colz_available(uint8_t alg);
size_t		sift_host_colz_bound(uint8_t alg, size_t len);
SiftStatus	sift_host_lz4_compress(const uint8_t *src, size_t src_len,
								   uint8_t *dst, size_t dst_cap, size_t *out_len, SiftErrBuf *err);
SiftStatus	sift_host_lz4_decompress(const uint8_t *src, size_t src_len,
									 uint8_t *dst, size_t dst_len, SiftErrBuf *err);
SiftStatus	sift_host_zstd_compress(const uint8_t *src, size_t src_len, int32_t level,
									uint8_t *dst, size_t dst_cap, size_t *out_len, SiftErrBuf *err);
SiftStatus	sift_host_zstd_decompress(const uint8_t *src, size_t src_len,
									  uint8_t *dst, size_t dst_len, SiftErrBuf *err);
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
SiftStatus	sift_rs_selftest_panic(SiftErrBuf *err);
SiftStatus	sift_rs_selftest_host_err(HostRel *rel, uint32_t bad_blkno, SiftErrBuf *err);
void	   *sift_rs_selftest_handle_new(uint64_t tag, SiftErrBuf *err);
void		sift_rs_selftest_handle_drop(void *ptr);
void		sift_rs_selftest_counts(uint64_t *live_out, uint64_t *dropped_out, uint64_t *unwind_drops_out);
#ifdef __cplusplus
}
#endif
#endif							/* SIFT_RS_FFI_H */
