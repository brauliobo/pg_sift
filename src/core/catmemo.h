/*
 * core/catmemo.h - per-backend catalog-memo ring keyed by catalog generation.
 *
 * A memo that names the syscaches its answer comes from (SIFT_CATMEMO_SYSCACHES) counts a generation at each callback of those caches: other backends' DDL when the backend accepts it,
 * the transaction's own at its command boundary and at the abort of a (sub)transaction. Its entries live across transactions and commands, a transaction that holds an XID included.
 * Any other memo (catalogs without a syscache, such as pg_trigger, pg_depend or pg_description) counts a generation whenever SharedInvalidMessageCounter moves or, in a transaction that
 * holds an XID, its subtransaction or command id does: its own uncommitted DDL does not bump the counter, but becomes visible only at a CommandCounterIncrement, and a rolled-back
 * subtransaction never hands its id out again. Both check the generation again after the catalog read before publishing into the ring.
 */
#ifndef SIFT_CORE_CATMEMO_H
#define SIFT_CORE_CATMEMO_H

#include "access/xact.h"
#include "storage/sinval.h"
#include "utils/inval.h"

#include "core/dispatch.h"
#include "core/ring.h"

#define SIFT_CATMEMO_SYSCACHES_MAX 4

typedef struct SiftCatMemo
{
	SiftRing	ring;
	uint64		gen;
	int			caches[SIFT_CATMEMO_SYSCACHES_MAX];
	int			ncaches;
	bool		hooked;
	uint64		seen_inval;
	TransactionId seen_xid;
	SubTransactionId seen_sub;
	CommandId	seen_cid;
} SiftCatMemo;

#define SIFT_CATMEMO_SYSCACHES(...) \
	{.caches = {__VA_ARGS__}, .ncaches = lengthof(((int[]) {__VA_ARGS__}))}

static inline void
sift_catmemo_inval(Datum arg, int cacheid pg_attribute_unused(), uint32 hashvalue pg_attribute_unused())
{
	((SiftCatMemo *) DatumGetPointer(arg))->gen++;
}

static inline void
sift_catmemo_count_state(SiftCatMemo *memo)
{
	const TransactionId xid = GetTopTransactionIdIfAny();
	const bool	own = TransactionIdIsValid(xid);
	const SubTransactionId sub = own ? GetCurrentSubTransactionId() : InvalidSubTransactionId;
	const CommandId cid = own ? GetCurrentCommandId(false) : InvalidCommandId;

	if (memo->seen_inval == SharedInvalidMessageCounter && memo->seen_xid == xid && memo->seen_sub == sub && memo->seen_cid == cid)
		return;
	memo->gen++;
	memo->seen_inval = SharedInvalidMessageCounter;
	memo->seen_xid = xid;
	memo->seen_sub = sub;
	memo->seen_cid = cid;
}

/* The generation of the catalogs the memo reads: never 0, the generation of an empty slot */
static inline uint64
sift_catmemo_gen(SiftCatMemo *memo)
{
	if (!memo->hooked)
	{
		for (int i = 0; i < memo->ncaches; i++)
			sift_syscache_register(memo->caches[i], sift_catmemo_inval, PointerGetDatum(memo));
		memo->hooked = true;
	}
	if (memo->ncaches == 0)
		sift_catmemo_count_state(memo);
	return memo->gen + 1;
}

static inline uint64
sift_catmemo_begin(SiftCatMemo *memo)
{
	if (IsTransactionState())
		AcceptInvalidationMessages();
	return sift_catmemo_gen(memo);
}

static inline bool
sift_catmemo_valid(SiftCatMemo *memo, uint64 gen)
{
	return sift_catmemo_gen(memo) == gen;
}

#define SIFT_CATMEMO_SLOT(memo, n) SIFT_RING_SLOT_NAMED((memo).ring, (n), #memo)

#endif							/* SIFT_CORE_CATMEMO_H */
