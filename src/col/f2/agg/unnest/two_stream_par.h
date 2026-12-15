#ifndef SIFT_F2_AGG_UNNEST_TWO_STREAM_PAR_H
#define SIFT_F2_AGG_UNNEST_TWO_STREAM_PAR_H

#include "agg/datum.h"
#include "agg/fsum.h"
#include "agg/par/group.h"
#include "agg/vexpr/str.h"
#include "col/f2/agg/unnest/two_stream.h"

#define STREAM_INIT_CELLS 64
#define STREAM_HASH_MIN 8
#define STREAM_PAR_HT_INIT 256
#define STREAM_PAR_OVERFLOW UINT32_MAX

typedef struct StreamPar StreamPar;
typedef union StreamParValue
{
	int64 count;
	double avg;
} StreamParValue;

typedef struct StreamParResult
{
	StreamParValue agg[STREAM_MAX_AGGS];
	uint32 agg_valid;
	uint32 key_valid;
	uint16 row;
	uint8 arm;
} StreamParResult;

typedef struct StreamParContResult
{
	int64 key[SIFT_AGG_MAX_KEYS];
	StreamParValue agg[STREAM_MAX_AGGS];
	uint32 agg_valid;
	uint32 key_valid;
	uint8 arm;
} StreamParContResult;

typedef void (*StreamParEmit) (void *arg, int arm, uint16 row, SiftVec *const *keys, uint32 key_valid, const Datum *agg, uint32 agg_valid);
typedef void (*StreamParEmitWords) (void *arg, int arm, const int64 *words, uint32 key_valid, const Datum *agg, uint32 agg_valid);
typedef void (*StreamParSerial) (void *arg, const SiftBatchSel *bs, SiftVec *const *keys, SiftVec *const *args,
								 const uint64 (*keep)[SIFT_VEC_WORDS]);

extern StreamPar *sift_two_stream_par_new(const StreamPlan *plan, SiftAggGenKeys *codes, uint32 coded, StreamParSerial serial, void (*finish_fact)(void *),
										 StreamParEmit emit, StreamParEmitWords emit_words, void *arg, bool *rejected, TwoFold *fold,
										 const TwoDirectInput *inputs, TwoHash *spine, const List *spine_keys, bool disjoint);
extern uint64 sift_two_stream_par_batches(const StreamPar *par);
extern bool sift_two_stream_par_batch(StreamPar *par, const SiftBatchSel *bs, SiftVec *const *keys, SiftVec *const *args);
extern void sift_two_stream_par_flush(StreamPar *par, bool finish);
extern void sift_two_stream_par_close(StreamPar *par);

static inline uint64
sift_two_stream_mix64(uint64 x)
{
	x += UINT64CONST(0x9e3779b97f4a7c15);
	x = (x ^ (x >> 30)) * UINT64CONST(0xbf58476d1ce4e5b9);
	x = (x ^ (x >> 27)) * UINT64CONST(0x94d049bb133111eb);
	return x ^ (x >> 31);
}

static inline bool
sift_two_stream_accumulate(AggAcc *acc, bool avg, double score, int64 max_rows)
{
	acc->n++;
	if (avg)
	{
		fsum_add(acc, score, SIFT_NAN_ACC8);
		return !fsum_may_overflow(acc, false) && fsum_count(acc) < max_rows;
	}
	return true;
}

static inline bool
sift_two_stream_combine(AggAcc *dst, const AggAcc *src, bool avg, int64 max_rows)
{
	if (avg)
	{
		if (fsum_count(src) == 0)
			return true;
		fsum_combine(dst, src, SIFT_NAN_ACC8);
		return !fsum_may_overflow(dst, false) && fsum_count(dst) < max_rows;
	}
	dst->n += src->n;
	return true;
}

static inline Datum
sift_two_stream_word_datum(int64 word, Oid type, const SiftAggGenKeys *codes, uint32 coded, int k)
{
	if ((coded >> k) & 1)
		return sift_agg_genkeys_datum(codes, k, word);
	switch (type)
	{
		case INT2OID:
			return Int16GetDatum((int16) word);
		case INT4OID:
		case DATEOID:
			return Int32GetDatum((int32) word);
		case BOOLOID:
			return BoolGetDatum(word != 0);
		default:
			return Int64GetDatum(word);
	}
}

static inline int64
sift_two_stream_word(const SiftVec *v, Oid type, uint16 r)
{
	const int64 value = v->type == SVEC_I64 ? ((const int64 *) v->data)[r] :
		v->type == SVEC_I32 ? ((const int32 *) v->data)[r] : ((const uint8 *) v->data)[r];

	switch (type)
	{
		case INT2OID:
			return (int16) value;
		case INT4OID:
		case DATEOID:
			return (int32) value;
		case BOOLOID:
			return value != 0;
		default:
			return value;
	}
}

static inline Datum
sift_two_stream_key(const SiftVec *v, Oid type, uint16 row, const SiftAggGenKeys *codes, uint32 coded, int k)
{
	if ((coded >> k) & 1)
		return sift_agg_genkeys_datum(codes, k, ((const int64 *) v->data)[row]);
	return sift_agg_native_datum(v, row, type, 0);
}

#endif
