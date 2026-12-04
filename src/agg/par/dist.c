/*
 * agg/par/dist.c - COUNT(DISTINCT integer column) of the parallel Sift Aggregate over the flat sets of agg/distinct/u64.h (agg/par/dist.h).
 *
 * A participant of a query of no keys leaves the values of its rows to the flat set the serial run fills (group_dist.c) and empties it into the partitions when it is full: its values repeat, so a
 * third of the rows is what it hands over. A participant of a GROUP BY makes a record of every row through the sink of group_dist.c: the set of (group, value) pairs is as large as the rows, and
 * its random probes leave the cache; the owner of a partition, which holds a share of the pairs, counts them in a cache. The owner fills a flat set with the records it is given, a batch at a
 * time (the prefetching of the sets works on batches), and the finish of its group reads the counts from it as it does in a serial run. A set that outgrows its budget at the owner moves to the exact
 * generic set, which spills, so that a partition larger than its memory is still counted.
 */
#include "postgres.h"

#include "agg/par/dist.h"
#include "agg/distinct/cache.h"
#include "agg/datum.h"

#define DIST_BATCH			512
#define DIST_PREFIX_MAX		((uint32) 1 << 20)	/* the bytes of the groups of the records a batch holds: a batch of wide groups is handed over before it is full */
#define DIST_OUT_FLUSH_MAX	((uint64) 32 << 20)
#define DIST_OUT_FLUSH_MIN	((uint64) 64 << 10)
#define DIST_MORSEL_BYTES	((uint64) SIFT_MORSEL_MAX * 8192 * sizeof(uint64) * 2)	/* what the values of one morsel add to a flat set of a participant: a flat set has room for its share and for them, whatever the batches in which the hand over runs */

static inline bool
flat_kind(const SiftAggCall *a)
{
	const SiftAggClass cls = sift_agg_col_class(&a->arg);

	return a->nxcols == 0 && (cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_BOOL);
}

bool
sift_agg_par_dist_lean(const SiftAggSpec *spec)
{
	bool		any = false;

	for (int k = 0; k < spec->nkeys; k++)
		if (sift_agg_key_generic(spec, &spec->key[k]))
			return false;
	for (int j = 0; j < spec->naggs; j++)
		if (sift_agg_kind_distinct(spec->agg[j].kind))
		{
			if (spec->agg[j].kind != SAGG_COUNT_DISTINCT || !flat_kind(&spec->agg[j]))
				return false;
			any = true;
		}
	return any && spec->nsets == 0;
}

void
sift_agg_par_check_record_size(Size rlen)
{
	if (rlen > MaxAllocSize)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("a group key or a COUNT(DISTINCT) value is over 1 GB"),
						errhint("Group by or count a shorter value.")));
}

/* ---- a participant that scans ---- */

struct SiftAggParDistOut
{
	SiftAggGroup *g;
	SiftDistCache *cache;
	SiftBytes	recs;			/* a GROUP BY: the records of its rows, as they will go to the partitions */
	SiftAggRecPut put;
	void	   *put_arg;
	uint64		flush_bytes;	/* the records it hands over at: a quarter of its share, at most DIST_OUT_FLUSH_MAX */
};

/* The routing hash of the group of a prefix (its nulls, then its key): the one the group has in its table, so that the value reaches the partition of the group's accumulators */
static uint64
prefix_hash(const AggSet *set, const uint8 *prefix, uint32 plen)
{
	const uint8 *key = prefix + sizeof(uint64);
	uint64		nulls;

	memcpy(&nulls, prefix, sizeof(nulls));
	return group_group_hash(set, key, plen - (uint32) sizeof(nulls), nulls);
}

/* the plen of the head of a group of 65535 bytes or more: the length is the uint32 after the head */
#define PLEN_BIG	UINT16_MAX

/* the bytes of a record of a value before the bytes of its group */
static inline uint32
value_head(uint32 plen)
{
	return (uint32) sizeof(SiftAggDistRec) + (plen >= PLEN_BIG ? (uint32) sizeof(uint32) : 0);
}

/* the head of the record of a value whose group has plen bytes */
static void
fill_head(uint8 *rec, uint32 rlen, uint32 slot, uint64 hash, uint64 value, uint32 plen)
{
	const SiftAggDistRec h = {.len = rlen,.plen = (uint16) Min(plen, PLEN_BIG),.flags = AGGREC_DIST_INT,.hash64 = hash,.value = (int64) value,.slot = (uint16) slot};

	memcpy(rec, &h, sizeof(h));
	if (plen >= PLEN_BIG)
		memcpy(rec + sizeof(h), &plen, sizeof(plen));
}

/* the record of a value: its head, the bytes of its group, the padding */
static void
fill_value(uint8 *rec, uint32 rlen, uint32 slot, uint64 hash, uint64 value, const uint8 *prefix, uint32 plen)
{
	const uint32 at = value_head(plen);

	fill_head(rec, rlen, slot, hash, value, plen);
	memcpy(rec + at, prefix, plen);
	memset(rec + at + plen, 0, rlen - at - plen);
}

/* A row of a GROUP BY COUNT(DISTINCT): the bytes group_dist.c builds (the length of the group's bytes, the bytes, the value as a distinct key) become a record */
static void
row_sink(void *arg, uint32 set_idx, uint32 slot, const void *bytes, uint32 len)
{
	SiftAggParDistOut *o = arg;
	const uint8 *b = bytes;
	uint32		plen;
	Size		size;
	uint32		rlen;
	int64		value;

	if (sift_dist_cache_seen(o->cache, sift_aggk_hash_bytes(bytes, len), slot, bytes, len))
		return;
	memcpy(&plen, b, sizeof(plen));
	memcpy(&value, b + len - sizeof(value), sizeof(value));
	size = MAXALIGN((Size) value_head(plen) + plen);
	sift_agg_par_check_record_size(size);
	rlen = (uint32) size;
	if (o->put != NULL && o->recs.len > 0 && (uint64) o->recs.len + rlen > o->flush_bytes)
		sift_agg_par_dist_export(o, o->put, o->put_arg);
	fill_value(sift_bytes_room(&o->recs, rlen), rlen, slot, prefix_hash(&o->g->set[set_idx], b + sizeof(plen), plen), (uint64) value, b + sizeof(plen), plen);
	o->recs.len += rlen;
	if (o->put != NULL && o->recs.len >= o->flush_bytes)
		sift_agg_par_dist_export(o, o->put, o->put_arg);
}

SiftAggParDistOut *
sift_agg_par_dist_out_new(SiftAggGroup *g, uint64 share, SiftAggRecPut put, void *put_arg)
{
	SiftAggParDistOut *o = MemoryContextAllocZero(g->cx, sizeof(SiftAggParDistOut));

	o->g = g;
	o->put = put;
	o->put_arg = put_arg;
	o->flush_bytes = Max(Min(share / 4, DIST_OUT_FLUSH_MAX), DIST_OUT_FLUSH_MIN);
	if (g->set[0].nk > 0)
	{
		o->cache = MemoryContextAllocZero(g->cx, SIFT_DIST_CACHE_SLOTS * sizeof(SiftDistCache));
		sift_bytes_init(&o->recs, g->cx);
		sift_agg_group_scan_sink(g, row_sink, o);
	}
	else
	{
		group_dist_unfuse(g);
		g->dist_budget = (uint64) g->ndist * 2 * (share + DIST_MORSEL_BYTES);
		g->budget = 2 * g->dist_budget;
	}
	return o;
}

uint64
sift_agg_par_dist_load(const SiftAggParDistOut *o)
{
	const SiftAggGroup *g = o->g;
	const AggSet *set = &g->set[0];
	uint64		bytes = 0;

	if (set->nk > 0)
		return o->recs.len;
	for (int k = 0; k < g->ndist; k++)
		bytes += set->flat != NULL && set->flat[k] != NULL ? sift_du64_bytes_after(set->flat[k], SIFT_VEC_LEN) : 0;
	return bytes;
}

static void
put_plain(void *arg, uint64 value)
{
	const struct
	{
		SiftAggRecPut put;
		void	   *arg;
		uint32		slot;
	}		   *to = arg;
	uint8		rec[sizeof(SiftAggDistRec)];

	fill_head(rec, sizeof(rec), to->slot, sift_aggk_hash1(value), value, 0);
	to->put(to->arg, rec, sizeof(rec));
}

void
sift_agg_par_dist_export(SiftAggParDistOut *o, SiftAggRecPut put, void *arg)
{
	AggSet	   *set = &o->g->set[0];

	if (set->nk > 0)
	{
		for (uint32 at = 0; at < o->recs.len; at += ((const SiftAggDistRec *) (o->recs.buf + at))->len)
			put(arg, o->recs.buf + at, ((const SiftAggDistRec *) (o->recs.buf + at))->len);
		sift_bytes_reset(&o->recs);
		return;
	}
	for (int k = 0; k < o->g->ndist; k++)
	{
		SIFT_INVARIANT(set->flat_moved == NULL || !set->flat_moved[k], "the flat set of a participant holds the values of a morsel over its share");
		if (set->flat != NULL && set->flat[k] != NULL)
		{
			const struct
			{
				SiftAggRecPut put;
				void	   *arg;
				uint32		slot;
			}			to = {put, arg, (uint32) k};

			sift_du64_each(set->flat[k], put_plain, (void *) &to);
			sift_du64_free(set->flat[k]);
			set->flat[k] = NULL;
		}
	}
}

/* ---- the owner of a partition ---- */

typedef struct DistIn
{
	uint32		n;
	uint32		off[DIST_BATCH];
	uint32		plen[DIST_BATCH];
	uint64		hash[DIST_BATCH];
	uint64		val[DIST_BATCH];
	uint32		gid[DIST_BATCH];
	SiftBytes	prefix;
} DistIn;

struct SiftAggParDist
{
	SiftAggGroup *g;
	SiftBytes	key;
	DistIn	   *in;				/* of each aggregate slot */
};

SiftAggParDist *
sift_agg_par_dist_new(SiftAggGroup *g)
{
	SiftAggParDist *d = MemoryContextAllocZero(g->cx, sizeof(SiftAggParDist));

	d->g = g;
	d->in = MemoryContextAllocZero(g->cx, Max(g->ndist, 1) * sizeof(DistIn));
	for (int k = 0; k < g->ndist; k++)
		sift_bytes_init(&d->in[k].prefix, g->cx);
	sift_bytes_init(&d->key, g->cx);
	return d;
}

/* One pair as the row of the exact generic set the serial run keeps, which the sets that outgrew their budget move to (the bytes group_dist.c builds for a row) */
static void
add_generic(SiftAggParDist *d, uint32 slot, const uint8 *prefix, uint32 plen, uint64 value)
{
	SiftAggGroup *g = d->g;
	AggSet	   *set = &g->set[0];

	sift_bytes_reset(&d->key);
	if (set->nk > 0)
	{
		sift_bytes_put(&d->key, &plen, sizeof(plen));
		sift_bytes_put(&d->key, prefix, plen);
	}
	sift_dkey_i64(&d->key, (int64) value);
	group_dist_add_dkey(g, set, slot, &d->key);
}

static void
move_value(void *arg, uint64 v)
{
	const struct
	{
		SiftAggParDist *d;
		uint32		slot;
	}		   *to = arg;

	add_generic(to->d, to->slot, NULL, 0, v);
}

static void
move_to_generic(SiftAggParDist *d, uint32 slot)
{
	AggSet	   *set = &d->g->set[0];
	const struct
	{
		SiftAggParDist *d;
		uint32		slot;
	}			to = {d, slot};

	if (set->nk == 0)
	{
		sift_du64_each(set->flat[slot], move_value, (void *) &to);
		sift_du64_free(set->flat[slot]);
		set->flat[slot] = NULL;
		set->flat_moved[slot] = true;
	}
	else
		group_dist_gflat_flush(d->g, set);
}

static bool
is_moved(const AggSet *set, uint32 slot)
{
	return set->nk == 0 ? set->flat_moved != NULL && set->flat_moved[slot] : set->dist_tier != NULL && set->dist_tier[slot] == DIST_TIER_MOVED;
}

/* the flat set of the slot, made when it is the first record of the slot */
static void
open_flat(SiftAggParDist *d, uint32 slot)
{
	SiftAggGroup *g = d->g;
	AggSet	   *set = &g->set[0];
	const uint64 budget = g->dist_budget / ((uint64) g->nsets * (uint64) g->ndist);

	if (set->nk == 0)
	{
		if (set->flat == NULL)
		{
			set->flat = MemoryContextAllocZero(g->cx, g->ndist * sizeof(SiftDistinctU64 *));
			set->flat_moved = MemoryContextAllocZero(g->cx, g->ndist * sizeof(bool));
		}
		if (set->flat[slot] == NULL)
			set->flat[slot] = sift_du64_create(g->cx, budget);
	}
	else
	{
		if (set->gflat == NULL)
		{
			set->gflat = MemoryContextAllocZero(g->cx, g->ndist * sizeof(SiftDu64G *));
			set->dist_tier = MemoryContextAllocZero(g->cx, g->ndist * sizeof(AggDistTier));
		}
		if (set->gflat[slot] == NULL)
			set->gflat[slot] = sift_du64g_create(g->cx, budget);
	}
}

/* The number of the group of a record in the table of the owner (its slot's ext_idx), made when the group is new: the table is the one the accumulators of the group merge into */
static uint32
group_gid(AggSet *set, uint64 hash, const uint8 *prefix, uint32 plen)
{
	const uint8 *key = prefix + sizeof(uint64);
	SiftInlineKey16 ik = {0};
	uint64		nulls;
	bool		found;

	memcpy(&nulls, prefix, sizeof(nulls));
	if (set->wide)
		return sift_ht_upsert_wide(&set->ht, hash, key, plen - (uint32) sizeof(nulls), nulls, &found)->ext_idx;
	if (set->packed)
		memcpy(&ik, key, sizeof(ik));
	else
	{
		memcpy(&ik.i64[0], key, sizeof(int64));
		ik.i64[1] = (int64) nulls;
	}
	return sift_ht_upsert(&set->ht, hash, &ik, &found)->ext_idx;
}

static uint32
add_flat_pairs(SiftAggParDist *d, uint32 slot, DistIn *in)
{
	AggSet	   *set = &d->g->set[0];
	uint32		done;

	if (set->nk == 0)
		return sift_du64_add(set->flat[slot], in->val, in->n);
	for (uint32 i = 0; i < in->n; i++)
		in->gid[i] = group_gid(set, in->hash[i], in->prefix.buf + in->off[i], in->plen[i]);
	done = sift_du64g_add_batch(set->gflat[slot], in->gid, in->val, in->n);
	group_spill_if_over(d->g);
	return done;
}

static void
flush_slot(SiftAggParDist *d, uint32 slot)
{
	DistIn	   *in = &d->in[slot];
	AggSet	   *set = &d->g->set[0];
	uint32		done = 0;

	if (in->n == 0)
		return;
	if (!is_moved(set, slot))
	{
		open_flat(d, slot);
		done = add_flat_pairs(d, slot, in);
		if (done < in->n)
			move_to_generic(d, slot);
	}
	for (uint32 i = done; i < in->n; i++)
		add_generic(d, slot, in->prefix.buf + in->off[i], in->plen[i], in->val[i]);
	in->n = 0;
	sift_bytes_reset(&in->prefix);
}

void
sift_agg_par_dist_add(SiftAggParDist *d, const uint8 *rec)
{
	const SiftAggDistRec *h = (const SiftAggDistRec *) rec;
	const uint32 slot = h->slot;
	DistIn	   *in = &d->in[slot];
	uint32		plen = h->plen;
	const uint8 *prefix = rec + value_head(plen);

	if (plen >= PLEN_BIG)
		memcpy(&plen, rec + sizeof(*h), sizeof(plen));
	if (in->n == DIST_BATCH || (in->n > 0 && (uint64) in->prefix.len + plen > DIST_PREFIX_MAX))
		flush_slot(d, slot);
	in->off[in->n] = in->prefix.len;
	in->plen[in->n] = plen;
	in->hash[in->n] = h->hash64;
	in->val[in->n++] = (uint64) h->value;
	sift_bytes_put(&in->prefix, prefix, plen);
}

void
sift_agg_par_dist_flush(SiftAggParDist *d)
{
	for (int k = 0; k < d->g->ndist; k++)
		flush_slot(d, (uint32) k);
}

uint64
sift_agg_par_dist_count(SiftAggParDist *d, uint32 slot)
{
	AggSet	   *set = &d->g->set[0];

	sift_agg_par_dist_flush(d);
	if (set->nk == 0 && set->flat != NULL && set->flat[slot] != NULL)
		return sift_du64_count(set->flat[slot]);
	return group_dist_count(d->g, slot);
}

void
sift_agg_par_dist_reset(SiftAggParDist *d)
{
	AggSet	   *set = &d->g->set[0];

	for (int k = 0; k < d->g->ndist; k++)
	{
		d->in[k].n = 0;
		sift_bytes_reset(&d->in[k].prefix);
		if (set->flat != NULL && set->flat[k] != NULL)
			sift_du64_free(set->flat[k]);
		if (set->gflat != NULL && set->gflat[k] != NULL)
			sift_du64g_free(set->gflat[k]);
		if (set->flat != NULL)
			set->flat[k] = NULL;
		if (set->gflat != NULL)
			set->gflat[k] = NULL;
		if (set->flat_moved != NULL)
			set->flat_moved[k] = false;
		if (set->dist_tier != NULL)
			set->dist_tier[k] = DIST_TIER_IDLE;
	}
}
