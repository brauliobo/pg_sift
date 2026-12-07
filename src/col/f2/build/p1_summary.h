/*
 * col/f2/build/p1_summary.h - Phase 1 single-pass dictionary, codec, and metadata summary
 * merged once at the Phase 1->2 barrier into read-only SiftBuildSharedCodecs.
 */
#ifndef SIFT_F2_BUILD_P1_SUMMARY_H
#define SIFT_F2_BUILD_P1_SUMMARY_H

#include "col/f2/f2.h"
#include "col/f2/preagg/v2.h"
#include "col/fsst.h"
#include "col/granule/part/int.h"

#define SIFT_P1_DICT_CAP		65536
#define SIFT_P1_GLOBAL_DICT_CAP	8192
#define SIFT_P1_DICT_BYTES_CAP	(4 * 1024 * 1024)
#define SIFT_P1_GLOBAL_BYTES_CAP (256 * 1024)
#define SIFT_P1_STR_SAMPLES		2048
#define SIFT_P1_STR_SAMPLE_BYTES (32 * 1024)
#define SIFT_P1_F8_SAMPLES		4096
#define SIFT_P1_PREAGG_SAMPLES	16384
#define SIFT_P1_INT_CARD_CAP	32

typedef struct SiftP1ColSummary
{
	uint8		kind;
	uint8		hint;
	uint8		group1;
	bool		astext;
	bool		dict_overflow;
	bool		has_exc;
	bool		any_key_present;
	bool		any_key_absent;
	bool		has_int_range;
	bool		int_overflow;
	uint8		int_ndist;
	int64		int_min;
	int64		int_max;
	int64		int_seen[SIFT_P1_INT_CARD_CAP];
	uint64		non_null_count;
	uint64		total_str_bytes;
	uint64		distinct_est_hll[64];

	/* Bounded distinct string table (open-addressed offsets into dict_bytes) */
	StringInfoData dict_bytes;
	uint32	   *dict_off;
	uint32	   *dict_len;
	uint64	   *dict_freq;
	int32	   *dict_slots;
	uint32		dict_n;
	uint32		dict_cap;
	uint32		dict_slot_cap;
	uint32		dict_max;
	uint32		dict_bytes_max;

	/* Reservoir samples for FSST/ZDICT/promo or float8 codec selection */
	uint32		nsamples;
	uint32		sample_cap;
	uint64		seen;
	char	  **str_samp;
	uint32	   *str_samp_len;
	uint8	   *str_samp_tag;
	uint64		str_samp_bytes;
	double	   *f8_samp;
} SiftP1ColSummary;

typedef struct SiftP1WorkerSummary
{
	MemoryContext cx;
	const SiftF2Rel *f;
	Size		budget;
	int			ncols;
	uint64		total_rows;
	SiftP1ColSummary *cols;
	SiftRowBuf *preagg_rb;
	uint32		preagg_cap;
	Size		preagg_mem_cap;
	uint64		prng_state;
} SiftP1WorkerSummary;

typedef struct SiftDictLookup
{
	int32	   *slots;
	uint32		mask;
} SiftDictLookup;

typedef struct SiftP1ScopeCol
{
	bool		dict_overflow;
	bool		has_exc;
	bool		any_key_present;
	bool		any_key_absent;
	bool		has_int_range;
	bool		int_overflow;
	uint8		int_ndist;
	int64		int_min;
	int64		int_max;
	int64		int_seen[SIFT_P1_INT_CARD_CAP];
	uint32		dict_n;
	const char **dict_str;
	uint32	   *dict_len;
	uint64	   *dict_freq;
} SiftP1ScopeCol;

typedef struct SiftBuildSharedCodecs
{
	MemoryContext cx;
	int			ncols;
	SiftDictEnc **dicts;
	SiftDictLookup *dict_hash;
	SiftColPromo *promos;
	int			npromo;
	SiftPartCodecs *codecs;
	uint8	   *f8_codec;
	uint8	   *int_card;
	bool		has_preagg_plan;
	SiftPreaggPlan preagg_plan;
	uint64		point_dir_colmask;
	uint64		skip_colmask;
	SiftPartBuf dictsec;		/* pre-encoded SEC_DICTS payload shared across partitions */
	bool		has_dictsec;
	uint64		total_rows;		/* the rows every participant staged, and of each column those that are not NULL: what the parts will hold (the leader's merge only) */
	uint64	   *non_null;
	SiftP1ScopeCol *scope_cols;	/* per-column exact scope inference stats (the leader's merge only) */
} SiftBuildSharedCodecs;

extern SiftP1WorkerSummary *sift_p1_summary_begin(const SiftF2Rel *f, Size budget, uint64 seed);
extern void sift_p1_summary_observe_rowbuf(SiftP1WorkerSummary *sum, const SiftRowBuf *rb);
extern void sift_p1_summary_free(SiftP1WorkerSummary *sum);

extern void *sift_p1_summary_serialize(const SiftP1WorkerSummary *sum, Size *out_len);
extern SiftBuildSharedCodecs *sift_p1_build_shared_codecs(const SiftF2Rel *f, SiftCompressTier tier,
														  SiftP1WorkerSummary *const *local_sums,
														  const void *const *blobs, const Size *blob_lens, int n);

extern void *sift_shared_codecs_serialize(const SiftBuildSharedCodecs *sc, Size *out_len);
extern SiftBuildSharedCodecs *sift_shared_codecs_deserialize(const SiftF2Rel *f, const void *blob, Size len);
extern void sift_shared_codecs_free(SiftBuildSharedCodecs *sc);

extern uint32 sift_shared_dict_code(const SiftBuildSharedCodecs *sc, int col, const char *s, uint32 len);

#endif							/* SIFT_F2_BUILD_P1_SUMMARY_H */
