/*
 * col/f2/build/p1_summary.c - Phase 1 single-pass per-worker dictionary, HLL, and
 * sample accumulator for streaming F2 index builds.
 *
 * check-memory: allow-allocs bounded by SIFT_P1_GLOBAL_DICT_CAP and fixed reservoir sample caps
 */
#include "postgres.h"

#include <math.h>
#include "common/hashfn.h"
#include "lib/stringinfo.h"
#include "port/pg_bitutils.h"
#include "utils/memutils.h"

#include "col/f2/build/p1_int.h"
#include "core/hash.h"
#include "core/memtrack.h"

static inline uint64
xorshift64(uint64 *s)
{
	uint64		x = *s;

	if (x == 0)
		x = UINT64CONST(0x9E3779B97F4A7C15);
	x ^= x << 13;
	x ^= x >> 7;
	x ^= x << 17;
	*s = x;
	return x;
}

static inline void
hll_add(uint64 hll[64], uint64 h)
{
	uint8	   *regs = (uint8 *) hll;
	uint32		idx = (uint32) (h >> 55);
	uint8		rank = (uint8) (64 - pg_leftmost_one_pos64((h << 9) | (UINT64CONST(1) << 8)));

	if (rank > regs[idx])
		regs[idx] = rank;
}

uint64
sift_p1_hll_estimate(const uint64 hll[64])
{
	const uint8 *regs = (const uint8 *) hll;
	const double m = (double) P1_HLL_REGS;
	double		sum = 0.0;
	int			zeros = 0;
	double		e;

	for (int i = 0; i < P1_HLL_REGS; i++)
	{
		sum += ldexp(1.0, -(int) regs[i]);
		zeros += regs[i] == 0;
	}
	e = (0.7213 / (1.0 + 1.079 / m)) * m * m / sum;
	if (e <= 2.5 * m && zeros > 0)
		e = m * log(m / (double) zeros);
	return (uint64) (e + 0.5);
}

void
sift_p1_dict_set_free(SiftP1ColSummary *cs)
{
	if (cs->dict_bytes.data != NULL)
	{
		pfree(cs->dict_bytes.data);
		cs->dict_bytes.data = NULL;
		cs->dict_bytes.len = 0;
		cs->dict_bytes.maxlen = 0;
	}
	if (cs->dict_off != NULL)
	{
		pfree(cs->dict_off);
		cs->dict_off = NULL;
	}
	if (cs->dict_len != NULL)
	{
		pfree(cs->dict_len);
		cs->dict_len = NULL;
	}
	if (cs->dict_freq != NULL)
	{
		pfree(cs->dict_freq);
		cs->dict_freq = NULL;
	}
	if (cs->dict_slots != NULL)
	{
		pfree(cs->dict_slots);
		cs->dict_slots = NULL;
	}
	cs->dict_n = 0;
	cs->dict_cap = 0;
	cs->dict_slot_cap = 0;
}

static void
dict_set_rehash(SiftP1ColSummary *cs, uint32 new_slot_cap)
{
	int32	   *slots = palloc((Size) new_slot_cap * sizeof(int32));
	uint32		mask = new_slot_cap - 1;

	memset(slots, 0xFF, (Size) new_slot_cap * sizeof(int32));
	for (uint32 id = 0; id < cs->dict_n; id++)
	{
		const char *p = cs->dict_bytes.data + cs->dict_off[id];
		uint32		len = cs->dict_len[id];
		uint32		h = hash_bytes((const unsigned char *) p, (int) len);
		uint32		at = h & mask;

		while (slots[at] >= 0)
			at = (at + 1) & mask;
		slots[at] = (int32) id;
	}
	if (cs->dict_slots != NULL)
		pfree(cs->dict_slots);
	cs->dict_slots = slots;
	cs->dict_slot_cap = new_slot_cap;
}

#define P1_FAST_SLOTS 512

static inline uint32
p1_fast_str_slot(const char *s, uint32 len)
{
	uint32		h = len * UINT32_C(2654435761);

	if (len >= sizeof(uint32))
	{
		uint32		a,
					b;

		memcpy(&a, s, sizeof(uint32));
		memcpy(&b, s + len - sizeof(uint32), sizeof(uint32));
		h ^= a * UINT32_C(2246822519) ^ b * UINT32_C(3266489917);
	}
	else if (len > 0)
		h ^= ((uint32) (uint8) s[0] << 16) | ((uint32) (uint8) s[len >> 1] << 8) | (uint8) s[len - 1];
	return (h ^ (h >> 16)) & (P1_FAST_SLOTS - 1);
}

static int32
dict_set_insert_id(SiftP1ColSummary *cs, const char *s, uint32 len, uint32 hash, uint64 freq, bool *is_new)
{
	uint32		mask;
	uint32		at;

	if (is_new != NULL)
		*is_new = false;
	if (cs->dict_overflow)
		return -1;
	if (len > P1_DICT_ENTRY_MAX || (uint64) cs->dict_bytes.len + len > cs->dict_bytes_max)
	{
		cs->dict_overflow = true;
		sift_p1_dict_set_free(cs);
		return -1;
	}
	if (cs->dict_slots == NULL)
	{
		initStringInfo(&cs->dict_bytes);
		cs->dict_cap = 128;
		cs->dict_off = palloc((Size) cs->dict_cap * sizeof(uint32));
		cs->dict_len = palloc((Size) cs->dict_cap * sizeof(uint32));
		cs->dict_freq = palloc((Size) cs->dict_cap * sizeof(uint64));
		dict_set_rehash(cs, 256);
	}
	if ((uint64) (cs->dict_n + 1) * 2 > cs->dict_slot_cap)
		dict_set_rehash(cs, cs->dict_slot_cap * 2);
	mask = cs->dict_slot_cap - 1;
	at = hash & mask;
	while (cs->dict_slots[at] >= 0)
	{
		int32		id = cs->dict_slots[at];

		if (cs->dict_len[id] == len && (len == 0 || memcmp(cs->dict_bytes.data + cs->dict_off[id], s, len) == 0))
		{
			cs->dict_freq[id] += freq;
			return id;
		}
		at = (at + 1) & mask;
	}
	if (cs->dict_n >= cs->dict_max)
	{
		cs->dict_overflow = true;
		sift_p1_dict_set_free(cs);
		return -1;
	}
	if (cs->dict_n == cs->dict_cap)
	{
		cs->dict_cap = Min(cs->dict_max, cs->dict_cap * 2);
		cs->dict_off = repalloc(cs->dict_off, (Size) cs->dict_cap * sizeof(uint32));
		cs->dict_len = repalloc(cs->dict_len, (Size) cs->dict_cap * sizeof(uint32));
		cs->dict_freq = repalloc(cs->dict_freq, (Size) cs->dict_cap * sizeof(uint64));
	}
	cs->dict_off[cs->dict_n] = (uint32) cs->dict_bytes.len;
	cs->dict_len[cs->dict_n] = len;
	cs->dict_freq[cs->dict_n] = freq;
	if (len > 0)
		appendBinaryStringInfo(&cs->dict_bytes, s, (int) len);
	cs->dict_slots[at] = (int32) cs->dict_n;
	if (is_new != NULL)
		*is_new = true;
	return (int32) cs->dict_n++;
}

void
sift_p1_dict_set_insert(SiftP1ColSummary *cs, const char *s, uint32 len, uint32 hash, uint64 freq)
{
	(void) dict_set_insert_id(cs, s, len, hash, freq, NULL);
}

SiftP1WorkerSummary *
sift_p1_summary_begin(const SiftF2Rel *f, Size budget, uint64 seed)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 p1 summary");
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftP1WorkerSummary *sum = palloc0(sizeof(SiftP1WorkerSummary));
	int			nc = Max(f->ncols, 1);
	/* Global merge rejects dicts above SIFT_P1_GLOBAL_DICT_CAP / SIFT_P1_GLOBAL_BYTES_CAP; overflow early per worker. */
	uint32		dict_max = (uint32) Min((Size) SIFT_P1_GLOBAL_DICT_CAP, Max((Size) 128, budget / (128 * (Size) nc)));
	uint32		dict_bytes_max = (uint32) Min((Size) SIFT_P1_GLOBAL_BYTES_CAP, Max((Size) 8192, budget / (4 * (Size) nc)));
	uint32		str_cap = (uint32) Min((Size) SIFT_P1_STR_SAMPLES, Max((Size) 64, budget / (256 * (Size) nc)));
	uint32		f8_cap = (uint32) Min((Size) SIFT_P1_F8_SAMPLES, Max((Size) 64, budget / (128 * (Size) nc)));

	sum->cx = cx;
	sum->f = f;
	sum->budget = budget;
	sum->ncols = f->ncols;
	sum->cols = palloc0((Size) nc * sizeof(SiftP1ColSummary));
	sum->prng_state = seed ^ UINT64CONST(0x517CC1B727220A95);
	for (int c = 0; c < f->ncols; c++)
	{
		SiftP1ColSummary *cs = &sum->cols[c];
		uint8		h = f->spec.hints != NULL ? f->spec.hints[c] : SIFT_CHINT_AUTO;

		cs->kind = (uint8) f->kinds[c];
		cs->hint = (uint8) (h & ~SIFT_CHINT_ASTEXT);
		cs->astext = (h & SIFT_CHINT_ASTEXT) != 0;
		cs->group1 = f->parent != NULL && f->parent[c] >= 0 ? (uint8) (f->parent[c] + 1) : 0;
		cs->dict_max = dict_max;
		cs->dict_bytes_max = dict_bytes_max;
		if (cs->kind == SIFT_CELL_STR && cs->hint != SIFT_CHINT_AUTO)
			cs->dict_overflow = true;
		if (cs->kind == SIFT_CELL_STR && (cs->hint == SIFT_CHINT_AUTO || cs->astext))
		{
			cs->sample_cap = str_cap;
			cs->str_samp = palloc0((Size) str_cap * sizeof(char *));
			cs->str_samp_len = palloc0((Size) str_cap * sizeof(uint32));
			cs->str_samp_tag = palloc0((Size) str_cap);
		}
		else if (cs->kind == SIFT_CELL_F8)
		{
			cs->sample_cap = f8_cap;
			cs->f8_samp = palloc((Size) f8_cap * sizeof(double));
		}
	}
	if (f->spec.preagg && f->spec.preagg_decl != NULL)
	{
		sum->preagg_cap = (uint32) Min((Size) SIFT_P1_PREAGG_SAMPLES, Max((Size) 256, budget / 256));
		sum->preagg_mem_cap = Max((Size) 32 * 1024, Min((Size) 8 * 1024 * 1024, budget / 16));
		sum->preagg_rb = sift_rowbuf_new_named(&f->spec, "sift p1 preagg sample");
	}
	MemoryContextSwitchTo(old);
	return sum;
}

static void
observe_str_sample(SiftP1WorkerSummary *sum, SiftP1ColSummary *cs, const char *s, uint32 len, uint8 tag)
{
	uint32		clen = Min(len, 512);
	uint64		idx;

	if (cs->sample_cap == 0)
		return;
	cs->seen++;
	if (cs->nsamples < cs->sample_cap && cs->str_samp_bytes + clen <= SIFT_P1_STR_SAMPLE_BYTES)
	{
		uint32		pos = cs->nsamples++;

		cs->str_samp[pos] = clen > 0 ? memcpy(palloc(clen), s, clen) : NULL;
		cs->str_samp_len[pos] = clen;
		cs->str_samp_tag[pos] = tag;
		cs->str_samp_bytes += clen;
		return;
	}
	idx = xorshift64(&sum->prng_state) % cs->seen;
	if (idx < cs->nsamples)
	{
		uint32		pos = (uint32) idx;
		int64		delta = (int64) clen - (int64) cs->str_samp_len[pos];

		if ((int64) cs->str_samp_bytes + delta <= SIFT_P1_STR_SAMPLE_BYTES)
		{
			void	   *copy = clen > 0 ? memcpy(palloc(clen), s, clen) : NULL;

			if (cs->str_samp[pos] != NULL)
				pfree(cs->str_samp[pos]);
			cs->str_samp[pos] = copy;
			cs->str_samp_len[pos] = clen;
			cs->str_samp_tag[pos] = tag;
			cs->str_samp_bytes = (uint64) ((int64) cs->str_samp_bytes + delta);
		}
	}
}

static inline void
p1_int_seen_add(SiftP1ColSummary *cs, int64 v)
{
	const uint32 mask = SIFT_P1_INT_CARD_CAP * 2 - 1;
	uint32		at = (uint32) sift_fmix64((uint64) v) & mask;

	for (uint32 probe = 0; probe < SIFT_P1_INT_CARD_CAP * 2; probe++)
	{
		uint8		s = cs->int_seen_slot[at];

		if (s == 0)
			break;
		if (cs->int_seen[s - 1] == v)
			return;
		at = (at + 1) & mask;
	}
	if (cs->int_ndist >= SIFT_P1_INT_CARD_CAP)
	{
		cs->int_overflow = true;
		return;
	}
	cs->int_seen[cs->int_ndist] = v;
	cs->int_seen_slot[at] = ++cs->int_ndist;
}

static void
p1_observe_int_col(SiftP1ColSummary *cs, const int64 *iv, const bool *isnull, uint32 nv)
{
	for (uint32 i = 0; i < nv; i++)
	{
		if (isnull != NULL && isnull[i])
			continue;
		cs->non_null_count++;
		if (!cs->has_int_range)
		{
			cs->int_min = cs->int_max = iv[i];
			cs->has_int_range = true;
		}
		else
		{
			if (iv[i] < cs->int_min)
				cs->int_min = iv[i];
			if (iv[i] > cs->int_max)
				cs->int_max = iv[i];
		}
		if (!cs->int_overflow && cs->group1 == 0)
			p1_int_seen_add(cs, iv[i]);
		hll_add(cs->distinct_est_hll, sift_fmix64((uint64) iv[i]));
	}
}

void
sift_p1_summary_observe_rowbuf(SiftP1WorkerSummary *sum, const SiftRowBuf *rb)
{
	MemoryContext old;

	if (sum == NULL || rb == NULL || rb->n == 0)
		return;
	old = MemoryContextSwitchTo(sum->cx);
	sum->total_rows += (uint64) rb->n;
	for (int c = 0; c < rb->ncols; c++)
	{
		SiftP1ColSummary *cs = &sum->cols[c];
		uint32		nv = sift_rowbuf_values(rb, c);
		const bool *isnull = rb->isnull[c];
		const uint8 *tag = rb->tag != NULL ? rb->tag[c] : NULL;

		if (!cs->has_exc && tag != NULL)
		{
			for (uint32 i = 0; i < nv; i++)
				if (tag[i] != 0)
				{
					cs->has_exc = true;
					break;
				}
		}
		if (sum->f->key_leaf != NULL && sum->f->key_leaf[c] && !(cs->any_key_present && cs->any_key_absent))
		{
			for (uint32 i = 0; i < nv; i++)
			{
				const bool	kp = sift_key_row_present(isnull != NULL && isnull[i], tag != NULL ? tag[i] : 0);

				cs->any_key_present |= kp;
				cs->any_key_absent |= !kp;
				if (cs->any_key_present && cs->any_key_absent)
					break;
			}
		}
		if (cs->kind == SIFT_CELL_INT)
			p1_observe_int_col(cs, rb->i[c], isnull, nv);
		else if (cs->kind == SIFT_CELL_F8)
		{
			const double *fv = rb->f[c];
			uint32		step = Max(1, nv / 64);

			for (uint32 i = 0; i < nv; i += step)
			{
				if (isnull != NULL && isnull[i])
					continue;
				cs->non_null_count += step;
				cs->seen++;
				if (cs->nsamples < cs->sample_cap)
					cs->f8_samp[cs->nsamples++] = fv[i];
				else
				{
					uint64		j = xorshift64(&sum->prng_state) % cs->seen;

					if (j < cs->nsamples)
						cs->f8_samp[j] = fv[i];
				}
			}
		}
		else
		{
			const char *const *sv = rb->s[c];
			const uint32 *slen = rb->slen[c];
			bool		track_dict = !cs->dict_overflow && cs->hint == SIFT_CHINT_AUTO;
			uint32		step = track_dict ? 1 : Max(1, nv / 64);
			uint32		samp_mask = (cs->non_null_count > 65536 && cs->nsamples >= cs->sample_cap) ? 1023U : 15U;
			int32		fast[P1_FAST_SLOTS];
			bool		use_fast = track_dict && nv >= 32;
			int32		last_id = -1;
			uint32		last_len = 0;
			uint32		last_off = 0;
			const char *ddata = cs->dict_bytes.data;

			if (use_fast)
				memset(fast, 0xFF, sizeof(fast));
			for (uint32 i = 0; i < nv; i += step)
			{
				const char *s;
				uint32		len;

				if (isnull != NULL && isnull[i])
					continue;
				s = sv[i];
				len = slen[i];
				cs->non_null_count += step;
				cs->total_str_bytes += (uint64) len * step;
				if (track_dict)
				{
					/*
					 * L1-resident MRU + direct-mapped cache avoids hash_bytes(), HLL, and hash-table
					 * probes on low-card hits while keeping exact dict_freq and never missing a late key.
					 */
					if (last_id >= 0 && last_len == len &&
						(len == 0 || memcmp(ddata + last_off, s, len) == 0))
						cs->dict_freq[last_id]++;
					else
					{
						uint32		slot = use_fast ? p1_fast_str_slot(s, len) : 0;
						int32		fid = use_fast ? fast[slot] : -1;

						if (fid >= 0 && cs->dict_len[fid] == len &&
							(len == 0 || memcmp(ddata + cs->dict_off[fid], s, len) == 0))
						{
							cs->dict_freq[fid]++;
							last_id = fid;
							last_len = len;
							last_off = cs->dict_off[fid];
						}
						else
						{
							uint32		h = hash_bytes((const unsigned char *) s, (int) len);
							bool		is_new = false;
							int32		id = dict_set_insert_id(cs, s, len, h, 1, &is_new);

							if (is_new || cs->dict_overflow)
								hll_add(cs->distinct_est_hll, sift_fmix64(((uint64) h << 32) | len));
							if (cs->dict_overflow)
							{
								track_dict = false;
								step = Max(1, nv / 64);
							}
							else
							{
								ddata = cs->dict_bytes.data;
								last_id = id;
								last_len = len;
								last_off = cs->dict_off[id];
								if (use_fast)
									fast[slot] = id;
							}
						}
					}
				}
				else
				{
					uint32		h = hash_bytes((const unsigned char *) s, (int) len);

					hll_add(cs->distinct_est_hll, sift_fmix64(((uint64) h << 32) | len));
				}
				if (cs->sample_cap > 0 && (step > 1 || (i & samp_mask) == 0))
				{
					observe_str_sample(sum, cs, s, len, tag != NULL ? tag[i] : 0);
					if (cs->non_null_count > 65536 && cs->nsamples >= cs->sample_cap)
						samp_mask = 1023U;
				}
			}
		}
	}
	if (sum->preagg_rb != NULL && (uint32) sum->preagg_rb->n < sum->preagg_cap &&
		sum->preagg_rb->mem_bytes < sum->preagg_mem_cap)
	{
		int			step = Max(1, rb->n / 64);

		for (int r = 0; r < rb->n && (uint32) sum->preagg_rb->n < sum->preagg_cap &&
			 sum->preagg_rb->mem_bytes < sum->preagg_mem_cap; r += step)
			sift_rowbuf_copy_row(sum->preagg_rb, rb, r, FrozenTransactionId, 0, 0);
	}
	MemoryContextSwitchTo(old);
}

void
sift_p1_summary_free(SiftP1WorkerSummary *sum)
{
	Size		freed;

	if (sum == NULL)
		return;
	freed = MemoryContextMemAllocated(sum->cx, true);
	if (sum->preagg_rb != NULL)
	{
		freed += MemoryContextMemAllocated(sum->preagg_rb->cx, true);
		sift_rowbuf_free(sum->preagg_rb);
		sum->preagg_rb = NULL;
	}
	MemoryContextDelete(sum->cx);
	sift_mem_release_os(freed);
}

void
sift_p1_sb_put_u32(StringInfo s, uint32 v)
{
	appendBinaryStringInfo(s, (const char *) &v, sizeof(v));
}

void
sift_p1_sb_put_u64(StringInfo s, uint64 v)
{
	appendBinaryStringInfo(s, (const char *) &v, sizeof(v));
}

uint32
sift_p1_rd_u32(const char **p, const char *end)
{
	uint32		v;

	SIFT_INVARIANT((Size) (end - *p) >= sizeof(v), "sift: p1 summary truncated");
	memcpy(&v, *p, sizeof(v));
	*p += sizeof(v);
	return v;
}

uint64
sift_p1_rd_u64(const char **p, const char *end)
{
	uint64		v;

	SIFT_INVARIANT((Size) (end - *p) >= sizeof(v), "sift: p1 summary truncated");
	memcpy(&v, *p, sizeof(v));
	*p += sizeof(v);
	return v;
}

void
sift_p1_rd_bytes(const char **p, const char *end, void *dst, Size n)
{
	SIFT_INVARIANT((Size) (end - *p) >= n, "sift: p1 summary truncated");
	memcpy(dst, *p, n);
	*p += n;
}

void *
sift_p1_summary_serialize(const SiftP1WorkerSummary *sum, Size *out_len)
{
	StringInfoData buf;

	initStringInfo(&buf);
	sift_p1_sb_put_u32(&buf, P1_SUM_MAGIC);
	sift_p1_sb_put_u32(&buf, (uint32) sum->ncols);
	sift_p1_sb_put_u64(&buf, sum->total_rows);
	for (int c = 0; c < sum->ncols; c++)
	{
		const SiftP1ColSummary *cs = &sum->cols[c];

		appendStringInfoChar(&buf, (char) cs->kind);
		appendStringInfoChar(&buf, (char) cs->dict_overflow);
		appendStringInfoChar(&buf, (char) cs->has_exc);
		appendStringInfoChar(&buf, (char) cs->any_key_present);
		appendStringInfoChar(&buf, (char) cs->any_key_absent);
		appendStringInfoChar(&buf, (char) cs->has_int_range);
		appendStringInfoChar(&buf, (char) cs->int_overflow);
		appendStringInfoChar(&buf, (char) (cs->int_overflow ? 0 : cs->int_ndist));
		sift_p1_sb_put_u64(&buf, (uint64) cs->int_min);
		sift_p1_sb_put_u64(&buf, (uint64) cs->int_max);
		if (!cs->int_overflow && cs->int_ndist > 0)
			appendBinaryStringInfo(&buf, (const char *) cs->int_seen, (int) (cs->int_ndist * sizeof(int64)));
		sift_p1_sb_put_u64(&buf, cs->non_null_count);
		sift_p1_sb_put_u64(&buf, cs->total_str_bytes);
		appendBinaryStringInfo(&buf, (const char *) cs->distinct_est_hll, sizeof(cs->distinct_est_hll));
		sift_p1_sb_put_u32(&buf, cs->dict_overflow ? 0 : cs->dict_n);
		sift_p1_sb_put_u32(&buf, cs->dict_overflow ? 0 : (uint32) cs->dict_bytes.len);
		if (!cs->dict_overflow && cs->dict_n > 0)
		{
			appendBinaryStringInfo(&buf, (const char *) cs->dict_off, (int) (cs->dict_n * sizeof(uint32)));
			appendBinaryStringInfo(&buf, (const char *) cs->dict_len, (int) (cs->dict_n * sizeof(uint32)));
			appendBinaryStringInfo(&buf, (const char *) cs->dict_freq, (int) (cs->dict_n * sizeof(uint64)));
			if (cs->dict_bytes.len > 0)
				appendBinaryStringInfo(&buf, cs->dict_bytes.data, cs->dict_bytes.len);
		}
		sift_p1_sb_put_u32(&buf, cs->nsamples);
		if (cs->kind == SIFT_CELL_STR && cs->nsamples > 0)
		{
			for (uint32 i = 0; i < cs->nsamples; i++)
			{
				sift_p1_sb_put_u32(&buf, cs->str_samp_len[i]);
				appendStringInfoChar(&buf, (char) cs->str_samp_tag[i]);
				if (cs->str_samp_len[i] > 0)
					appendBinaryStringInfo(&buf, cs->str_samp[i], (int) cs->str_samp_len[i]);
			}
		}
		else if (cs->kind == SIFT_CELL_F8 && cs->nsamples > 0)
			appendBinaryStringInfo(&buf, (const char *) cs->f8_samp, (int) (cs->nsamples * sizeof(double)));
	}
	*out_len = (Size) buf.len;
	return buf.data;
}
