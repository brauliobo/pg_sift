/*
 * core/catmemo.h - per-backend catalog-memo ring keyed by catalog generation.
 *
 * A sinval-keyed memo (syscache == false) calls AcceptInvalidationMessages(), reads SharedInvalidMessageCounter, refuses caching when the transaction holds an XID (its own uncommitted
 * DDL does not bump SharedInvalidMessageCounter), and verifies both the XID state and counter again after the catalog read before publishing into the ring.
 * A syscache-keyed memo (syscache == true) keys entries by local_gen, bumped immediately via sift_catmemo_inval() on syscache callbacks, so same-tx DDL invalidates it without disabling
 * caching inside transactions.
 */
#ifndef SIFT_CORE_CATMEMO_H
#define SIFT_CORE_CATMEMO_H

#include "access/xact.h"
#include "storage/sinval.h"
#include "utils/inval.h"

#include "core/ring.h"

typedef struct SiftCatMemo
{
	SiftRing	ring;
	uint64		local_gen;
	bool		syscache;
} SiftCatMemo;

typedef struct SiftCatMemoSnap
{
	uint64		gen;
	bool		keep;
} SiftCatMemoSnap;

static inline uint64
sift_catmemo_gen(const SiftCatMemo *memo)
{
	uint64		g = (memo->syscache ? memo->local_gen : SharedInvalidMessageCounter) + 1;

	return g == 0 ? 1 : g;
}

static inline void
sift_catmemo_inval(Datum arg, int cacheid pg_attribute_unused(), uint32 hashvalue pg_attribute_unused())
{
	((SiftCatMemo *) DatumGetPointer(arg))->local_gen++;
}

static inline SiftCatMemoSnap
sift_catmemo_begin(const SiftCatMemo *memo)
{
	SiftCatMemoSnap s;

	if (IsTransactionState())
		AcceptInvalidationMessages();
	s.gen = sift_catmemo_gen(memo);
	s.keep = memo->syscache || !TransactionIdIsValid(GetTopTransactionIdIfAny());
	return s;
}

static inline bool
sift_catmemo_valid(const SiftCatMemo *memo, SiftCatMemoSnap snap)
{
	if (!snap.keep)
		return false;
	if (!memo->syscache && TransactionIdIsValid(GetTopTransactionIdIfAny()))
		return false;
	return sift_catmemo_gen(memo) == snap.gen;
}

#define SIFT_CATMEMO_SLOT(memo, n) SIFT_RING_SLOT_NAMED((memo).ring, (n), #memo)

#endif							/* SIFT_CORE_CATMEMO_H */
