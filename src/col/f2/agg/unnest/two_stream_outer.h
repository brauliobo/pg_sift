#ifndef SIFT_F2_AGG_UNNEST_TWO_STREAM_OUTER_H
#define SIFT_F2_AGG_UNNEST_TWO_STREAM_OUTER_H

#include "col/f2/agg/unnest/two_stream_par.h"

#define STREAM_OUTER_KEY_NULL  (-1)
#define STREAM_OUTER_KEY_CONST (-2)
#define STREAM_OUTER_KEY_SPINE (-3)

typedef struct StreamSpineMap
{
	int			nskeys;
	int			nproj;
	int8		proj_slot[SIFT_AGG_MAX_KEYS];
	int8		src[32][SIFT_AGG_MAX_KEYS];
	int64		src_const[32][SIFT_AGG_MAX_KEYS];
	uint32		null_safe;
	uint32		coded_keys;
	uint32		nrows;
	uint32		ht_mask;
	uint32	   *ht;
	int64	   *join_keys;		/* [nrows * nskeys] */
	uint32	   *join_valid;		/* [nrows] */
	int64	   *proj_keys;		/* [nrows * nproj] */
	uint32	   *proj_valid;		/* [nrows] */
} StreamSpineMap;

typedef struct StreamOuterPlan
{
	const StreamPlan *plan;
	const TwoDirectInput *inputs;
	TwoHash	   *spine_hash;
	StreamSpineMap *spine;
	int8		key[32][SIFT_AGG_MAX_KEYS];
	int8		key_source[SIFT_AGG_MAX_KEYS];
	int64		const_word[32][SIFT_AGG_MAX_KEYS];
	SiftStrView *lit_sv;
	Datum	   *lit_datum;
	uint32		nlits;
	uint32		lits_cap;
	uint32		strings;
	uint32		jsonb;
	uint32		spine_keys;
	uint32		disjoint;
	uint32		distinct;
	uint32		f64;
	uint32		sums;
	uint32		counts;
	uint32		averages;
} StreamOuterPlan;

typedef struct StreamOuterBatch StreamOuterBatch;

extern bool sift_two_stream_outer_int_type(Oid t);
extern bool sift_two_stream_outer_fixed_type(Oid t);
extern int64 sift_two_stream_outer_datum_word(Oid t, Datum d);
extern int64 sift_two_stream_outer_add_lit(StreamOuterPlan *out, Oid t, Datum d);
extern bool sift_two_stream_spine_build(StreamOuterPlan *out, const StreamPlan *plan, const TwoDirectInput *inputs,
										TwoFold *fold, TwoHash *spine, const List *spine_keys,
										SiftAggGenKeys *codes, uint32 coded);
extern int64 sift_two_stream_spine_probe(const StreamOuterPlan *p, uint8 arm, SiftVec *const *words, uint16 row,
										 const int64 *direct_words, uint32 key_valid);

extern bool sift_two_stream_outer_plan(StreamOuterPlan *out, const StreamPlan *plan, const TwoDirectInput *inputs,
									   TwoFold *fold, TwoHash *spine, const List *spine_keys,
									   SiftAggGenKeys *codes, uint32 coded, bool disjoint);
extern Size sift_two_stream_outer_size(const StreamOuterPlan *p);
extern StreamOuterBatch *sift_two_stream_outer_new(const StreamOuterPlan *p, uint64 seg_budget);
extern void sift_two_stream_outer_free(StreamOuterBatch *b);
extern void sift_two_stream_outer_reset(StreamOuterBatch *b);
extern bool sift_two_stream_outer_can_fit(const StreamOuterBatch *b, uint32 est_cells);
extern bool sift_two_stream_outer_full(const StreamOuterBatch *b);
extern void sift_two_stream_outer_begin_fact(StreamOuterBatch *b, uint32 est_cells);
extern void sift_two_stream_outer_add(StreamOuterBatch *b, SiftVec *const *words, const StreamParResult *row, uint16 fact);
extern void sift_two_stream_outer_add_words(StreamOuterBatch *b, const StreamParContResult *row, uint16 fact);
extern bool sift_two_stream_outer_emit(TwoFold *fold, const StreamOuterBatch *b,
									   const SiftAggGenKeys *codes, uint32 coded);

#endif
