/*
 * f2sec.c - the modes of the f2granule target that read what a Format 2 part and a scope object keep besides the granules (f2sec.h):
 *
 *   part        a part image as object storage serves it (sift_part_open_desc of a remote part: col/f2/part/format.c), every section read with its checksum, the pre-aggregates
 *               (SEC_PREAGG v2, col/f2/preagg/v2_read.c) of every cube and granule, and the skipping indexes (SEC_SKIP_INDEX, sift_skip_check); arg bit 0 makes the header name the part
 *               and the checksums of the sections match, so that what is behind them is read
 *   scope_obj   a scope object (sift_scope_meta_open, col/f2/cube/object.c and map_meas.c): its roots, nodes, cubes, references, part map and entity-month lookups
 *   dayblock    the day cubes of a scope: arg 0 the days of a node (sift_l1_days_read), 1 the excluded rows (sift_l1_excl_read), 2 a day block of a month
 *               (sift_dayblock_unpack_to_table, the entry in the first bytes) (col/f2/cube/dayblock.c)
 *   ent_month   a SEC_SCOPE_ENTITY_MONTH section (col/f2/cube/ent_month_read.c) merged into a new one; its seeds come from the accumulator of col/f2/cube/ent_month.c
 */
#include "postgres.h"

#include <stdlib.h>

#include "col/f2/cube/meta.h"
#include "col/f2/cube/record.h"
#include "col/f2/cube/int.h"
#include "col/f2/part/format.h"
#include "col/f2/part/tags.h"
#include "col/f2/preagg/stats_test.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/tier/tier.h"
#include "col/skip/skip.h"
#include "host_pg/ffi_pg.h"
#include "f2sec.h"
#include "shim.h"
#include "../unit/col/granule/fixture.h"

#ifdef SIFT_TESTING
SiftPreaggRefreshStats sift_preagg_refresh_stats;
#endif

#define PART_GEN	7
#define PART_ID		3
#define MAX_WALK	64
#define MAX_REFS	(1U << 16)

static const uint8 *part_img;
static uint32 part_len;

/* Object storage holds the input: the image is the part, and the bytes of its stream are read from the same input */
void
sift_tier_host_open(Relation rel, const SiftPartDesc *d, char **image, uint32 *image_len, SiftTierRemote **remote)
{
	*remote = palloc0(sizeof(SiftTierRemote));
	(*remote)->ref.part_id = PART_ID;
	*image = (char *) part_img;
	*image_len = part_len;
}

void
sift_tier_host_read(Relation rel, SiftTierRemote *remote, uint64 off, uint64 len, void *dst)
{
	if (off > part_len || len > part_len - off)
		ereport(ERROR, (errcode(ERRCODE_INDEX_CORRUPTED), errmsg("sift: a read of %llu bytes at %llu is past the object of %u bytes",
																	(unsigned long long) len, (unsigned long long) off, part_len)));
	memcpy(dst, part_img + off, len);
}

typedef struct F2SecStorReq
{
	uint64		u64s[6];
	int64		i64s[2];
	double		f64s[2];
	void	   *p[8];
	uint32		u32s[8];
	int32		i32s[8];
} F2SecStorReq;

/* Intercept Rust's tier host open/read op5 so remote parts read directly from the fuzz input. */
SiftStatus
sift_pg_f2_stor_op5(F2SecStorReq *r, SiftErrBuf *err)
{
	SiftStatus	st;

	SIFT_HOST_TRY(err, st)
	{
		int32		k = r->i32s[0];
		Relation	rel = (Relation) r->p[0];

		if (k == 3)
		{
			SiftPartDesc d = {.part_gen = r->u64s[0]};
			char	   *image = NULL;
			uint32		image_len = 0;
			SiftTierRemote *rem = NULL;

			sift_tier_host_open(rel, &d, &image, &image_len, &rem);
			*r = (F2SecStorReq) {.p = {rel, image, rem}, .u32s = {image_len, rem->ref.part_id}};
		}
		else if (k == 4)
		{
			SiftTierRemote *rem = (SiftTierRemote *) r->p[1];

			if (r->i32s[1] == 0)
				r->p[2] = NULL;
			else if (r->i32s[1] == 2)
			{
				const SiftByteRange *ranges = (const SiftByteRange *) r->p[2];
				char	   *dst = (char *) r->p[3];

				for (int i = 0; i < r->i32s[2]; i++)
				{
					sift_tier_host_read(rel, rem, ranges[i].off, ranges[i].len, dst);
					dst += ranges[i].len;
				}
			}
			else
				sift_tier_host_read(rel, rem, r->u64s[0], r->u64s[1], r->p[2]);
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

/* The header names the part the reader opens, and the checksum of each section whose bytes are in the input is theirs */
static void
part_fix(uint8 *p, uint32 len)
{
	SiftPartHeaderData *h = (SiftPartHeaderData *) p;
	uint32		dir = h->secdir_off;
	uint16		nsec = h->nsec;

	h->part_gen = PART_GEN;
	h->part_id = PART_ID;
	if (dir != sizeof(*h) || (uint64) nsec * sizeof(SiftSecDirEntry) > len - dir)
		return;
	for (int i = 0; i < nsec; i++)
	{
		SiftSecDirEntry *s = (SiftSecDirEntry *) (p + dir) + i;

		if (s->off <= len && s->len <= len - s->off)
			s->crc32c = sift_crc32c(p + s->off, s->len);
	}
}

void
part_run(void *a)
{
	Job		   *j = a;
	Relation	rel = granule_fixture_rel();
	SiftPartDesc d = {.part_gen = PART_GEN,.ext_flags = SIFT_PART_EXT_REMOTE};
	SiftPart   *part;
	SiftPreaggPart *pp;

	if (j->len < sizeof(SiftPartHeaderData))
		return;
	if (j->arg & 1)
		part_fix(j->p, j->len);
	part_img = j->p;
	part_len = j->len;
	part = sift_part_open_desc(rel, &d, PART_ID);
	for (int i = 0; i < part->hdr.nsec; i++)
	{
		uint64		len;

		pfree(sift_part_read_section(rel, part, part->secdir[i].tag, &len));
	}
	if ((pp = sift_preagg_part_open(rel, part)) != NULL)
		for (int k = 0; k < pp->hdr.ncubes; k++)
			for (uint32 g = 0; g < Min(pp->hdr.ngranules, MAX_WALK); g++)
			{
				SiftPreaggGran gran;

				sift_preagg_gran_read(rel, pp, k, g, &gran);
			}
	sift_skip_check(rel, part);
}

static void
refs_of_key(const SiftScopeMeta *m, const SiftScopeL2Root *r)
{
	uint32		n = sift_scope_key_refs(m, r, NULL);

	if (n <= MAX_REFS)
		(void) sift_scope_key_refs(m, r, palloc(Max(n, 1) * sizeof(SiftScopeGranRef)));
}

static void
scope_walk(const SiftScopeMeta *m)
{
	SiftScopeCubeAcc *acc = palloc0(sizeof(SiftScopeCubeAcc));
	uint64		gen;
	uint32		gid;

	for (uint32 i = 0; i < Min(m->hdr.nkeys, MAX_WALK); i++)
	{
		SiftScopeL2Root rb, fb;
		const SiftScopeL2Root *r = sift_scope_root_at(m, i, &rb);

		if (sift_scope_key_cube(m, r, SIFT_SCOPE_NO_MONTH, acc))
			sift_scube_free(acc);
		refs_of_key(m, r);
		(void) sift_scope_l2_find(m, r->scope_key, &fb);
	}
	for (uint32 i = 0; i < Min(m->hdr.nl1_nodes, MAX_WALK); i++)
	{
		SiftScopeL1Node nb;
		const SiftScopeL1Node *n = sift_scope_node_at(m, i, &nb);

		if (sift_scope_node_cube(m, n, SIFT_SCOPE_NO_MONTH, acc))
			sift_scube_free(acc);
		(void) sift_scope_node_refs(m, n, palloc(Max(n->nrefs, 1) * sizeof(SiftScopeGranRef)));
	}
	for (uint32 g = 0; g < Min(m->hdr.total_granules, MAX_WALK); g++)
		(void) sift_scope_gidx_part(m, g, &gen, &gid);
	if (m->entity_month.len > 0)
		for (int64 e = -1; e < 4; e++)
			if (sift_scope_entity_month_cube(m, e, PG_INT32_MIN + 1, PG_INT32_MAX, true, true, acc->shape, acc))
				sift_scube_free(acc);
}

void
scope_obj_run(void *a)
{
	Job		   *j = a;
	SiftScopeMeta *m = palloc0(sizeof(SiftScopeMeta));

	if (!sift_scope_meta_open(m, (const char *) j->p, j->len))
		return;
	scope_walk(m);
	sift_scope_meta_close(m);
}

void
dayblock_run(void *a)
{
	Job		   *j = a;
	SiftScopeDayTable days;
	SiftScopeMonthTable months;
	SiftScopeCubeAcc *all = palloc0(sizeof(SiftScopeCubeAcc));
	SiftScopeDayBlockEntry e;

	sift_sday_init(&days);
	sift_smonth_init(&months);
	switch (j->arg % 3)
	{
		case 0:
			(void) sift_l1_days_read((const char *) j->p, j->len, &days);
			break;
		case 1:
			(void) sift_l1_excl_read((const char *) j->p, j->len, all, &months, &days);
			break;
		default:
			if (j->len < sizeof(e))
				return;
			memcpy(&e, j->p, sizeof(e));
			e.len = j->len - sizeof(e);
			if (!(e.flags & SIFT_DAYBLOCK_LZ4))
				e.raw_len = e.len;
			(void) sift_dayblock_unpack_to_table((const char *) j->p + sizeof(e), &e, &days);
	}
	sift_sday_free(&days);
	sift_smonth_free(&months);
}

static void
append_str(void *arg, const void *bytes, uint64 n)
{
	appendBinaryStringInfo((StringInfo) arg, bytes, n);
}

void
ent_month_run(void *a)
{
	Job		   *j = a;
	SiftScopeSection sec = {.p = (const char *) j->p,.len = j->len};
	StringInfoData out;
	SiftScopeWrite w = {.append = append_str,.arg = &out};

	initStringInfo(&out);
	if (sift_em_nentries(&sec) > 0)
		sift_em_merge_sections(&sec, 1, &w);
}

/* ---- the seeds, from the writers ---- */

static SiftScopeCubeAcc *
seed_cube(uint64 rows, int64 t)
{
	SiftScopeCubeAcc *acc = palloc0(sizeof(SiftScopeCubeAcc));

	acc->row_count = rows;
	acc->time_min = t;
	acc->time_max = t + 3600;
	acc->has_time = true;
	return acc;
}

static void
put_sec(StringInfo obj, SiftScopeSecEntry *dir, int *n, uint16 tag, const void *p, uint32 len)
{
	while (obj->len % 8)
		appendStringInfoChar(obj, 0);
	dir[*n] = (SiftScopeSecEntry) {.tag = tag,.off = obj->len,.len = len};
	appendBinaryStringInfo(obj, p, len);
	(*n)++;
}

/* A section with a footer of count records of rec bytes (zeros), the pool before them empty */
static void
put_footer_sec(StringInfo obj, SiftScopeSecEntry *dir, int *n, uint16 tag, uint32 count, uint32 rec)
{
	uint32		len = count * rec + 16;
	char	   *b = palloc0(len);
	uint32		f[2] = {count, 0};

	memcpy(b + len - 16, f, 8);
	put_sec(obj, dir, n, tag, b, len);
}

/* A scope object of nkeys keys (zeroed roots, one key fence) and as many nodes, with no slices, rings or months */
static void
gen_scope_obj(const char *dir, int mode, uint32 nkeys)
{
	StringInfoData obj;
	SiftScopeSecEntry secs[SIFT_SCOPE_SECTIONS_CAP];
	int			n = 0;
	char		hdr[sizeof(SiftScopeMetaHeader) + sizeof(SiftScopePartMapEntry)] = {0};
	SiftScopeMetaHeader *h = (SiftScopeMetaHeader *) hdr;
	SiftScopePartMapEntry pm = {.part_gen = PART_GEN,.ngranules = 4};
	int64		fence = 0;
	SiftScopeTrailer tr = {.magic = SIFT_SCOPE_META_MAGIC};
	char		name[32];

	h->magic = SIFT_SCOPE_META_MAGIC;
	h->version = SIFT_SCOPE_META_VER;
	h->flags = SIFT_SMETA_VAR_TOPK | SIFT_SMETA_TOPK_DELTA;
	h->time_leaf = -1;
	h->nkeys = nkeys;
	h->nl1_nodes = nkeys;
	h->nparts = 1;
	h->total_granules = 4;
	memcpy(hdr + sizeof(*h), &pm, sizeof(pm));
	initStringInfo(&obj);
	put_sec(&obj, secs, &n, SEC_SCOPE_HDR, hdr, sizeof(hdr));
	put_sec(&obj, secs, &n, SEC_SCOPE_DICT, "", 0);
	put_footer_sec(&obj, secs, &n, SEC_SCOPE_L0_SLICE, 0, sizeof(SiftScopeL0SliceEntry));
	put_footer_sec(&obj, secs, &n, SEC_SCOPE_L1, nkeys, sizeof(SiftScopeL1Node));
	put_sec(&obj, secs, &n, SEC_SCOPE_TOPK, "", 0);
	put_sec(&obj, secs, &n, SEC_SCOPE_MONTHMAP, "", 0);
	put_footer_sec(&obj, secs, &n, SEC_SCOPE_L2, nkeys, sizeof(SiftScopeL2Root));
	put_sec(&obj, secs, &n, SEC_SCOPE_KEYDIR, &fence, nkeys > 0 ? sizeof(fence) : 0);
	while (obj.len % 8)
		appendStringInfoChar(&obj, 0);
	tr.nsec = n;
	tr.dir_off = obj.len;
	appendBinaryStringInfo(&obj, (const char *) secs, n * sizeof(SiftScopeSecEntry));
	appendBinaryStringInfo(&obj, (const char *) &tr, sizeof(tr));
	snprintf(name, sizeof(name), "scope-obj-%u", nkeys);
	fz_emit(dir, name, mode, 0, obj.data, obj.len);
}

static void
gen_dayblocks(const char *dir, int mode)
{
	SiftScopeDayTable days;
	SiftScopeMonthTable months;
	SiftScopeCubeAcc *c = seed_cube(5, 86400 * 10);
	StringInfoData out, blk;
	SiftScopeWrite w = {.append = append_str,.arg = &blk};
	SiftScopeDayBlockEntry e = {0};
	const int32 month = 300,
				day0 = sift_scope_day_of(sift_scope_month_start(month));

	sift_sday_init(&days);
	sift_smonth_init(&months);
	for (int32 d = 0; d < 6; d++)
		sift_sday_merge_cube(&days, c->shape, day0 + d * 3, c, NULL);
	sift_smonth_merge_cube(&months, c->shape, month, c, NULL);
	initStringInfo(&out);
	sift_l1_days_write(&days, &out);
	fz_emit(dir, "days", mode, 0, out.data, out.len);
	resetStringInfo(&out);
	sift_l1_excl_write(c, &months, &days, &out);
	fz_emit(dir, "excl", mode, 1, out.data, out.len);
	initStringInfo(&blk);
	sift_sday_sort(&days);
	sift_dayblock_pack_month(0, month, &days, 0, days.n, &w, 0, &e);
	resetStringInfo(&out);
	appendBinaryStringInfo(&out, (const char *) &e, sizeof(e));
	appendBinaryStringInfo(&out, blk.data, blk.len);
	fz_emit(dir, "dayblock", mode, 2, out.data, out.len);
}

static void
gen_ent_month(const char *dir, int mode)
{
	SiftEntityMonthAcc *em = sift_em_begin(CurrentMemoryContext, (SiftScopeShape) {0}, NULL, 1 << 20, 0);
	SiftScopeCubeAcc *c = seed_cube(3, 0);
	StringInfoData out;
	SiftScopeWrite w = {.append = append_str,.arg = &out};

	for (int64 e = 0; e < 40; e++)
		sift_em_add_cube(em, e * 7 - 20, 590 + (int32) (e % 5), (uint8) (e % 2), c);
	initStringInfo(&out);
	if (!sift_em_finish(em, &w))
		abort();
	fz_emit(dir, "ent-month", mode, 0, out.data, out.len);
}

/* A part of two granules in memory: a pre-aggregate cube of all rows with an empty granule and one cell, and the skipping indexes of one integer column */
static void
gen_part(const char *dir, int mode)
{
	enum { ROWS = 64, NG = 2 };
	int64		v[ROWS];
	SiftColIn	col = {.kind = SIFT_CELL_INT,.i = v,.hint = SIFT_CHINT_AUTO};
	SiftRows	rows = {.nrows = ROWS,.ncols = 1,.cols = &col};
	int			gstart[NG + 1] = {0, ROWS / 2, ROWS};
	SiftAuxBudget aux = {.cap = UINT64_MAX,.rem = UINT64_MAX,.d_total = UINT64_MAX / 2,.d_comp = UINT64_MAX / 2,.nrows = SIFT_AUX_SKIP_MIN_ROWS};
	SiftPartBuf skip = {0};
	SiftPreaggCubeDesc cd = {.gran_dir_off = sizeof(SiftPreaggSecHdr) + sizeof(SiftPreaggCubeDesc)};
	SiftPreaggSecHdr ph = {.magic = SIFT_PREAGG_MAGIC,.version = SIFT_PREAGG_VERSION,.ncubes = 1,.ngranules = NG,.cubes_off = sizeof(SiftPreaggSecHdr)};
	uint32		gdir[NG + 1] = {0, 0, 1};
	StringInfoData pa;
	SiftSecInput secs[2];
	SiftPartIn	in = {.part_id = PART_ID,.part_gen = PART_GEN,.ncols = 1,.nrows = ROWS,.ngranules = NG,.granule_rows = ROWS / NG,.sections = secs,.nsections = 2};
	SiftPartDesc d;
	SiftPart   *part;

	for (int r = 0; r < ROWS; r++)
		v[r] = r * 3 % 41;
	if (!sift_skip_build(&rows, gstart, NG, NULL, NULL, &aux, &skip))
		abort();
	cd.cells_off = cd.gran_dir_off + sizeof(gdir);
	initStringInfo(&pa);
	appendBinaryStringInfo(&pa, (const char *) &ph, sizeof(ph));
	appendBinaryStringInfo(&pa, (const char *) &cd, sizeof(cd));
	appendBinaryStringInfo(&pa, (const char *) gdir, sizeof(gdir));
	appendStringInfoSpaces(&pa, sift_pag_cell_size(&cd));
	secs[0] = (SiftSecInput) {.tag = SEC_PREAGG,.data = pa.data,.len = pa.len};
	secs[1] = (SiftSecInput) {.tag = SEC_SKIP_INDEX,.data = skip.data,.len = skip.len};
	part = sift_part_in_memory(granule_fixture_rel(), &in, &d);
	fz_emit(dir, "part", mode, 0, part->inline_payload, part->inline_len);
	fz_emit(dir, "part-fixed", mode, 1, part->inline_payload, part->inline_len);
}

void
f2sec_gen(const char *dir, int mode_part)
{
	gen_part(dir, mode_part);
	gen_scope_obj(dir, mode_part + 1, 0);
	gen_scope_obj(dir, mode_part + 1, 1);
	gen_dayblocks(dir, mode_part + 2);
	gen_ent_month(dir, mode_part + 3);
}
