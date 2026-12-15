/*
 * col/skip/probe.c - what the skipping indexes of a part say of a predicate (col/skip_index.h). A predicate is made executable once for the part: the keys it names are hashed, the strings of the
 * dictionary of the part it selects are found, the windows of its pattern are hashed. A granule is then probed with the summaries its column has, the exact ones first, and one that holds no row
 * that can pass is never read. A summary says "may match" for a granule it cannot decide, and "prune" only for one that it proves holds no row: no row is lost.
 */
/* check-memory: allow-allocs every array here follows the columns, the granules or the predicates of one part, whose rows are bounded by the build buffer, not the rows of the table */
#include "postgres.h"

#include "miscadmin.h"

#include "col/f2/pred/pred.h"
#include "col/granule/filter.h"
#include "col/skip/int.h"
#include "core/cmp.h"
#include "core/page_io.h"

typedef struct EntryMeta
{
	uint32	   *off;			/* the end of the payload of each granule, from the start of the data: ngranules + 1 entries */
	uint8	   *flags;
} EntryMeta;

#define SKIP_SPAN_SLOTS 4
#define SKIP_SPAN_BYTES (4 * BLCKSZ)

typedef struct SkipSpan
{
	uint64		from, to;
	uint8	   *bytes;
} SkipSpan;

struct SiftSkipReader
{
	MemoryContext cx;			/* what the reader keeps between granules lives here, whatever context a probe runs in */
	SiftSecDirEntry sec;
	SiftSkipIndexHeader h;
	SiftSkipColDesc *desc;
	EntryMeta  *meta;
	uint8	   *buf;
	uint64		buf_cap;
	SkipSpan	span[SKIP_SPAN_SLOTS];
};

#define MAX_TRIGRAMS	32
#define BLOOM_MAX_PROBES	256	/* at a 1.2% false positive rate, 256 misses still pass about 95% of the time */

struct SiftSkipQuery
{
	const SiftColPred *p;
	bool		is_int;
	int			ent[SIFT_SKIP_NKINDS + 1];	/* the entry of each kind that can say something of the predicate, -1 for none */
	uint64 *hashes;         /* the keys of an equality or IN, hashed as the writer hashed them, ascending */
	uint32 nhashes;
	const int64 *ivals;           /* the integers of an IN or NOT IN list, ascending and distinct */
	uint32 nivals;
	uint64		tri[MAX_TRIGRAMS];
	uint32		ntri;
	const SiftDictPredCache *dict;
};

SiftSkipReader *
sift_skip_open(Relation rel, const SiftPart *part)
{
	const SiftSecDirEntry *sec = sift_part_section(part, SEC_SKIP_INDEX);
	SiftSkipReader *r;
	uint32		ng = part->hdr.ngranules;

	if (sec == NULL)
		return NULL;
	r = palloc0(sizeof(SiftSkipReader));
	r->cx = CurrentMemoryContext;
	r->sec = *sec;
	if (sec->len < sizeof(r->h))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The skipping indexes of the part are shorter than their header.");
	sift_part_read_section_bytes(rel, part, sec, 0, sizeof(r->h), &r->h);
	if (r->h.magic != SIFT_SKIP_MAGIC || r->h.version != SIFT_SKIP_VERSION || r->h.ngranules != ng ||
		sec->len < sizeof(r->h) + (uint64) r->h.nentries * sizeof(SiftSkipColDesc))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The skipping indexes of the part do not describe its granules.");
	if (r->h.nentries == 0)
	{
		pfree(r);
		return NULL;
	}
	r->desc = palloc(r->h.nentries * sizeof(SiftSkipColDesc));
	r->meta = palloc0(r->h.nentries * sizeof(EntryMeta));
	sift_part_read_section_bytes(rel, part, sec, sizeof(r->h), (uint64) r->h.nentries * sizeof(SiftSkipColDesc), r->desc);
	for (uint32 i = 0; i < r->h.nentries; i++)
	{
		const SiftSkipColDesc *d = &r->desc[i];
		uint64		hdr_end = sizeof(r->h) + (uint64) r->h.nentries * sizeof(SiftSkipColDesc);

		if (d->col >= part->hdr.ncols || d->kind < 1 || d->kind > SIFT_SKIP_NKINDS ||
			(uint64) d->meta_off < hdr_end ||
			(uint64) d->meta_off + MAXALIGN(((uint64) ng + 1) * 4 + ng) > d->data_off ||
			d->data_off > sec->len)
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "An entry of the skipping indexes of the part lies outside it.");
	}
	return r;
}

#define SKIP_CHECK_CHUNK 4096

void
sift_skip_check(Relation rel, const SiftPart *part)
{
	SiftSkipReader *r = sift_skip_open(rel, part);
	uint32		ng;
	uint64		off_bytes;
	uint32		off_buf[SKIP_CHECK_CHUNK + 1];
	uint8		fl_buf[SKIP_CHECK_CHUNK];

	if (r == NULL)
		return;
	ng = r->h.ngranules;
	off_bytes = ((uint64) ng + 1) * sizeof(uint32);
	for (uint32 e = 0; e < r->h.nentries; e++)
	{
		const SiftSkipColDesc *d = &r->desc[e];
		uint64		flags_off = (uint64) d->meta_off + off_bytes;
		uint32		last_off = 0;

		if (ng == 0)
		{
			sift_part_read_section_bytes(rel, part, &r->sec, d->meta_off, sizeof(uint32), &last_off);
			if (last_off != 0)
				SIFT_SEG_CORRUPT(rel, part->hdr.part_gen,
								 "An entry of the skipping indexes of the part has nonzero initial offset %u.", last_off);
		}
		for (uint64 at = 0; at < ng; at += SKIP_CHECK_CHUNK)
		{
			uint32		n = (uint32) Min((uint64) SKIP_CHECK_CHUNK, (uint64) ng - at);

			CHECK_FOR_INTERRUPTS();
			sift_part_read_section_bytes(rel, part, &r->sec,
										 (uint64) d->meta_off + at * sizeof(uint32),
										 ((uint64) n + 1) * sizeof(uint32), off_buf);
			sift_part_read_section_bytes(rel, part, &r->sec, flags_off + at, n, fl_buf);
			if (at == 0 && off_buf[0] != 0)
				SIFT_SEG_CORRUPT(rel, part->hdr.part_gen,
								 "An entry of the skipping indexes of the part has nonzero initial offset %u.", off_buf[0]);
			for (uint32 i = 0; i < n; i++)
			{
				uint8		fl = fl_buf[i];
				uint32		from = off_buf[i];
				uint32		to = off_buf[i + 1];

				if (fl != SIFT_SKIP_GRAN_PRESENT && fl != SIFT_SKIP_GRAN_EMPTY && fl != SIFT_SKIP_GRAN_NONE)
					SIFT_SEG_CORRUPT(rel, part->hdr.part_gen,
									 "An entry of the skipping indexes of the part has invalid flag %u at granule %u.",
									 (unsigned) fl, (uint32) (at + i));
				if (to < from)
					SIFT_SEG_CORRUPT(rel, part->hdr.part_gen,
									 "An entry of the skipping indexes of the part has descending offsets at granule %u.",
									 (uint32) (at + i));
				if (fl == SIFT_SKIP_GRAN_PRESENT && to == from)
					SIFT_SEG_CORRUPT(rel, part->hdr.part_gen,
									 "An entry of the skipping indexes of the part has an empty payload for present granule %u.",
									 (uint32) (at + i));
				if (fl != SIFT_SKIP_GRAN_PRESENT && to != from)
					SIFT_SEG_CORRUPT(rel, part->hdr.part_gen,
									 "An entry of the skipping indexes of the part has payload bytes for absent granule %u.",
									 (uint32) (at + i));
			}
			last_off = off_buf[n];
		}
		if ((uint64) d->data_off + (uint64) last_off > r->sec.len)
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen,
							 "An entry of the skipping indexes of the part extends past its section.");
	}
	pfree(r->desc);
	pfree(r->meta);
	pfree(r);
}

static int
find_entry(const SiftSkipReader *r, int col, SiftSkipKind kind)
{
	for (uint32 i = 0; i < r->h.nentries; i++)
		if (r->desc[i].col == col && r->desc[i].kind == kind)
			return (int) i;
	return -1;
}

/* The distinct hashes of the three byte windows of s that a trigram filter is asked about; windows of ASCII only when the match folds case */
static uint32
windows(const char *s, uint32 len, bool ascii_only, uint64 *out)
{
	uint32		n = 0;

	for (uint32 i = 0; i + 3 <= len && n < MAX_TRIGRAMS; i++)
	{
		uint64		h;
		bool		dup = false;

		if (ascii_only && (((uint8) s[i] | (uint8) s[i + 1] | (uint8) s[i + 2]) & 0x80))
			continue;
		h = sift_skip_hash_trigram(sift_skip_trigram(s + i));
		for (uint32 j = 0; j < n && !dup; j++)
			dup = out[j] == h;
		if (!dup)
			out[n++] = h;
	}
	return n;
}

static bool
usable(const SiftColDef *d)
{
	return sift_col_def_net_lane(d) || (d->parent < 0 && d->lane == 0 && !sift_col_def_is_wide(d) && !(d->flags & SIFT_COLD_LOSSY) && d->type != SIFT_COLT_VARLENA && d->type != SIFT_COLT_TIMETZ);
}

/* The folded windows of an ICONTAINS pattern are tested whatever the leaf; the windows of the other texts only where the bytes of the leaf decide the predicate */
static bool
trigram_applies(const SiftColDef *def, const SiftColPred *p)
{
	if (p->op == SIFT_COLOP_ICONTAINS)
		return p->nvals == 1 && !sift_f2_collation_undecided(p);
	return (p->op == SIFT_COLOP_EQ || p->op == SIFT_COLOP_PREFIX || p->op == SIFT_COLOP_CONTAINS || p->op == SIFT_COLOP_SUFFIX) && !sift_f2_undecided(def, p);
}

SiftSkipQuery *
sift_skip_query(const SiftSkipReader *r, const SiftColDef *def, const SiftColPred *p, const SiftDictPredCache *dict, SiftPredSet *ps)
{
	SiftSkipQuery *q;
	bool		any = false;
	bool		point = p->op == SIFT_COLOP_EQ || p->op == SIFT_COLOP_IN;

	if (r == NULL || !usable(def) || p->op == SIFT_COLOP_ISNULL || p->op == SIFT_COLOP_NOTNULL || p->op == SIFT_COLOP_SHAPE || p->op == SIFT_COLOP_KEY_EXISTS || p->op == SIFT_COLOP_JSON_TYPE)
		return NULL;
	q = palloc0(sizeof(SiftSkipQuery));
	q->p = p;
	for (int k = 0; k <= SIFT_SKIP_NKINDS; k++)
		q->ent[k] = -1;
	if (def->store == SIFT_COLS_INT)
	{
		if (p->op < SIFT_COLOP_EQ || p->op > SIFT_COLOP_NOTIN)
			return NULL;
		q->is_int = true;
		q->ent[SIFT_SKIP_INT_BITSET64] = find_entry(r, p->col, SIFT_SKIP_INT_BITSET64);
		q->ent[SIFT_SKIP_EXACT_SET] = find_entry(r, p->col, SIFT_SKIP_EXACT_SET);
		if ((p->op == SIFT_COLOP_IN || p->op == SIFT_COLOP_NOTIN) && (q->ent[SIFT_SKIP_INT_BITSET64] >= 0 || q->ent[SIFT_SKIP_EXACT_SET] >= 0))
		{
			q->ivals = sift_f2_pred_i64_set(ps, p, &q->nivals);
			if (!q->ivals)
				return NULL;
		}
		if (point && p->nvals <= BLOOM_MAX_PROBES)
		{
			q->ent[SIFT_SKIP_BLOOM_SB] = find_entry(r, p->col, SIFT_SKIP_BLOOM_SB);
			if (q->ent[SIFT_SKIP_BLOOM_SB] >= 0)
			{
				q->hashes = palloc(Max(p->nvals, 1) * sizeof(uint64));
				for (int j = 0; j < p->nvals; j++)
					q->hashes[q->nhashes++] = sift_skip_hash_i64(p->vals[j].v.i);
			}
		}
	}
	else if (def->store == SIFT_COLS_STR)
	{
		const SiftColValue *v = &p->vals[0];

		if (dict != NULL && (p->op <= SIFT_COLOP_NOTIN || p->op == SIFT_COLOP_IPREFIX || p->op == SIFT_COLOP_IEQ || p->op == SIFT_COLOP_IIN || (SIFT_COLOP_SCANS(p->op) && !SIFT_COLOP_IS_EXT(p->op)) || p->op == SIFT_COLOP_PREFIX) && !sift_f2_undecided(def, p))
		{
			q->ent[SIFT_SKIP_DICT_BITSET] = find_entry(r, p->col, SIFT_SKIP_DICT_BITSET);
			if (q->ent[SIFT_SKIP_DICT_BITSET] >= 0)
				q->dict = dict;
		}
		if (point && !sift_f2_undecided(def, p))
		{
			q->ent[SIFT_SKIP_EXACT_SET] = find_entry(r, p->col, SIFT_SKIP_EXACT_SET);
			if (p->nvals <= BLOOM_MAX_PROBES)
				q->ent[SIFT_SKIP_BLOOM_SB] = find_entry(r, p->col, SIFT_SKIP_BLOOM_SB);
			q->hashes = palloc(Max(p->nvals, 1) * sizeof(uint64));
			for (int j = 0; j < p->nvals; j++)
				q->hashes[q->nhashes++] = sift_skip_hash_bytes(p->vals[j].v.s, p->vals[j].len);
		}
		if (trigram_applies(def, p))
			q->ent[SIFT_SKIP_TRIGRAM_SB] = find_entry(r, p->col, SIFT_SKIP_TRIGRAM_SB);
		if (q->ent[SIFT_SKIP_TRIGRAM_SB] >= 0)
		{
			q->ntri = windows(v->v.s, v->len, p->op == SIFT_COLOP_ICONTAINS, q->tri);
			if (q->ntri == 0)
				q->ent[SIFT_SKIP_TRIGRAM_SB] = -1;
		}
	}
	if (q->nhashes > 1)
		qsort(q->hashes, q->nhashes, sizeof(uint64), sift_cmp_u64);
	for (int k = 1; k <= SIFT_SKIP_NKINDS; k++)
		any |= q->ent[k] >= 0;
	return any ? q : NULL;
}

static const EntryMeta *
load_meta(Relation rel, const SiftPart *part, SiftSkipReader *r, int e)
{
	EntryMeta  *m = &r->meta[e];
	uint32		ng = r->h.ngranules;
	uint64		at = r->desc[e].meta_off;

	if (m->off == NULL)
	{
		Size		bytes = ((Size) ng + 1) * sizeof(uint32) + ng;

		m->off = MemoryContextAlloc(r->cx, bytes);
		m->flags = (uint8 *) (m->off + ng + 1);
		sift_part_read_section_bytes(rel, part, &r->sec, at, bytes, m->off);
	}
	return m;
}

static bool
int_holds(const SiftColPred *p, int64 v)
{
	bool		in = false;

	switch (p->op)
	{
		case SIFT_COLOP_EQ:
			return v == p->vals[0].v.i;
		case SIFT_COLOP_NE:
			return v != p->vals[0].v.i;
		case SIFT_COLOP_LT:
			return v < p->vals[0].v.i;
		case SIFT_COLOP_LE:
			return v <= p->vals[0].v.i;
		case SIFT_COLOP_GT:
			return v > p->vals[0].v.i;
		case SIFT_COLOP_GE:
			return v >= p->vals[0].v.i;
		default:
			for (int j = 0; j < p->nvals && !in; j++)
				in = v == p->vals[j].v.i;
			return in == (p->op == SIFT_COLOP_IN);
	}
}

/* Whether any, and whether every one, of the values of an exact summary passes */
typedef struct Held
{
	bool		any;
	bool		all;
} Held;



static SiftSkipVerdict
verdict_of(Held h, bool no_nulls)
{
	return !h.any ? SIFT_SKIP_PRUNE : (h.all && no_nulls ? SIFT_SKIP_ALL_MATCH : SIFT_SKIP_MAY_MATCH);
}

static bool
ints_have(const SiftSkipQuery *q, int64 v)
{
	uint32 lo = 0,
		   hi = q->nivals;

	SIFT_BISECT(uint32, m, lo, hi, q->ivals[m] < v);
	return lo < q->nivals && q->ivals[lo] == v;
}

/* The bits of the 64 values base .. base + 63 that the integer predicate holds for, by arithmetic on the position of its literals and not a test of each value */
static uint64
bitset_hold(const SiftSkipQuery *q, int64 base)
{
	const SiftColPred *p = q->p;
	int64 c = p->nvals > 0 ? p->vals[0].v.i : 0;
	uint64 hit = 0;

	switch (p->op)
	{
		case SIFT_COLOP_EQ:
		case SIFT_COLOP_NE:
			hit = (uint64) c - (uint64) base < SIFT_SKIP_SPAN ? UINT64CONST(1) << ((uint64) c - (uint64) base) : 0;
			return p->op == SIFT_COLOP_EQ ? hit : ~hit;
		case SIFT_COLOP_LT:
		case SIFT_COLOP_GE:
		case SIFT_COLOP_LE:
		case SIFT_COLOP_GT:
			{
				bool incl = p->op == SIFT_COLOP_LE || p->op == SIFT_COLOP_GT;
				uint64 d = (uint64) c - (uint64) base,
					   n = c < base ? 0 : d >= SIFT_SKIP_SPAN ? SIFT_SKIP_SPAN : d + incl;

				if (c < base)
					hit = 0;
				else
					hit = n >= SIFT_SKIP_SPAN ? ~UINT64CONST(0) : (UINT64CONST(1) << n) - 1;
				return p->op == SIFT_COLOP_LT || p->op == SIFT_COLOP_LE ? hit : ~hit;
			}
		default:
			{
				uint32 lo = 0,
					   hi = q->nivals;

				SIFT_BISECT(uint32, m, lo, hi, q->ivals[m] < base);
				for (; lo < q->nivals && (uint64) q->ivals[lo] - (uint64) base < SIFT_SKIP_SPAN; lo++)
					hit |= UINT64CONST(1) << ((uint64) q->ivals[lo] - (uint64) base);
				return p->op == SIFT_COLOP_IN ? hit : ~hit;
			}
	}
}

/* Whether h is among the nd ascending hashes at sorted, which a payload holds at any alignment */
static bool
hash_in(const uint8 *sorted, uint32 nd, uint64 h)
{
	for (uint32 lo = 0, hi = nd; lo < hi;)
	{
		uint32		mid = lo + (hi - lo) / 2;
		uint64		v;

		memcpy(&v, sorted + (uint64) mid * 8, 8);
		if (v == h)
			return true;
		if (v < h)
			lo = mid + 1;
		else
			hi = mid;
	}
	return false;
}

static SiftSkipVerdict
judge(const SiftSkipQuery *q, const SiftSkipColDesc *d, const uint8 *pay, uint32 len, bool no_nulls)
{
	Held		h = {false, true};

	switch (d->kind)
	{
		case SIFT_SKIP_INT_BITSET64:
			{
				SiftSkipIntBitset64 bs;

				if (len != sizeof(bs))
					return SIFT_SKIP_MAY_MATCH;
				memcpy(&bs, pay, sizeof(bs));
				{
					uint64 hold = bitset_hold(q, bs.base);

					h.any = (bs.bits & hold) != 0;
					h.all = (bs.bits & ~hold) == 0;
				}
				return verdict_of(h, no_nulls);
			}
		case SIFT_SKIP_EXACT_SET:
			{
				uint32		nd;

				if (len < 8)
					return SIFT_SKIP_MAY_MATCH;
				memcpy(&nd, pay, 4);
				if ((uint64) len != 8 + (uint64) nd * 8)
					return SIFT_SKIP_MAY_MATCH;
				if (q->is_int)
				{
					bool set_op = q->p->op == SIFT_COLOP_IN || q->p->op == SIFT_COLOP_NOTIN;

					for (uint32 i = 0; i < nd; i++)
					{
						int64 v;
						bool yes;

						memcpy(&v, pay + 8 + (uint64) i * 8, 8);
						yes = set_op ? ints_have(q, v) == (q->p->op == SIFT_COLOP_IN) : int_holds(q->p, v);
						h.any |= yes;
						h.all &= yes;
					}
					return verdict_of(h, no_nulls);
				}
				if (q->nhashes > nd)
				{
					for (uint32 i = 0; i < nd; i++)
					{
						uint64 gh;

						memcpy(&gh, pay + 8 + (uint64) i * 8, 8);
						if (hash_in((const uint8 *) q->hashes, q->nhashes, gh))
							return SIFT_SKIP_MAY_MATCH;
					}
					return SIFT_SKIP_PRUNE;
				}
				for (uint32 j = 0; j < q->nhashes; j++)
					if (hash_in(pay + 8, nd, q->hashes[j]))
						return SIFT_SKIP_MAY_MATCH;
				return SIFT_SKIP_PRUNE;
			}
		case SIFT_SKIP_DICT_BITSET:
			{
				uint64		w,
							any = 0,
							rest = 0;

				if (len != (uint64) d->param * 8 || q->dict == NULL)
					return SIFT_SKIP_MAY_MATCH;
				for (uint32 i = 0; i < d->param; i++)
				{
					memcpy(&w, pay + (uint64) i * 8, 8);
					if (i < q->dict->nwords64)
					{
						const uint64 yes = q->dict->bits[i];
						const uint64 maybe = q->dict->maybe_bits != NULL ? q->dict->maybe_bits[i] : 0;

						any |= w & (yes | maybe);
						rest |= w & ~yes;
					}
					else
						rest |= w;
				}
				return any == 0 ? SIFT_SKIP_PRUNE : (rest == 0 && no_nulls ? SIFT_SKIP_ALL_MATCH : SIFT_SKIP_MAY_MATCH);
			}
		case SIFT_SKIP_BLOOM_SB:
		case SIFT_SKIP_TRIGRAM_SB:
			if (len == 0 || len % SIFT_SBBF_BLOCK_BYTES != 0)
				return SIFT_SKIP_MAY_MATCH;
			if (d->kind == SIFT_SKIP_BLOOM_SB)
				return sift_sbbf_probe_any(pay, len / SIFT_SBBF_BLOCK_BYTES, q->hashes, q->nhashes) ? SIFT_SKIP_MAY_MATCH : SIFT_SKIP_PRUNE;
			return sift_sbbf_probe_all(pay, len / SIFT_SBBF_BLOCK_BYTES, q->tri, q->ntri) ? SIFT_SKIP_MAY_MATCH : SIFT_SKIP_PRUNE;
		default:
			return SIFT_SKIP_MAY_MATCH;
	}
}

static const uint8 *
read_payload(Relation rel, const SiftPart *part, SiftSkipReader *r, int e, uint32 g)
{
	const EntryMeta *m = &r->meta[e];
	uint64		data = r->desc[e].data_off,
				from = data + m->off[g],
				to = data + m->off[g + 1],
				len = to - from;
	SkipSpan   *s = &r->span[e % SKIP_SPAN_SLOTS];

	if (to <= from || to > r->sec.len || !AllocSizeIsValid(len))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "A payload of the skipping indexes of the part lies outside it.");
	if (len > SKIP_SPAN_BYTES)
	{
		if (len > r->buf_cap)
		{
			r->buf = r->buf ? repalloc(r->buf, len) : MemoryContextAlloc(r->cx, len);
			r->buf_cap = len;
		}
		sift_part_read_section_bytes(rel, part, &r->sec, from, len, r->buf);
		return r->buf;
	}
	if (s->bytes == NULL)
		s->bytes = MemoryContextAlloc(r->cx, SKIP_SPAN_BYTES);
	if (from < s->from || to > s->to)
	{
		uint64		end = to;

		for (uint32 j = g + 2; j <= Min(g + 4, r->h.ngranules); j++)
		{
			uint64		next = data + m->off[j];

			if (next < end || next - from > SKIP_SPAN_BYTES || next > r->sec.len)
				break;
			end = next;
		}
		sift_part_read_section_bytes(rel, part, &r->sec, from, end - from, s->bytes);
		s->from = from;
		s->to = end;
	}
	return s->bytes + from - s->from;
}

SiftSkipVerdict
sift_skip_probe_kind(Relation rel, const SiftPart *part, SiftSkipReader *r, const SiftSkipQuery *q, uint32 g, bool no_nulls, SiftSkipKind *kind_out)
{
	SiftSkipVerdict out = SIFT_SKIP_MAY_MATCH;

	if (kind_out != NULL)
		*kind_out = 0;
	for (int k = 1; k <= SIFT_SKIP_NKINDS; k++)
	{
		int			e = q->ent[k];
		const EntryMeta *m;
		const SiftSkipColDesc *d;
		uint32		len;
		SiftSkipVerdict v;

		if (e < 0)
			continue;
		d = &r->desc[e];
		m = load_meta(rel, part, r, e);
		if (m->flags[g] == SIFT_SKIP_GRAN_EMPTY)
		{
			if (kind_out != NULL)
				*kind_out = (SiftSkipKind) d->kind;
			return SIFT_SKIP_PRUNE;
		}
		if (m->flags[g] != SIFT_SKIP_GRAN_PRESENT)
			continue;
		len = m->off[g + 1] - m->off[g];
		v = judge(q, d, read_payload(rel, part, r, e, g), len, no_nulls);
		if (v == SIFT_SKIP_PRUNE)
		{
			if (kind_out != NULL)
				*kind_out = (SiftSkipKind) d->kind;
			return v;
		}
		if (v == SIFT_SKIP_ALL_MATCH)
			out = v;
	}
	return out;
}

SiftSkipVerdict
sift_skip_probe(Relation rel, const SiftPart *part, SiftSkipReader *r, const SiftSkipQuery *q, uint32 g, bool no_nulls)
{
	return sift_skip_probe_kind(rel, part, r, q, g, no_nulls, NULL);
}
