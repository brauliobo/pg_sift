#ifndef SIFT_F2_JOURNAL_HOLD_H
#define SIFT_F2_JOURNAL_HOLD_H

typedef struct Held
{
	Oid			index;
	uint32		slot, kind;
	TransactionId xid;
	SubTransactionId subid;
	int64		key;
	int64		after_key;
	uint64		spec;
	uint16		edit_flags;
	uint8		operation;
	uint8		domain;
	uint64		tid;
	uint64		attrs;
} Held;

static struct
{
	Held	   *recs;
	int			n, cap, flushed;	/* flushed: of the flush under way, the first records written */
	bool		hooked, flushing;
} held;

static void
journal_xact(XactEvent event, void *arg)
{
	if (event == XACT_EVENT_PRE_COMMIT || event == XACT_EVENT_PRE_PREPARE)
		sift_f2_journal_flush();
	else if (event == XACT_EVENT_COMMIT || event == XACT_EVENT_PREPARE || event == XACT_EVENT_ABORT)
	{
		held.recs = NULL;
		held.n = held.cap = 0;
	}
}

/* The writes of a subtransaction that rolls back are no change: they leave with it, and those of one that commits are its parent's */
static void
journal_subxact(SubXactEvent event, SubTransactionId mysubid, SubTransactionId parentsubid, void *arg)
{
	sift_phase_visit(sift_resource_id(col_journal_update, journal_subxact_visits, count));
	int			kept = 0;

	if (event != SUBXACT_EVENT_ABORT_SUB && event != SUBXACT_EVENT_COMMIT_SUB)
		return;
	for (int i = 0; i < held.n; i++)
	{
		if (held.recs[i].subid == mysubid && event == SUBXACT_EVENT_ABORT_SUB)
			continue;
		held.recs[kept] = held.recs[i];
		held.recs[kept++].subid = held.recs[i].subid == mysubid ? parentsubid : held.recs[i].subid;
	}
	held.n = kept;
}

static void
hold(Oid index, uint32 kind, uint8 op, uint8 domain, uint16 edit_flags,
	 uint64 spec, int64 before_key, int64 after_key, uint64 tid, uint64 attrs)
{
	sift_phase_visit(sift_resource_id(col_journal_update, hold_visits, count));
	TransactionId xid = GetCurrentTransactionId();
	SubTransactionId subid = GetCurrentSubTransactionId();

	sift_xact_touch();
	if (!held.hooked)
	{
		sift_xact_callback(journal_xact, NULL);
		sift_subxact_callback(journal_subxact, NULL);
		held.hooked = true;
	}
	if (held.n == KJ_HOLD_MAX)
		sift_f2_journal_flush();
	if (held.n == held.cap)
	{
		const int cap = held.cap == 0 ? 256 : Min(held.cap * 2, KJ_HOLD_MAX);

		held.recs = held.recs == NULL ? MemoryContextAlloc(TopTransactionContext, cap * sizeof(Held)) : repalloc(held.recs, cap * sizeof(Held));
		held.cap = cap;
	}
	held.recs[held.n++] = (Held) {
		.index = index, .slot = xid % SIFT_KJ_SLOTS, .kind = kind,
		.xid = xid, .subid = subid, .key = before_key, .after_key = after_key,
		.spec = spec, .edit_flags = edit_flags, .operation = op, .domain = domain,
		.tid = tid, .attrs = attrs
	};
}

/* Drops the inserts that replace an ended version and merges repeated records */
static int
resolve_changes(Held *v, int n)
{
	sift_phase_visit(sift_resource_id(col_journal_update, resolve_changes_visits, count));
	return sift_f2rs_kj_resolve(v, n);
}

/* The records a write looked for on its page (key_journal::held) */
static void
already_changed(uint32 compared)
{
	for (uint32 i = 0; i < compared; i++)
		sift_phase_visit(sift_resource_id(col_journal_update, already_changed_visits, count));
}

#ifdef SIFT_TESTING
static uint64 journal_test_slot_probes;

PG_FUNCTION_INFO_V1(sift_test_journal_slot_probes);

Datum
sift_test_journal_slot_probes(PG_FUNCTION_ARGS)
{
	const bool	reset = PG_GETARG_BOOL(0);
	const uint64 val = journal_test_slot_probes;

	if (reset)
		journal_test_slot_probes = 0;
	PG_RETURN_INT64((int64) val);
}
#endif

#endif
