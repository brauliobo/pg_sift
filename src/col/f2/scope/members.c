#include "postgres.h"
#include "core/bounds.h"

#include "fmgr.h"
#include "miscadmin.h"

#include "col/f2/scope/int.h"
#include "col/f2/scope/mem.h"
#include "col/f2/scope/members.h"
#include "core/cmp.h"

#ifdef SIFT_TESTING
static uint64 member_probes;

PG_FUNCTION_INFO_V1(sift_test_scope_member_probes);

Datum
sift_test_scope_member_probes(PG_FUNCTION_ARGS)
{
	const uint64 probes = member_probes;

	if (PG_GETARG_BOOL(0))
		member_probes = 0;
	PG_RETURN_INT64(probes);
}
#endif

static inline int64
member_key_at(const SiftF2MemberRead *r, uint32 i)
{
#ifdef SIFT_TESTING
	member_probes++;
#endif
	return r->keys[i];
}

const int64 *
sift_f2s_selected_key(const SiftF2MemberRead *r, int64 key)
{
	uint32		lo = 0, hi = r->nkeys - 1;
	const uint64 first = (uint64) member_key_at(r, 0);
	const uint64 offset = (uint64) key - first;

	if ((uint64) member_key_at(r, hi) - first == hi)
		return offset <= hi ? &r->keys[offset] : NULL;
	SIFT_BISECT(uint32, i, lo, hi, member_key_at(r, i) < key);
	return member_key_at(r, lo) == key ? &r->keys[lo] : NULL;
}

/* Each sorted member leaves one weighted entry, or one entry per requested group. */
bool
sift_f2s_member_add(SiftF2MemberRead *r, int64 member, const int64 *key)
{
	if (r->last.weight > 0 && r->last.id == member)
	{
		if (r->key == *key)
			return true;
		if (!r->by_key)
		{
			r->last.weight++;
			r->key = *key;
			return true;
		}
	}
	if (++r->total > r->limit)
		return false;
	if (r->last.weight > 0)
		sift_spool_write(r->rows, &r->last, sizeof(r->last));
	r->last = (SiftF2MemberRow) {member, r->by_key ? key - r->keys : 0, 1};
	r->out[r->last.group].n++;
	r->key = *key;
	return true;
}

static void
member_finish(SiftF2MemberRead *r, Oid type, uint32 groups)
{
	sift_phase_visit(sift_resource_id(scope_members_sort, member_finish_visits, count));
	const bool	weighted = !r->by_key && r->nkeys > 1;
	const Size	bytes = (Size) r->total * (sizeof(Datum) + (weighted ? sizeof(uint32) : 0));

	if (r->total == 0)
		return;
	if (r->total <= r->limit)
		sift_spool_write(r->rows, &r->last, sizeof(r->last));
	if (r->total > r->limit || bytes > MaxAllocSize || sift_mem_would_exceed(&r->mem, bytes))
	{
		memset(r->out, 0, groups * sizeof(*r->out));
		r->out->n = r->total;
		return;
	}
	for (uint32 i = 0; i < groups; i++)
	{
		SiftScopeMembers *m = &r->out[i];

		if (m->n > 0)
		{
			m->member = palloc(m->n * sizeof(Datum));
			if (weighted)
				m->nkeys = palloc(m->n * sizeof(uint32));
			m->n = 0;
		}
	}
	sift_spool_rewind(r->rows);
	for (uint32 i = 0; i < r->total; i++)
	{
		SiftF2MemberRow row;
		SiftScopeMembers *m;

		CHECK_FOR_INTERRUPTS();
		sift_spool_read(r->rows, &row, sizeof(row));
		m = &r->out[row.group];
		m->member[m->n] = sift_scope_key_datum(type, r->map, row.id);
		if (weighted)
			m->nkeys[m->n] = row.weight;
		m->n++;
	}
}

void
sift_f2s_key_members(Relation heap, Relation index, Relation summary, int ord, Snapshot snap, SiftKeyMap *km, const int64 *keys, uint32 nkeys, Oid member_type, bool by_key, SiftScopeMembers *out)
{
	SiftF2ScopeCfg sc;
	SiftF2Store *store = sift_f2_store_open(index);
	const Relation owner = summary != NULL ? summary : index;
	const SiftScopeStorage storage = {.base = index,.summaries = owner};
	SiftF2MemberRead r = {.out = out,.keys = keys,.nkeys = nkeys,.by_key = by_key};
	MemoryContext cx = sift_mem_allocset_exact_create(CurrentMemoryContext, "sift scope members");
	MemoryContext old = MemoryContextSwitchTo(cx);
	const uint32 groups = by_key ? nkeys : 1;
	const Size	budget = sift_mem_budget_bytes(SIFT_BUDGET_WORK_MEM, 1, 1);
	const Size	share = Max(budget / 4, (Size) SIFT_MEM_GEN_BLOCK);

	memset(out, 0, groups * sizeof(*out));
	sift_mem_init_sub(&r.mem, "agg_scope_dedup", cx, false, share);
	r.limit = Min(share / (sizeof(Datum) + sizeof(uint32)), UINT32_MAX - 1);
	r.rows = sift_spool_budget(share / 16);
	sift_f2s_storage_cfg(&storage, store, ord, &sc);
	r.map = sift_f2s_mem_map(sift_f2s_mem_open(heap, owner, store, &sc, false));
	if (nkeys > 0)
	{
		MemoryContext scratch = sift_mem_allocset_exact_create(cx, "sift member cursor");

		MemoryContextSwitchTo(scratch);
		sift_f2s_read_members(&r, heap, owner, sc.spec, snap, km);
		MemoryContextSwitchTo(cx);
		MemoryContextDelete(scratch);
	}
	member_finish(&r, member_type, groups);
	(void) sift_mem_used(&r.mem);
	sift_spool_close(r.rows);
	sift_mem_end(&r.mem);
	MemoryContextSwitchTo(old);
}
