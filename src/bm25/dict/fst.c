/*
 * bm25/dict/fst.c - streaming minimal acyclic FST builder (Daciuk's algorithm with bounded
 * suffix-dedup registry), reader, lookup, and prefix/Levenshtein automaton intersection.
 */
#include "bm25/dict/fst_int.h"
#include "core/alloc_simd.h"
#include "core/damage.h"

#define FST_REG_BITS		11
#define FST_REG_SIZE		(1u << FST_REG_BITS)
#define FST_REG_MASK		(FST_REG_SIZE - 1u)
#define FST_REG_BUF_INIT	((uint32) (8 * 1024))
#define FST_REG_BUF_MAX		((uint32) (64 * 1024))
#define FST_MAX_DEPTH		(SIFT_MAX_TERM_BYTES + 1)

/* ---- Builder ---- */

typedef struct FstBuildArc
{
	uint8		label;
	uint64		target;
	uint64		out;
} FstBuildArc;

typedef struct FstBuildNode
{
	bool		is_final;
	uint64		final_out;
	int			narcs;
	int			cap;
	FstBuildArc *arcs;
} FstBuildNode;

typedef struct FstRegSlot
{
	uint64		hash;
	uint64		off;
	uint32		canon_off;		/* offset inside reg_buf for exact memcmp verification */
	uint32		canon_len;
	uint32		epoch;			/* matches builder->reg_epoch when slot is live */
} FstRegSlot;

struct SiftFstBuilder
{
	MemoryContext mcxt;
	SiftSpool  *spool;
	SiftStreamWriter *sw;
	uint64		len;
	FstBuildNode frontier[FST_MAX_DEPTH + 1];
	uint8		prev[SIFT_MAX_TERM_BYTES];
	int			prevlen;
	bool		has_terms;
	FstRegSlot *reg;
	uint8	   *reg_buf;		/* bounded arena of canonical node encodings for memcmp */
	uint32		reg_used;
	uint32		reg_cap;
	uint32		reg_epoch;
	SiftFstHashFn hash_fn;
	uint8	   *tmp;
	Size		tmpcap;
};

void
sift_fst_builder_set_hash(SiftFstBuilder *b, SiftFstHashFn fn)
{
	b->hash_fn = fn;
}

static inline uint64
fst_hash_bytes(const uint8 *p, Size n)
{
	uint64		h = UINT64CONST(14695981039346656037);

	for (Size i = 0; i < n; i++)
		h = (h ^ p[i]) * UINT64CONST(1099511628211);
	return h ? h : 1;
}

static void
node_reset(FstBuildNode *nd)
{
	nd->is_final = false;
	nd->final_out = 0;
	nd->narcs = 0;
}

static void
node_add_arc(SiftFstBuilder *b, FstBuildNode *nd, uint8 label, uint64 target, uint64 out)
{
	if (nd->narcs == nd->cap)
	{
		const uint32 cap = Min(nd->cap ? nd->cap * 2 : 4, 256);

		sift_regrow_safe(b->mcxt, nd->arcs, nd->cap, cap, sizeof(FstBuildArc));
	}
	nd->arcs[nd->narcs++] = (FstBuildArc) {.label = label, .target = target, .out = out};
}

static void
fst_write(SiftFstBuilder *b, const void *data, Size len)
{
	if (b->sw)
		sift_sw_write(b->sw, data, len);
	else
		sift_spool_write(b->spool, data, len);
	b->len += len;
}

static uint64
compile_node(SiftFstBuilder *b, FstBuildNode *nd)
{
	Size		need = 16 + (Size) nd->narcs * 24,
				canon_len;
	uint8	   *p,
			   *canon;
	uint64		h,
				off;
	FstRegSlot *slot;

	if (need > b->tmpcap)
	{
		b->tmpcap = Max(need, 1024);
		b->tmp = b->tmp ? repalloc(b->tmp, b->tmpcap) : MemoryContextAlloc(b->mcxt, b->tmpcap);
	}
	canon = b->tmp;
	p = canon;
	*p++ = (nd->is_final ? FST_FLAG_FINAL : 0) | (nd->final_out ? FST_FLAG_FOUT : 0);
	if (nd->final_out)
		p = sift_put_varint(p, nd->final_out);
	p = sift_put_varint(p, (uint64) nd->narcs);
	for (int i = 0; i < nd->narcs; i++)
	{
		*p++ = nd->arcs[i].label;
		p = sift_put_varint(p, nd->arcs[i].target);
		p = sift_put_varint(p, nd->arcs[i].out);
	}
	canon_len = (Size) (p - canon);
	h = b->hash_fn ? b->hash_fn(canon, canon_len) : fst_hash_bytes(canon, canon_len);
	slot = &b->reg[h & FST_REG_MASK];
	/* Exact canonical byte check via memcmp prevents any hash collision from false-merging distinct states */
	if (slot->epoch == b->reg_epoch && slot->hash == h &&
		slot->canon_len == (uint32) canon_len &&
		memcmp(b->reg_buf + slot->canon_off, canon, canon_len) == 0)
	{
		off = slot->off;
		node_reset(nd);
		return off;
	}

	/* Cache canonical bytes before tmp is reused for relative-delta serialization */
	if (canon_len <= FST_REG_BUF_MAX)
	{
		if (b->reg_used + (uint32) canon_len > b->reg_cap)
		{
			if (b->reg_cap < FST_REG_BUF_MAX)
			{
				uint32		ncap = Max(b->reg_cap ? b->reg_cap * 2 : FST_REG_BUF_INIT,
									   b->reg_used + (uint32) canon_len);

				if (ncap > FST_REG_BUF_MAX)
					ncap = FST_REG_BUF_MAX;
				b->reg_buf = b->reg_buf ? repalloc(b->reg_buf, ncap) : MemoryContextAlloc(b->mcxt, ncap);
				b->reg_cap = ncap;
			}
			if (b->reg_used + (uint32) canon_len > b->reg_cap)
			{
				b->reg_used = 0;
				if (++b->reg_epoch == 0)
				{
					memset(b->reg, 0, (Size) FST_REG_SIZE * sizeof(FstRegSlot));
					b->reg_epoch = 1;
				}
			}
		}
		memcpy(b->reg_buf + b->reg_used, canon, canon_len);
		slot->canon_off = b->reg_used;
		slot->canon_len = (uint32) canon_len;
		slot->hash = h;
		slot->epoch = b->reg_epoch;
		b->reg_used += (uint32) canon_len;
	}

	off = b->len;
	p = b->tmp;
	{
		uint8		flags = (nd->is_final ? FST_FLAG_FINAL : 0) |
		(nd->final_out ? FST_FLAG_FOUT : 0) |
		(nd->narcs == 1 ? FST_FLAG_ONE_ARC : 0);

		*p++ = flags;
		if (nd->final_out)
			p = sift_put_varint(p, nd->final_out);
		if (nd->narcs != 1)
			p = sift_put_varint(p, (uint64) nd->narcs);
		for (int i = 0; i < nd->narcs; i++)
		{
			uint64		delta = off - nd->arcs[i].target;

			*p++ = nd->arcs[i].label;
			*p++ = nd->arcs[i].out ? FST_ARC_OUT : 0;
			p = sift_put_varint(p, delta);
			if (nd->arcs[i].out)
				p = sift_put_varint(p, nd->arcs[i].out);
		}
	}
	fst_write(b, b->tmp, p - b->tmp);

	if (canon_len <= FST_REG_BUF_MAX)
		slot->off = off;
	node_reset(nd);
	return off;
}

SiftFstBuilder *
sift_fst_builder_stream(SiftStreamWriter *sw)
{
	SiftFstBuilder *b = palloc0(sizeof(SiftFstBuilder));

	b->mcxt = CurrentMemoryContext;
	b->sw = sw;
	b->reg = palloc0((Size) FST_REG_SIZE * sizeof(FstRegSlot));
	b->reg_epoch = 1;
	return b;
}

SiftFstBuilder *
sift_fst_builder_spool(SiftSpool *spool)
{
	SiftFstBuilder *b = sift_fst_builder_stream(NULL);

	b->spool = spool;
	return b;
}

SiftFstBuilder *
sift_fst_builder_begin(void)
{
	return sift_fst_builder_spool(sift_spool_begin());
}

void
sift_fst_builder_add(SiftFstBuilder *b, const char *term, int len, uint64 val)
{
	const uint8 *s = (const uint8 *) term;
	int			lcp = 0;
	uint64		rem = val;

	SIFT_INVARIANT(len >= 1 && len <= SIFT_MAX_TERM_BYTES, "sift fst: invalid term len %d", len);
	if (b->has_terms)
	{
		while (lcp < b->prevlen && lcp < len && b->prev[lcp] == s[lcp])
			lcp++;
		for (int i = b->prevlen; i > lcp; i--)
		{
			uint64		addr = compile_node(b, &b->frontier[i]);
			FstBuildNode *parent = &b->frontier[i - 1];

			parent->arcs[parent->narcs - 1].target = addr;
		}
	}
	for (int i = lcp; i < len; i++)
	{
		node_reset(&b->frontier[i + 1]);
		node_add_arc(b, &b->frontier[i], s[i], 0, 0);
	}
	b->frontier[len].is_final = true;

	for (int i = 0; i < lcp; i++)
	{
		FstBuildNode *nd = &b->frontier[i];
		FstBuildArc *arc = &nd->arcs[nd->narcs - 1];
		uint64		common = Min(arc->out, rem);
		uint64		push = arc->out - common;

		arc->out = common;
		rem -= common;
		if (push > 0)
		{
			FstBuildNode *child = &b->frontier[i + 1];

			for (int j = 0; j < child->narcs; j++)
				child->arcs[j].out += push;
			if (child->is_final)
				child->final_out += push;
		}
	}
	if (lcp == len)
		b->frontier[len].final_out = rem;
	else
	{
		FstBuildNode *nd = &b->frontier[lcp];

		nd->arcs[nd->narcs - 1].out = rem;
	}
	memcpy(b->prev, s, len);
	b->prevlen = len;
	b->has_terms = true;
}

uint64
sift_fst_builder_bytes(const SiftFstBuilder *b)
{
	return sizeof(SiftFstHeader) + b->len + sizeof(uint64);
}

static void
fst_builder_free(SiftFstBuilder *b)
{
	for (int i = 0; i <= FST_MAX_DEPTH; i++)
		if (b->frontier[i].arcs)
			pfree(b->frontier[i].arcs);
	pfree(b->reg);
	if (b->reg_buf)
		pfree(b->reg_buf);
	if (b->tmp)
		pfree(b->tmp);
	pfree(b);
}

void
sift_fst_builder_abort(SiftFstBuilder *b)
{
	if (b->spool)
		sift_spool_close(b->spool);
	fst_builder_free(b);
}

static void
fst_seal(SiftFstBuilder *b)
{
	uint64		root_off = PG_UINT64_MAX;

	if (b->has_terms)
	{
		for (int i = b->prevlen; i > 0; i--)
		{
			uint64		addr = compile_node(b, &b->frontier[i]);
			FstBuildNode *parent = &b->frontier[i - 1];

			parent->arcs[parent->narcs - 1].target = addr;
		}
		root_off = compile_node(b, &b->frontier[0]);
	}
	fst_write(b, &root_off, sizeof(root_off));
}

uint64
sift_fst_builder_finish_stream(SiftFstBuilder *b)
{
	uint64		bytes;

	fst_seal(b);
	bytes = b->len;
	fst_builder_free(b);
	return bytes;
}

uint64
sift_fst_builder_finish(SiftFstBuilder *b, SiftStreamWriter *sw)
{
	fst_seal(b);
	SiftFstHeader hdr = {SIFT_FST_MAGIC, SIFT_FST_VERSION, b->len};
	uint64		total = sizeof(hdr) + b->len;

	sift_sw_write(sw, &hdr, sizeof(hdr));
	sift_sw_write_spool(sw, b->spool);
	fst_builder_free(b);
	return total;
}

/* ---- Reader & Lookup ---- */

SiftFst *
sift_fst_open_mem(const uint8 *data, uint64 len, MemoryContext mcxt)
{
	SiftFst    *fst = MemoryContextAllocZero(mcxt, sizeof(SiftFst));

	if (len < sizeof(uint64))
		SIFT_DAMAGE_INDEX(NULL, errmsg("sift FST payload is truncated (%llu bytes)", (unsigned long long) len));
	fst->data = data;
	fst->len = len - sizeof(uint64);
	memcpy(&fst->root_off, data + fst->len, sizeof(uint64));
	if (fst->root_off != PG_UINT64_MAX && fst->root_off >= fst->len)
		SIFT_DAMAGE_INDEX(NULL, errmsg("sift FST root offset %llu exceeds payload %llu",
									   (unsigned long long) fst->root_off, (unsigned long long) fst->len));
	return fst;
}

SiftFst *
sift_fst_open_stream(SiftStreamReader *sr, uint64 off, uint64 len, MemoryContext mcxt)
{
	/* check-memory: allow bounded by per-segment FST dictionary stream length (SIFT_DICT_MAX_64) */
	uint8	   *buf = MemoryContextAllocHuge(mcxt, Max((Size) len, 1));
	const void *src = sift_sr_get(sr, off, (Size) len, buf);

	if (src != buf)
		memcpy(buf, src, (Size) len);
	sift_sr_unlock(sr);
	return sift_fst_open_mem(buf, len, mcxt);
}

static bool
fst_follow_prefix(const SiftFst *fst, uint64 start_off, const uint8 *pfx, int pfxlen, uint64 *out_off, uint64 *out_acc)
{
	uint64		off = start_off,
				acc = 0;

	for (int i = 0; i < pfxlen; i++)
	{
		FstStateHdr st;
		const uint8 *p;
		bool		found = false;

		if (!fst_read_state(fst, off, &st))
			return false;
		p = st.arcs;
		for (uint32 a = 0; a < st.narcs; a++)
		{
			uint8		lbl;
			uint64		tgt,
						out;

			p = fst_next_arc(fst, off, p, &lbl, &tgt, &out);
			if (!p)
				return false;
			if (lbl == pfx[i])
			{
				off = tgt;
				acc += out;
				found = true;
				break;
			}
			if (lbl > pfx[i])
				return false;
		}
		if (!found)
			return false;
	}
	*out_off = off;
	*out_acc = acc;
	return true;
}

bool
sift_fst_lookup(const SiftFst *fst, const char *term, int len, uint64 *val)
{
	uint64		off,
				acc;
	FstStateHdr st;

	if (fst->root_off == PG_UINT64_MAX)
		return false;
	if (!fst_follow_prefix(fst, fst->root_off, (const uint8 *) term, len, &off, &acc))
		return false;
	if (!fst_read_state(fst, off, &st) || !st.is_final)
		return false;
	*val = acc + st.final_out;
	return true;
}

static void
fst_dfs_all(const SiftFst *fst, uint64 off, uint64 acc, bool skip_ctrl, FstEmit *em)
{
	FstStateHdr st;
	const uint8 *p;

	if (em->stop || !fst_read_state(fst, off, &st))
		return;
	if (st.is_final)
		fst_emit(em, acc + st.final_out);
	p = st.arcs;
	for (uint32 a = 0; a < st.narcs && !em->stop; a++)
	{
		uint8		lbl;
		uint64		tgt,
					out;

		p = fst_next_arc(fst, off, p, &lbl, &tgt, &out);
		if (!p)
			return;
		if (skip_ctrl && lbl < (uint8) ' ')
			continue;
		fst_dfs_all(fst, tgt, acc + out, false, em);
	}
}

/* ---- Parametric UTF-8 Levenshtein Automaton (SQ_FUZZY) ---- */

typedef struct LevCtx
{
	const SiftFst *fst;
	const pg_wchar *qw;
	int			n;
	int			k;
	FstEmit    *em;
} LevCtx;

static inline int
utf8_lead_len(uint8 b)
{
	if (b < 0x80)
		return 1;
	if ((b & 0xE0) == 0xC0)
		return 2;
	if ((b & 0xF0) == 0xE0)
		return 3;
	if ((b & 0xF8) == 0xF0)
		return 4;
	return 1;
}

static inline pg_wchar
utf8_decode_bytes(const uint8 *buf, int len)
{
	if (len == 1)
		return (pg_wchar) buf[0];
	if (len == 2)
		return ((pg_wchar) (buf[0] & 0x1F) << 6) | (buf[1] & 0x3F);
	if (len == 3)
		return ((pg_wchar) (buf[0] & 0x0F) << 12) | ((pg_wchar) (buf[1] & 0x3F) << 6) | (buf[2] & 0x3F);
	return ((pg_wchar) (buf[0] & 0x07) << 18) | ((pg_wchar) (buf[1] & 0x3F) << 12) |
		((pg_wchar) (buf[2] & 0x3F) << 6) | (buf[3] & 0x3F);
}

static void
fst_dfs_lev(const LevCtx *lc, uint64 off, uint64 acc, const uint8 *prev_row, uint32 mb_packed, int mblen, int mbneed)
{
	FstStateHdr st;
	const uint8 *p;

	if (lc->em->stop || !fst_read_state(lc->fst, off, &st))
		return;
	if (mblen == 0 && st.is_final && prev_row[lc->n] <= lc->k)
		fst_emit(lc->em, acc + st.final_out);
	p = st.arcs;
	for (uint32 a = 0; a < st.narcs && !lc->em->stop; a++)
	{
		uint8		lbl;
		uint64		tgt,
					out;
		uint32		next_mb;
		int			need = mbneed;

		p = fst_next_arc(lc->fst, off, p, &lbl, &tgt, &out);
		if (!p)
			return;
		if (mblen == 0)
		{
			need = utf8_lead_len(lbl);
			next_mb = (uint32) lbl;
			if (need > 1)
			{
				fst_dfs_lev(lc, tgt, acc + out, prev_row, next_mb, 1, need);
				continue;
			}
		}
		else
		{
			next_mb = mb_packed | ((uint32) lbl << (mblen * 8));
			if (mblen + 1 < need)
			{
				fst_dfs_lev(lc, tgt, acc + out, prev_row, next_mb, mblen + 1, need);
				continue;
			}
		}
		{
			uint8		mb[4] = {(uint8) next_mb, (uint8) (next_mb >> 8), (uint8) (next_mb >> 16), (uint8) (next_mb >> 24)};
			pg_wchar	ch = utf8_decode_bytes(mb, need);
			uint8		row[SIFT_MAX_TERM_BYTES + 2];
			int			big = lc->k + 1,
						best;

			row[0] = (uint8) Min((int) prev_row[0] + 1, big);
			best = row[0];
			for (int j = 1; j <= lc->n; j++)
			{
				int			v = prev_row[j - 1] + (ch != lc->qw[j - 1]);

				v = Min(v, (int) prev_row[j] + 1);
				v = Min(v, (int) row[j - 1] + 1);
				row[j] = (uint8) Min(v, big);
				if (row[j] < best)
					best = row[j];
			}
			if (best <= lc->k)
				fst_dfs_lev(lc, tgt, acc + out, row, 0, 0, 0);
		}
	}
}

bool
sift_fst_scan_blocks(const SiftFst *fst, const SiftQNode *leaf, char field,
					 SiftFstBlockCb cb, void *arg)
{
	uint64		off = fst->root_off,
				acc = 0;
	FstEmit		em = {.cb = cb, .arg = arg, .last_blk = PG_UINT64_MAX, .stop = false};

	if (off == PG_UINT64_MAX)
		return true;
	if (field)
	{
		uint8		fb = (uint8) field;

		if (!fst_follow_prefix(fst, off, &fb, 1, &off, &acc))
			return true;
	}
	switch (leaf->kind)
	{
		case SQ_PREFIX:
			if (leaf->textlen > 0)
			{
				uint64		sub_acc = 0;

				if (!fst_follow_prefix(fst, off, (const uint8 *) leaf->text, leaf->textlen, &off, &sub_acc))
					return true;
				acc += sub_acc;
				fst_dfs_all(fst, off, acc, false, &em);
			}
			else
				fst_dfs_all(fst, off, acc, true, &em);
			return true;

		case SQ_WILDCARD:
		case SQ_REGEX:
			return sift_fst_scan_nfa(fst, off, acc, leaf, &em);

		case SQ_FUZZY:
			{
				uint8		row[SIFT_MAX_TERM_BYTES + 2];
				uint64		sub_acc = 0;
				LevCtx		lc;

				if (leaf->ntail > SIFT_MAX_TERM_BYTES)
					return false;
				if (leaf->headlen > 0)
				{
					if (!fst_follow_prefix(fst, off, (const uint8 *) leaf->text, leaf->headlen, &off, &sub_acc))
						return true;
					acc += sub_acc;
				}
				for (int j = 0; j <= leaf->ntail; j++)
					row[j] = (uint8) Min(j, leaf->fuzzy + 1);
				lc = (LevCtx) {.fst = fst, .qw = leaf->tail, .n = leaf->ntail, .k = leaf->fuzzy, .em = &em};
				fst_dfs_lev(&lc, off, acc, row, 0, 0, 0);
				return true;
			}

		default:
			return false;
	}
}
