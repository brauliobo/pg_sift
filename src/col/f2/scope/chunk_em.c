#include "postgres.h"

#include "col/f2/cube/wire.h"
#include "col/f2/scope/chunk_tree.h"
#include "core/memtrack.h"

#define EM_MEMBER_RANGE 64
#define EM_ENTRY_WINDOW (SIFT_SCOPE_CHUNK_BYTES / sizeof(SiftScopeEntityMonthEntry))

typedef struct EmPack
{
	const SiftScopeSection *raw;
	SiftScopeWrite *out;
	uint64		em_start;
	uint64		packed_start;
	uint16		tag;
	ScopeEmSpan *spans;
	uint32		n;
	Size		cap;
} EmPack;

static void
emit_span(EmPack *p, uint64 raw_off, uint32 raw_len, const SiftScopeSection *encoded, uint64 cube_base)
{
	StringInfoData packed;
	const uint64 off = p->out->len;
	const SiftScopeSection *src = encoded != NULL ? encoded : p->raw;
	const uint32 len = encoded != NULL ? (uint32) encoded->len : raw_len;
	const uint64 src_off = encoded != NULL ? 0 : p->em_start + raw_off;

	if (p->n * sizeof(*p->spans) == p->cap)
	{
		const Size cap = sift_alloc_grow(p->cap, (p->n + 1) * sizeof(*p->spans), "entity-month chunk directory");

		p->spans = p->spans != NULL ? repalloc(p->spans, cap) : palloc(cap);
		p->cap = cap;
	}
	sift_scope_pack_subs(src, src_off, len, NULL, 0, SIFT_SCOPE_BULK_LEVEL, &packed, NULL);
	p->spans[p->n++] = (ScopeEmSpan) {
		.raw_off = raw_off,.raw_len = raw_len,.blob_off = off - p->packed_start,.blob_len = packed.len,
		.encoded_len = len,.entries = encoded != NULL,.cube_base = cube_base
	};
	sift_scope_write(p->out, packed.data, packed.len);
	p->out->mark(p->out->arg, off, packed.len, p->tag);
	pfree(packed.data);
}

static void
emit_raw(EmPack *p, uint64 lo, uint64 hi)
{
	while (lo < hi)
	{
		const uint32 n = (uint32) Min(hi - lo, (uint64) (16 * SIFT_SCOPE_CHUNK_BYTES));

		emit_span(p, lo, n, NULL, 0);
		lo += n;
	}
}

static SiftScopeEntityMonthEntry
entry_at(const EmPack *p, const SiftScopeEntityMonthHeader *h, uint32 i)
{
	SiftScopeEntityMonthEntry e;

	sift_scope_bytes_read(p->raw, p->em_start + h->entries_off + (uint64) i * sizeof(e), sizeof(e), &e);
	return e;
}

static uint64
member_range(int64 member)
{
	return ((uint64) member ^ (UINT64CONST(1) << 63)) / EM_MEMBER_RANGE;
}

static void
emit_entries(EmPack *p, const SiftScopeEntityMonthHeader *h)
{
	StringInfoData encoded;

	initStringInfo(&encoded);
	for (uint32 i = 0; i < h->nentries;)
	{
		const uint32 first = i;
		SiftScopeEntityMonthEntry e = entry_at(p, h, i);
		const uint64 cube_base = e.cube_off;
		const uint64 range = member_range(e.entity_id);
		uint64		member = 0;
		int64		month = 0;
		bool		has_part = false;

		resetStringInfo(&encoded);
		do
		{
			if (e.part_slot != 0)
				has_part = true;
			if (!has_part)
			{
				const int64 month_base = (uint64) e.entity_id == member ? month : 0;

				wire_put_var(&encoded, (uint64) e.entity_id - member);
				wire_put_var(&encoded, wire_zig((int64) e.month_id - month_base));
				wire_put_var(&encoded, ((uint64) e.cube_len << 1) | e.is_excl);
				member = (uint64) e.entity_id;
				month = e.month_id;
			}
			if (++i == h->nentries)
				break;
			e = entry_at(p, h, i);
		} while (i - first < EM_ENTRY_WINDOW && member_range(e.entity_id) == range);
		/* Delta-encoded entry spans omit part_slot; keep raw ZSTD spans when part ownership is present. */
		if (has_part)
			emit_span(p, h->entries_off + (uint64) first * sizeof(e), (i - first) * sizeof(e), NULL, 0);
		else
			emit_span(p, h->entries_off + (uint64) first * sizeof(e), (i - first) * sizeof(e),
					  &(SiftScopeSection) {.p = encoded.data,.len = encoded.len}, cube_base);
	}
	pfree(encoded.data);
}

uint64
sift_scope_em_pack(const SiftScopeSection *raw, uint64 start, uint64 len, uint64 section_len, uint64 pair_data, SiftScopeWrite *out)
{
	EmPack		p = {.raw = raw,.out = out,.em_start = start,.packed_start = out->len,.tag = SEC_SCOPE_COW_EM};
	SiftScopeEntityMonthHeader h;
	uint64		cube_start = 0,
				range = 0;
	uint64		entries_end;

	sift_scope_bytes_read(raw, start + section_len - sizeof(h), sizeof(h), &h);
	for (uint32 i = 0; i < h.nentries; i++)
	{
		const SiftScopeEntityMonthEntry e = entry_at(&p, &h, i);
		const uint64 bucket = member_range(e.entity_id);

		if (i > 0 && bucket != range)
		{
			emit_raw(&p, cube_start, h.cubes_off + e.cube_off);
			cube_start = h.cubes_off + e.cube_off;
		}
		range = bucket;
	}
	emit_raw(&p, cube_start, h.fences_off);
	emit_raw(&p, h.fences_off, h.entries_off);
	emit_entries(&p, &h);
	entries_end = h.entries_off + (uint64) h.nentries * sizeof(SiftScopeEntityMonthEntry);
	if (pair_data != 0)
	{
		emit_raw(&p, entries_end, section_len);
		p.tag = SEC_SCOPE_COW_CHUNK;
		emit_raw(&p, section_len, pair_data - start);
		entries_end = pair_data - start;
	}
	emit_raw(&p, entries_end, len);
	sift_scope_write(out, p.spans, (uint64) p.n * sizeof(*p.spans));
	sift_scope_write(out, &p.n, sizeof(p.n));
	pfree(p.spans);
	return out->len - p.packed_start;
}

bool
sift_scope_em_decode(const ScopeEmSpan *s, const char *encoded, SiftScopeEntityMonthEntry *entries)
{
	WireCur		cur = {encoded, encoded + s->encoded_len};
	const uint32 n = s->raw_len / sizeof(*entries);
	uint64		member = 0,
				cube = s->cube_base;
	int64		month = 0;

	for (uint32 i = 0; i < n; i++)
	{
		const uint64 dm = wire_get_var(&cur);
		const int64 dt = wire_unzig(wire_get_var(&cur));
		const uint64 size_and_excl = wire_get_var(&cur);

		member += dm;
		if (dm != 0)
			month = 0;
		if (cur.bad || dt < PG_INT32_MIN - month || dt > PG_INT32_MAX - month ||
			(size_and_excl >> 1) > PG_UINT32_MAX || (size_and_excl >> 1) > PG_UINT64_MAX - cube)
			return false;
		month += dt;
		entries[i] = (SiftScopeEntityMonthEntry) {
			.entity_id = (int64) member,.month_id = (int32) month,.cube_len = (uint32) (size_and_excl >> 1),
			.cube_off = cube,.is_excl = size_and_excl & 1
		};
		cube += entries[i].cube_len;
	}
	return !cur.bad && cur.p == cur.end;
}
