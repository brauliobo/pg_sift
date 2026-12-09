/*
 * col/f2/agg/proj/exec.c - the groups of a Sift Aggregate node from the projections of its relation. A SIFT_PROJ_AGG projection that is ready, has a definition that still parses and can answer the
 * statement (col/f2/agg/proj/proj.h) stands for some of the base parts under the snapshot (a link of the part as it is now, or of a part whose dead rows can be taken away; the heap shows every address of
 * a sift_col part to every snapshot) and costs less than the scan. The cells of those parts are rolled up into the groups of the query and the rows the deletion vectors have since killed are taken
 * away; every row of the rest of the relation (the parts it does not stand for, the slabs, the partitions with deletes pending) comes from the host's scan and is added. The aggregates are then
 * finished as the groups of the scan finish them (agg/group/group.c), so the answer is the scan's, row for row.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/htup_details.h"
#include "access/relation.h"
#include "access/table.h"
#include "catalog/pg_type_d.h"
#include "utils/builtins.h"
#include "utils/numeric.h"
#include "utils/snapmgr.h"
#include "utils/uuid.h"

#include "agg/win/datebin.h"
#include "col/f2/preagg/measure.h"
#include "col/f2/agg/colstat.h"
#include "col/f2/agg/proj/ctx.h"
#include "col/f2/agg/proj/exec.h"
#include "col/f2/agg/proj/fold.h"
#include "col/f2/agg/proj/key.h"
#include "col/am.h"
#include "core/errctx.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "miscadmin.h"

/* The aggregate as a measure of a projection, with its FILTER: false for what a projection cannot answer, and never with a FILTER left out */
static bool
measure_of(const SiftAggProjHost *h, const SiftAggSpec *spec, const SiftAggCall *a, SiftProjMeasure *m)
{
	static const struct
	{
		SiftAggKind	kind;
		SiftPreaggMeasureFn fn;
	}			map[] = {{SAGG_COUNT_STAR, SPM_COUNT_STAR}, {SAGG_COUNT, SPM_COUNT}, {SAGG_SUM, SPM_SUM}, {SAGG_AVG, SPM_AVG}, {SAGG_MIN, SPM_MIN}, {SAGG_MAX, SPM_MAX},
	{SAGG_COUNT_DISTINCT, SPM_COUNT_DISTINCT}};

	if (sift_agg_class(a->arg.typid) == SAGG_C_TEXT)
		return false;
	if ((a->kind == SAGG_COUNT_DISTINCT || a->kind == SAGG_MIN || a->kind == SAGG_MAX) && !sift_proj_type_supported(a->arg.typid, a->arg.collid, false))
		return false;
	if (a->kind != SAGG_COUNT_STAR && (a->arg.src != SAGG_SRC_ATTR || a->arg.jleaf > 0 || a->arg.jmember > 0 || a->arg.attno <= 0 || a->arg.attno > h->store->natts || h->store->att_first[a->arg.attno] < 0))
		return false;
	for (int i = 0; i < lengthof(map); i++)
		if (map[i].kind == a->kind && a->nxcols == 0)
		{
			*m = (SiftProjMeasure) {.fn = map[i].fn,.leaf = a->kind == SAGG_COUNT_STAR ? -1 : h->store->att_first[a->arg.attno]};
			return a->fclause == 0 || sift_agg_proj_preds_of_quals(h->store, h->rel, list_nth_node(List, spec->filter, a->fclause - 1), m->filter, (int) sift_limit(proj_filter_preds, SIFT_PROJ_FILTER_MAX), &m->nfilter, CurrentMemoryContext);
		}
	return false;
}

/* The leaf of a group key holds its value in a cell that key_datum turns back into a datum of the key's type */
static bool
key_servable(const SiftF2Store *store, const SiftAggCol *k)
{
	int			leaf;

	if (k->src != SAGG_SRC_ATTR || k->jleaf > 0 || k->jmember > 0 || k->attno <= 0 || k->attno > store->natts)
		return false;
	leaf = store->att_first[k->attno];
	if (leaf < 0 || !sift_proj_type_supported(k->typid, k->collid, false))
		return false;

	switch (k->typid)
	{
		case NUMERICOID:
			return store->hints[leaf] == SIFT_CHINT_NUM64;
		case FLOAT4OID:
		case FLOAT8OID:
			/* SIFT_PROJ_AGG refuses float group keys; guard against serving pre-existing ones */
			return false;
		case UUIDOID:
			return store->kinds[leaf] == SIFT_CELL_STR && store->hints[leaf] == SIFT_CHINT_UUID;
		case TEXTOID:
		case VARCHAROID:
		case BYTEAOID:
			return store->kinds[leaf] == SIFT_CELL_STR && store->hints[leaf] == SIFT_CHINT_AUTO;
		default:
			return store->kinds[leaf] == SIFT_CELL_INT && (sift_agg_class(k->typid) == SAGG_C_I32 || sift_agg_class(k->typid) == SAGG_C_I64 || k->typid == BOOLOID);
	}
}

/* Map a SiftAggBin produced for date_trunc() to a SiftProjUnit; false for custom strides/origins. */
static bool
bin_unit(const SiftAggBin *bin, SiftProjUnit *unit)
{
	if (bin->origin != 0 || bin->status != 0)
		return false;
	switch (bin->stride_us)
	{
		case INT64CONST(60000000):
			*unit = SPU_MINUTE;
			return true;
		case INT64CONST(3600000000):
			*unit = SPU_HOUR;
			return true;
		case INT64CONST(86400000000):
			*unit = SPU_DAY;
			return true;
		case SIFT_DATEBIN_MONTH:
			*unit = SPU_MONTH;
			return true;
		default:
			return false;
	}
}

/* The query as the selector sees it; false for what a projection cannot answer (sets, a count(DISTINCT) of several columns, no group, more columns or predicates than a projection has) */
bool
sift_agg_proj_query_of(const SiftAggProjHost *h, const SiftAggSpec *spec, SiftAggProjQuery *q)
{
	*q = (SiftAggProjQuery) {.limit = -1};
	if (h->heap != NULL && h->npreds == 0 && sift_agg_spec_whole_parts(spec))
		return false;
	if (spec->nderive > 0 || spec->jmembers != NIL || spec->vqual != NIL || spec->affine || spec->nsets > 0 || spec->nfuncs > 0 || spec->nkeys > SAGG_P_MAX || spec->naggs > SAGG_P_MAX || h->npreds > SAGG_P_MAX)
		return false;
	for (int i = 0; i < spec->nkeys; i++)
	{
		const SiftAggBin *bin = sift_agg_key_bin(spec, i);
		SiftProjUnit unit = SPU_NONE;

		if (!key_servable(h->store, &spec->key[i]))
			return false;
		if (bin != NULL)
		{
			if (spec->key[i].typid != TIMESTAMPOID || !bin_unit(bin, &unit))
				return false;
			q->group[q->ngroup++] = (SiftProjKey) {.leaf = h->store->att_first[spec->key[i].attno], .fn = SPF_TRUNC, .unit = unit};
		}
		else
			q->group[q->ngroup++] = (SiftProjKey) {.leaf = h->store->att_first[spec->key[i].attno], .fn = SPF_COLUMN};
	}
	for (int j = 0; j < spec->naggs; j++)
		if (!measure_of(h, spec, &spec->agg[j], &q->agg[q->nagg++]))
			return false;
	for (int k = 0; k < h->npreds; k++)
		q->pred[q->npred++] = sift_agg_proj_query_pred(&h->preds[k]);
	return true;
}

typedef struct FoldIO
{
	SiftProjFold *fold;
	SiftCell   *buf;
} FoldIO;

static void
stored_row(void *arg, const SiftRowBuf *rows, int r)
{
	FoldIO	   *io = arg;

	for (int i = 0; i < io->fold->nlay; i++)
		io->buf[i] = sift_rowbuf_cell(rows, i, r);
	sift_proj_fold_stored(io->fold, io->buf);
}

static void
dead_row(void *arg, const SiftRowBuf *rows, int r)
{
	FoldIO	   *io = arg;

	for (int c = 0; c < io->fold->ncols; c++)
		io->buf[c] = sift_rowbuf_cell(rows, c, r);
	sift_proj_fold_dead(io->fold, io->buf);
}

static void
live_row(void *arg, uint64 tid, const SiftCell *row)
{
	sift_proj_fold_live(arg, row);
}

static Datum
int_datum(Oid typid, int64 x)
{
	switch (typid)
	{
		case INT2OID:
			return Int16GetDatum((int16) x);
		case INT4OID:
		case DATEOID:
			return Int32GetDatum((int32) x);
		case BOOLOID:
			return BoolGetDatum(x != 0);
		default:
			return Int64GetDatum(x);
	}
}

typedef struct SiftProjStream
{
	SiftProjCube *cube;
	uint64		ngroups;
	uint64		n;
	uint64		cur;
	int			nkeys;
	int			naggs;
	bool		constant_groups;
	bool		headerless;
	uint8		key_scales[SIFT_PROJ_MAX_COLS];
	SiftAggCol	key[SIFT_PROJ_MAX_COLS];
	SiftAggCall agg[SIFT_PROJ_MAX_COLS];
	SiftPreaggMeasure empty_st[SIFT_PROJ_MAX_COLS];
} SiftProjStream;

static Datum
key_datum(const SiftProjStream *s, int k, const SiftCell *c, bool *isnull)
{
	const SiftAggCol *col = &s->key[k];

	*isnull = c->isnull;
	if (c->isnull)
		return (Datum) 0;
	switch (col->typid)
	{
		case NUMERICOID:
			return sift_agg_scaled_numeric((SiftI128) {.lo = (uint64) c->i,.hi = c->i < 0 ? -1 : 0}, s->key_scales[k]);
		case FLOAT4OID:
			return Float4GetDatum((float4) c->f);
		case FLOAT8OID:
			return Float8GetDatum(c->f);
		case UUIDOID:
			return UUIDPGetDatum((pg_uuid_t *) memcpy(palloc(UUID_LEN), c->s, UUID_LEN));
		case BYTEAOID:
			return s->headerless ? sift_f2_bare_datum_of(BYTEAOID, c->s, c->slen, CurrentMemoryContext) : PointerGetDatum(memcpy(palloc(c->slen), c->s, c->slen));
		case TEXTOID:
		case VARCHAROID:
			return PointerGetDatum(cstring_to_text_with_len(c->s, c->slen));
		default:
			return int_datum(col->typid, c->i);
	}
}

static SiftProjStream *
stream_open(const SiftF2Store *store, const SiftAggSpec *spec, SiftProjCube *cube, MemoryContext cx)
{
	const uint64 ngroups = sift_proj_cube_ngroups(cube);
	const uint64 n = Max(ngroups, (uint64) (spec->nkeys == 0 && !spec->constant_groups));
	SiftProjStream *s = MemoryContextAllocZero(cx, sizeof(SiftProjStream));

	MemoryContextSetParent(sift_proj_cube_cx(cube), cx);
	s->cube = cube;
	s->ngroups = ngroups;
	s->n = n;
	s->nkeys = spec->nkeys;
	s->naggs = spec->naggs;
	s->constant_groups = spec->constant_groups;
	s->headerless = store->headerless;
	for (int k = 0; k < spec->nkeys; k++)
	{
		s->key[k] = spec->key[k];
		s->key_scales[k] = store->scales[store->att_first[spec->key[k].attno]];
	}
	for (int j = 0; j < spec->naggs; j++)
		s->agg[j] = spec->agg[j];
	return s;
}

static Datum
agg_datum(const SiftAggCall *a, const SiftProjGroup *g, const SiftPreaggMeasure *st, bool *isnull)
{
	SiftI128	sum = {.lo = (uint64) st->u.i.sum_lo,.hi = st->u.i.sum_hi};

	*isnull = false;
	switch (a->kind)
	{
		case SAGG_COUNT_STAR:
			return Int64GetDatum(a->fclause != 0 ? st->count_nonnull : g->rows);
		case SAGG_COUNT:
		case SAGG_COUNT_DISTINCT:
			return Int64GetDatum(st->count_nonnull);
		case SAGG_SUM:
		case SAGG_AVG:
			*isnull = st->count_nonnull == 0;
			if (st->count_nonnull == 0)
				return (Datum) 0;
			if (a->kind == SAGG_AVG)
				return DirectFunctionCall2(numeric_div, sift_agg_scaled_numeric(sum, a->arg.scale), NumericGetDatum(int64_to_numeric(st->count_nonnull)));
			if (a->restype == INT8OID)
			{
				if ((sum.hi == 0 && (int64) sum.lo >= 0) || (sum.hi == -1 && (int64) sum.lo < 0))
					return Int64GetDatum((int64) sum.lo);
				ereport(ERROR, (errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE), errmsg("bigint out of range")));
			}
			return sift_agg_scaled_numeric(sum, a->arg.scale);
		default:
			*isnull = st->count_nonnull == 0;
			if (*isnull)
				return (Datum) 0;
			if (a->arg.typid == FLOAT4OID)
				return Float4GetDatum((float4) sift_preagg_extreme_f8(st, a->kind == SAGG_MIN));
			if (a->arg.typid == FLOAT8OID)
				return Float8GetDatum(sift_preagg_extreme_f8(st, a->kind == SAGG_MIN));
			{
				const int64 v = sift_preagg_extreme_i64(st, a->kind == SAGG_MIN);

				if (a->arg.typid == NUMERICOID)
					return sift_agg_scaled_numeric((SiftI128) {.lo = (uint64) v,.hi = v < 0 ? -1 : 0}, a->arg.scale);
				return int_datum(a->arg.typid, v);
			}
	}
}

/* The leaves a scan of the rest has to decode: the groups, the measures and the predicates of the statement */
static int
rest_leaves(const SiftAggProjQuery *q, int *leaves)
{
	int			all[3 * SAGG_P_MAX + SAGG_P_MAX * SIFT_PROJ_FILTER_MAX],
				na = 0,
				n = 0;

	for (int i = 0; i < q->ngroup; i++)
		all[na++] = q->group[i].leaf;
	for (int j = 0; j < q->nagg; j++)
		if (q->agg[j].leaf >= 0)
			all[na++] = q->agg[j].leaf;
	for (int k = 0; k < q->npred; k++)
		all[na++] = q->pred[k].leaf;
	for (int j = 0; j < q->nagg; j++)
		for (int f = 0; f < q->agg[j].nfilter && na < lengthof(all); f++)
			all[na++] = q->agg[j].filter[f].leaf;
	for (int i = 0; i < na; i++)
	{
		bool		seen = false;

		for (int j = 0; j < n; j++)
			seen |= leaves[j] == all[i];
		if (!seen)
			leaves[n++] = all[i];
	}
	return n;
}

/* The cube of the statement: the cells of every part the projection stands for, the dead rows of those taken away, the rows of the rest added; false when it cannot be exact or outgrows work_mem */
static bool
fold_sources(const SiftAggProjCtx *c, const SiftAggProjSource *src, const SiftProjRollup *map, const SiftAggProjQuery *q, const SiftProjSpec *qspec, SiftProjFold **out, SiftProjResult *res)
{
	const SiftAggProjHost *h = c->h;
	SiftProjPartSpec *pps = palloc(sizeof(SiftProjPartSpec));
	SiftProjFold *f;
	FoldIO		io;
	int			leaves[3 * SAGG_P_MAX + SAGG_P_MAX * SIFT_PROJ_FILTER_MAX],
				nleaves = rest_leaves(q, leaves),
				nskip;
	uint64	   *skip = sift_agg_proj_served_gens(c, src, &nskip);
	MemoryContext pcx = sift_mem_allocset_create(CurrentMemoryContext, "sift proj part");

	sift_proj_part_spec(h->store, &src->def->spec, &c->cols, pps);
	f = sift_proj_fold_new(qspec, &src->def->spec, pps->lay, pps->nlay, map, h->preds, h->npreds, h->store->ncols, &c->cols);
	io = (FoldIO) {f, palloc(Max(Max(pps->nlay, h->store->ncols), 1) * sizeof(SiftCell))};
	*out = f;
	for (int i = 0; i < c->base.n && f->ok; i++)
	{
		MemoryContext old;
		const SiftProjLink *l;
		const SiftProjLink *end = src->parts.links + src->parts.nlinks;

		if (src->serve[i].serve == SPS_BASE)
			continue;
		CHECK_FOR_INTERRUPTS();
		old = MemoryContextSwitchTo(pcx);
		l = sift_proj_link_of(&src->parts, c->base.part[i].part_gen);
		for (; l != NULL && l < end && l->src_gen == c->base.part[i].part_gen; l++)
		{
			sift_proj_scan_part(h->rel, sift_agg_proj_part_of(src, l->proj_gen), SIFT_PROJ_PART_ID, &pps->spec, false, stored_row, &io);
			res->nparts++;
		}
		if (src->serve[i].serve == SPS_OVERLAY)
		{
			sift_agg_host_overlay_rows(h, &c->base, i, sift_proj_link_of(&src->parts, c->base.part[i].part_gen), dead_row, &io);
			res->nsubtracted++;
		}
		MemoryContextSwitchTo(old);
		MemoryContextReset(pcx);
	}
	MemoryContextDelete(pcx);
	res->nbase = c->base.n - nskip;
	if (!f->ok || !sift_agg_host_scan_rest(h, c->plan, skip, nskip, leaves, nleaves, live_row, f))
		return false;
	res->nrest_rows = f->nlive;
	return sift_proj_fold_finish(f);
}

static bool
sift_agg_proj_serve_agg(const SiftAggProjHost *h, const SiftAggSpec *spec, MemoryContext cx, SiftProjResult *out)
{
	SiftAggProjQuery q;
	SiftAggProjCtx c;
	SiftAggProjChoice ch;
	SiftProjSpec qspec = {.kind = SIFT_PROJ_AGG};
	SiftProjFold *fold = NULL;
	MemoryContext work_cx;
	MemoryContext old;
	bool		ok = false;

	*out = (SiftProjResult) {0};
	if (!sift_agg_proj_query_of(h, spec, &q))
		return false;
	work_cx = sift_mem_allocset_create(cx, "sift proj serve");
	old = MemoryContextSwitchTo(work_cx);
	if (sift_agg_proj_ctx_open(&c, h, SIFT_PROJ_AGG))
	{
		ch = sift_agg_proj_ctx_choose(&c, &q);
		if (ch.cand >= 0)
		{
			qspec.nkeys = q.ngroup;
			memcpy(qspec.key, q.group, q.ngroup * sizeof(SiftProjKey));
			qspec.nmeas = q.nagg;
			memcpy(qspec.meas, q.agg, q.nagg * sizeof(SiftProjMeasure));
			ok = fold_sources(&c, &c.src[ch.cand], &ch.rollup, &q, &qspec, &fold, out);
			if (ok)
			{
				SiftProjStream *s = stream_open(h->store, spec, fold->cube, cx);

				fold->cube = NULL;
				out->stream = s;
				out->natts = spec->nkeys + spec->naggs;
				out->nrows = (int) s->n;
				out->used = true;
				strlcpy(out->name, c.src[ch.cand].ref->name, sizeof(out->name));
			}
			sift_proj_fold_free(fold);
		}
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(work_cx);
	return ok;
}

static bool
serve_keys(SiftAggProjHost *h, const SiftAggSpec *spec, MemoryContext cx, SiftProjResult *out)
{
	SiftProjPred *preds;

	*out = (SiftProjResult) {0};
	if (!sift_proj_relation_has(h->rel))
		return false;
	h->store = sift_f2_store_open(h->rel);
	if (!sift_agg_proj_preds_of_keys(h->store, RelationGetDescr(h->rel), h->keys, h->nkeys, &preds, cx))
		return false;
	h->preds = preds;
	h->npreds = h->nkeys;
	return sift_agg_proj_serve_agg(h, spec, cx, out);
}

bool
sift_agg_proj_serve(const SiftAggSpec *spec, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap, MemoryContext cx, SiftProjResult *out)
{
	SiftAggProjHost h = {.rel = index,.heap = heap,.snap = snap,.keys = keys,.nkeys = nkeys};

	return serve_keys(&h, spec, cx, out);
}

bool
sift_agg_proj_serve_table(const SiftAggSpec *spec, Relation rel, ScanKey keys, int nkeys, Snapshot snap, MemoryContext cx, SiftProjResult *out)
{
	SiftAggProjHost h = {.rel = rel,.snap = snap,.keys = keys,.nkeys = nkeys};

	return serve_keys(&h, spec, cx, out);
}

bool
sift_agg_proj_next(SiftProjResult *r, Datum *values, bool *isnull)
{
	SiftProjStream *s = r->stream;
	SiftProjGroup empty = {.st = s != NULL ? s->empty_st : NULL};
	const SiftProjGroup *g;

	if (s == NULL || s->cur >= s->n)
	{
		if (s != NULL && s->cube != NULL)
		{
			sift_proj_cube_free(s->cube);
			s->cube = NULL;
		}
		return false;
	}
	g = s->cur < s->ngroups ? sift_proj_cube_group(s->cube, s->cur) : &empty;
	for (int k = 0; k < s->nkeys; k++)
		values[k] = key_datum(s, k, &g->key[k], &isnull[k]);
	for (int j = 0; j < s->naggs; j++)
		values[s->nkeys + j] = agg_datum(&s->agg[j], g, &g->st[j], &isnull[s->nkeys + j]);
	s->cur++;
	r->next++;
	if (s->cur >= s->n && s->cube != NULL)
	{
		sift_proj_cube_free(s->cube);
		s->cube = NULL;
	}
	return true;
}

static void
fill_plan_est(const SiftAggProjCtx *c, const SiftAggProjSource *src, SiftProjPlanEst *out)
{
	const SiftProjLink *end = src->parts.links + src->parts.nlinks;

	memset(out, 0, sizeof(*out));
	strlcpy(out->name, src->ref->name, sizeof(out->name));
	sift_agg_proj_rest_size(c, src, &out->base_rows, &out->base_bytes);
	for (int i = 0; i < c->base.n; i++)
	{
		const SiftProjLink *l;

		if (src->serve[i].serve == SPS_BASE)
		{
			out->nbase++;
			continue;
		}
		out->nserved++;
		for (l = sift_proj_link_of(&src->parts, c->base.part[i].part_gen);
			 l != NULL && l < end && l->src_gen == c->base.part[i].part_gen; l++)
		{
			const SiftPartDesc *pp = sift_agg_proj_part_of(src, l->proj_gen);

			if (pp != NULL)
			{
				out->proj_rows += (double) pp->nrows;
				out->proj_bytes += (double) pp->nbytes;
			}
		}
		if (src->serve[i].serve == SPS_OVERLAY)
			out->dead_rows += (double) c->base.part[i].ndead;
	}
}

bool
sift_agg_proj_plan_agg(Oid relid, bool is_table, const SiftAggSpec *spec, SiftProjPlanEst *out)
{
	Snapshot	snap;
	Relation	rel;
	Relation	heap = NULL;
	MemoryContext pcx,
				old;
	SiftAggProjHost h;
	SiftProjPred *preds = NULL;
	SiftAggProjQuery q;
	SiftAggProjCtx c;
	SiftAggProjChoice ch;
	int			npreds = 0;
	bool		matched = false;

	if (spec->nparts > 0 || spec->ext != NULL || OidIsValid(spec->text_indexoid) || spec->rows || spec->jsonqual != NIL ||
		spec->nderive > 0 || spec->jmembers != NIL || spec->vqual != NIL || spec->affine ||
		spec->nsets > 0 || spec->nfuncs > 0 || spec->nkeys > SAGG_P_MAX || spec->naggs > SAGG_P_MAX ||
		list_length(spec->indexqual) > SAGG_P_MAX)
		return false;
	snap = ActiveSnapshotSet() ? GetActiveSnapshot() : GetTransactionSnapshot();
	if (snap == NULL)
		return false;
	rel = relation_open(relid, AccessShareLock);
	if (!sift_proj_relation_has(rel))
	{
		relation_close(rel, AccessShareLock);
		return false;
	}
	if (!is_table)
		heap = table_open(rel->rd_index->indrelid, AccessShareLock);
	pcx = sift_mem_allocset_create(CurrentMemoryContext, "sift proj plan");
	old = MemoryContextSwitchTo(pcx);
	h = (SiftAggProjHost) {.rel = rel,.store = sift_f2_store_open(rel),.heap = heap,.snap = snap};
	if (sift_agg_proj_preds_of_indexqual(h.store, rel, spec->indexqual, &preds, &npreds, pcx))
	{
		h.preds = preds;
		h.npreds = npreds;
		if (sift_agg_proj_query_of(&h, spec, &q) && sift_agg_proj_ctx_open_ro(&c, &h, SIFT_PROJ_AGG))
		{
			ch = sift_agg_proj_ctx_choose(&c, &q);
			if (ch.cand >= 0)
			{
				fill_plan_est(&c, &c.src[ch.cand], out);
				matched = true;
			}
		}
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(pcx);
	if (heap != NULL)
		table_close(heap, AccessShareLock);
	relation_close(rel, AccessShareLock);
	return matched;
}
