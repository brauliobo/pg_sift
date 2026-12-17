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

static int
held_order(const Held *x, const Held *y, bool match_tid)
{
	if (x->index != y->index)
		return SIFT_CMP3(x->index, y->index);
	if (x->xid != y->xid)
		return SIFT_CMP3(x->xid, y->xid);
	if (match_tid && x->tid != y->tid)
		return SIFT_CMP3(x->tid, y->tid);
	if (match_tid && (sift_kj_base_kind(x->kind) == SIFT_KJ_CHG) != (sift_kj_base_kind(y->kind) == SIFT_KJ_CHG))
		return sift_kj_base_kind(x->kind) == SIFT_KJ_CHG ? -1 : 1;
	if (match_tid && sift_kj_base_kind(x->kind) != sift_kj_base_kind(y->kind))
		return SIFT_CMP3(sift_kj_base_kind(x->kind), sift_kj_base_kind(y->kind));
	if (x->domain != y->domain)
		return SIFT_CMP3(x->domain, y->domain);
	if (x->operation != y->operation)
		return SIFT_CMP3(x->operation, y->operation);
	if (x->spec != y->spec)
		return SIFT_CMP3(x->spec, y->spec);
	if (x->kind != y->kind)
		return SIFT_CMP3(x->kind, y->kind);
	if (x->key != y->key)
		return SIFT_CMP3(x->key, y->key);
	if (x->after_key != y->after_key)
		return SIFT_CMP3(x->after_key, y->after_key);
	return SIFT_CMP3(x->edit_flags, y->edit_flags);
}

static int
held_cmp(const void *a, const void *b)
{
	return held_order(a, b, false);
}

static int
by_tid(const void *a, const void *b)
{
	return held_order(a, b, true);
}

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

static int
resolve_changes(Held *v, int n)
{
	sift_phase_visit(sift_resource_id(col_journal_update, resolve_changes_visits, count));
	int			kept = 0;

	qsort(v, n, sizeof(*v), by_tid);
	for (int i = 0; i < n; i++)
	{
		Held	   *prev = kept ? &v[kept - 1] : NULL;
		const uint32 vk = sift_kj_base_kind(v[i].kind);
		const uint32 pk = prev ? sift_kj_base_kind(prev->kind) : 0;

		if (prev && (vk == SIFT_KJ_ADD || vk == SIFT_KJ_INS || v[i].operation == SIFT_KJ_OP_INSERT) &&
			pk == SIFT_KJ_CHG && v[i].tid &&
			v[i].tid == prev->tid && v[i].index == prev->index && v[i].xid == prev->xid)
			continue;
		v[kept++] = v[i];
	}
	qsort(v, kept, sizeof(*v), held_cmp);
	n = 0;
	for (int i = 0; i < kept; i++)
	{
		Held	   *prev = n ? &v[n - 1] : NULL;

		if (prev && v[i].index == prev->index && v[i].xid == prev->xid && v[i].kind == prev->kind &&
			v[i].domain == prev->domain && v[i].operation == prev->operation && v[i].spec == prev->spec &&
			v[i].edit_flags == prev->edit_flags &&
			(v[i].domain == SIFT_KJ_DOM_UNKEYED || (v[i].key == prev->key && v[i].after_key == prev->after_key)))
		{
			prev->attrs |= v[i].attrs;
			if (v[i].domain == SIFT_KJ_DOM_UNKEYED)
			{
				prev->key += v[i].key;
				prev->after_key += v[i].after_key;
			}
		}
		else
			v[n++] = v[i];
	}
	return n;
}

static bool
already_changed(const SiftKeyJrnlPage *jp, int prior, const SiftKeyJrnlSummary *stats, const Held *rec)
{
	sift_phase_visit(sift_resource_id(col_journal_update, already_changed_visits, count));
	if (!prior || rec->domain == SIFT_KJ_DOM_UNKEYED || TransactionIdPrecedes(rec->xid, stats->min_xid) ||
		TransactionIdFollows(rec->xid, stats->max_xid))
		return false;
	if (slot_is_v2(jp))
	{
		const SiftKeyJrnlEdit *e = slot_edits_const(jp);

		for (int i = prior - 1; i >= 0; i--)
			if (e[i].xid == rec->xid && e[i].flags == rec->edit_flags && e[i].operation == rec->operation &&
				e[i].domain == rec->domain && e[i].spec == rec->spec &&
				e[i].before_key == rec->key && e[i].after_key == rec->after_key)
				return true;
		return false;
	}
	for (int i = prior - 1; i >= 0; i--)
		if (jp->rec[i].xid == rec->xid && jp->rec[i].kind == rec->kind && jp->rec[i].key == rec->key)
			return true;
	return false;
}

typedef struct XidMemo
{
	TransactionId xid[64];
	bool		aborted[64];
} XidMemo;

static bool
xid_aborted(XidMemo *m, TransactionId xid)
{
	int			s = xid % lengthof(m->xid);

	if (m->xid[s] != xid)
	{
		m->aborted[s] = !TransactionIdIsCurrentTransactionId(xid) && !TransactionIdIsInProgress(xid) && !TransactionIdDidCommit(xid);
		m->xid[s] = xid;
	}
	return m->aborted[s];
}

static void
summary_add(SiftKeyJrnlSummary *s, TransactionId xid, uint64 attrs)
{
	if (!TransactionIdIsNormal(s->min_xid) || TransactionIdPrecedes(xid, s->min_xid))
		s->min_xid = xid;
	s->max_xid = later(s->max_xid, xid);
	s->attrs |= attrs;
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
