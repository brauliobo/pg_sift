#include "postgres.h"

#include "col/f2/col_delta/idx.h"
#include "col/f2/tid/hash.h"
#include "table/f2/col_delta/fold_store.h"

typedef struct PlaceMatch
{
	Placement  *out;
	int			cap;
	uint64		tid;
	uint64		gen;
	bool		twice;
} PlaceMatch;

static void
place_match(void *arg, uint32 granule, uint16 row)
{
	PlaceMatch *m = arg;
	if (m->out->n == m->cap)
		m->twice = true;
	else
		m->out->v[m->out->n++] = (Placed) {m->tid, m->gen, granule, row};
}

bool
sift_col_delta_fold_place_hashed(Relation rel, const SiftPartDesc *d, const SiftPart *part, const SiftGranuleDesc *dir, const uint64 *want, int nwant, Placement *pl)
{
	SiftTidHashProbe probe = {0};
	PlaceMatch	m = {.out = pl,.cap = nwant,.gen = d->part_gen};
	for (int i = 0; i < nwant && !m.twice; i++)
	{
		if (want[i] < d->tid_min || want[i] > d->tid_max)
			continue;
		CHECK_FOR_INTERRUPTS();
		m.tid = want[i];
		sift_tid_hash_probe(rel, part, dir, d->nrows, m.tid, &probe, place_match, &m);
	}
	return m.twice;
}

