#ifndef SIFT_COL_FFI_H
#define SIFT_COL_FFI_H

#include "postgres.h"
#include "utils/rel.h"
#include "core/host.h"
#include "funcapi.h"
#include "col/am.h"

/* Rewrite column references inside a SQL expression string */
extern char *sift_names_rewrite_expr(const char *text, const char *from, const char *to);

/* True when the build can both compress and decompress with the algorithm (SIFT_CC_ALG_LZ4, SIFT_CC_ALG_ZSTD) */
extern bool sift_colz_available(int alg);

/* Refuse cleanly with ERRCODE_FEATURE_NOT_SUPPORTED (never corruption/quarantine) when alg is unavailable */
static inline void
sift_colz_require(int alg, const char *what)
{
	if (!sift_colz_available(alg))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
						errmsg("sift: %s uses unavailable compression algorithm %d", what, alg),
						errhint("Build pg_sift with support for the compression library that wrote the data.")));
}

/* The most compressed bytes n input bytes can need */
extern Size sift_colz_bound(int alg, Size n);

/*
 * Compresses src[0..n) into dst (cap bytes, at least sift_colz_bound). level 0 is the default of the algorithm (lz4 1, zstd 3); for lz4 a
 * level of 3 or more selects the high-compression coder (LZ4HC). Returns the compressed size, or 0 when it did not fit or failed.
 */
extern Size sift_colz_compress(int alg, int level, const void *src, Size n, void *dst, Size cap);

extern bool sift_colz_decompress(int alg, const void *src, Size clen, void *dst, Size rawlen);

/* Frees the compression context of the calling thread: the backend gives its workspace back to the cache budget at the end of every transaction */
extern void sift_colz_cctx_release(void);
extern Size sift_colz_cctx_bytes(void);
extern void sift_colz_thread_fini(void);

#define SIFT_ZSTD_DICT_MAX_BYTES	16384u

/*
 * A dictionary of zstd trained on the nsamples samples (sample i is sample_sizes[i] bytes, one after the other in samples_buf), into dst (cap bytes). Returns its length, or 0 when
 * the build has no zstd, there are too few samples or the training fails. The handles below are opaque (NULL: none), made by the build that has zstd and freed by their owner.
 */
extern Size sift_colz_zstd_train_dict(void *dst, Size cap, const void *samples_buf, const Size *sample_sizes, unsigned nsamples);
extern void *sift_colz_zstd_create_cdict(const void *dict, Size dict_len);
extern void sift_colz_zstd_free_cdict(void *cdict);
extern const void *sift_colz_zstd_create_ddict(MemoryContext cx, const void *dict, Size dict_len);

/* Compresses src[0..slen) with a dictionary of zstd into dst (dcap bytes, at least sift_colz_bound of zstd); returns the compressed size, or 0 when it did not fit or failed */
extern Size sift_colz_compress_zdict(const void *cdict, const void *src, Size slen, void *dst, Size dcap);

/* Decompresses exactly dlen bytes into dst; false on any error, including a stream that does not produce exactly dlen */
extern bool sift_colz_decompress_zdict(const void *ddict, const void *src, Size slen, void *dst, Size dlen);

typedef struct SiftClusterZone
{
	uint64		order;
	double		lo;
	double		hi;
} SiftClusterZone;

typedef struct SiftLeafClust
{
	int64		n;				/* units with a value and a usable zone */
	double		useful_pct;		/* NaN when the leaf has no unit */
	double		point;			/* units an equality touches, on average */
	double		range;
	double		ideal;
	double		depth;
	double		corr;
	bool		has_range;		/* point, range, ideal and depth are set */
	bool		has_corr;
	const char *verdict;
} SiftLeafClust;

/* Compute clustering metrics over za[0..n) plus nbad overflow/unzoned units. Sorts za in place by order. */
extern void sift_col_leaf_clustering(SiftClusterZone *za, int64 n, int64 nbad, double width, SiftLeafClust *o);

/* Append one row of sift.col_clustering to rsi->setResult. */
extern void sift_col_emit_clustering_row(ReturnSetInfo *rsi, Relation index, int c, const SiftColDef *def,
										 int64 units, const SiftLeafClust *lc, bool scored);

#endif
