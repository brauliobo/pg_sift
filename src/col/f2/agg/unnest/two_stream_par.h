#ifndef SIFT_F2_AGG_UNNEST_TWO_STREAM_PAR_H
#define SIFT_F2_AGG_UNNEST_TWO_STREAM_PAR_H

#include "agg/fsum.h"
#include "agg/par/group.h"
#include "agg/vexpr/str.h"
#include "col/f2/agg/unnest/two_stream.h"

#define STREAM_MAX_CELLS 64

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

typedef void (*StreamParEmit) (void *arg, int arm, uint16 row, SiftVec *const *keys, uint32 key_valid, const Datum *agg, uint32 agg_valid);
typedef void (*StreamParSerial) (void *arg, const SiftBatchSel *bs, SiftVec *const *keys, SiftVec *const *args,
								 const uint64 (*keep)[SIFT_VEC_WORDS]);

extern StreamPar *sift_two_stream_par_new(const StreamPlan *plan, uint64 budget, StreamParSerial serial, void (*finish_fact)(void *),
										 StreamParEmit emit, void *arg, bool *rejected, TwoFold *fold,
										 const TwoDirectInput *inputs, bool disjoint);
extern uint64 sift_two_stream_par_batches(const StreamPar *par);
extern bool sift_two_stream_par_batch(StreamPar *par, const SiftBatchSel *bs, SiftVec *const *keys, SiftVec *const *args);
extern void sift_two_stream_par_flush(StreamPar *par);
extern void sift_two_stream_par_close(StreamPar *par);

static inline bool
sift_two_stream_accumulate(AggAcc *acc, bool avg, double score, int64 max_rows)
{
	acc->n++;
	if (avg)
	{
		fsum_add(acc, score);
		return !fsum_may_overflow(acc, false) && fsum_count(acc) < max_rows;
	}
	return true;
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

static inline SiftStrRef
sift_two_stream_string(const SiftVec *v, uint16 r)
{
	if (v->type == SVEC_DICT32)
	{
		const SiftGranuleDict *d = v->dict;
		const uint32 code = ((const uint32 *) v->data)[r];

		return (SiftStrRef) {(const uint8 *) d->bytes + d->off[code], d->off[code + 1] - d->off[code]};
	}
	const SiftStrView *s = &((const SiftStrView *) v->data)[r];

	return (SiftStrRef) {(const uint8 *) sift_vstr_bytes(s), s->len};
}

#endif
