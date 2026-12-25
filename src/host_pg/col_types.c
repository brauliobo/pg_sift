/*
 * src/host_pg/col_types.c - PostgreSQL datum/type conversion hooks for col.
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "core/cachebudget.h"
#include <math.h>
#include <sys/socket.h>
#include "access/tupmacs.h"
#include "lib/ilist.h"
#include "storage/ipc.h"
#include "utils/date.h"
#include "utils/fmgrprotos.h"
#include "utils/inet.h"
#include "utils/numeric.h"
#include "utils/rangetypes.h"
#include "utils/typcache.h"
#include "utils/uuid.h"
#include "col/api/predicate.h"
#include "col/cluster.h"
#include "core/damage.h"
#include "core/shm/budget.h"
#include "utils/relfilenumbermap.h"
#include "agg/stats.h"
#include "col/f1/seg/int.h"
static Datum
flip7_numeric_pow10(int scale) {
	static Datum pow10[SIFT_COL_MAX_WIDE_SCALE + 1];
	if (pow10[scale] == (Datum) 0) {
		MemoryContext old = MemoryContextSwitchTo(TopMemoryContext);
		char		txt[SIFT_COL_MAX_WIDE_SCALE + 2] = "1";
		memset(txt + 1, '0', scale);
		txt[scale + 1] = '\0';
		pow10[scale] = DirectFunctionCall3(numeric_in, CStringGetDatum(txt), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1));
		MemoryContextSwitchTo(old);
	}
	return pow10[scale];
}
static Datum
flip7_numeric_scaled(int scale, Datum value, SiftColRound round) {
	Datum		scaled = DirectFunctionCall2(numeric_mul, value, flip7_numeric_pow10(scale));
	if (round == SIFT_COL_ROUND_DOWN)
		return DirectFunctionCall1(numeric_floor, scaled);
	if (round == SIFT_COL_ROUND_UP)
		return DirectFunctionCall1(numeric_ceil, scaled);
	return DirectFunctionCall2(numeric_round, scaled, Int32GetDatum(0));
}
int64
sift_col_numeric_key(int scale, Datum value, SiftColRound round) {
	int64		key;
	if (round == SIFT_COL_ROUND_NEAREST && sift_col_numeric_key_exact(scale, value, &key))
		return key;
	return DatumGetInt64(DirectFunctionCall1(numeric_int8, flip7_numeric_scaled(scale, value, round)));
}
Datum
sift_col_image_numeric(const uint8 *img, uint32 len, int32 dscale) {
	char		txt[SIFT_NIMG_TEXT_MAX];
	if (sift_col_numimg_to_text(img, len, dscale, txt, sizeof(txt)) == 0)
		SIFT_DAMAGE_DATA(NULL, errmsg("sift_col: a numeric image of %u bytes is damaged", len));
	return DirectFunctionCall3(numeric_in, CStringGetDatum(txt), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1));
}
uint8
sift_flip7_types_classify_extra(Oid typid) {
	if (type_is_enum(typid))
		return SIFT_COLT_ENUM;
	return OidIsValid(get_element_type(typid)) || type_is_range(typid) || type_is_multirange(typid)
		? SIFT_COLT_VARLENA : SIFT_COLT_OTHER;
}
Oid
sift_flip7_types_desc_att_base_oid(TupleDesc desc, int attno) {
	return getBaseType(TupleDescAttr(desc, attno - 1)->atttypid);
}
const char *
sift_flip7_types_desc_att_name(TupleDesc desc, int attno) {
	return NameStr(TupleDescAttr(desc, attno - 1)->attname);
}
char *
sift_flip7_types_format_type(Oid typid) {
	char *volatile res = NULL;
	CF_TRY_VOID(
		res = format_type_be(typid);
	);
	return res;
}
const char *
sift_flip7_types_att_info(Form_pg_attribute att, Oid *base_oid, int32 *typmod) {
	*typmod = att->atttypmod;
	*base_oid = getBaseTypeAndTypmod(att->atttypid, typmod);
	return NameStr(att->attname);
}
bool
sift_flip7_types_is_array(Oid typid) {
	Oid			elem = get_element_type(typid);
	return OidIsValid(elem) && get_array_type(elem) == typid;
}
const uint8 *
sift_flip7_types_varlena_payload(Datum d, uint32 *len_out) {
	const struct varlena *v = (const struct varlena *) DatumGetPointer(d);
	if (VARATT_IS_COMPRESSED(v) || VARATT_IS_EXTERNAL(v))
		return NULL;
	*len_out = VARSIZE_ANY_EXHDR(v);
	return (const uint8 *) VARDATA_ANY(v);
}
bool
sift_flip7_types_numeric_fits(int scale, Datum value) {
	bool volatile res = false;
	CF_TRY_VOID(
		Numeric		n = DatumGetNumeric(value);
		if (!numeric_is_nan(n) && !numeric_is_inf(n))
			res = DatumGetInt32(DirectFunctionCall2(numeric_cmp,
													DirectFunctionCall1(numeric_abs, DirectFunctionCall2(numeric_mul, value, flip7_numeric_pow10(scale))),
													flip7_numeric_pow10(SIFT_COL_MAX_SCALE))) < 0;
	);
	return res;
}
bool
sift_flip7_types_numeric_is_nan(Datum value) {
	return numeric_is_nan(DatumGetNumeric(value));
}
bool
sift_flip7_types_numeric_is_special_or_scale(Datum value, int expected_scale) {
	Numeric		n = DatumGetNumeric(value);
	return numeric_is_nan(n) || numeric_is_inf(n) ||
		DatumGetInt32(DirectFunctionCall1(numeric_scale, NumericGetDatum(n))) != expected_scale;
}
int64
sift_flip7_types_numeric_key_slow(int scale, Datum value, int round) {
	CF_TRY_VAL(int64, 0, DatumGetInt64(DirectFunctionCall1(numeric_int8, flip7_numeric_scaled(scale, value, (SiftColRound) round))));
}
Datum
sift_flip7_types_key_numeric(int scale, int64 key) {
	CF_TRY_VAL(Datum, 0, NumericGetDatum(int64_div_fast_to_numeric(key, scale)));
}
int
sift_flip7_types_numeric_wide_key(int scale, Datum value, int round, int64 *hi, int64 *lo) {
	int volatile rc = 2;
	CF_TRY_VOID(
		char	   *txt = DatumGetCString(DirectFunctionCall1(numeric_out, flip7_numeric_scaled(scale, value, (SiftColRound) round)));
		sift_w128	v = 0;
		SiftW128Status st = sift_col_decimal_to_w128(txt, 0, &v);
		pfree(txt);
		if (st == SIFT_W128_ABOVE)
			v = (sift_w128) (((sift_wu128) 1 << 127) - 1);
		else if (st == SIFT_W128_BELOW)
			v = (sift_w128) ((sift_wu128) 1 << 127);
		if (st == SIFT_W128_OK || st == SIFT_W128_ABOVE || st == SIFT_W128_BELOW) {
			*hi = sift_col_wide_hi(v);
			*lo = sift_col_wide_lo(v);
			rc = st == SIFT_W128_ABOVE ? 1 : st == SIFT_W128_BELOW ? -1 : 0;
		}
	);
	return rc;
}
Datum
sift_flip7_types_w128_numeric(int64 hi, int64 lo, int scale) {
	Datum volatile res = 0;
	CF_TRY_VOID(
		sift_w128	v = ((sift_w128) hi << 64) | (sift_w128) (uint64) lo;
		char		txt[SIFT_COL_W128_TEXT];
		if (scale >= 0 && scale <= 18 && v == (sift_w128) (int64) v)
			res = NumericGetDatum(int64_div_fast_to_numeric((int64) v, scale));
		else {
			sift_col_w128_to_decimal(v, scale, txt);
			res = DirectFunctionCall3(numeric_in, CStringGetDatum(txt), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1));
		}
	);
	return res;
}
uint8 *
sift_flip7_types_numeric_image(Datum value, uint32 *len, int32 *dscale) {
	uint8 *volatile img = NULL;
	CF_TRY_VOID(
		char	   *txt = DatumGetCString(DirectFunctionCall1(numeric_out, value));
		img = palloc(SIFT_NIMG_MAXLEN(strlen(txt)));
		*len = sift_col_numimg_from_text(txt, img, dscale);
		pfree(txt);
	);
	return img;
}
Datum
sift_flip7_types_nan_numeric(void) {
	CF_TRY_VAL(Datum, 0, DirectFunctionCall3(numeric_in, CStringGetDatum("NaN"), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1)));
}
Datum
sift_flip7_types_numeric_datum_detoast(Datum d, const char **out_ptr, uint32 *out_len) {
	Numeric		n = DatumGetNumeric(d);
	*out_ptr = (const char *) n;
	*out_len = VARSIZE(n);
	return NumericGetDatum(n);
}
bool
sift_flip7_types_numeric_wide_datum(Datum d, int scale, int64 *hi, int64 *lo) {
	bool volatile ok = false;
	CF_TRY_VOID(
		if (!numeric_is_nan(DatumGetNumeric(d))) {
			char	   *txt = DatumGetCString(DirectFunctionCall1(numeric_out, d));
			sift_w128	w = 0;
			if (sift_col_decimal_to_w128(txt, scale, &w) == SIFT_W128_OK &&
				DatumGetInt32(DirectFunctionCall1(numeric_scale, d)) == scale) {
				*hi = sift_col_wide_hi(w);
				*lo = sift_col_wide_lo(w);
				ok = true;
			}
			pfree(txt);
		}
	);
	return ok;
}
void
sift_flip7_types_interval_to_lanes(int64 time, int32 day, int32 month, int64 *hi, int64 *lo, int64 *md) {
	sift_w128	total = sift_col_interval_total(time, day, month);
	*hi = sift_col_wide_hi(total);
	*lo = sift_col_wide_lo(total);
	*md = sift_col_interval_md(day, month);
}
void
sift_flip7_types_lanes_to_interval(int64 hi, int64 lo, int64 md, int64 *time, int32 *day, int32 *month) {
	sift_col_interval_raw(sift_col_wide_join(hi, lo), md, time, day, month);
}
void
sift_flip7_types_datum_to_values(const SiftColDef *def, int16 attlen, bool attbyval, Datum d, bool name, SiftColValue *v) {
	CF_TRY_VOID(
		switch (def->type) {
			case SIFT_COLT_UUID:
			case SIFT_COLT_MACADDR:
			case SIFT_COLT_MACADDR8:
			case SIFT_COLT_TIMETZ:
				v->v.s = (const char *) DatumGetPointer(d);
				v->len = def->type == SIFT_COLT_UUID ? UUID_LEN :
					def->type == SIFT_COLT_MACADDR ? sizeof(macaddr) :
					def->type == SIFT_COLT_MACADDR8 ? sizeof(macaddr8) : 12;
				break;
			case SIFT_COLT_BYTEA:
			case SIFT_COLT_VARLENA:
				{
					struct varlena *image = pg_detoast_datum((struct varlena *) DatumGetPointer(d));
					v->v.s = (const char *) image;
					v->len = VARSIZE(image);
					if (sift_col_def_arrlen_head(def)) {
						const ArrayType *a = (const ArrayType *) image;
						v[1].v.i = ArrayGetNItems(ARR_NDIM(a), ARR_DIMS(a));
						v[2].v.i = ARR_NDIM(a) > 0 && v[1].v.i > 0 ? ARR_DIMS(a)[0] : 0;
						v[2].isnull = v[2].v.i == 0;
						v->isnull |= (def->flags & SIFT_COLD_NOIMAGE) != 0 &&
							(ARR_NDIM(a) == 0 || (ARR_NDIM(a) == 1 && ARR_LBOUND(a)[0] == 1));
					}
				}
				break;
			case SIFT_COLT_INTERVAL:
				sift_col_interval_lanes(DatumGetIntervalP(d), &v[0].v.i, &v[1].v.i, &v[2].v.i);
				break;
			case SIFT_COLT_FLOAT4:
				v->v.f = sift_f4_datum_wide(d);
				break;
			case SIFT_COLT_OTHER:
				if (attbyval) {
					char	   *buf = palloc(attlen);
					store_att_byval(buf, d, attlen);
					v->v.s = buf;
					v->len = attlen;
				}
				else if (attlen > 0) {
					v->v.s = DatumGetPointer(d);
					v->len = attlen;
				}
				else if (attlen == -2) {
					v->v.s = DatumGetCString(d);
					v->len = strlen(v->v.s) + 1;
				}
				else {
					struct varlena *image = pg_detoast_datum((struct varlena *) DatumGetPointer(d));
					v->v.s = (const char *) image;
					v->len = VARSIZE(image);
				}
				break;
			default:
				if (name) {
					v->v.s = NameStr(*DatumGetName(d));
					v->len = strlen(v->v.s);
				}
				else {
					text	   *t = DatumGetTextPP(d);
					v->v.s = VARDATA_ANY(t);
					v->len = VARSIZE_ANY_EXHDR(t);
				}
				break;
		}
	);
}
Datum
sift_flip7_types_values_to_datum(const SiftColDef *def, Oid typid, int16 typlen, bool typbyval,
								 const SiftColValue *v, MemoryContext cx) {
	Datum volatile d = 0;
	MemoryContext old = MemoryContextSwitchTo(cx);
	{
		SiftStatus	_sift_hook_st;
		SIFT_HOST_TRY(NULL, _sift_hook_st) {
		switch (def->type) {
			case SIFT_COLT_BOOL:
				d = BoolGetDatum(v->v.i != 0);
				break;
			case SIFT_COLT_INT2:
				d = Int16GetDatum((int16) v->v.i);
				break;
			case SIFT_COLT_INT4:
			case SIFT_COLT_DATE:
				d = Int32GetDatum((int32) v->v.i);
				break;
			case SIFT_COLT_FLOAT4:
				d = sift_f4_datum(v->v.f);
				break;
			case SIFT_COLT_FLOAT8:
				d = Float8GetDatum(v->v.f);
				break;
			case SIFT_COLT_INT8:
			case SIFT_COLT_TIMESTAMP:
			case SIFT_COLT_TIMESTAMPTZ:
			case SIFT_COLT_MONEY:
			case SIFT_COLT_TIME:
				d = Int64GetDatum(v->v.i);
				break;
			case SIFT_COLT_ENUM:
				d = ObjectIdGetDatum((Oid) v->v.i);
				break;
			case SIFT_COLT_NUMERIC:
				d = v->isnull ? sift_col_numeric_exception(v->xp, v->xplen)
					: def->store == SIFT_COLS_STR ? sift_col_image_numeric((const uint8 *) v->v.s, v->len, (int32) v[1].v.i)
					: def->lanes == 2 ? sift_col_w128_numeric(sift_col_wide_join(v[0].v.i, v[1].v.i), def->scale)
					: sift_col_key_numeric(def->scale, v->v.i);
				break;
			case SIFT_COLT_INTERVAL:
				d = IntervalPGetDatum(sift_col_lanes_interval(v[0].v.i, v[1].v.i, v[2].v.i));
				break;
			case SIFT_COLT_UUID:
			case SIFT_COLT_MACADDR:
			case SIFT_COLT_MACADDR8:
			case SIFT_COLT_TIMETZ:
				{
					Size		alloc_sz = def->type == SIFT_COLT_UUID ? UUID_LEN :
						def->type == SIFT_COLT_MACADDR ? sizeof(macaddr) :
						def->type == SIFT_COLT_MACADDR8 ? sizeof(macaddr8) : sizeof(TimeTzADT);
					Size		copy_sz = def->type == SIFT_COLT_TIMETZ ? 12 : alloc_sz;
					d = PointerGetDatum(memcpy(MemoryContextAllocZero(cx, alloc_sz), v->v.s, copy_sz));
				}
				break;
			case SIFT_COLT_BYTEA:
			case SIFT_COLT_VARLENA:
				d = PointerGetDatum(memcpy(MemoryContextAllocZero(cx, v->len), v->v.s, v->len));
				break;
			case SIFT_COLT_OTHER:
				if (!typbyval)
					d = PointerGetDatum(memcpy(MemoryContextAllocZero(cx, v->len), v->v.s, v->len));
				else {
					int64		word = 0;
					memcpy(&word, v->v.s, typlen);
					d = fetch_att(&word, true, typlen);
				}
				break;
			default:
				if (getBaseType(typid) != NAMEOID)
					d = PointerGetDatum(cstring_to_text_with_len(v->v.s, v->len));
				else {
					NameData   *nm = MemoryContextAllocZero(cx, NAMEDATALEN);
					memcpy(NameStr(*nm), v->v.s, Min(v->len, NAMEDATALEN - 1));
					d = NameGetDatum(nm);
				}
				break;
		}
		}
		SIFT_HOST_CATCH();
		if (_sift_hook_st != SIFT_STATUS_OK)
			d = 0;
	}
	MemoryContextSwitchTo(old);
	return d;
}
typedef struct Flip7DictKey {
	Oid			spc_oid;
	Oid			db_oid;
	RelFileNumber rel_number;
	BlockNumber header_blk;
	uint64		gen_id;
	uint64		ndocs;
	int32		col;
	uint32		unit;
} Flip7DictKey;
typedef struct Flip7Unpin {
	MemoryContextCallback cb;
	uint64		ent_id;
	void		(*unpin_cb) (uint64);
} Flip7Unpin;
#include "core/ring.h"
static SiftCacheCounts flip7_dc_counts;
static SiftCacheKind flip7_dc_kind;
static void (*flip7_relcache_cb) (void);
static void
flip7_relcache_trampoline(Datum arg, int cacheid, uint32 hashvalue) {
	if (flip7_relcache_cb != NULL)
		flip7_relcache_cb();
}
static void
flip7_unpin_trampoline(void *arg) {
	Flip7Unpin *u = (Flip7Unpin *) arg;
	if (u->unpin_cb != NULL)
		u->unpin_cb(u->ent_id);
}
MemoryContext
sift_flip7_dc_register(uint64 (*oldest) (void *), bool (*evict_one) (void *),
					   void (*evict_all) (void *), Size (*bytes) (void *),
					   void (*relcache_cb) (void)) {
	MemoryContext volatile cx = NULL;
	{
		SiftStatus _sift_hook_st;
		SIFT_HOST_TRY(NULL, _sift_hook_st) {
			cx = sift_cache_create_context("sift cache dictionaries");
			flip7_dc_kind = (SiftCacheKind) {
				.name = "col_dictcache",
				.oldest = oldest,
				.evict_one = evict_one,
				.evict_all = evict_all,
				.counts = &flip7_dc_counts,
				.bytes = bytes,
				.ctx = NULL
			};
			flip7_relcache_cb = relcache_cb;
			sift_cache_register(&flip7_dc_kind);
			sift_syscache_register(RELOID, flip7_relcache_trampoline, (Datum) 0);
		}
		SIFT_HOST_CATCH();
		if (_sift_hook_st != SIFT_STATUS_OK)
			cx = NULL;
	}
	return cx;
}
int
sift_flip7_dc_backend_cache_kb(void) {
	return sift_backend_cache_kb;
}
Size
sift_flip7_dc_mem_allocated(MemoryContext cx) {
	return MemoryContextMemAllocated(cx, true);
}
void
sift_flip7_dc_note_hit(bool hit) {
	sift_cache_counted(&flip7_dc_counts, hit);
	sift_cache_stats_note(SIFT_CACHE_CLS_DICT, hit);
}
void
sift_flip7_dc_pin_register(MemoryContext mcxt, uint64 ent_id, void (*unpin_cb) (uint64)) {
	CF_TRY_VOID(
		Flip7Unpin *u = MemoryContextAlloc(mcxt, sizeof(Flip7Unpin));
		u->cb = (MemoryContextCallback) {flip7_unpin_trampoline, u, NULL};
		u->ent_id = ent_id;
		u->unpin_cb = unpin_cb;
		MemoryContextRegisterResetCallback(mcxt, &u->cb);
	);
}
bool
sift_flip7_dc_rel_exists(Oid spc_oid, RelFileNumber rel_number) {
	CF_TRY_VAL(bool, true, OidIsValid(RelidByRelfilenumber(spc_oid == MyDatabaseTableSpace ? InvalidOid : spc_oid, rel_number)));
}
void
sift_flip7_dc_index_loc(Relation index, Oid *spc, Oid *db, RelFileNumber *rel) {
	*spc = index->rd_locator.spcOid;
	*db = index->rd_locator.dbOid;
	*rel = index->rd_locator.relNumber;
}
void
sift_flip7_dc_entry_key(Relation index, const SiftSegEntry *entry, int col, uint32 unit, Flip7DictKey *out) {
	out->spc_oid = index->rd_locator.spcOid;
	out->db_oid = index->rd_locator.dbOid;
	out->rel_number = index->rd_locator.relNumber;
	out->header_blk = entry->header_blk;
	out->gen_id = entry->gen;
	out->ndocs = entry->ndocs;
	out->col = col;
	out->unit = unit;
}
void
sift_flip7_dc_seg_key(SiftColSegment *seg, int col, uint32 unit, Flip7DictKey *out, MemoryContext *seg_mcxt_out) {
	sift_flip7_dc_entry_key(seg->index, &seg->entry, col, unit, out);
	*seg_mcxt_out = seg->mcxt;
}
bool
sift_flip7_dc_head_matches(const SegHead *hd, const SiftSegHeaderData *h) {
	return hd->hdrlen == SEG_HDRLEN(h) && memcmp(hd->hdr, h, hd->hdrlen) == 0;
}
static SiftRing retire_ring;
uint32
sift_flip7_dc_retire_ring_slot(void) {
	return SIFT_RING_SLOT(retire_ring, 32);
}
void
sift_flip7_dc_snap_info(const SiftDirSnapshot *snap, uint32 *version_out, int *nsegs_out) {
	*version_out = snap->version;
	*nsegs_out = snap->nsegs;
}
uint64
sift_flip7_dc_snap_gen(const SiftDirSnapshot *snap, int idx) {
	return snap->segs[idx].gen;
}
void
sift_flip7_dc_dict_meta(SiftCDict *d, uint32 *n_out, bool *needs_built_cb) {
	*n_out = d->n;
	*needs_built_cb = (d->slots == NULL || d->sorted == NULL);
}
void
sift_flip7_dc_dict_set_built(SiftCDict *d, void (*cb) (SiftCDict *, void *), void *arg) {
	d->built_arg = arg;
	d->built = cb;
}
SiftCBisect *
sift_flip7_dc_alloc_bisect(MemoryContext seg_mcxt, MemoryContext *cx_out) {
	SiftCBisect *volatile b = NULL;
	*cx_out = NULL;
	{
		SiftStatus _sift_hook_st;
		SIFT_HOST_TRY(NULL, _sift_hook_st) {
			MemoryContext cx = AllocSetContextCreate(seg_mcxt, "sift cache segment bisection", ALLOCSET_SMALL_SIZES);
			b = MemoryContextAllocZero(cx, sizeof(SiftCBisect));
			*cx_out = cx;
		}
		SIFT_HOST_CATCH();
		if (_sift_hook_st != SIFT_STATUS_OK)
			b = NULL;
	}
	return b;
}
SiftCBisectSlots *
sift_flip7_dc_alloc_bisect_slots(MemoryContext seg_mcxt, uint32 slots, MemoryContext *cx_out) {
	SiftCBisectSlots *volatile t = NULL;
	*cx_out = NULL;
	{
		SiftStatus	_sift_hook_st;
		SIFT_HOST_TRY(NULL, _sift_hook_st) {
		MemoryContext cx = AllocSetContextCreate(seg_mcxt, "sift cache segment bisection slots", ALLOCSET_SMALL_SIZES);
		t = MemoryContextAllocZero(cx, offsetof(SiftCBisectSlots, slot) + (Size) slots * sizeof(BisectSlot));
		t->mask = slots - 1;
		*cx_out = cx;
		}
		SIFT_HOST_CATCH();
		if (_sift_hook_st != SIFT_STATUS_OK)
			t = NULL;
	}
	return t;
}
SiftCLens *
sift_flip7_dc_alloc_lens(uint32 n, const uint32 *counts, uint32 nelems, MemoryContext *cx_out, Size *size_out) {
	SiftCLens *volatile l = NULL;
	*cx_out = NULL;
	*size_out = 0;
	{
		SiftStatus	_sift_hook_st;
		SIFT_HOST_TRY(NULL, _sift_hook_st) {
		Size		size = sizeof(SiftCLens) + (Size) n * sizeof(uint16);
		MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "sift cache segment lengths", ALLOCSET_SMALL_SIZES);
		uint16	   *kept;
		l = MemoryContextAlloc(cx, size);
		kept = (uint16 *) (l + 1);
		for (uint32 i = 0; i < n; i++)
			kept[i] = (uint16) counts[i];
		l->counts = kept;
		l->nelems = nelems;
		*cx_out = cx;
		*size_out = size;
		}
		SIFT_HOST_CATCH();
		if (_sift_hook_st != SIFT_STATUS_OK)
			l = NULL;
	}
	return l;
}

/* C entrypoint so `load(seg, col, cx)` runs outside any Rust frame (zero longjmp through Rust) */
SiftCDict *
sift_cseg_dict_cached(SiftColSegment *seg, int col, SiftCDictLoad load) {
	SiftCDict  *d = sift_cseg_dict_peek(seg, col);
	MemoryContext cx;
	if (d != NULL)
		return d;
	cx = AllocSetContextCreate(seg->mcxt, "sift cache segment dictionary", ALLOCSET_SMALL_SIZES);
	d = load(seg, col, cx);
	return sift_rs_cseg_dict_keep(seg, col, cx, d);
}
void
sift_flip7_col_emit_cluster_row(ReturnSetInfo *rsi, Relation index, int c, const SiftColDef *def,
								int64 units, const SiftLeafClust *lc, bool scored) {
	CF_TRY_VOID(
		Datum		v[11] = {0};
		bool		nulls[11] = {false, false, false, true, true, true, true, true, true, true, true};
		v[0] = Int32GetDatum(c);
		v[1] = CStringGetTextDatum(def->path[0] ? def->path : NameStr(TupleDescAttr(RelationGetDescr(index), def->attno - 1)->attname));
		v[2] = Int64GetDatum(units);
		if (scored) {
			nulls[3] = false;
			v[3] = Int64GetDatum(lc->n);
			if (!isnan(lc->useful_pct)) {
				nulls[4] = false;
				v[4] = Float8GetDatum(lc->useful_pct);
			}
			if (lc->has_range) {
				nulls[5] = nulls[6] = nulls[7] = nulls[10] = false;
				v[10] = Int64GetDatum((int64) lc->depth);
				v[5] = Float8GetDatum(lc->point);
				v[6] = Float8GetDatum(lc->range);
				v[7] = Float8GetDatum(lc->ideal);
				if (lc->has_corr) {
					nulls[8] = false;
					v[8] = Float8GetDatum(lc->corr);
				}
				nulls[9] = false;
				v[9] = CStringGetTextDatum(lc->verdict);
			}
		}
		tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
	);
}
static int64
shape_elem_key_of(Oid sub, Datum d) {
	switch (sub) {
		case INT4OID:
			return DatumGetInt32(d);
		case DATEOID:
			return DatumGetDateADT(d);
		default:
			return DatumGetInt64(d);
	}
}
Oid
sift_flip7_shape_range_elem_oid(Oid typid) {
	Oid volatile res = InvalidOid;
	CF_TRY_VOID(
		if (type_is_range(typid)) {
			TypeCacheEntry *tc = lookup_type_cache(typid, TYPECACHE_RANGE_INFO);
			if (tc->rngelemtype != NULL &&
				lookup_type_cache(tc->rngelemtype->type_id, TYPECACHE_CMP_PROC)->cmp_proc == tc->rng_cmp_proc_finfo.fn_oid)
				res = tc->rngelemtype->type_id;
		}
	);
	return res;
}
bool
sift_flip7_shape_range_deser(Datum d, bool *empty, bool *lo_inf, bool *lo_inc, int64 *lo_val,
							 bool *hi_inf, bool *hi_inc, int64 *hi_val) {
	static Oid	tc_type = InvalidOid;
	static TypeCacheEntry *tc = NULL;
	bool volatile ok = false;
	CF_TRY_VOID(
		const RangeType *r = DatumGetRangeTypeP(d);
		RangeBound	lo,
					hi;
		if (tc_type != RangeTypeGetOid(r)) {
			tc = lookup_type_cache(RangeTypeGetOid(r), TYPECACHE_RANGE_INFO);
			tc_type = RangeTypeGetOid(r);
		}
		range_deserialize(tc, r, &lo, &hi, empty);
		*lo_inf = lo.infinite;
		*lo_inc = lo.inclusive;
		*lo_val = (!*empty && !lo.infinite) ? shape_elem_key_of(tc->rngelemtype->type_id, lo.val) : 0;
		*hi_inf = hi.infinite;
		*hi_inc = hi.inclusive;
		*hi_val = (!*empty && !hi.infinite) ? shape_elem_key_of(tc->rngelemtype->type_id, hi.val) : 0;
		ok = true;
	);
	return ok;
}
void
sift_flip7_shape_inet_info(Datum d, bool *is_v4, int *bits, uint64 *prefix) {
	*is_v4 = true;
	*bits = 0;
	*prefix = 0;
	CF_TRY_VOID(
		inet	   *ip = DatumGetInetPP(d);
		const unsigned char *a = ip_addr(ip);
		*is_v4 = ip_family(ip) == PGSQL_AF_INET;
		*bits = ip_bits(ip);
		if (*is_v4)
			*prefix = ((uint64) a[0] << 24) | ((uint64) a[1] << 16) | ((uint64) a[2] << 8) | a[3];
		else {
			uint64		v = 0;
			for (int i = 0; i < 8; i++)
				v = (v << 8) | a[i];
			*prefix = v >> 2;
		}
	);
}
int64
sift_flip7_shape_elem_key(Oid typid, Datum operand) {
	int64 volatile res = 0;
	CF_TRY_VOID(
		TypeCacheEntry *tc = lookup_type_cache(typid, TYPECACHE_RANGE_INFO);
		res = shape_elem_key_of(tc->rngelemtype->type_id, operand);
	);
	return res;
}
static const Oid flip7_shape_fn[] = {
	[SIFT_COLW_R_CONTAINS - SIFT_COLW_SHAPE_FIRST] = F_RANGE_CONTAINS,
	[SIFT_COLW_R_CONTAINED - SIFT_COLW_SHAPE_FIRST] = F_RANGE_CONTAINED_BY,
	[SIFT_COLW_R_OVERLAPS - SIFT_COLW_SHAPE_FIRST] = F_RANGE_OVERLAPS,
	[SIFT_COLW_R_BEFORE - SIFT_COLW_SHAPE_FIRST] = F_RANGE_BEFORE,
	[SIFT_COLW_R_AFTER - SIFT_COLW_SHAPE_FIRST] = F_RANGE_AFTER,
	[SIFT_COLW_R_OVERLEFT - SIFT_COLW_SHAPE_FIRST] = F_RANGE_OVERLEFT,
	[SIFT_COLW_R_OVERRIGHT - SIFT_COLW_SHAPE_FIRST] = F_RANGE_OVERRIGHT,
	[SIFT_COLW_R_ADJACENT - SIFT_COLW_SHAPE_FIRST] = F_RANGE_ADJACENT,
	[SIFT_COLW_R_ELEM - SIFT_COLW_SHAPE_FIRST] = F_RANGE_CONTAINS_ELEM,
	[SIFT_COLW_N_SUB - SIFT_COLW_SHAPE_FIRST] = F_NETWORK_SUB,
	[SIFT_COLW_N_SUBEQ - SIFT_COLW_SHAPE_FIRST] = F_NETWORK_SUBEQ,
	[SIFT_COLW_N_SUP - SIFT_COLW_SHAPE_FIRST] = F_NETWORK_SUP,
	[SIFT_COLW_N_SUPEQ - SIFT_COLW_SHAPE_FIRST] = F_NETWORK_SUPEQ,
	[SIFT_COLW_N_OVERLAP - SIFT_COLW_SHAPE_FIRST] = F_NETWORK_OVERLAP,
	[SIFT_COLW_R_EQ - SIFT_COLW_SHAPE_FIRST] = F_RANGE_EQ,
	[SIFT_COLW_N_EQ - SIFT_COLW_SHAPE_FIRST] = F_NETWORK_EQ,
	[SIFT_COLW_R_EMPTY - SIFT_COLW_SHAPE_FIRST] = F_ISEMPTY_ANYRANGE,
	[SIFT_COLW_R_NONEMPTY - SIFT_COLW_SHAPE_FIRST] = F_ISEMPTY_ANYRANGE,
	[SIFT_COLW_R_LOWER_INF - SIFT_COLW_SHAPE_FIRST] = F_LOWER_INF_ANYRANGE,
	[SIFT_COLW_R_LOWER_FIN - SIFT_COLW_SHAPE_FIRST] = F_LOWER_INF_ANYRANGE,
	[SIFT_COLW_R_UPPER_INF - SIFT_COLW_SHAPE_FIRST] = F_UPPER_INF_ANYRANGE,
	[SIFT_COLW_R_UPPER_FIN - SIFT_COLW_SHAPE_FIRST] = F_UPPER_INF_ANYRANGE,
	[SIFT_COLW_R_LOWER_INC - SIFT_COLW_SHAPE_FIRST] = F_LOWER_INC_ANYRANGE,
	[SIFT_COLW_R_LOWER_EXC - SIFT_COLW_SHAPE_FIRST] = F_LOWER_INC_ANYRANGE,
	[SIFT_COLW_R_UPPER_INC - SIFT_COLW_SHAPE_FIRST] = F_UPPER_INC_ANYRANGE,
	[SIFT_COLW_R_UPPER_EXC - SIFT_COLW_SHAPE_FIRST] = F_UPPER_INC_ANYRANGE
};
void *
sift_flip7_shape_fmgr_init(int op, MemoryContext mcxt) {
	FmgrInfo *volatile fn = NULL;
	CF_TRY_VOID(
		fn = MemoryContextAllocZero(mcxt, sizeof(FmgrInfo));
		fmgr_info_cxt(flip7_shape_fn[op - SIFT_COLW_SHAPE_FIRST], fn, mcxt);
	);
	return fn;
}
void
sift_flip7_shape_decide(const SiftColUnit *unit, int col, void *fn_info, Datum operand,
						bool unary, bool negate, SiftColSel *rows) {
	if (rows->count == 0)
		return;
	CF_TRY_VOID(
		SiftColVec	v;
		uint32	   *idx = palloc((rows->count + SIFT_COL_IDXPAD) * sizeof(uint32)); /* check-memory: allow bounded by unit, granule, plan, or directory size */
		FmgrInfo   *fn = (FmgrInfo *) fn_info;
		sift_col_read(unit, col, rows, &v);
		sift_col_sel_idx(rows, idx);
		for (uint32 k = 0; k < rows->count; k++) {
			uint32		len = SIFT_COL_DICT_LEN(v.dict, v.codes[k]);
			void	   *image = memcpy(palloc(len), SIFT_COL_DICT_STR(v.dict, v.codes[k]), len);
			if (DatumGetBool(unary ? FunctionCall1(fn, PointerGetDatum(image))
							 : FunctionCall2(fn, PointerGetDatum(image), operand)) == negate)
				sift_col_bit_clear(rows->bits, idx[k]);
			pfree(image);
		}
		pfree(idx);
		sift_col_sel_count(rows);
	);
}
int
sift_flip7_col_unit_def_shape(const SiftColUnit *unit, int col) {
	return sift_col_def_shape(sift_col_def(unit->src, col));
}
