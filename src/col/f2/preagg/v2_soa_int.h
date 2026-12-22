/*
 * col/f2/preagg/v2_soa_int.h - The stream directory entry and the stream codecs that the PAG2 v8 SoA encoder and decoder
 * files share (v2_soa.c, v2_soa_pack.c, v2_soa_codec.c, v2_soa_float.c, v2_soa_fact.c).
 */
#ifndef SIFT_PREAGG_V2_SOA_INT_H
#define SIFT_PREAGG_V2_SOA_INT_H

#include "col/f2/preagg/v2_soa.h"
#include "core/bounds.h"
#include "core/span.h"

typedef struct SoaStreamEntry
{
	uint8		id;
	uint8		codec;
	uint8		ref_id;
	uint32		off;
	uint32		len;
	uint32		crc;
} SoaStreamEntry;

/* Sub-vectors, presence bitmaps and measure heads (v2_soa_codec.c) */
extern void sift_soa_put_sub_vec(SiftPartBuf *out, const uint64 *vals, uint32 n,
								 bool is_signed, bool allow_exc);
extern bool sift_soa_get_sub_vec(SiftSpan *sp, uint32 n, bool is_signed, uint64 *out);
extern uint8 *sift_soa_get_present(SiftSpan *sp, uint32 n, uint32 *np_out);
extern void sift_soa_put_meas_head(SiftPartBuf *out, uint8 mflags, const uint64 *cnt, const uint64 *flg, uint32 n,
								   const uint64 *rows);
extern bool sift_soa_get_meas_head(SiftSpan *sp, uint32 n, const uint64 *rows, uint8 *mflags, SiftPreaggMeasure *dst);

/* Columnar float measures and SIMD encode helpers (v2_soa_float.c) */
extern void sift_soa_scan_minmax_nruns(const uint64 *vals, uint32 n, bool is_signed,
									   uint64 *min_out, uint64 *max_out, uint32 *nruns_out);
extern void sift_soa_delta_minmax(const uint64 *vals, uint32 n, int64 *dmin_out, int64 *dmax_out);
extern bool sift_soa_exc_scan(const uint64 *vals, uint32 n, uint64 for_base, uint64 lim,
							  bool is_signed, uint32 max_exc, uint32 *nexc_out, uint64 *extra_bytes_out);
extern void sift_soa_sub_base_u64(const uint64 *vals, uint32 n, uint64 base, uint64 *out);
extern void sift_soa_sub_delta_u64(const uint64 *vals, uint32 n, uint64 delta_min, uint64 *out);
extern void sift_soa_pack_float_meas(const SiftPreaggMeasure *pms, uint32 n, const uint64 *rows, SiftPartBuf *out);
extern bool sift_soa_unpack_float_meas(SiftSpan *sp, uint32 n, const uint64 *rows, SiftPreaggMeasure *dst);
extern bool sift_soa_unpack_float_payload(SiftSpan *sp, uint32 n, SiftPreaggMeasure *dst);

/* Element streams of a block (v2_soa.c) */
extern bool sift_soa_resolve_stream(const SoaStreamEntry *ent, uint32 nent, const uint8 *payload,
									uint8 id, const SoaStreamEntry **out, bool *verified);
extern bool sift_soa_unpack_meas_stream(const SiftPreaggCubeDesc *cd, const uint8 *data, uint32 len,
										uint32 n, int m, const uint64 *rows, SiftPreaggMeasure *dst);
extern bool sift_soa_ensure_aos_bins(const SiftPreaggCubeDesc *cd, const SoaStreamEntry *ent, uint32 nent,
									 const uint8 *payload, bool *verified, uint32 n,
									 char *aos_dst, bool *decoded_bins);

/* Columnar per-fact streams (v2_soa_fact.c) */
extern void sift_soa_pack_fact_columns(const SiftPreaggCubeDesc *cd, const void *cells, uint32 n,
									   const uint64 *rows, SiftPartBuf *out);
extern bool sift_soa_unpack_fact_columns(const SiftPreaggCubeDesc *cd, const uint8 *data, uint32 len,
										 uint32 n, const uint64 *rows, const SoaStreamEntry *ent, uint32 nent,
										 const uint8 *payload, bool *verified, char *aos_base,
										 uint32 *decoded_meas_mask, bool *decoded_bins);

/* Track per-bin min/max and check whether sum(bs->n) == total for 1-bin elision. */
static inline bool
sift_soa_bins_track_elide(const SiftPreaggBins *bs, uint64 total, uint32 *bmin, uint32 *bmax)
{
	uint64		sum = 0;

	sift_phase_visit(sift_resource_id(col_preagg_soa_codec, bins_track_elide_visits, count));
	for (int b = 0; b < SIFT_PAG_NBINS; b++)
	{
		sum += bs->n[b];
		if (bs->n[b] < bmin[b])
			bmin[b] = bs->n[b];
		if (bs->n[b] > bmax[b])
			bmax[b] = bs->n[b];
	}
	return sum == total && total <= UINT32_MAX;
}

/* Choose the widest-span bin to elide when every cell's bins sum to its row/fact count. */
static inline int
sift_soa_bins_pick_elide(const uint32 *bmin, const uint32 *bmax)
{
	uint32		best_span = 0;
	int			elide_b = 0;

	sift_phase_visit(sift_resource_id(col_preagg_soa_codec, bins_pick_elide_visits, count));
	for (int b = 0; b < SIFT_PAG_NBINS; b++)
	{
		const uint32 span = bmax[b] - bmin[b];

		if (span > best_span)
		{
			best_span = span;
			elide_b = b;
		}
	}
	return elide_b;
}

#endif							/* SIFT_PREAGG_V2_SOA_INT_H */
