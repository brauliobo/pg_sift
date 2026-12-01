/*
 * agg/osa/ship.c - bounded records of ordered-set inputs between parallel participants.
 */
#include "postgres.h"

#include "catalog/pg_aggregate.h"
#include "miscadmin.h"
#include "storage/buffile.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"

#include "agg/gen/sort.h"
#include "agg/osa/mode.h"
#include "agg/osa/osa.h"
#include "agg/osa/ship.h"
#include "core/compat.h"
#include "core/memtrack.h"

#define OSA_RECORD_BYTES (64 * 1024)

typedef struct OsaPosition
{
	int			file;
	off_t		offset;
	uint64		left;
} OsaPosition;

typedef struct AggOsaHeld
{
	MemoryContext cx;
	BufFile    *pairs;
	OsaPosition *pos;
	StringInfoData scratch;
	int16		typlen;
	bool		typbyval;
} AggOsaHeld;

bool
sift_agg_osa_shippable(const Aggref *a)
{
	return a->aggkind == AGGKIND_ORDERED_SET && a->aggdistinct == NIL && sift_agg_osa_eligible(a);
}

static void
hold_pair(void *arg, uint32 sid, Datum value, int64 count)
{
	AggOsaHeld  *h = arg;
	OsaPosition *pos = &h->pos[sid];
	const uint32 len = datumEstimateSpace(value, false, h->typbyval, h->typlen);
	char	   *at;

	if (pos->left++ == 0)
		BufFileTell(h->pairs, &pos->file, &pos->offset);
	resetStringInfo(&h->scratch);
	enlargeStringInfo(&h->scratch, len);
	at = h->scratch.data;
	datumSerialize(value, false, h->typbyval, h->typlen, &at);
	BufFileWrite(h->pairs, &count, sizeof(count));
	BufFileWrite(h->pairs, &len, sizeof(len));
	BufFileWrite(h->pairs, h->scratch.data, len);
}

void
agg_osa_hold(AggGen *gen, AggGenAgg *ga)
{
	MemoryContext cx;
	MemoryContext old;
	AggOsaHeld  *h;

	if (ga->nsid == 0)
		return;
	cx = sift_mem_allocset_create(gen->cx, "sift agg ordered-set inputs held");
	old = MemoryContextSwitchTo(cx);
	h = palloc0(sizeof(AggOsaHeld));
	ga->held = h;
	/* check-memory: allow one position entry per group already held by the sort */
	*h = (AggOsaHeld) {.cx = cx,.pairs = BufFileCreateTemp(false),
		.pos = MemoryContextAllocExtended(cx, mul_size(ga->nsid, sizeof(OsaPosition)), MCXT_ALLOC_HUGE | MCXT_ALLOC_ZERO)};
	initStringInfo(&h->scratch);
	get_typlenbyval(ga->arg[0].typid, &h->typlen, &h->typbyval);
	if (ga->mode != NULL)
		agg_mode_spill(ga);
	agg_gen_sort_each(ga->sort, hold_pair, h);
	pfree(h->scratch.data);
	MemoryContextSwitchTo(old);
}

bool
agg_osa_put(AggGenAgg *ga, uint32 sid, AggAcc *out, SiftHugeBytes *buf)
{
	AggOsaHeld  *h = ga->held;
	OsaPosition *pos = &h->pos[sid];
	const Size	header = buf->len;
	uint32		npairs = 0;

	if (pos->left == 0)
	{
		out->v1 = 0;
		return false;
	}
	if (BufFileSeek(h->pairs, pos->file, pos->offset, SEEK_SET) != 0)
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not seek in the ordered-set inputs file")));
	sift_hbytes_put(buf, &npairs, sizeof(npairs));
	do
	{
		int64		count;
		uint32		len;

		CHECK_FOR_INTERRUPTS();
		BufFileReadExact(h->pairs, &count, sizeof(count));
		BufFileReadExact(h->pairs, &len, sizeof(len));
		sift_hbytes_put(buf, &count, sizeof(count));
		sift_hbytes_put(buf, &len, sizeof(len));
		BufFileReadExact(h->pairs, sift_hbytes_room(buf, len), len);
		buf->len += len;
		npairs++;
		pos->left--;
	} while (pos->left > 0 && buf->len - header < OSA_RECORD_BYTES);
	BufFileTell(h->pairs, &pos->file, &pos->offset);
	memcpy(buf->buf + header, &npairs, sizeof(npairs));
	out->v1 = 1;
	return pos->left > 0;
}

const char *
agg_osa_take(AggGen *gen, AggGenAgg *ga, AggAcc *dst, const char *tail)
{
	const bool	isnull = false;
	uint32		npairs;

	memcpy(&npairs, tail, sizeof(npairs));
	tail += sizeof(npairs);
	if (npairs > 0 && dst->v1 == 0)
		dst->v1 = ++ga->nsid;
	for (uint32 i = 0; i < npairs; i++)
	{
		int64		count;
		uint32		len;
		const char *at;
		bool		n;
		MemoryContext old = MemoryContextSwitchTo(gen->tmp->ecxt_per_tuple_memory);
		Datum		value;
		const uint32 sid = (uint32) dst->v1 - 1;

		CHECK_FOR_INTERRUPTS();
		memcpy(&count, tail, sizeof(count));
		memcpy(&len, tail + sizeof(count), sizeof(len));
		at = tail + sizeof(count) + sizeof(len);
		value = datumRestore((char **) &at, &n);
		dst->aux += count;
		if (ga->mode == NULL || !agg_mode_take_count(ga, sid, value, count))
			agg_gen_sort_put_weighted(ga->sort, sid, &value, &isnull, count);
		MemoryContextSwitchTo(old);
		ResetExprContext(gen->tmp);
		tail += sizeof(count) + sizeof(len) + len;
	}
	return tail;
}

void
agg_osa_release(AggGenAgg *ga)
{
	if (ga->held == NULL)
		return;
	BufFileClose(ga->held->pairs);
	MemoryContextDelete(ga->held->cx);
	ga->held = NULL;
}
