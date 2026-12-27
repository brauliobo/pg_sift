#ifndef SIFT_COL_F1_FFI_H
#define SIFT_COL_F1_FFI_H

#include "access/transam.h"
#include "core/f1/store/store.h"
#include "col/col.h"
#include "col/f1/src_exec.h"
#include "col/f1/preagg/preagg.h"
#include "col/am.h"
#include "nodes/bitmapset.h"
#include "col/f1/seg/seg.h"

/*
 * Every transaction that inserted an entry committed before the xid next, but those the bits of open name: bit i is the transaction i steps before base, which had
 * not finished when the stamp was made. A stamp with no bit set is SIFT_SEG_XSTAMP of the directory entry (reserved = next), the one a read may take for every inserter
 * committed and finished once its snapshot's xmin is not below next. One with bits set is SIFT_SEG_XPENDING (reserved = next, pad = base, sum_dl = open), which no read uses:
 * sift_xstamp_settle drops the bits of the transactions that committed, so that the stamp is a plain one when they all did, and none when one did not.
 */
typedef struct SiftXStamp
{
	TransactionId next;			/* InvalidTransactionId: the segment does not say */
	TransactionId base;
	uint64		open;
} SiftXStamp;

/* The xid before which every transaction that inserted an entry of the segment committed; false when the segment does not say, or has transactions still to commit */
static inline bool
sift_seg_xstamp(const SiftSegEntry *e, TransactionId *xid)
{
	if (!(e->flags & SIFT_SEG_XSTAMP))
		return false;
	*xid = e->reserved;
	return true;
}

/* The pad word is a scope segment's ordinal: a segment of a scope never waits for a transaction (nothing stamps it) */
static inline void
sift_seg_set_xstamp(SiftSegEntry *e, SiftXStamp s)
{
	if (e->flags & SIFT_SEG_XPENDING)
		e->pad = 0;
	if (e->flags & (SIFT_SEG_XSTAMP | SIFT_SEG_XPENDING))
		e->reserved = e->sum_dl = 0;
	e->flags &= ~(SIFT_SEG_XSTAMP | SIFT_SEG_XPENDING);
	if (!TransactionIdIsNormal(s.next))
		return;
	e->reserved = s.next;
	if (s.open == 0)
		e->flags |= SIFT_SEG_XSTAMP;
	else
	{
		Assert(!(e->flags & SIFT_SEG_SCOPE));
		e->flags |= SIFT_SEG_XPENDING;
		e->pad = s.base;
		e->sum_dl = s.open;
	}
}

/* The stamp of rows whose latest inserter is top and of which the transactions xid[n] had not finished (none when top is invalid, or they are more than SIFT_XSTAMP_OPEN_MAX xids apart); no commit log is asked */
extern SiftXStamp sift_xstamp_pack(TransactionId top, const TransactionId *xid, int n);

/* The stamp of the rows of both: false when either has none */
extern bool sift_xstamp_union(SiftXStamp *a, const SiftXStamp *b);

/* The most predicates the zone tests of one begin hold (two for each entry that is no junction) */
#define SIFT_SRCZONE_MAX	(2 * SIFT_COLSRC_MAX_LEAVES)

/* What a source keeps between the begins of one scan: the zone trees and the tests of the last entries */
typedef struct SiftSrcZoneTests
{
	const SiftSrcPrune *zfor;	/* the prune entries of the last begin, and the zone trees made of those that are junctions */
	SiftColPrune *zone;
	int			nzone;
	SiftColPred *zpred;			/* the zone tests of the other entries, kept while the entries are the same */
	int			nzpred;
	const int64 *zvals[SIFT_SRCZONE_MAX];	/* the set of values zpred[i] was made from: the same array is the same values (the entries are made once), so a begin does not compare them */
} SiftSrcZoneTests;

/* The value every row of a source holds on a leaf it lacks, in the leaf's vector type: what the catalog gives rows written before ADD COLUMN; unknown: a declared JSONB path absent from older segments (cannot be pruned as a constant) */
typedef struct SiftSrcConst
{
	bool		unknown;
	bool		isnull;
	int64		v;
} SiftSrcConst;

/*
 * The predicates of the entries that are no junction into out (SIFT_SRCZONE_MAX at most), and z->zone / z->nzone the trees of the junctions, for
 * sift_col_begin_zones. col: the leaf of the source that holds leaf i of the entries (NULL: the same numbers); absent[i]: the value of leaf i in a source
 * that lacks it (col[i] < 0), which decides the entries on it: a source none of whose rows pass an entry keeps no unit.
 */
extern int	sift_srczone_preds(SiftSrcZoneTests *z, MemoryContext cxt, const int *col, const SiftSrcConst *absent, const SiftSrcPrune *prune, int nprune,
							   SiftColPred *out);

/* spec->ktn and ktm: the leaves of spec->set that get a table when option key_table is on, and the measures of each (the writer picks the same) */
extern void sift_ktab_spec(const SiftColSchema *s, SiftCPaggSpec *spec);

#define SIFT_CSET_EXACT			1		/* the sorted distinct keys, as offsets from the smallest in 1, 2, 4 or 8 bytes each */
#define SIFT_CSET_BLOOM			2		/* a bloom filter of the keys */
#define SIFT_CSET_LIMIT			32		/* up to this many distinct keys a unit keeps them exactly in a summary, a bloom filter beyond (a key list has no such limit: it takes the bytes of the unit's share) */
#define SIFT_CSET_LIMIT_MAX		1024	/* a stored exact summary has at most this many keys */
#define SIFT_CSET_PRES_PCT		3		/* the key lists and bitmaps of all the leaves of a unit take at most this share of its bytes together */

typedef struct SiftCSet
{
	uint8		kind;
	uint8		aux;			/* EXACT: bytes of a key offset; BLOOM: probes */
	uint32		n;				/* distinct keys */
	int64		base;			/* EXACT, RUNS: the smallest key; PRES: the key of bit 0 (a multiple of 64) */
	uint64		nbits;			/* BLOOM, PRES: bits */
	const uint8 *data;			/* PRES: little endian words, not aligned */
	uint32		dlen;			/* RUNS: bytes of data */
} SiftCSet;

/*
 * Appends the summary of the nd keys (ascending, distinct) to out and returns true, or appends nothing and returns false when it would tell
 * no more than the zone: fewer than two keys, or every integer between the smallest and the largest.
 */
/* a bloom filter of the keys of a unit in at most max_bytes: up to SIFT_CSET_BLOOM_BITS bits for each key, the probes that fit; false when a key would get fewer than SIFT_CSET_BLOOM_MIN_BITS */
extern bool sift_cset_build(const int64 *keys, uint32 nd, uint32 limit, StringInfo out);

/*
 * Appends the presence of the non-NULL, non-overflow keys of the leaf's column to out, as the smaller of a bitmap and a list of offsets, and returns
 * true, or appends nothing and returns false when there is none or it would take more than max_bytes. A unit whose keys are too many for the list
 * and span too wide a range for the bitmap costs a pass for its smallest and largest key and a hash set that gives up at the most the list holds.
 */
extern bool sift_cset_build_pres(const SiftCPaggCol *c, Size max_bytes, StringInfo out);

/* Parses a stored summary; false when it is malformed (kind, flag bits, count, length, order, filter fill, bitmap ends and population) */
extern bool sift_cset_open(const uint8 *blob, uint32 len, SiftCSet *s);

/* Is the stored blob what the writer makes from keys (the verifier): an exact one holds exactly them, a filter has their bits and no others */
extern bool sift_cset_matches(const SiftCSet *s, const int64 *keys, uint32 nd);

extern int sift_f1_max_leaves(void);
extern void sift_f1_init_rel(Relation index, SiftColRel *r, const SiftColDef *defs, char **names);
extern bool sift_f1_stored_layout(Relation index, uint32 *hash, uint32 *flags);
extern bool sift_f1_rekey_layout(Relation index, const SiftColSchema *schema, uint32 hash, int attno, const char *from, const char *to);
extern void sift_f1_alter_check(Relation index, Datum before);
extern int sift_f1_derived_leaves(Relation index, SiftColRel *r, SiftColDef *defs, int n, int max);
extern void sift_f1_check_build_features(Relation heap, Relation index);

extern int	sift_col_unit_net_rows(const SiftColUnit *unit);

/* A range of the keys of a leaf: [lo, hi] of an integer leaf, or for a text leaf the strings from slo to shi (NULL: no bound; excl: the bound itself is out) under the collation collid */
typedef struct SiftColRange
{
	bool		str;
	int64		lo;
	int64		hi;
	const char *slo;
	const char *shi;
	uint32		slolen;
	uint32		shilen;
	bool		slo_excl;
	bool		shi_excl;
	Oid			collid;
} SiftColRange;

/* Per leaf of the index definition: the dims and measures a default or configured spec asks for (planner side, docs/COL-PREAGG.md section 3) */
struct RelationData;
extern void sift_col_pagg_spec(struct RelationData *index, SiftCPaggSpec *spec);

#endif
