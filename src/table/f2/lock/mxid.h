/*
 * table/f2/lock/mxid.h - the holders of a row of tier 1 (f2_rowlock.h): the ones the entry has room for, and, past them, the members of a MultiXactId. The members of a MultiXactId never change, so a
 * caller reads them, or makes the MultiXactId that adds a holder, with no stripe lock held: the multixact SLRU does I/O and writes WAL, and a stripe holds a 256th of the rows of every table.
 *
 * Whether a holder or an updater still runs, and whether it committed, is asked with no stripe lock held either (SiftXidAsk): the process array, pg_subtrans and pg_xact may read from disk. A try under
 * the lock reads the answers, and a transaction it has none for runs: the try waits for it or keeps its entry, never more, and asks the question for the next try. A transaction that ended does not run
 * again, so an answer is only ever late in that same way.
 */
#ifndef SIFT_TABLE_F2_LOCK_MXID_H
#define SIFT_TABLE_F2_LOCK_MXID_H

#include "postgres.h"

#include "access/multixact.h"
#include "access/tableam.h"
#include "utils/rel.h"

#include "table/f2/lock/rowlock.h"

/* LockTupleMode of a holder of an entry: two bits of holder_modes (f2_rowlock.h) */
static inline LockTupleMode
sift_hold_mode(const SiftRowLockEntry *e, int i)
{
	return (LockTupleMode) ((e->holder_modes >> (2 * i)) & 3);
}

static inline void
sift_hold_set_mode(SiftRowLockEntry *e, int i, LockTupleMode m)
{
	e->holder_modes = (e->holder_modes & ~(UINT32_C(3) << (2 * i))) | ((uint32) m << (2 * i));
}

static inline void
sift_hold_drop(SiftRowLockEntry *e, int i)
{
	e->holders[i] = e->holders[--e->nholders];
	sift_hold_set_mode(e, i, sift_hold_mode(e, e->nholders));
}

typedef struct SiftMxMembers
{
	MultiXactId mx;				/* InvalidMultiXactId: nothing read */
	MultiXactMember *members;
	bool	   *running;		/* each member ran when the members were read */
	int			n;
} SiftMxMembers;

/* The first running member of another transaction whose mode is in the set of modes (1 << LockTupleMode) that conflict with the request, or InvalidTransactionId */

/* The MultiXactId of base with xid added in the mode; without a base, of first and xid. Makes the multixact: not under a stripe lock */

/* The MultiXactId of the members of s with the member of xid gone, or kept in keep_mode (-1: none): s->mx itself where xid holds nothing above keep_mode. Makes the multixact: not under a stripe lock */
extern MultiXactId sift_mx_lowered(const SiftMxMembers *s, TransactionId xid, int keep_mode);

#define SIFT_ASK_MAX	32
#define SIFT_ASK_ROUNDS	4		/* the tries of one request that wait for their questions to be answered; the ones after go on with what they know */

typedef struct SiftXidAsk
{
	Relation	rel;			/* the horizon of its snapshots */
	int			n;
	int			nq;
	int			rounds;
	TransactionId xid[SIFT_ASK_MAX];
	uint8		state[SIFT_ASK_MAX];	/* running, committed or aborted (mxid.c) */
	TransactionId q[SIFT_ASK_MAX];
	FullTransactionId gone_q;	/* asked: whether every snapshot sees this transaction as ended */
	FullTransactionId gone_fxid;	/* answered for gone_fxid: gone */
	bool		gone;
} SiftXidAsk;

/*
 * What an acquire learns of the MultiXactId of an entry, and makes for a new holder, with no stripe lock held, and what it asks to be done outside the lock before it tries again. The holders past the
 * room of an entry grow its MultiXactId one at a time, under the grow lock of the stripe: a holder that made one from a base another had replaced would make it again, and so would every holder after it.
 */
typedef struct SiftHoldOutside
{
	SiftXidAsk	ask;
	SiftMxMembers seen;			/* the members of the MultiXactId the entry names */
	MultiXactId grown;			/* a MultiXactId that adds the holder to grown_from (or to grown_first alone where there is none) */
	MultiXactId grown_from;
	TransactionId grown_first;
	MultiXactId read;			/* asked: read the members of this one */
	bool		grow;			/* asked: make the MultiXactId for the holder, from base (or first) */
	bool		answer;			/* asked: answer the questions of ask */
	MultiXactId base;
	TransactionId first;
	LockTupleMode first_mode;
	LWLock	   *grow_lock;		/* the grow lock of the stripe, held from the first ask to grow to the end of the request */
} SiftHoldOutside;

static inline bool
sift_hold_asks(const SiftHoldOutside *o)
{
	return MultiXactIdIsValid(o->read) || o->grow || o->answer;
}

#endif
