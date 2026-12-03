/*
 * agg/topn/tbl_src.c - Top-N tournament source over a sift_table (agg/topn/topn.h):
 * streams vectorized batches from sift_agg_rel_open (which handles MVCC visibility, write buffers,
 * col_delta updates, deletes, and compiled vexpr quals), evaluates leading-key theta pruning on
 * decoded sort-key vectors, offers surviving rows into SiftTournament, and fetches full tuples
 * only for the winning offset + limit rows.
 */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "miscadmin.h"

#include "agg/topn/topn.h"

typedef struct TblTopSrc
{
	SiftAggSource *src;
	SiftAggTopNSpec spec;
	int			key_slot[SIFT_TOURN_MAX_KEYS];
	uint64		fetches;
} TblTopSrc;

static inline bool
vec_valid(const SiftVec *v, int r)
{
	return v->all_valid || ((v->valid[r >> 6] >> (r & 63)) & 1);
}

static inline int64
key_i64(const SiftVec *v, Oid typid, int r)
{
	if (typid == FLOAT8OID)
		return sift_f64_order_i64(((const double *) v->data)[r]);
	if (v->type == SVEC_I32)
		return ((const int32 *) v->data)[r];
	return ((const int64 *) v->data)[r];
}

/* False when a leading key cannot beat or tie theta (tie needed for multi-key or WITH TIES) */
static inline bool
lead_may_win(const SiftTournKey *k0, bool allow_tie, int64 val, bool isnull, int64 th_val, bool th_null)
{
	if (isnull != th_null)
		return isnull ? k0->nulls_first : !k0->nulls_first;
	if (isnull)
		return allow_tie;
	if (val == th_val)
		return allow_tie;
	return k0->desc ? val > th_val : val < th_val;
}

static void
tbl_seed(void *vsrc, SiftTournament *t)
{
	(void) vsrc;
	sift_tourn_push(t, STOK_L0_SLAB, 0, 0, 0, NULL, NULL);
}

static void
tbl_expand(void *vsrc, SiftTournament *t, const SiftTopNSchedTok *tok)
{
	(void) vsrc;
	(void) t;
	(void) tok;
}

static void
tbl_scan(void *vsrc, SiftTournament *t, const SiftTopNSchedTok *tok)
{
	TblTopSrc  *s = vsrc;
	const SiftAggTopNSpec *spec = &s->spec;
	const bool	allow_tie = spec->nkeys > 1 || spec->with_ties;
	SiftAggBatch b;

	(void) tok;
	while (s->src->next(s->src, &b))
	{
		const SiftVec *k0 = &b.col[s->key_slot[0]];
		int64		th_val = 0;
		bool		th_null = false;
		bool		has_th = sift_tourn_theta(t, &th_val, &th_null);

		CHECK_FOR_INTERRUPTS();
		for (int w = 0; w < (b.n + 63) / 64; w++)
		{
			for (uint64 bits = b.mask != NULL ? b.mask[w] : ~UINT64CONST(0); bits != 0; bits &= bits - 1)
			{
				const int	r = w * 64 + __builtin_ctzll(bits);
				SiftTopNWinRow row;
				bool		null0;
				int64		val0;

				if (r >= b.n)
					break;
				null0 = !vec_valid(k0, r);
				val0 = null0 ? 0 : key_i64(k0, spec->key[0].typid, r);
				if (has_th && !lead_may_win(&spec->order[0], allow_tie, val0, null0, th_val, th_null))
					continue;
				row = (SiftTopNWinRow) {.tid = b.tag[r]};
				row.key[0] = val0;
				row.nulls = null0 ? 1 : 0;
				for (int k = 1; k < spec->nkeys; k++)
				{
					const SiftVec *kv = &b.col[s->key_slot[k]];

					if (!vec_valid(kv, r))
						row.nulls |= (uint8) (1u << k);
					else
						row.key[k] = key_i64(kv, spec->key[k].typid, r);
				}
				if (sift_tourn_offer(t, &row))
					has_th = sift_tourn_theta(t, &th_val, &th_null);
			}
		}
	}
}

static bool
tbl_fetch(void *vsrc, const SiftTopNWinRow *w, const AttrNumber *attnos, int n, Datum *values, bool *isnull)
{
	TblTopSrc  *s = vsrc;

	s->fetches++;
	return s->src->fetch(s->src, w->tid, attnos, n, values, isnull);
}

static uint64
tbl_fetches(void *vsrc)
{
	return ((const TblTopSrc *) vsrc)->fetches;
}

static void
tbl_close(void *vsrc)
{
	TblTopSrc  *s = vsrc;

	if (s->src != NULL)
		s->src->close(s->src);
	pfree(s);
}

bool
sift_agg_topn_table_open(EState *estate, const SiftAggTopNSpec *spec, const SiftAggInput *in, const SiftAggVexpr *quals, List *clauses, SiftAggTopNSource *dst)
{
	SiftAggInput kin = *in;
	int			slots[SIFT_TOURN_MAX_KEYS];
	TblTopSrc  *s;

	(void) clauses;
	for (int k = 0; k < spec->nkeys; k++)
	{
		SiftAggInCol col;
		int			found = -1;

		if (!sift_agg_vec_type(spec->key[k].typid, -1, &col))
			return false;
		col.attno = spec->key[k].attno;
		for (int c = 0; c < kin.ncols; c++)
			if (kin.col[c].attno == col.attno)
			{
				found = c;
				break;
			}
		if (found < 0)
		{
			if (kin.ncols >= SIFT_AGG_MAX_COLS || !sift_agg_input_holds(&kin, col.attno, sift_agg_class(col.typid)))
				return false;
			found = kin.ncols++;
			kin.col[found] = col;
		}
		slots[k] = found;
	}
	s = palloc0(sizeof(TblTopSrc));
	s->spec = *spec;
	for (int k = 0; k < spec->nkeys; k++)
		s->key_slot[k] = slots[k];
	s->src = sift_agg_rel_open(estate, &kin, quals, false);
	*dst = (SiftAggTopNSource) {
		.ops = {.expand = tbl_expand, .scan = tbl_scan},
		.src = s,
		.seed = tbl_seed,
		.fetch = tbl_fetch,
		.close = tbl_close,
		.fetches = tbl_fetches,
	};
	return true;
}
