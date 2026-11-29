/*
 * agg/par/gsink.h - the groups that the compute threads deliver (agg/par/group.h SiftParGroupHooks.emit) as a stream of records of each thread (core/par/radix.h), which the leader reads
 * to its fold when the run is over. A stream that is full says so: the groups of the threads are then not the whole answer.
 */
#ifndef SIFT_AGG_PAR_GSINK_H
#define SIFT_AGG_PAR_GSINK_H

#include "postgres.h"

#include "agg/par/group.h"

typedef struct SiftAggGSink SiftAggGSink;

typedef void (*SiftAggGSinkFold) (void *arg, const SiftParGroupRow *row);

/* The streams of nthreads threads of `bytes` each, for the groups of gs */
extern SiftAggGSink *sift_agg_gsink_new(MemoryContext cx, const SiftParGroupSpec *gs, int nthreads, size_t bytes);
/* The bytes of the record of a group of gs: with each text key of up to SIFT_AGG_GSINK_STR bytes */
#define SIFT_AGG_GSINK_STR	32
extern uint64 sift_agg_gsink_record_bytes(const SiftParGroupSpec *gs);
/* Thread `worker`: the group goes to its stream (the hook emit of the groups) */
extern void sift_agg_gsink_emit(SiftAggGSink *s, int worker, const SiftParGroupRow *row);
extern uint64 sift_agg_gsink_records(const SiftAggGSink *k);
extern bool sift_agg_gsink_full(const SiftAggGSink *s);
/* The leader: every group of every stream to fold */
extern void sift_agg_gsink_drain(SiftAggGSink *s, SiftAggGSinkFold fold, void *arg);

#endif							/* SIFT_AGG_PAR_GSINK_H */
