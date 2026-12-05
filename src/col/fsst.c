/*
 * col/fsst.c - the static symbol table of strings (col/fsst.h).
 *
 * The table is trained on a sample, five generations: each codes the sample with the table of the one before, counts every symbol (a byte no symbol covers counts as a symbol of its
 * own) and every pair of symbols that follow one another and are at most 8 bytes together, and keeps the 255 candidates that would save the most bytes (count times length).
 * The coding is greedy: the longest symbol that starts at the byte, else the escape and the byte. The symbols of 2 bytes or more are found by the hash of their first 2 bytes, those of
 * one byte by the byte.
 */
#include "core/host.h"

#include "col/fsst.h"
#include "core/hash.h"
#include "core/par/sbuf.h"

#define GENERATIONS		5
#define LITERAL			256		/* the id of the byte b that no symbol covers is LITERAL + b */
#define IDS				(LITERAL + 256)
#define BUCKET_BITS		9

StaticAssertDecl(SIFT_FSST_BUCKETS == 1 << BUCKET_BITS && SIFT_FSST_BUCKETS > 2 * SIFT_FSST_MAX_SYMBOLS, "a bucket of the hash is always free");

typedef struct Cand
{
	uint64		key;			/* the bytes, the first the lowest */
	uint64		gain;
	uint8		len;			/* 0: a free slot of the hash */
} Cand;

/* The 8 bytes at p as a little-endian word */
static inline uint64
load_le(const uint8 *p)
{
	uint64		w;

	memcpy(&w, p, 8);
#ifdef WORDS_BIGENDIAN
	w = __builtin_bswap64(w);
#endif
	return w;
}

static void
set_symbol(SiftFsst *t, uint32 code, const uint8 *bytes, uint32 len)
{
	memset(t->sym[code], 0, SIFT_FSST_SYMBOL_BYTES);
	memcpy(t->sym[code], bytes, len);
	t->len[code] = (uint8) len;
	t->mask[code] = len == 8 ? UINT64_MAX : (UINT64CONST(1) << (8 * len)) - 1;
}

static inline uint32
bucket_hash(uint32 prefix)
{
	return (prefix * 0x9E3779B1u) >> (32 - BUCKET_BITS);
}

static inline uint32
sym_prefix(const SiftFsst *t, uint32 code)
{
	return t->sym[code][0] | (uint32) t->sym[code][1] << 8;
}

/* The bucket of prefix: its own, else the free one it takes */
static SiftFsstBucket *
bucket_of(SiftFsst *t, uint32 prefix)
{
	uint32		h = bucket_hash(prefix);

	while (t->bucket[h].n != 0 && t->bucket[h].prefix != prefix)
		h = (h + 1) & (SIFT_FSST_BUCKETS - 1);
	t->bucket[h].prefix = (uint16) prefix;
	return &t->bucket[h];
}

/* The symbols of one byte by their byte, the others by their 2-byte prefix the longest first (the lowest code first of the same length), and the escape in place */
static void
index_table(SiftFsst *t)
{
	uint8		fill[SIFT_FSST_BUCKETS] = {0};
	uint32		at = 0;

	set_symbol(t, SIFT_FSST_ESCAPE, (const uint8 *) "", 0);
	t->len[SIFT_FSST_ESCAPE] = 1;
	memset(t->single, SIFT_FSST_ESCAPE, sizeof(t->single));
	memset(t->maxlen, 1, sizeof(t->maxlen));
	memset(t->bucket, 0, sizeof(t->bucket));
	for (uint32 c = 0; c < t->nsym; c++)
	{
		uint8		b = t->sym[c][0];

		t->maxlen[b] = Max(t->maxlen[b], t->len[c]);
		if (t->len[c] > 1)
			bucket_of(t, sym_prefix(t, c))->n++;
		else if (t->single[b] == SIFT_FSST_ESCAPE)
			t->single[b] = (uint8) c;
	}
	for (uint32 h = 0; h < SIFT_FSST_BUCKETS; at += t->bucket[h++].n)
		t->bucket[h].at = (uint8) at;
	for (uint32 c = 0; c < t->nsym; c++)
	{
		SiftFsstBucket *bk;
		uint32		i;

		if (t->len[c] == 1)
			continue;
		bk = bucket_of(t, sym_prefix(t, c));
		i = bk->at + fill[bk - t->bucket]++;
		while (i > bk->at && t->len[t->order[i - 1]] < t->len[c])
		{
			t->order[i] = t->order[i - 1];
			i--;
		}
		t->order[i] = (uint8) c;
	}
}

/* The code of the longest symbol that the n bytes w (zero past n) start with, else the escape */
static inline uint32
longest(const SiftFsst *t, uint64 w, uint32 n)
{
	uint32		prefix = (uint32) (w & 0xFFFF);

	if (n < 2)
		return t->single[w & 0xFF];
	for (uint32 h = bucket_hash(prefix); t->bucket[h].n != 0; h = (h + 1) & (SIFT_FSST_BUCKETS - 1))
	{
		const SiftFsstBucket *bk = &t->bucket[h];

		if (bk->prefix != prefix)
			continue;
		for (uint32 k = bk->at; k < (uint32) bk->at + bk->n; k++)
		{
			uint32		code = t->order[k];

			if (t->len[code] <= n && ((w ^ load_le(t->sym[code])) & t->mask[code]) == 0)
				return code;
		}
		break;
	}
	return t->single[w & 0xFF];
}

/* s, or a copy of it with 8 bytes before when it is shorter than a word: what word_at reads */
static inline const uint8 *
readable(const char *s, uint32 len, uint8 *pad)
{
	if (len >= 8)
		return (const uint8 *) s;
	if (len == 0)
		return pad + 8;
	memset(pad, 0, 8);
	memcpy(pad + 8, s, len);
	return pad + 8;
}

/* The bytes of s from i on as a word, zero past len */
static inline uint64
word_at(const uint8 *s, uint32 len, uint32 i)
{
	uint32		n = len - i;

	return n >= 8 ? load_le(s + i) : load_le(s + len - 8) >> (8 * (8 - n));
}

/* The code at s[i] written to out[o] (the escape with the byte); returns the bytes it took, *o advanced */
static inline uint32
put_code(const SiftFsst *t, const uint8 *s, uint32 len, uint32 i, uint8 *out, uint32 *o)
{
	uint32		code = longest(t, word_at(s, len, i), len - i);

	out[*o] = (uint8) code;
	out[*o + 1] = s[i];
	*o += 1 + (code == SIFT_FSST_ESCAPE);
	return t->len[code];
}

uint32
sift_fsst_encode(const SiftFsst *t, const char *str, uint32 len, uint8 *out)
{
	uint8		pad[16];
	const uint8 *s = readable(str, len, pad);
	uint32		o = 0;

	for (uint32 i = 0; i < len;)
		i += put_code(t, s, len, i, out, &o);
	return o;
}

uint32
sift_fsst_encode_safe_prefix(const SiftFsst *t, const char *prefix, uint32 plen, uint8 *out, uint32 *raw_len)
{
	uint8		pad[16];
	const uint8 *s = readable(prefix, plen, pad);
	uint32		i = 0,
				o = 0;

	while (i < plen && i + t->maxlen[s[i]] <= plen)
		i += put_code(t, s, plen, i, out, &o);
	*raw_len = i;
	return o;
}

static int
cand_by_gain(const void *a, const void *b)
{
	const Cand *x = a,
			   *y = b;

	if (x->gain != y->gain)
		return x->gain > y->gain ? -1 : 1;
	if (x->len != y->len)
		return x->len > y->len ? -1 : 1;
	return x->key > y->key ? -1 : x->key < y->key;
}

typedef struct Sample
{
	const char **p;
	uint32	   *len;
	uint32		n;
	uint64		bytes;
} Sample;

/* The strings every k-th of the n, k so that they are about SIFT_FSST_SAMPLE_BYTES */
static Sample
take_sample(const char *const *p, const uint32 *len, uint32 n)
{
	uint64		total = 0;
	uint32		stride;
	Sample		s = {sift_alloc(sizeof(char *) * (n + 1)), sift_alloc(sizeof(uint32) * (n + 1)), 0, 0};

	for (uint32 i = 0; i < n; i++)
		total += len[i];
	stride = total <= SIFT_FSST_SAMPLE_BYTES ? 1 : (uint32) Min(total / SIFT_FSST_SAMPLE_BYTES, n);
	for (uint32 i = 0; i < n && s.bytes < 2 * SIFT_FSST_SAMPLE_BYTES; i += Max(stride, 1))
	{
		s.p[s.n] = p[i];
		s.len[s.n++] = len[i];
		s.bytes += len[i];
	}
	return s;
}

/* What a generation counts: the symbols (ids) the sample used, and the gain of every candidate by its bytes, kept across the generations */
typedef struct Counts
{
	uint32		single[IDS];
	uint64		word[IDS];		/* the bytes of each id, and their length */
	uint8		len[IDS];
	Cand	   *slots;			/* the hash of the candidates, 1 << bits of them */
	uint32	   *live;			/* the slots that hold one, used of them */
	uint32		bits;
	uint32		used;
	Cand		top[SIFT_FSST_MAX_SYMBOLS];	/* a heap of the best candidates, the worst at the root */
} Counts;

static Cand *
cand_slot(const Counts *cn, uint64 key, uint32 len)
{
	uint32		mask = (1u << cn->bits) - 1,
				i = (uint32) (sift_fib64(key ^ len) >> (64 - cn->bits));

	while (cn->slots[i].len != 0 && (cn->slots[i].key != key || cn->slots[i].len != len))
		i = (i + 1) & mask;
	return &cn->slots[i];
}

/* Twice the slots, the candidates moved to them */
static void
grow_counts(Counts *cn)
{
	Cand	   *old = cn->slots;

	cn->slots = sift_alloc0(sizeof(Cand) << ++cn->bits);
	sift_free(cn->live);
	cn->live = sift_alloc(sizeof(uint32) << (cn->bits - 1));
	for (uint32 i = 0, at = 0; at < 1u << (cn->bits - 1); at++)
		if (old[at].len != 0)
		{
			Cand	   *slot = cand_slot(cn, old[at].key, old[at].len);

			*slot = old[at];
			cn->live[i++] = (uint32) (slot - cn->slots);
		}
	sift_free(old);
}

static void
add_cand(Counts *cn, uint64 key, uint32 len, uint64 gain)
{
	Cand	   *slot = cand_slot(cn, key, len);

	if (slot->len == 0)
	{
		if (2 * (cn->used + 1) > (1u << cn->bits))
		{
			grow_counts(cn);
			slot = cand_slot(cn, key, len);
		}
		*slot = (Cand) {key, 0, (uint8) len};
		cn->live[cn->used++] = (uint32) (slot - cn->slots);
	}
	slot->gain += gain;
}

/* The ids of the table t, no symbol counted yet */
static void
reset_counts(Counts *cn, const SiftFsst *t)
{
	memset(cn->single, 0, sizeof(cn->single));
	for (uint32 i = 0; i < cn->used; i++)
		cn->slots[cn->live[i]].len = 0;
	cn->used = 0;
	for (uint32 id = 0; id < IDS; id++)
	{
		cn->word[id] = id < LITERAL ? load_le(t->sym[id]) : id - LITERAL;
		cn->len[id] = id < LITERAL ? t->len[id] : 1;
	}
}

/* The coded size of the sample, and with cn the symbols and pairs it used */
static uint64
code_sample(const SiftFsst *t, const Sample *sm, Counts *cn)
{
	uint64		coded = 0;

	for (uint32 k = 0; k < sm->n; k++)
	{
		uint8		pad[16];
		uint32		n = sm->len[k],
					prev = IDS;
		const uint8 *s = readable(sm->p[k], n, pad);

		for (uint32 i = 0; i < n;)
		{
			uint32		code = longest(t, word_at(s, n, i), n - i),
						id = code == SIFT_FSST_ESCAPE ? LITERAL + s[i] : code;

			coded += 1 + (code == SIFT_FSST_ESCAPE);
			i += t->len[code];
			if (cn == NULL)
				continue;
			cn->single[id]++;
			if (prev != IDS && cn->len[prev] + cn->len[id] <= SIFT_FSST_SYMBOL_BYTES)
				add_cand(cn, cn->word[prev] | cn->word[id] << (8 * cn->len[prev]), cn->len[prev] + cn->len[id], cn->len[prev] + cn->len[id]);
			prev = id;
		}
	}
	return coded;
}

static void
heap_down(Cand *h, uint32 m, uint32 i)
{
	for (uint32 w = 2 * i + 1; w < m; i = w, w = 2 * i + 1)
	{
		Cand		tmp = h[i];

		if (w + 1 < m && cand_by_gain(&h[w + 1], &h[w]) > 0)
			w++;
		if (cand_by_gain(&h[w], &h[i]) <= 0)
			break;
		h[i] = h[w];
		h[w] = tmp;
	}
}

/* c among the best m candidates of the heap h, when better than its worst; returns the size of the heap */
static uint32
keep_best(Cand *h, uint32 m, const Cand *c)
{
	uint32		i = m;

	if (m == SIFT_FSST_MAX_SYMBOLS)
	{
		if (cand_by_gain(c, &h[0]) < 0)
		{
			h[0] = *c;
			heap_down(h, m, 0);
		}
		return m;
	}
	for (h[i] = *c; i > 0 && cand_by_gain(&h[i], &h[(i - 1) / 2]) > 0; i = (i - 1) / 2)
	{
		Cand		tmp = h[i];

		h[i] = h[(i - 1) / 2];
		h[(i - 1) / 2] = tmp;
	}
	return m + 1;
}

/* The next table: the candidates of the symbols and pairs the sample used, the same bytes merged, the 255 of most gain kept */
static void
next_table(SiftFsst *t, const Sample *sm, Counts *cn)
{
	uint32		m = 0;
	uint8		b[SIFT_FSST_SYMBOL_BYTES];

	reset_counts(cn, t);
	(void) code_sample(t, sm, cn);
	for (uint32 id = 0; id < IDS; id++)
		if (cn->single[id] > 0)
			add_cand(cn, cn->word[id], cn->len[id], (uint64) cn->single[id] * cn->len[id]);
	for (uint32 i = 0; i < cn->used; i++)
		m = keep_best(cn->top, m, &cn->slots[cn->live[i]]);
	t->nsym = m;
	for (uint32 end = m; end > 1; heap_down(cn->top, end, 0))
	{
		Cand		worst = cn->top[0];

		cn->top[0] = cn->top[--end];
		cn->top[end] = worst;
	}
	for (uint32 i = 0; i < m; i++)
	{
		for (uint32 k = 0; k < cn->top[i].len; k++)
			b[k] = (uint8) (cn->top[i].key >> (8 * k));
		set_symbol(t, i, b, cn->top[i].len);
	}
	index_table(t);
}

void
sift_fsst_train(SiftFsst *t, const char *const *p, const uint32 *len, uint32 n, uint32 *permille)
{
	Sample		sm = take_sample(p, len, n);
	Counts	   *cn = sift_alloc(sizeof(Counts));

	cn->bits = 10;
	cn->used = 0;
	cn->slots = sift_alloc0(sizeof(Cand) << cn->bits);
	cn->live = sift_alloc(sizeof(uint32) << (cn->bits - 1));
	memset(t, 0, sizeof(*t));
	index_table(t);
	for (int g = 0; g < GENERATIONS && sm.bytes > 0; g++)
		next_table(t, &sm, cn);
	if (permille != NULL)
		*permille = sm.bytes > 0 ? (uint32) (code_sample(t, &sm, NULL) * 1000 / sm.bytes) : 1000;
	sift_free(cn->slots);
	sift_free(cn->live);
	sift_free(cn);
	sift_free(sm.p);
	sift_free(sm.len);
}

void
sift_fsst_put_table(StringInfo s, const SiftFsst *t)
{
	uint32		hdr = t->nsym;
	uint32		start = s->len;

	sift_sb_append(s, (char *) &hdr, 4);
	for (uint32 c = 0; c < t->nsym; c++)
		sift_sb_char(s, (char) t->len[c]);
	for (uint32 c = 0; c < t->nsym; c++)
		sift_sb_append(s, (const char *) t->sym[c], t->len[c]);
	while ((s->len - start) % 8 != 0)
		sift_sb_char(s, '\0');
}

uint32
sift_fsst_read_table(SiftFsst *t, const uint8 *p, uint32 avail)
{
	uint32		nsym,
				at;

	if (avail < 4)
		return 0;
	memcpy(&nsym, p, 4);
	if (nsym > SIFT_FSST_MAX_SYMBOLS || avail < 4 + nsym)
		return 0;
	memset(t, 0, sizeof(*t));
	t->nsym = nsym;
	at = 4 + nsym;
	for (uint32 c = 0; c < nsym; c++)
	{
		uint32		l = p[4 + c];

		if (l < 1 || l > SIFT_FSST_SYMBOL_BYTES || avail - at < l)
			return 0;
		set_symbol(t, c, p + at, l);
		at += l;
	}
	at = (at + 7) & ~(uint32) 7;
	if (at > avail)
		return 0;
	index_table(t);
	return at;
}

/* The codes in [in, end) decoded to *outp: an escape needs its byte, which a string ends before when the pointer returned is past end */
static inline const uint8 *
decode_run(const SiftFsst *t, const uint8 *in, const uint8 *end, uint8 **outp)
{
	uint8	   *out = *outp;

	while (in < end)
	{
		uint32		code = in[0];

		if (in + 1 < end && code != SIFT_FSST_ESCAPE && in[1] != SIFT_FSST_ESCAPE)
		{
			const uint32 next = in[1];
			const uint32 first = t->len[code];

			memcpy(out, t->sym[code], SIFT_FSST_SYMBOL_BYTES);
			memcpy(out + first, t->sym[next], SIFT_FSST_SYMBOL_BYTES);
			out += first + t->len[next];
			in += 2;
			continue;
		}
		memcpy(out, t->sym[code], SIFT_FSST_SYMBOL_BYTES);
		if (code == SIFT_FSST_ESCAPE)
		{
			if (in + 1 >= end)
				return end + 1;
			out[0] |= in[1];
			in += 2;
		}
		else
			in += 1;
		out += t->len[code];
	}
	*outp = out;
	return in;
}

uint32
sift_fsst_decode(const SiftFsst *t, const uint8 *in, uint32 inlen, uint8 *out)
{
	uint8	   *o = out;

	if (decode_run(t, in, in + inlen, &o) != in + inlen)
		return UINT32_MAX;
	return (uint32) (o - out);
}

/* A string that may not fit what is left of the output: each code is checked */
static bool
decode_checked(const SiftFsst *t, const uint8 *in, const uint8 *end, uint8 *out, uint64 cap, uint8 **outp)
{
	uint8	   *o = *outp;

	while (in < end)
	{
		uint32		code = in[0],
					l = t->len[code];
		bool		esc = code == SIFT_FSST_ESCAPE;

		if ((uint64) (o - out) + l + SIFT_FSST_SLACK > cap || (esc && in + 1 >= end))
			return false;
		memcpy(o, t->sym[code], SIFT_FSST_SYMBOL_BYTES);
		o[0] |= esc ? in[1] : 0;
		o += l;
		in += 1 + esc;
	}
	*outp = o;
	return true;
}

bool
sift_fsst_decode_strs(const SiftFsst *t, const uint8 *enc, const uint32 *off, uint32 n, uint8 *out, uint64 cap, uint32 *outoff)
{
	uint8	   *o = out;

	outoff[0] = 0;
	for (uint32 i = 0; i < n; i++)
	{
		const uint8 *in = enc + off[i],
				   *end = enc + off[i + 1];

		bool		room;

		if (off[i + 1] < off[i])
			return false;
		room = (uint64) (o - out) + (uint64) 8 * (off[i + 1] - off[i]) + SIFT_FSST_SLACK <= cap;
		if (!(room ? decode_run(t, in, end, &o) == end : decode_checked(t, in, end, out, cap, &o)))
			return false;
		outoff[i + 1] = (uint32) (o - out);
	}
	return true;
}
