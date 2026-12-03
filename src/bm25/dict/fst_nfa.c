/*
 * bm25/dict/fst_nfa.c - 256-state bitset Thompson NFA for FST wildcard and regex intersection.
 */
#include "bm25/dict/fst_int.h"

#define NFA_MAX_STATES	256
#define NFA_WORDS		(NFA_MAX_STATES / 64)

typedef struct NfaBits
{
	uint64		w[NFA_WORDS];
} NfaBits;

typedef enum NfaKind
{
	NFA_EPS,
	NFA_BYTE,
	NFA_ACCEPT
} NfaKind;

typedef struct NfaState
{
	NfaKind		kind;
	int16		out1;
	int16		out2;
	uint8		bm[32];
} NfaState;

typedef struct Nfa
{
	NfaState	st[NFA_MAX_STATES];
	int			n;
	int			start;
	int			accept;
} Nfa;

static inline bool
nfa_empty(const NfaBits *b)
{
	return (b->w[0] | b->w[1] | b->w[2] | b->w[3]) == 0;
}

static inline bool
nfa_has(const NfaBits *b, int s)
{
	return (b->w[s >> 6] >> (s & 63)) & 1;
}

static inline void
nfa_set(NfaBits *b, int s)
{
	b->w[s >> 6] |= UINT64CONST(1) << (s & 63);
}

static inline void
bm_set(uint8 bm[32], uint8 c)
{
	bm[c >> 3] |= (uint8) (1u << (c & 7));
}

static inline bool
bm_has(const uint8 bm[32], uint8 c)
{
	return (bm[c >> 3] >> (c & 7)) & 1;
}

static int
nfa_add(Nfa *nfa, NfaKind kind, int out1, int out2)
{
	int			id;

	if (nfa->n >= NFA_MAX_STATES)
		return -1;
	id = nfa->n++;
	memset(&nfa->st[id], 0, sizeof(NfaState));
	nfa->st[id].kind = kind;
	nfa->st[id].out1 = (int16) out1;
	nfa->st[id].out2 = (int16) out2;
	return id;
}

/* Add a UTF-8 codepoint matcher ending at `next`; ascii_bm == NULL matches all ASCII (0x00..0x7F) */
static int
nfa_add_utf8_class(Nfa *nfa, int next, const uint8 *ascii_bm)
{
	int			s1, s2, c2, s3, c3a, c3b, s4, c4a, c4b, c4c, e1, e2;

	if (nfa->n + 14 > NFA_MAX_STATES)
		return -1;
	s1 = nfa_add(nfa, NFA_BYTE, next, -1);
	if (ascii_bm)
		memcpy(nfa->st[s1].bm, ascii_bm, 16);
	else
		memset(nfa->st[s1].bm, 0xFF, 16);
	c2 = nfa_add(nfa, NFA_BYTE, next, -1);
	for (int c = 0x80; c <= 0xBF; c++)
		bm_set(nfa->st[c2].bm, (uint8) c);
	s2 = nfa_add(nfa, NFA_BYTE, c2, -1);
	for (int c = 0xC2; c <= 0xDF; c++)
		bm_set(nfa->st[s2].bm, (uint8) c);
	c3b = nfa_add(nfa, NFA_BYTE, next, -1);
	c3a = nfa_add(nfa, NFA_BYTE, c3b, -1);
	for (int c = 0x80; c <= 0xBF; c++)
		bm_set(nfa->st[c3a].bm, (uint8) c), bm_set(nfa->st[c3b].bm, (uint8) c);
	s3 = nfa_add(nfa, NFA_BYTE, c3a, -1);
	for (int c = 0xE0; c <= 0xEF; c++)
		bm_set(nfa->st[s3].bm, (uint8) c);
	c4c = nfa_add(nfa, NFA_BYTE, next, -1);
	c4b = nfa_add(nfa, NFA_BYTE, c4c, -1);
	c4a = nfa_add(nfa, NFA_BYTE, c4b, -1);
	for (int c = 0x80; c <= 0xBF; c++)
		bm_set(nfa->st[c4a].bm, (uint8) c), bm_set(nfa->st[c4b].bm, (uint8) c), bm_set(nfa->st[c4c].bm, (uint8) c);
	s4 = nfa_add(nfa, NFA_BYTE, c4a, -1);
	for (int c = 0xF0; c <= 0xF4; c++)
		bm_set(nfa->st[s4].bm, (uint8) c);

	e1 = nfa_add(nfa, NFA_EPS, s1, s2);
	e2 = nfa_add(nfa, NFA_EPS, s3, s4);
	return nfa_add(nfa, NFA_EPS, e1, e2);
}

static void
nfa_eps_closure(const Nfa *nfa, NfaBits *set)
{
	int			stk[NFA_MAX_STATES];
	int			top = 0;

	for (int wi = 0; wi < NFA_WORDS; wi++)
		for (uint64 m = set->w[wi]; m; m &= m - 1)
			if (top < NFA_MAX_STATES)
				stk[top++] = wi * 64 + __builtin_ctzll(m);
	while (top > 0)
	{
		int			s = stk[--top];
		const NfaState *st = &nfa->st[s];

		if (st->kind != NFA_EPS)
			continue;
		if (st->out1 >= 0 && !nfa_has(set, st->out1) && top < NFA_MAX_STATES)
			nfa_set(set, st->out1), stk[top++] = st->out1;
		if (st->out2 >= 0 && !nfa_has(set, st->out2) && top < NFA_MAX_STATES)
			nfa_set(set, st->out2), stk[top++] = st->out2;
	}
}

static void
nfa_step(const Nfa *nfa, const NfaBits *cur, uint8 c, NfaBits *next)
{
	memset(next, 0, sizeof(*next));
	for (int wi = 0; wi < NFA_WORDS; wi++)
		for (uint64 m = cur->w[wi]; m; m &= m - 1)
		{
			int			s = wi * 64 + __builtin_ctzll(m);
			const NfaState *st = &nfa->st[s];

			if (st->kind == NFA_BYTE && bm_has(st->bm, c) && st->out1 >= 0)
				nfa_set(next, st->out1);
		}
	if (!nfa_empty(next))
		nfa_eps_closure(nfa, next);
}

static bool
nfa_compile_wildcard(Nfa *nfa, const char *pat, int len)
{
	uint8		tk[SIFT_MAX_TERM_BYTES + 4];
	uint8		tv[SIFT_MAX_TERM_BYTES + 4];
	int			nt = 0,
				cur,
				i = 0;

	memset(nfa, 0, sizeof(*nfa));
	nfa->accept = nfa_add(nfa, NFA_ACCEPT, -1, -1);
	while (i < len)
	{
		if (nt >= (int) sizeof(tk))
			return false;
		if (pat[i] == '*')
		{
			if (nt == 0 || tk[nt - 1] != 1)
				tk[nt] = 1, tv[nt] = 0, nt++;
			i++;
		}
		else if (pat[i] == '?')
			tk[nt] = 2, tv[nt] = 0, nt++, i++;
		else
		{
			if (pat[i] == '\\' && i + 1 < len)
				i++;
			tk[nt] = 0, tv[nt] = (uint8) pat[i], nt++, i++;
		}
	}
	cur = nfa->accept;
	for (int k = nt - 1; k >= 0; k--)
	{
		if (tk[k] == 0)
		{
			int			s = nfa_add(nfa, NFA_BYTE, cur, -1);

			if (s < 0)
				return false;
			bm_set(nfa->st[s].bm, tv[k]);
			cur = s;
		}
		else if (tk[k] == 2)
		{
			if ((cur = nfa_add_utf8_class(nfa, cur, NULL)) < 0)
				return false;
		}
		else
		{
			int			loop = nfa_add(nfa, NFA_BYTE, -1, -1);
			int			split = nfa_add(nfa, NFA_EPS, loop, cur);

			if (loop < 0 || split < 0)
				return false;
			memset(nfa->st[loop].bm, 0xFF, 32);
			nfa->st[loop].out1 = (int16) split;
			cur = split;
		}
	}
	nfa->start = cur;
	return true;
}

typedef struct ReParser
{
	const uint8 *p;
	const uint8 *end;
	Nfa		   *nfa;
	bool		ok;
} ReParser;

typedef struct ReFrag
{
	int			start;
	int			end;
} ReFrag;

static ReFrag re_parse_alt(ReParser *rp);

static ReFrag
re_make_empty(ReParser *rp)
{
	int			s = nfa_add(rp->nfa, NFA_EPS, -1, -1);

	if (s < 0)
		rp->ok = false;
	return (ReFrag) {s, s};
}

static inline bool
is_ascii_alnum(uint8 c)
{
	return (c >= '0' && c <= '9') || (c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z');
}

/* Validate and return UTF-8 multi-byte sequence length (2..4) at p < end, or 0 if invalid. */
static int
utf8_seq_len(const uint8 *p, const uint8 *end)
{
	uint8		b0 = p[0];

	if (b0 >= 0xC2 && b0 <= 0xDF)
	{
		if (end - p >= 2 && (p[1] & 0xC0) == 0x80)
			return 2;
		return 0;
	}
	if (b0 >= 0xE0 && b0 <= 0xEF)
	{
		if (end - p >= 3 && (p[1] & 0xC0) == 0x80 && (p[2] & 0xC0) == 0x80 &&
			!(b0 == 0xE0 && p[1] < 0xA0) && !(b0 == 0xED && p[1] >= 0xA0))
			return 3;
		return 0;
	}
	if (b0 >= 0xF0 && b0 <= 0xF4)
	{
		if (end - p >= 4 && (p[1] & 0xC0) == 0x80 && (p[2] & 0xC0) == 0x80 &&
			(p[3] & 0xC0) == 0x80 && !(b0 == 0xF0 && p[1] < 0x90) && !(b0 == 0xF4 && p[1] >= 0x90))
			return 4;
		return 0;
	}
	return 0;
}

static ReFrag
re_make_byte_bm(ReParser *rp, const uint8 bm[32])
{
	int			e = nfa_add(rp->nfa, NFA_EPS, -1, -1);
	int			s = nfa_add(rp->nfa, NFA_BYTE, e, -1);

	if (e < 0 || s < 0)
		rp->ok = false;
	else
		memcpy(rp->nfa->st[s].bm, bm, 32);
	return (ReFrag) {s, e};
}

static ReFrag
re_make_utf8_class(ReParser *rp, const uint8 *ascii_bm)
{
	int			e = nfa_add(rp->nfa, NFA_EPS, -1, -1);
	int			s = e >= 0 ? nfa_add_utf8_class(rp->nfa, e, ascii_bm) : -1;

	if (s < 0)
		rp->ok = false;
	return (ReFrag) {s, e};
}

static ReFrag
re_make_utf8_literal(ReParser *rp, const uint8 *p, int len)
{
	int			e = nfa_add(rp->nfa, NFA_EPS, -1, -1);
	int			cur = e;

	if (e < 0)
	{
		rp->ok = false;
		return (ReFrag) {-1, -1};
	}
	for (int i = len - 1; i >= 0; i--)
	{
		int			s = nfa_add(rp->nfa, NFA_BYTE, cur, -1);

		if (s < 0)
		{
			rp->ok = false;
			return (ReFrag) {-1, -1};
		}
		bm_set(rp->nfa->st[s].bm, p[i]);
		cur = s;
	}
	return (ReFrag) {cur, e};
}

static void
bm_add_escape(uint8 bm[32], uint8 c, bool *non_ascii, bool *ok)
{
	switch (c)
	{
		case 'd':
			for (int x = '0'; x <= '9'; x++)
				bm_set(bm, (uint8) x);
			break;
		case 'D':
			for (int x = 0; x < 128; x++)
				if (x < '0' || x > '9')
					bm_set(bm, (uint8) x);
			*non_ascii = true;
			break;
		case 'w':
			for (int x = 0; x < 128; x++)
				if ((x >= '0' && x <= '9') || (x >= 'a' && x <= 'z') || (x >= 'A' && x <= 'Z') || x == '_')
					bm_set(bm, (uint8) x);
			break;
		case 'W':
			for (int x = 0; x < 128; x++)
				if (!((x >= '0' && x <= '9') || (x >= 'a' && x <= 'z') || (x >= 'A' && x <= 'Z') || x == '_'))
					bm_set(bm, (uint8) x);
			*non_ascii = true;
			break;
		case 's':
			bm_set(bm, ' '), bm_set(bm, '\t'), bm_set(bm, '\n'), bm_set(bm, '\r'), bm_set(bm, '\f'), bm_set(bm, '\v');
			break;
		case 'S':
			for (int x = 0; x < 128; x++)
				if (x != ' ' && x != '\t' && x != '\n' && x != '\r' && x != '\f' && x != '\v')
					bm_set(bm, (uint8) x);
			*non_ascii = true;
			break;
		default:
			if (is_ascii_alnum(c) || c >= 0x80)
				*ok = false;
			else
				bm_set(bm, c);
			break;
	}
}

static ReFrag
re_parse_class(ReParser *rp)
{
	uint8		bm[32] = {0};
	bool		neg = false;
	bool		has_non_ascii = false;

	if (rp->p < rp->end && *rp->p == '^')
		neg = true, rp->p++;
	if (rp->p < rp->end && *rp->p == ']')
		bm_set(bm, ']'), rp->p++;
	while (rp->p < rp->end && *rp->p != ']')
	{
		uint8		c;

		if ((*rp->p == '[' && rp->p + 1 < rp->end && (rp->p[1] == ':' || rp->p[1] == '.' || rp->p[1] == '=')) ||
			*rp->p >= 0x80)
		{
			rp->ok = false;
			return (ReFrag) {-1, -1};
		}
		if (*rp->p == '\\')
		{
			if (rp->p + 1 >= rp->end)
			{
				rp->ok = false;
				return (ReFrag) {-1, -1};
			}
			c = *++rp->p;
			rp->p++;
			if (c == 'd' || c == 'D' || c == 'w' || c == 'W' || c == 's' || c == 'S')
			{
				bm_add_escape(bm, c, &has_non_ascii, &rp->ok);
				if (!rp->ok)
					return (ReFrag) {-1, -1};
				continue;
			}
			if (is_ascii_alnum(c) || c >= 0x80)
			{
				rp->ok = false;
				return (ReFrag) {-1, -1};
			}
		}
		else
			c = *rp->p++;
		if (rp->p + 1 < rp->end && *rp->p == '-' && rp->p[1] != ']')
		{
			uint8		hi;

			rp->p++;
			if (*rp->p == '\\')
			{
				if (rp->p + 1 >= rp->end)
				{
					rp->ok = false;
					return (ReFrag) {-1, -1};
				}
				hi = *++rp->p;
				rp->p++;
				if (is_ascii_alnum(hi) || hi >= 0x80)
				{
					rp->ok = false;
					return (ReFrag) {-1, -1};
				}
			}
			else
			{
				if (*rp->p >= 0x80)
				{
					rp->ok = false;
					return (ReFrag) {-1, -1};
				}
				hi = *rp->p++;
			}
			if (hi < c)
			{
				rp->ok = false;
				return (ReFrag) {-1, -1};
			}
			for (int x = c; x <= hi; x++)
				bm_set(bm, (uint8) x);
		}
		else
			bm_set(bm, c);
	}
	if (rp->p >= rp->end || *rp->p != ']')
	{
		rp->ok = false;
		return (ReFrag) {-1, -1};
	}
	rp->p++;
	if (neg)
	{
		for (int i = 0; i < 16; i++)
			bm[i] = (uint8) ~bm[i];
		has_non_ascii = !has_non_ascii;
	}
	if (has_non_ascii)
		return re_make_utf8_class(rp, bm);
	return re_make_byte_bm(rp, bm);
}

static ReFrag
re_parse_atom(ReParser *rp)
{
	uint8		c;

	if (!rp->ok || rp->p >= rp->end)
		return re_make_empty(rp);
	c = *rp->p;
	if (c == '(')
	{
		ReFrag		f;

		rp->p++;
		if (rp->p < rp->end && *rp->p == '?')
		{
			if (rp->p + 1 < rp->end && rp->p[1] == ':')
				rp->p += 2;
			else
			{
				rp->ok = false;
				return (ReFrag) {-1, -1};
			}
		}
		f = re_parse_alt(rp);
		if (!rp->ok || rp->p >= rp->end || *rp->p != ')')
		{
			rp->ok = false;
			return (ReFrag) {-1, -1};
		}
		rp->p++;
		return f;
	}
	if (c == '[')
	{
		rp->p++;
		return re_parse_class(rp);
	}
	if (c == '.')
	{
		rp->p++;
		return re_make_utf8_class(rp, NULL);
	}
	if (c == '^' || c == '$')
	{
		rp->p++;
		return re_make_empty(rp);
	}
	if (c == '\\')
	{
		uint8		bm[32] = {0};
		bool		non_ascii = false;

		rp->p++;
		if (rp->p >= rp->end)
		{
			rp->ok = false;
			return (ReFrag) {-1, -1};
		}
		if (*rp->p >= 0x80)
		{
			const uint8 *q = rp->p;
			int			mlen = utf8_seq_len(q, rp->end);

			if (mlen == 0)
			{
				rp->ok = false;
				return (ReFrag) {-1, -1};
			}
			rp->p += mlen;
			return re_make_utf8_literal(rp, q, mlen);
		}
		bm_add_escape(bm, *rp->p++, &non_ascii, &rp->ok);
		if (!rp->ok)
			return (ReFrag) {-1, -1};
		if (non_ascii)
			return re_make_utf8_class(rp, bm);
		return re_make_byte_bm(rp, bm);
	}
	if (c >= 0x80)
	{
		const uint8 *q = rp->p;
		int			mlen = utf8_seq_len(q, rp->end);

		if (mlen == 0)
		{
			rp->ok = false;
			return (ReFrag) {-1, -1};
		}
		rp->p += mlen;
		return re_make_utf8_literal(rp, q, mlen);
	}
	{
		uint8		bm[32] = {0};

		rp->p++;
		bm_set(bm, c);
		return re_make_byte_bm(rp, bm);
	}
}

static ReFrag
re_parse_quant(ReParser *rp)
{
	ReFrag		f = re_parse_atom(rp);

	if (!rp->ok || rp->p >= rp->end)
		return f;
	if (*rp->p == '*' || *rp->p == '+' || *rp->p == '?')
	{
		uint8		q = *rp->p++;
		int			s,
					e;

		if (rp->p < rp->end && *rp->p == '?')
			rp->p++;
		e = nfa_add(rp->nfa, NFA_EPS, -1, -1);
		s = e >= 0 ? nfa_add(rp->nfa, NFA_EPS, f.start, e) : -1;
		if (s < 0)
		{
			rp->ok = false;
			return f;
		}
		if (q == '*')
		{
			rp->nfa->st[f.end].out1 = (int16) s;
			return (ReFrag) {s, e};
		}
		if (q == '+')
		{
			rp->nfa->st[f.end].out1 = (int16) s;
			return (ReFrag) {f.start, e};
		}
		rp->nfa->st[f.end].out1 = (int16) e;
		return (ReFrag) {s, e};
	}
	if (*rp->p == '{')
		rp->ok = false;
	return f;
}

static ReFrag
re_parse_concat(ReParser *rp)
{
	ReFrag		acc = {-1, -1};

	while (rp->ok && rp->p < rp->end && *rp->p != '|' && *rp->p != ')')
	{
		ReFrag		part = re_parse_quant(rp);

		if (!rp->ok)
			return acc;
		if (acc.start < 0)
			acc = part;
		else
		{
			rp->nfa->st[acc.end].out1 = (int16) part.start;
			acc.end = part.end;
		}
	}
	return acc.start < 0 ? re_make_empty(rp) : acc;
}

static ReFrag
re_parse_alt(ReParser *rp)
{
	ReFrag		acc = re_parse_concat(rp);

	while (rp->ok && rp->p < rp->end && *rp->p == '|')
	{
		ReFrag		rhs;
		int			s,
					e;

		rp->p++;
		rhs = re_parse_concat(rp);
		if (!rp->ok)
			return acc;
		s = nfa_add(rp->nfa, NFA_EPS, acc.start, rhs.start);
		e = nfa_add(rp->nfa, NFA_EPS, -1, -1);
		if (s < 0 || e < 0)
		{
			rp->ok = false;
			return acc;
		}
		rp->nfa->st[acc.end].out1 = (int16) e;
		rp->nfa->st[rhs.end].out1 = (int16) e;
		acc = (ReFrag) {s, e};
	}
	return acc;
}

static bool
nfa_compile_regex(Nfa *nfa, const char *pat, int len)
{
	ReParser	rp;
	ReFrag		f;

	if (len >= 2 && pat[0] == '(' && pat[1] == '?')
		return false;
	for (int i = 0; i < len; i++)
	{
		if (pat[i] == '\\' && i + 1 < len)
		{
			i++;
			continue;
		}
		if (pat[i] == '^' && i > 0 && pat[i - 1] != '[' && pat[i - 1] != '(' && pat[i - 1] != '|')
			return false;
		if (pat[i] == '$' && i + 1 < len && pat[i + 1] != ')' && pat[i + 1] != '|')
			return false;
	}
	memset(nfa, 0, sizeof(*nfa));
	nfa->accept = nfa_add(nfa, NFA_ACCEPT, -1, -1);
	rp = (ReParser) {.p = (const uint8 *) pat, .end = (const uint8 *) pat + len, .nfa = nfa, .ok = true};
	f = re_parse_alt(&rp);
	if (!rp.ok || rp.p != rp.end || f.start < 0)
		return false;
	nfa->st[f.end].out1 = (int16) nfa->accept;
	nfa->start = f.start;
	return true;
}

static void
fst_dfs_nfa(const SiftFst *fst, uint64 off, uint64 acc, const Nfa *nfa, const NfaBits *cur, bool skip_ctrl, FstEmit *em)
{
	FstStateHdr st;
	const uint8 *p;

	if (em->stop || nfa_empty(cur) || !fst_read_state(fst, off, &st))
		return;
	if (st.is_final && nfa_has(cur, nfa->accept))
		fst_emit(em, acc + st.final_out);
	p = st.arcs;
	for (uint32 a = 0; a < st.narcs && !em->stop; a++)
	{
		uint8		lbl;
		uint64		tgt,
					out;
		NfaBits		next;

		p = fst_next_arc(fst, off, p, &lbl, &tgt, &out);
		if (!p)
			return;
		if (skip_ctrl && lbl < (uint8) ' ')
			continue;
		nfa_step(nfa, cur, lbl, &next);
		if (!nfa_empty(&next))
			fst_dfs_nfa(fst, tgt, acc + out, nfa, &next, false, em);
	}
}

bool
sift_fst_scan_nfa(const SiftFst *fst, uint64 start_off, uint64 start_acc, const SiftQNode *leaf, FstEmit *em)
{
	Nfa			nfa;
	NfaBits		init = {{0}};
	bool		ok = (leaf->kind == SQ_WILDCARD) ?
	nfa_compile_wildcard(&nfa, leaf->text, leaf->textlen) :
	nfa_compile_regex(&nfa, leaf->text, leaf->textlen);

	if (!ok)
		return false;
	nfa_set(&init, nfa.start);
	nfa_eps_closure(&nfa, &init);
	fst_dfs_nfa(fst, start_off, start_acc, &nfa, &init, true, em);
	return true;
}
