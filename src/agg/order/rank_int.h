/*
 * agg/order/rank_int.h - internal state and tail-sort entry points for Sift Sort (agg/order/rank.c, agg/order/rank_tail.c)
 */
#ifndef SIFT_AGG_ORDER_RANK_INT_H
#define SIFT_AGG_ORDER_RANK_INT_H

#include "postgres.h"

#include "nodes/extensible.h"
#include "utils/sortsupport.h"
#include "varatt.h"

#include "agg/order/bsort.h"

/* a key with more than this share distinct, seen at RANK_SAMPLE*2^k or EOF, is demoted to RK_RAW */
#define RANK_SAMPLE 4096
/* the Sort stays above this many keys */
#define RANK_MAX_KEYS 8
/* the rows come out in an order that is not the order in memory: the next ones are fetched ahead */
#define RANK_AHEAD 8

typedef enum RankKeyKind
{
	RK_RANKED = 0,
	RK_DIRECT_I32,
	RK_DIRECT_I64,
	RK_DIRECT_U64,
	RK_RAW
} RankKeyKind;

typedef struct RankKey
{
	AttrNumber	att;
	Oid			sortop;
	Oid			collation;
	bool		nulls_first;
	int16		typlen;
	bool		byval;
	SortSupportData ssup;
	RankKeyKind init_kind;
	RankKeyKind kind;
	MemoryContext valcxt;		/* copied non-byval distinct values for RK_RANKED */
	uint32	   *slot;			/* open addressing: id + 1 of the value, 0 free */
	uint32		mask;
	Datum	   *val;			/* by id - 1 */
	uint32	   *hash;
	uint32		nd;
	uint32		cap;
	uint32	   *ids;			/* RK_RANKED: per-row value id (then remapped to rank) */
	uint32	   *u32;			/* RK_DIRECT_I32: per-row order-preserving unsigned bits */
	uint64	   *u64;			/* RK_DIRECT_I64 / RK_DIRECT_U64: per-row order-preserving unsigned bits */
	uint64	   *nullbits;		/* RK_DIRECT_*: lazy per-row null bitmap */
	uint64		min_u;
	uint64		max_u;
	bool		has_null;
	bool		has_val;
	Size		row_bytes;
	Size		hash_bytes;
} RankKey;

typedef struct RankExec
{
	CustomScanState css;
	int			nkeys;
	RankKey    *key;
	MemoryContext pcxt;			/* what lives as long as the node */
	MemoryContext cxt;			/* the rows and their keys of one pass */
	MemoryContext tupcxt;		/* bump context holding MinimalTuples of one pass */
	MemoryContext rowcxt;		/* transient per-row / per-compare workspace */
	MinimalTuple *tup;
	uint64		nrows;
	uint64		cap;
	Size		bytes;
	Size		key_bytes;
	uint32	   *perm;
	int			prefix_keys;	/* leading non-RK_RAW keys packed in Phase 1 */
	uint64		ntie_groups;	/* tie-groups with m > 1 sorted in Phase 2 */
	bool		done;			/* the rows are sorted */
	SiftBlockSort *ts;			/* the tuplesort they went to */
	const char *why;			/* ... and why */
	bool		random;			/* backward, mark and restore: the plan needs a sort that can */
	uint64		current;
	bool		eof;
	uint64		mark;
	bool		mark_eof;
	Size		mem;
} RankExec;

typedef struct KeyPackMeta
{
	RankKeyKind kind;
	bool		has_null;
	bool		nulls_first;
	uint8		null_bits;		/* 0 or 1 */
	uint8		val_bits;		/* 0 .. 64 */
	uint32		min_r;			/* RK_RANKED offset */
	uint64		min_u;			/* RK_DIRECT_* offset */
	const uint32 *ids;
	const uint32 *u32;
	const uint64 *u64;
	const uint64 *nullbits;
} KeyPackMeta;

/* the ranks of a row packed into one 64-bit integer, the first key in the high bits */
typedef struct PackedRow
{
	uint64		key;
	uint32		row;
} PackedRow;

/* ... or two 64-bit integers when total bits exceed 64 */
typedef struct PackedRow128
{
	uint64		hi;
	uint64		lo;
	uint32		row;
} PackedRow128;

static inline Datum
rank_mask_bits(const RankKey *k, Datum d)
{
	switch (k->typlen)
	{
		case 1:
			return (Datum) (uint8) d;
		case 2:
			return (Datum) (uint16) d;
		case 4:
			return (Datum) (uint32) d;
		default:
			return d;
	}
}

static inline bool
rank_direct_isnull(const RankKey *k, uint32 row)
{
	return k->nullbits != NULL && (k->nullbits[row >> 6] & (UINT64CONST(1) << (row & 63))) != 0;
}

static inline int
rank_cmp_direct(const RankKey *k, uint32 ra, uint32 rb)
{
	const bool	na = rank_direct_isnull(k, ra),
				nb = rank_direct_isnull(k, rb);

	if (na != nb)
		return (na ^ k->nulls_first) ? 1 : -1;
	if (na)
		return 0;
	if (k->kind == RK_DIRECT_I32)
	{
		const uint32 ua = k->u32[ra],
					ub = k->u32[rb];

		return (ua > ub) - (ua < ub);
	}
	else
	{
		const uint64 ua = k->u64[ra],
					ub = k->u64[rb];

		return (ua > ub) - (ua < ub);
	}
}

static inline bool
rank_varlena_eq(Datum a, Datum b)
{
	struct varlena *pa = (struct varlena *) DatumGetPointer(a),
			   *pb = (struct varlena *) DatumGetPointer(b);
	Size		la;

	if (VARATT_IS_COMPRESSED(pa) != VARATT_IS_COMPRESSED(pb))
		return false;
	la = VARSIZE_ANY_EXHDR(pa);
	return la == VARSIZE_ANY_EXHDR(pb) && memcmp(VARDATA_ANY(pa), VARDATA_ANY(pb), la) == 0;
}

static inline uint64
rank_meta_val(const KeyPackMeta *m, uint32 r, uint64 *null_bit)
{
	if (m->kind == RK_RANKED)
	{
		*null_bit = 0;
		return (uint64) (m->ids[r] - m->min_r);
	}
	if (m->null_bits)
	{
		const bool	isnull = m->nullbits != NULL && (m->nullbits[r >> 6] & (UINT64CONST(1) << (r & 63))) != 0;

		if (isnull)
		{
			*null_bit = m->nulls_first ? 0 : 1;
			return 0;
		}
		*null_bit = m->nulls_first ? 1 : 0;
	}
	else
		*null_bit = 0;
	if (m->kind == RK_DIRECT_I32)
		return (uint64) m->u32[r] - m->min_u;
	return m->u64[r] - m->min_u;
}

extern void rank_direct_put(RankExec *ex, RankKey *k, uint64 row, Datum d, bool isnull);
#define RANK_FREE(p) do { if ((p) != NULL) { pfree(p); (p) = NULL; } } while (0)

extern void rank_free_hash(RankExec *ex, RankKey *k);
extern void rank_demote_varied(RankExec *ex);
extern PackedRow128 *rank_sort_pack128(RankExec *ex, int p, const KeyPackMeta *meta);
extern void rank_prefix_sort(RankExec *ex, int p);
extern void rank_tie_sort(RankExec *ex, int p, const PackedRow *pk, const PackedRow128 *pk128);

#endif							/* SIFT_AGG_ORDER_RANK_INT_H */
