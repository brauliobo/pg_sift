#include "postgres.h"

#include "utils/hsearch.h"
#include "utils/memutils.h"

#include "table/f2/col_delta/col_delta.h"

typedef struct EpqKey
{
	uint64		tid;
	RelFileLocator locator;
	CommandId	cid;
} EpqKey;

typedef struct EpqAck
{
	EpqKey		key;
	TransactionId seen_xid;
	CommandId	seen_cid;
} EpqAck;

static HTAB *epq_acks;

static void
ack_reset(void *arg)
{
	epq_acks = NULL;
}

void
sift_epq_ack_record(const RelFileLocator *loc, uint64 tid, CommandId cid, const SiftColDeltaLast *seen)
{
	EpqKey		key = {tid, *loc, cid};
	EpqAck	   *ack;

	if (epq_acks == NULL)
	{
		HASHCTL		ctl = {.keysize = sizeof(EpqKey),.entrysize = sizeof(EpqAck),.hcxt = TopTransactionContext};
		MemoryContextCallback *cb = MemoryContextAlloc(TopTransactionContext, sizeof(*cb));

		epq_acks = hash_create("sift EPQ acknowledgements", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
		*cb = (MemoryContextCallback) {ack_reset, NULL, NULL};
		MemoryContextRegisterResetCallback(TopTransactionContext, cb);
	}
	ack = hash_search(epq_acks, &key, HASH_ENTER, NULL);
	ack->seen_xid = seen->xid;
	ack->seen_cid = seen->cid;
}

bool
sift_epq_ack_matches(const RelFileLocator *loc, uint64 tid, CommandId cid, const SiftColDeltaLast *last)
{
	EpqKey		key = {tid, *loc, cid};
	const EpqAck *ack = epq_acks != NULL ? hash_search(epq_acks, &key, HASH_FIND, NULL) : NULL;

	return ack != NULL && ack->seen_xid == last->xid && ack->seen_cid == last->cid;
}

void
sift_epq_ack_drop(const RelFileLocator *loc, uint64 tid, CommandId cid)
{
	EpqKey		key = {tid, *loc, cid};

	if (epq_acks != NULL)
		hash_search(epq_acks, &key, HASH_REMOVE, NULL);
}
