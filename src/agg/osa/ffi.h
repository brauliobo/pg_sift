#ifndef SIFT_AGG_OSA_FFI_H
#define SIFT_AGG_OSA_FFI_H

#include "core/host.h"
#include "agg/gen/gen.h"

typedef struct SiftTDigestCentroid
{
	double		mean;
	double		weight;
} SiftTDigestCentroid;

typedef struct SiftTDigest
{
	MemoryContext cxt;
	double		compression;
	double		total_weight;		/* finite centroid weight + buffered finite count */
	double		min_val;
	double		max_val;
	uint64		neg_inf_count;
	uint64		pos_inf_count;
	uint64		nan_count;
	uint32		ncents;
	uint32		cap_cents;
	SiftTDigestCentroid *cents;
	uint32		nbuf;
	uint32		cap_buf;
	double	   *buf;
} SiftTDigest;

extern void sift_tdigest_init(SiftTDigest *td, MemoryContext cxt, double compression);
extern void sift_tdigest_free(SiftTDigest *td);

extern void sift_tdigest_add(SiftTDigest *td, double x);
extern void sift_tdigest_add_batch_f64(SiftTDigest *td, const double *vals, const uint64 *valid, uint16 n);

extern void sift_tdigest_merge(SiftTDigest *dst, const SiftTDigest *src);

extern uint64 sift_tdigest_count(const SiftTDigest *td);
extern double sift_tdigest_quantile(SiftTDigest *td, double q);
extern double sift_tdigest_disc(SiftTDigest *td, double q);

extern size_t sift_tdigest_encoded_size(SiftTDigest *td);
extern size_t sift_tdigest_encode(SiftTDigest *td, uint8 *dst, size_t cap);
extern bool sift_tdigest_decode(SiftTDigest *td, const uint8 *src, size_t len);

/* the shapes of WITHIN GROUP the scan runs: one sort column for mode, percentile_disc and percentile_cont, as many as the call has arguments for a hypothetical-set aggregate */
extern bool sift_agg_osa_eligible(const Aggref *a);

/* The values of every group of ga taken out of its count and its sort, as the pairs of each group; its inputs start over empty */
extern void agg_osa_hold(AggGen *gen, AggGenAgg *ga);
/* The held pairs are gone: the records went out */
extern void agg_osa_release(AggGenAgg *ga);

#endif
