/*
 * agg/dim_cache_int.h - internal sharing between agg/dim_cache.c and agg/dim_cache_keyed.c.
 */
#ifndef SIFT_AGG_DIM_CACHE_INT_H
#define SIFT_AGG_DIM_CACHE_INT_H

#include "postgres.h"

#include "agg/dim_cache.h"
#include "lib/ilist.h"
#include "storage/relfilelocator.h"
#include "utils/hsearch.h"
#include "utils/relcache.h"

typedef struct DimStamp
{
	Relation	heap;
	Oid			relid;
	Oid			index;
	uint32		rel_hash;
	uint32		index_hash;
	RelFileLocator loc;
	RelFileLocator index_loc;
	TupleDesc	desc;
	SiftConnStamp stamp;
	bool		stamped;
} DimStamp;

typedef struct DimEnt
{
	char	   *key;
	uint32		rel_hash;
	uint32		index_hash;
	RelFileLocator loc;
	Oid			index;
	RelFileLocator index_loc;
	TupleDesc	desc;
	SiftConnStamp stamp;
	DimStamp   *stamps;
	int			nstamps;
	SiftStarDim *dim;
	HTAB	   *probes;
	uint64		expr_epoch;
	uint64		type_epoch;
	MemoryContext cx;
	uint64		used;
	dlist_node	queue, all;
	int			pins;
	bool		dead;
	bool		stale;
} DimEnt;

struct SiftDimTry
{
	MemoryContext mcx;
	MemoryContext rcx;
	Snapshot	snap;
	Relation	heap;
	Oid			index;
	RelFileLocator index_loc;
	SiftConnStamp stamp;
	DimStamp   *stamps;
	int			nstamps;
	char	   *key;
	uint64		expr_epoch;
	uint64		type_epoch;
	bool		type_sensitive;
	bool		stamped;
};

typedef struct DimPin
{
	MemoryContextCallback cb;
	DimEnt	   *ent;
} DimPin;

extern uint64 sift_dimcache_expr_epoch(void);
extern uint64 sift_dimcache_type_epoch(void);
extern bool sift_dimcache_expr_changed(const DimEnt *e, const SiftDimTry *t);
extern bool sift_dimcache_same_storage(const DimEnt *e, const SiftDimTry *t);
extern void sift_dimcache_pin_release(void *arg);
extern DimPin *sift_dimcache_ent_pin(DimEnt *e, MemoryContext mcx);
extern bool sift_dimcache_unstable(List *filters);
extern bool sift_dimcache_type_sensitive(Node *n, void *ctx);
extern bool sift_dimcache_readable(const SiftDimTry *t, const SiftConnStamp *stamp);
extern bool sift_dimcache_journal_try(SiftDimTry *t, Relation heap, Snapshot snap);
extern bool sift_dimcache_journal_stamp(SiftDimTry *t);
extern DimEnt *sift_dimcache_ent_find(const SiftDimTry *t);
extern DimEnt *sift_dimcache_ent_new(const SiftDimTry *t);
extern bool sift_dimcache_ent_publish(SiftDimTry *t, DimEnt *e);

extern void sift_dimcache_shm_bump_expr(void);
extern void sift_dimcache_shm_bump_type(void);

#endif							/* SIFT_AGG_DIM_CACHE_INT_H */
