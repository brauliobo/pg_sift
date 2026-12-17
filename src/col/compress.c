/*
 * col/compress.c - the implementation of col/compress.h for every host: liblz4 and libzstd, each optional (a build defines SIFT_HAVE_LZ4 and
 * SIFT_HAVE_ZSTD from what the build machine provides; the PostgreSQL Makefile probes them, SIFT_NO_LZ4=1 / SIFT_NO_ZSTD=1 leave one out).
 * Without either it answers "not available" and the codec writes no wrapped chunk.
 */

#include <limits.h>

#include "col/codec/codec.h"
#include "col/compress.h"

#ifdef SIFT_HAVE_LZ4
#include <lz4.h>
#include <lz4hc.h>
#endif
#ifdef SIFT_HAVE_ZSTD
#include <zdict.h>
#define ZSTD_STATIC_LINKING_ONLY
#include <zstd.h>
#endif

bool
sift_colz_available(int alg)
{
#ifdef SIFT_HAVE_LZ4
	if (alg == SIFT_CC_ALG_LZ4)
		return true;
#endif
#ifdef SIFT_HAVE_ZSTD
	if (alg == SIFT_CC_ALG_ZSTD)
		return true;
#endif
	return false;
}

Size
sift_colz_bound(int alg, Size n)
{
#ifdef SIFT_HAVE_LZ4
	if (alg == SIFT_CC_ALG_LZ4)
		return n <= LZ4_MAX_INPUT_SIZE ? (Size) LZ4_compressBound((int) n) : 0;
#endif
#ifdef SIFT_HAVE_ZSTD
	if (alg == SIFT_CC_ALG_ZSTD)
		return ZSTD_compressBound(n);
#endif
	return 0;
}

#ifdef SIFT_HAVE_ZSTD
/*
 * The contexts of the thread, made once for a transaction (a backend frees its compression context at the end of each, and the rest at its idle trim, core/cachebudget.c): ZSTD_compress and ZSTD_decompress make and free one for each call,
 * which a dictionary of 200,000 strings in blocks of 64 does 3,000 times. The compression context of the backend is static, in a workspace of sift_host_codec_context() that only
 * grows to what the largest frame of the transaction needs: one that zstd sizes itself frees and allocates its workspace again whenever the frames alternate between small and large, which
 * fragments the heap in proportion to the frames compressed. A thread of a pool has no memory context and keeps the one zstd sizes.
 */
static _Thread_local bool zstd_pool_thread;
static _Thread_local ZSTD_CCtx *zstd_cctx;
static _Thread_local void *zstd_cctx_work;
static _Thread_local size_t zstd_cctx_size;
static _Thread_local ZSTD_DCtx *zstd_dctx;
#endif

void
sift_colz_thread_init(void)
{
#ifdef SIFT_HAVE_ZSTD
	zstd_pool_thread = true;
#endif
}

void
sift_colz_cctx_release(void)
{
#ifdef SIFT_HAVE_ZSTD
	if (zstd_pool_thread)
		ZSTD_freeCCtx(zstd_cctx);
	else if (zstd_cctx_work != NULL)
		pfree(zstd_cctx_work);
	zstd_cctx = NULL;
	zstd_cctx_work = NULL;
	zstd_cctx_size = 0;
#endif
}

Size
sift_colz_cctx_bytes(void)
{
#ifdef SIFT_HAVE_ZSTD
	return (Size) zstd_cctx_size;
#else
	return 0;
#endif
}

void
sift_colz_thread_fini(void)
{
	sift_colz_cctx_release();
#ifdef SIFT_HAVE_ZSTD
	ZSTD_freeDCtx(zstd_dctx);
	zstd_dctx = NULL;
#endif
}

#ifdef SIFT_HAVE_ZSTD
/* The compression context of the thread; on the backend its workspace holds at least need bytes (ZSTD_estimateCCtxSize*: enough for a one-shot compression). NULL when it cannot be made */
static ZSTD_CCtx *
zstd_cctx_for(size_t need)
{
	if (zstd_pool_thread)
		return zstd_cctx != NULL ? zstd_cctx : (zstd_cctx = ZSTD_createCCtx());
	if (need <= zstd_cctx_size)
		return zstd_cctx;
	if (zstd_cctx_work != NULL)
		pfree(zstd_cctx_work);
	zstd_cctx_work = MemoryContextAllocExtended(sift_host_codec_context(), need, MCXT_ALLOC_HUGE | MCXT_ALLOC_NO_OOM);
	zstd_cctx = zstd_cctx_work != NULL ? ZSTD_initStaticCCtx(zstd_cctx_work, need) : NULL;
	zstd_cctx_size = zstd_cctx != NULL ? need : 0;
	return zstd_cctx;
}
#endif

Size
sift_colz_compress(int alg, int level, const void *src, Size n, void *dst, Size cap)
{
#ifdef SIFT_HAVE_LZ4
	if (alg == SIFT_CC_ALG_LZ4)
	{
		int			r;

		if (n > LZ4_MAX_INPUT_SIZE)
			return 0;
		cap = Min(cap, (Size) INT_MAX);
		r = level >= 3 ? LZ4_compress_HC(src, dst, (int) n, (int) cap, level) : LZ4_compress_default(src, dst, (int) n, (int) cap);
		return r > 0 ? (Size) r : 0;
	}
#endif
#ifdef SIFT_HAVE_ZSTD
	if (alg == SIFT_CC_ALG_ZSTD)
	{
		const int	zl = level ? level : 3;
		const bool	capped = n > 65536 && zl > 3;
		ZSTD_compressionParameters cp = ZSTD_getCParams(capped ? Min(zl, 12) : zl, n, 0);
		ZSTD_CCtx  *cx;
		size_t		r;

		/* Bound hash/chain tables on large high-level frames so the static backend CCtx stays <= 1.75 MiB. */
		if (capped)
		{
			if (cp.chainLog > 16)
				cp.chainLog = 16;
			if (cp.hashLog > 16)
				cp.hashLog = 16;
		}
		cx = zstd_cctx_for(ZSTD_estimateCCtxSize_usingCParams(cp));
		if (cx != NULL && capped &&
			!ZSTD_isError(ZSTD_CCtx_reset(cx, ZSTD_reset_session_and_parameters)) &&
			!ZSTD_isError(ZSTD_CCtx_setCParams(cx, cp)))
			r = ZSTD_compress2(cx, dst, cap, src, n);
		else
			r = cx != NULL ? ZSTD_compressCCtx(cx, dst, cap, src, n, zl) : ZSTD_compress(dst, cap, src, n, zl);

		return ZSTD_isError(r) ? 0 : r;
	}
#endif
	return 0;
}

bool
sift_colz_decompress(int alg, const void *src, Size clen, void *dst, Size rawlen)
{
#ifdef SIFT_HAVE_LZ4
	if (alg == SIFT_CC_ALG_LZ4)
		return clen <= INT_MAX && rawlen <= INT_MAX && LZ4_decompress_safe(src, dst, (int) clen, (int) rawlen) == (int) rawlen;
#endif
#ifdef SIFT_HAVE_ZSTD
	if (alg == SIFT_CC_ALG_ZSTD)
	{
		if (zstd_dctx == NULL)
			zstd_dctx = ZSTD_createDCtx();
		return (zstd_dctx != NULL ? ZSTD_decompressDCtx(zstd_dctx, dst, rawlen, src, clen) : ZSTD_decompress(dst, rawlen, src, clen)) == rawlen;
	}
#endif
	return false;
}

bool
sift_colz_decompress_prefix(int alg, const void *src, Size clen, void *dst, Size len)
{
#ifdef SIFT_HAVE_LZ4
	if (alg == SIFT_CC_ALG_LZ4)
		return clen <= INT_MAX && len <= INT_MAX &&
			LZ4_decompress_safe_partial(src, dst, (int) clen, (int) len, (int) len) == (int) len;
#endif
#ifdef SIFT_HAVE_ZSTD
	if (alg == SIFT_CC_ALG_ZSTD)
	{
		ZSTD_DCtx *cx = ZSTD_createDCtx();
		ZSTD_inBuffer input = {src, clen, 0};
		ZSTD_outBuffer output = {dst, len, 0};
		size_t rc;

		if (cx == NULL)
			return false;
		rc = ZSTD_decompressStream(cx, &output, &input);
		ZSTD_freeDCtx(cx);
		return !ZSTD_isError(rc) && output.pos == len;
	}
#endif
	return false;
}

Size
sift_colz_zstd_train_dict(void *dst, Size cap, const void *samples_buf, const Size *sample_sizes, unsigned nsamples)
{
#ifdef SIFT_HAVE_ZSTD
	size_t		r;

	if (nsamples < SIFT_ZSTD_DICT_MIN_SAMPLES || cap < SIFT_ZSTD_DICT_MIN_BYTES)
		return 0;
	r = ZDICT_trainFromBuffer(dst, cap, samples_buf, sample_sizes, nsamples);
	return ZDICT_isError(r) ? 0 : r;
#else
	return 0;
#endif
}

void *
sift_colz_zstd_create_cdict(const void *dict, Size dict_len)
{
#ifdef SIFT_HAVE_ZSTD
	return ZSTD_createCDict(dict, dict_len, SIFT_ZSTD_L2_LEVEL);
#else
	return NULL;
#endif
}

void
sift_colz_zstd_free_cdict(void *cdict)
{
#ifdef SIFT_HAVE_ZSTD
	ZSTD_freeCDict(cdict);
#endif
}

const void *
sift_colz_zstd_create_ddict(MemoryContext cx, const void *dict, Size dict_len)
{
#ifdef SIFT_HAVE_ZSTD
	Size		n = ZSTD_estimateDDictSize(dict_len, ZSTD_dlm_byRef);
	void	   *work = MemoryContextAlloc(cx, n);

	return ZSTD_initStaticDDict(work, n, dict, dict_len, ZSTD_dlm_byRef, ZSTD_dct_auto);
#else
	return NULL;
#endif
}

Size
sift_colz_compress_zdict(const void *cdict, const void *src, Size slen, void *dst, Size dcap)
{
#ifdef SIFT_HAVE_ZSTD
	ZSTD_CCtx  *cx = zstd_cctx_for(ZSTD_estimateCCtxSize(SIFT_ZSTD_L2_LEVEL));
	size_t		r;

	if (cx == NULL)
		return 0;
	r = ZSTD_compress_usingCDict(cx, dst, dcap, src, slen, cdict);
	return ZSTD_isError(r) ? 0 : r;
#else
	return 0;
#endif
}

bool
sift_colz_decompress_zdict(const void *ddict, const void *src, Size slen, void *dst, Size dlen)
{
#ifdef SIFT_HAVE_ZSTD
	if (zstd_dctx == NULL)
		zstd_dctx = ZSTD_createDCtx();
	return zstd_dctx != NULL && ZSTD_decompress_usingDDict(zstd_dctx, dst, dlen, src, slen, ddict) == dlen;
#else
	return false;
#endif
}
