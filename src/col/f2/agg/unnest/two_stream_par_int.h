#ifndef SIFT_F2_AGG_UNNEST_TWO_STREAM_PAR_INT_H
#define SIFT_F2_AGG_UNNEST_TWO_STREAM_PAR_INT_H

#include <pthread.h>

#include "col/f2/agg/unnest/two_stream_outer.h"

#define STREAM_PAR_TARGET_ROWS 1024
#define STREAM_PAR_FLUSH_MIN_ROWS 128
#define STREAM_PAR_MAX_SLOTS 8

typedef enum StreamSlotState
{
	STREAM_SLOT_FREE = 0,
	STREAM_SLOT_QUEUED,
	STREAM_SLOT_RUNNING,
	STREAM_SLOT_DONE
} StreamSlotState;

typedef enum StreamContKind
{
	STREAM_CONT_NONE = 0,
	STREAM_CONT_FIRST,
	STREAM_CONT_MID,
	STREAM_CONT_LAST
} StreamContKind;

typedef struct StreamParCell
{
	AggAcc		acc[STREAM_MAX_AGGS];
	uint32		valid;
	uint16		row;
} StreamParCell;

typedef struct StreamParArmCells
{
	StreamParCell *cells;
	uint32		count;
	uint32		cap;
	uint32	   *ht;
	uint32		ht_mask;
	bool		ht_dirty;
} StreamParArmCells;

typedef struct StreamParWorker
{
	StreamParArmCells arm[32];
	uint64		bytes;
	uint64		budget;
} StreamParWorker;

typedef struct StreamParContCell
{
	int64		key[SIFT_AGG_MAX_KEYS];
	AggAcc		acc[STREAM_MAX_AGGS];
	uint32		valid;
} StreamParContCell;

typedef struct StreamParContArm
{
	StreamParContCell *cells;
	uint32		count;
	uint32		cap;
	uint32	   *ht;
	uint32		ht_mask;
	bool		ht_dirty;
} StreamParContArm;

typedef struct StreamParCont
{
	pthread_mutex_t mu;
	pthread_cond_t cv;
	uint64		done_seq;
	StreamParContArm arm[32];
	uint64		bytes;
	uint64		budget;
	bool		failed;
} StreamParCont;

typedef struct StreamParBatch
{
	SiftVec		keyvec[SIFT_AGG_MAX_KEYS];
	SiftVec		argvec[STREAM_MAX_AGGS];
	SiftVec	   *keys[SIFT_AGG_MAX_KEYS];
	SiftVec	   *args[STREAM_MAX_AGGS];
	uint64		keep[STREAM_MAX_AGGS][SIFT_VEC_WORDS];
	uint16		rows[SIFT_VEC_LEN];
	uint16		fact[SIFT_VEC_LEN + 1];
	uint32		nresult[SIFT_VEC_LEN];
	uint16		nfacts;
	uint16		nrows;
	uint16		nraw;
	int64		last_id;
	bool		last_valid;
	bool		bulk_loaded;
	StreamSlotState state;
	StreamContKind cont_kind;
	uint64		cont_seq;
	bool		rejected;
	bool		has_overflow;
	bool		helped;
	StreamParResult *result;
	StreamParContResult *cont_result;
	uint32		cont_nresult;
	uint32		cont_cap;
	StreamOuterBatch *outer;
} StreamParBatch;

struct StreamPar
{
	const StreamPlan *plan;
	const SiftAggSpec *spec;
	const SiftAggGenKeys *codes;
	int64		max_rows;
	int			threads;
	int			nslots;
	uint32		coded;
	uint32		averages;
	pthread_mutex_t mu;
	pthread_cond_t work;
	pthread_cond_t ready;
	StreamParBatch *q[STREAM_PAR_MAX_SLOTS + 1];
	int			qhead;
	int			qtail;
	int			inflight;
	bool		stopped;
	bool		started;
	uint64		batches;
	uint64		next_cont_seq;
	StreamParWorker *workers;
	StreamParCont cont;
	StreamParBatch *pool;
	StreamParBatch *stage;
	TwoFold	   *fold;
	StreamOuterPlan outer;
	StreamParSerial serial;
	void		(*finish_fact) (void *);
	StreamParEmit emit;
	StreamParEmitWords emit_words;
	void	   *arg;
	bool	   *rejected;
};

extern void sift_two_stream_par_worker_init(StreamParWorker *w, int narms, uint64 budget);
extern void sift_two_stream_par_worker_free(StreamParWorker *w, int narms);
extern void sift_two_stream_par_cont_init(StreamParCont *c, int narms, uint64 budget);
extern void sift_two_stream_par_cont_free(StreamParCont *c, int narms);
extern void sift_two_stream_par_fold_batch(StreamPar *p, StreamParBatch *b, int worker);

#endif
