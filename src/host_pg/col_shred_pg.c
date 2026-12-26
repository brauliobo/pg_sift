/*
 * src/host_pg/col_shred_pg.c - PostgreSQL host primitives and FastJbIter for JSONB/array shredding.
 */
#include "host_pg/col_f1_rs.h"
#include "core/host.h"
#include "catalog/pg_type.h"
#include "fmgr.h"
#include "miscadmin.h"
#include "nodes/miscnodes.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/fmgrprotos.h"
#include "utils/jsonb.h"
#include "utils/memutils.h"
#include "utils/numeric.h"
#include "col/shred/pg.h"
#include "core/compat.h"
#include "core/float4.h"
#include "core/limits.h"
#include "core/par/arena.h"
#include "host_pg/ffi_pg.h"
StaticAssertDecl(sizeof(SiftShredVal) == 8, "SiftShredVal Rust ABI");
StaticAssertDecl(sizeof(SiftShredCol) == 32, "SiftShredCol Rust ABI");
StaticAssertDecl(sizeof(SiftShredGroup) == 48, "SiftShredGroup Rust ABI");
StaticAssertDecl(sizeof(SiftShredPay) == 32, "SiftShredPay Rust ABI");
StaticAssertDecl(sizeof(SiftShredDoc) == 96, "SiftShredDoc Rust ABI");
StaticAssertDecl(sizeof(SiftShredLimits) == 12, "SiftShredLimits Rust ABI");
StaticAssertDecl(sizeof(SiftShredFrame) == 48, "SiftShredFrame Rust ABI");
StaticAssertDecl(sizeof(SiftShred) == 192, "SiftShred Rust ABI");
StaticAssertDecl(sizeof(SiftShredRecheck) == 56, "SiftShredRecheck Rust ABI");
StaticAssertDecl(sizeof(JsonbValue) <= 64, "JsonbValue scratch buffer size");
StaticAssertDecl(WJB_KEY == 1 && WJB_ELEM == 3, "JsonbIteratorToken Rust ABI");
StaticAssertDecl(jbvNull == 0 && jbvString == 1 && jbvNumeric == 2 && jbvBool == 3 && jbvBinary == 0x12, "jbvType Rust ABI");
typedef struct CR3JsonbVal {
	int ty;
	bool boolean;
	const void *ptr;
	int len;
} CR3JsonbVal;
typedef struct CR3ArrElem {
	bool isnull;
	bool is_int;
	int64 ival;
	const char *str_ptr;
	int str_len;
	void *str_free_ptr;
} CR3ArrElem;
SiftStatus sift_r3_shred_ctx_create(MemoryContext parent, const char *name, bool cached, bool small, MemoryContext *out, SiftErrBuf *err);
void sift_r3_shred_ctx_delete(MemoryContext cx);
uint32 sift_r3_shred_limit(int which, uint32 def);
SiftStatus sift_r3_shred_call_pay_fn(const char *(*pay_fn)(const void *, uint32 *), const void *ev, uint32 *len_out, const char **bytes_out, SiftErrBuf *err);
SiftStatus sift_r3_check_stack_depth(SiftErrBuf *err);
void sift_r3_jb_root_info(const void *jb, bool *is_scalar, const void **cont_out, int *cont_len_out);
uint32 sift_r3_jb_container_size(const void *c);
bool sift_r3_jb_container_is_array(const void *c);
void sift_r3_jb_init_binary_val(void *jbv_buf, const void *c, int len);
SiftStatus sift_r3_jb_get_key(const void *c, const char *key, int len, void *jbv_buf, CR3JsonbVal *out, bool *found_out, SiftErrBuf *err);
SiftStatus sift_r3_jb_iter_init(const void *c, void **it_out, SiftErrBuf *err);
SiftStatus sift_r3_jb_iter_next(void **it_io, void *jbv_buf, CR3JsonbVal *out, int *tok_out, SiftErrBuf *err);
void sift_r3_jb_iter_free(void *it);
SiftStatus sift_r3_numeric_scale(const void *num, int *out, SiftErrBuf *err);
SiftStatus sift_r3_numeric_float8(const void *num, double *out, SiftErrBuf *err);
SiftStatus sift_r3_numeric_out(const void *num, char **out, SiftErrBuf *err);
SiftStatus sift_r3_int8_out(int64 v, char **out, SiftErrBuf *err);
SiftStatus sift_r3_arr_iter_begin(const void *arr, uint32 *elem_oid_out, void **it_out, SiftErrBuf *err);
SiftStatus sift_r3_arr_iter_next(void *it, uint32 elem_oid, CR3ArrElem *out, bool *has_next_out, SiftErrBuf *err);
void sift_r3_arr_iter_end(void *it);
SiftStatus sift_r3_recheck_init_fmgr(MemoryContext mcxt, const SiftShredSpec *spec, MemoryContext *err_cx_out, void **in_fns_out, SiftErrBuf *err);
void sift_r3_memctx_reset(MemoryContext cx);
SiftStatus sift_r3_recheck_save_error(MemoryContext err_cx, int code_tag, const char *msg, void **edata_out, SiftErrBuf *err);
SiftStatus sift_r3_recheck_input_call_safe(void *in_fns, int col, int shred_ty, MemoryContext err_cx, char *text, bool *ok_out, int64 *ival_out, double *fval_out, void **edata_out, SiftErrBuf *err);
SiftStatus sift_r3_recheck_value_text(const CR3JsonbVal *v, char **out, SiftErrBuf *err);
int64 sift_r3_recheck_numeric_int8(const void *num, bool *err_flag);
SiftStatus sift_r3_recheck_format_type(uint32 typid, char **out, SiftErrBuf *err);
bool sift_r3_recheck_json_null_cast_raises(void);
static inline uint32 fast_jb_offset(const JEntry *children, uint32 index) {
	uint32 offset = 0;
	for (int i = (int) index - 1; i >= 0; i--) {
		offset += JBE_OFFLENFLD(children[i]);
		if (JBE_HAS_OFF(children[i]))
			break;
	}
	return offset;
}
static inline bool fast_jb_fill_val(JEntry je, const char *data, uint32 offset, JsonbValue *v, CR3JsonbVal *out) {
	uint32 len = JBE_HAS_OFF(je) ? (JBE_OFFLENFLD(je) - offset) : JBE_OFFLENFLD(je);
	switch (je & JENTRY_TYPEMASK) {
	case JENTRY_ISSTRING:
		v->type = jbvString;
		v->val.string.val = (char *) (data + offset);
		v->val.string.len = (int) len;
		*out = (CR3JsonbVal) {.ty = (int) jbvString, .ptr = data + offset, .len = (int) len};
		return true;
	case JENTRY_ISNUMERIC: {
		uint32 aligned = INTALIGN(offset);
		v->type = jbvNumeric;
		v->val.numeric = (Numeric) (data + aligned);
		*out = (CR3JsonbVal) {.ty = (int) jbvNumeric, .ptr = data + aligned};
		return true;
	}
	case JENTRY_ISBOOL_TRUE:
		v->type = jbvBool;
		v->val.boolean = true;
		*out = (CR3JsonbVal) {.ty = (int) jbvBool, .boolean = true};
		return true;
	case JENTRY_ISBOOL_FALSE:
		v->type = jbvBool;
		v->val.boolean = false;
		*out = (CR3JsonbVal) {.ty = (int) jbvBool, .boolean = false};
		return true;
	case JENTRY_ISNULL:
		v->type = jbvNull;
		*out = (CR3JsonbVal) {.ty = (int) jbvNull};
		return true;
	case JENTRY_ISCONTAINER: {
		uint32 aligned = INTALIGN(offset);
		int blen = (int) (len - (aligned - offset));
		v->type = jbvBinary;
		v->val.binary.data = (JsonbContainer *) (data + aligned);
		v->val.binary.len = blen;
		*out = (CR3JsonbVal) {.ty = (int) jbvBinary, .ptr = data + aligned, .len = blen};
		return true;
	}
	default:
		return false;
	}
}
typedef struct FastJbIter {
	const JEntry *children;
	const char *data;
	uint32 n;
	uint32 idx;
	uint32 key_off;
	uint32 val_off;
	uint8 state;
	bool is_scalar;
} FastJbIter;
#define FAST_JB_POOL_N 32
static FastJbIter fast_jb_pool[FAST_JB_POOL_N];
static uint32 fast_jb_busy = 0;
static inline bool fast_jb_is_pooled(const void *p) {
	return (uintptr_t) p - (uintptr_t) fast_jb_pool < sizeof(fast_jb_pool);
}
static inline void fast_jb_release(void *p) {
	uint32 slot = (uint32) ((FastJbIter *) p - fast_jb_pool);
	fast_jb_busy &= ~(1u << slot);
}
static void decode_jbv(const JsonbValue *v, CR3JsonbVal *out) {
	*out = (CR3JsonbVal) {.ty = (int) v->type};
	switch (v->type) {
	case jbvBool:
		out->boolean = v->val.boolean;
		break;
	case jbvString:
		out->ptr = v->val.string.val;
		out->len = v->val.string.len;
		break;
	case jbvNumeric:
		out->ptr = v->val.numeric;
		break;
	case jbvBinary:
		out->ptr = v->val.binary.data;
		out->len = v->val.binary.len;
		break;
	default: break;
	}
}
SiftStatus sift_r3_shred_ctx_create(MemoryContext parent, const char *name, bool cached, bool small, MemoryContext *out, SiftErrBuf *err) {
	SiftStatus st;
	MemoryContext p = parent != NULL ? parent : CurrentMemoryContext;
	*out = NULL;
	SIFT_HOST_TRY(err, st) {
		(void) name;
		if (small)
			*out = AllocSetContextCreate(p, "sift shred keys", ALLOCSET_SMALL_SIZES);
		else if (cached)
			*out = AllocSetContextCreate(p, "sift cache shred", ALLOCSET_SMALL_MINSIZE, ALLOCSET_SMALL_INITSIZE, ALLOCSET_DEFAULT_MAXSIZE);
		else
			*out = AllocSetContextCreate(p, "sift shred", ALLOCSET_DEFAULT_SIZES);
	}
	SIFT_HOST_CATCH();
	return st;
}
void sift_r3_shred_ctx_delete(MemoryContext cx) { if (cx != NULL) MemoryContextDelete(cx); }
void sift_r3_memctx_reset(MemoryContext cx) { if (cx != NULL) MemoryContextReset(cx); }
uint32 sift_r3_shred_limit(int which, uint32 def) {
	switch (which) {
	case 0: return (uint32) sift_limit_or(shred_elems, def);
	case 1: return (uint32) sift_limit_or(shred_keys, def);
	case 3: return (uint32) sift_limit_or(shred_spec_bytes, def);
	case 4: return (uint32) sift_limit_or(shred_leaves, def);
	case 5: return (uint32) sift_limit_or(shred_groups, def);
	case 6: return (uint32) sift_limit_or(shred_steps, def);
	case 7: return (uint32) sift_limit_or(shred_text, def);
	default: return (uint32) sift_limit_or(shred_key_bytes, def);
	}
}
SiftStatus sift_r3_shred_call_pay_fn(const char *(*pay_fn)(const void *, uint32 *), const void *ev, uint32 *len_out, const char **bytes_out, SiftErrBuf *err) {
	SiftStatus st;
	*len_out = 0;
	*bytes_out = NULL;
	SIFT_HOST_TRY(err, st) { *bytes_out = pay_fn(ev, len_out); }
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_r3_check_stack_depth(SiftErrBuf *err) {
	if (likely(!stack_is_too_deep()))
		return SIFT_STATUS_OK;
	{
		SiftStatus st;
		SIFT_HOST_TRY(err, st) { check_stack_depth(); }
		SIFT_HOST_CATCH();
		return st;
	}
}
void sift_r3_jb_root_info(const void *jb_p, bool *is_scalar, const void **cont_out, int *cont_len_out) {
	const Jsonb *jb = (const Jsonb *) jb_p;
	*is_scalar = JsonContainerIsScalar((JsonbContainer *) &jb->root);
	*cont_out = &jb->root;
	*cont_len_out = (int) (VARSIZE(jb) - VARHDRSZ);
}
uint32 sift_r3_jb_container_size(const void *c) { return JsonContainerSize((JsonbContainer *) c); }
bool sift_r3_jb_container_is_array(const void *c) { return JsonContainerIsArray((JsonbContainer *) c); }
void sift_r3_jb_init_binary_val(void *jbv_buf, const void *c, int len) {
	JsonbValue *v = (JsonbValue *) jbv_buf;
	v->type = jbvBinary;
	v->val.binary.data = (JsonbContainer *) c;
	v->val.binary.len = len;
}
SiftStatus sift_r3_jb_get_key(const void *c, const char *key, int len, void *jbv_buf, CR3JsonbVal *out, bool *found_out, SiftErrBuf *err) {
	const JsonbContainer *jc = (const JsonbContainer *) c;
	*found_out = false;
	if (likely(JsonContainerIsObject(jc))) {
		uint32 n = JsonContainerSize(jc);
		if (n == 0)
			return SIFT_STATUS_OK;
		const JEntry *children = jc->children;
		const char *data = (const char *) (children + 2 * n);
		uint32 lo = 0, hi = n;
		while (lo < hi) {
			uint32 mid = lo + ((hi - lo) >> 1);
			JEntry je = children[mid];
			uint32 off = fast_jb_offset(children, mid);
			uint32 klen = JBE_HAS_OFF(je) ? (JBE_OFFLENFLD(je) - off) : JBE_OFFLENFLD(je);
			int cmp = klen != (uint32) len ? (klen < (uint32) len ? -1 : 1) : memcmp(data + off, key, (size_t) len);
			if (cmp == 0) {
				uint32 voff = fast_jb_offset(children, n + mid);
				if (likely(fast_jb_fill_val(children[n + mid], data, voff, (JsonbValue *) jbv_buf, out))) {
					*found_out = true;
					return SIFT_STATUS_OK;
				}
				break;
			}
			if (cmp < 0)
				lo = mid + 1;
			else
				hi = mid;
		}
		if (lo >= hi)
			return SIFT_STATUS_OK;
	}
	{
		SiftStatus st;
		SIFT_HOST_TRY(err, st) {
			JsonbValue *v = (JsonbValue *) jbv_buf;
			if (getKeyJsonValueFromContainer((JsonbContainer *) c, key, len, v) != NULL) {
				decode_jbv(v, out);
				*found_out = true;
			}
		}
		SIFT_HOST_CATCH();
		return st;
	}
}
SiftStatus sift_r3_jb_iter_init(const void *c, void **it_out, SiftErrBuf *err) {
	const JsonbContainer *jc = (const JsonbContainer *) c;
	uint32 free_mask = ~fast_jb_busy;
	if (likely(free_mask != 0 && (JsonContainerIsObject(jc) || JsonContainerIsArray(jc)))) {
		uint32 slot = (uint32) __builtin_ctz(free_mask);
		FastJbIter *fi = &fast_jb_pool[slot];
		uint32 n = JsonContainerSize(jc);
		fast_jb_busy |= (1u << slot);
		fi->children = jc->children;
		fi->n = n;
		fi->idx = 0;
		fi->key_off = 0;
		if (JsonContainerIsObject(jc)) {
			fi->data = (const char *) (jc->children + 2 * n);
			fi->val_off = fast_jb_offset(jc->children, n);
			fi->state = (uint8) JBI_OBJECT_START;
			fi->is_scalar = false;
		} else {
			fi->data = (const char *) (jc->children + n);
			fi->val_off = 0;
			fi->state = (uint8) JBI_ARRAY_START;
			fi->is_scalar = JsonContainerIsScalar(jc);
		}
		*it_out = fi;
		return SIFT_STATUS_OK;
	}
	{
		SiftStatus st;
		*it_out = NULL;
		SIFT_HOST_TRY(err, st) { *it_out = JsonbIteratorInit((JsonbContainer *) c); }
		SIFT_HOST_CATCH();
		return st;
	}
}
static inline SiftStatus
fast_jb_finish(FastJbIter *fi, void **it_io, int *tok_out,
			   JsonbIteratorToken tok, SiftStatus st) {
	fast_jb_release(fi);
	*it_io = NULL;
	*tok_out = (int) tok;
	return st;
}
static inline SiftStatus
fast_jb_emit_val(FastJbIter *fi, JEntry je, uint32 *off_io, JsonbValue *v,
				 CR3JsonbVal *out, JsonbIteratorToken ok_tok, uint8 next_state,
				 void **it_io, int *tok_out) {
	if (likely(fast_jb_fill_val(je, fi->data, *off_io, v, out))) {
		JBE_ADVANCE_OFFSET(*off_io, je);
		fi->idx++;
		fi->state = next_state;
		*tok_out = (int) ok_tok;
		return SIFT_STATUS_OK;
	}
	return fast_jb_finish(fi, it_io, tok_out, WJB_DONE, SIFT_STATUS_ERR_CORRUPT_DATA);
}
SiftStatus sift_r3_jb_iter_next(void **it_io, void *jbv_buf, CR3JsonbVal *out, int *tok_out, SiftErrBuf *err) {
	void *raw = *it_io;
	if (likely(raw != NULL && fast_jb_is_pooled(raw))) {
		FastJbIter *fi = (FastJbIter *) raw;
		JsonbValue *v = (JsonbValue *) jbv_buf;
		switch ((JsonbIterState) fi->state) {
		case JBI_OBJECT_START:
			v->type = jbvObject;
			v->val.object.nPairs = (int) fi->n;
			fi->state = (uint8) JBI_OBJECT_KEY;
			*tok_out = (int) WJB_BEGIN_OBJECT;
			return SIFT_STATUS_OK;
		case JBI_OBJECT_KEY:
			if (fi->idx >= fi->n)
				return fast_jb_finish(fi, it_io, tok_out, WJB_END_OBJECT, SIFT_STATUS_OK);
			{
				JEntry je = fi->children[fi->idx];
				uint32 off = fi->key_off;
				uint32 len = JBE_HAS_OFF(je) ? (JBE_OFFLENFLD(je) - off) : JBE_OFFLENFLD(je);
				v->type = jbvString;
				v->val.string.val = (char *) (fi->data + off);
				v->val.string.len = (int) len;
				*out = (CR3JsonbVal) {.ty = (int) jbvString, .ptr = fi->data + off, .len = (int) len};
				fi->key_off = off + len;
				fi->state = (uint8) JBI_OBJECT_VALUE;
				*tok_out = (int) WJB_KEY;
				return SIFT_STATUS_OK;
			}
		case JBI_OBJECT_VALUE:
			return fast_jb_emit_val(fi, fi->children[fi->n + fi->idx], &fi->val_off,
									v, out, WJB_VALUE, (uint8) JBI_OBJECT_KEY, it_io, tok_out);
		case JBI_ARRAY_START:
			v->type = jbvArray;
			v->val.array.nElems = (int) fi->n;
			v->val.array.rawScalar = fi->is_scalar;
			fi->state = (uint8) JBI_ARRAY_ELEM;
			*tok_out = (int) WJB_BEGIN_ARRAY;
			return SIFT_STATUS_OK;
		case JBI_ARRAY_ELEM:
			if (fi->idx >= fi->n)
				return fast_jb_finish(fi, it_io, tok_out, WJB_END_ARRAY, SIFT_STATUS_OK);
			return fast_jb_emit_val(fi, fi->children[fi->idx], &fi->key_off,
									v, out, WJB_ELEM, fi->state, it_io, tok_out);
		}
		return fast_jb_finish(fi, it_io, tok_out, WJB_DONE, SIFT_STATUS_ERR_CORRUPT_DATA);
	}
	{
		SiftStatus st;
		*tok_out = WJB_DONE;
		SIFT_HOST_TRY(err, st) {
			JsonbIterator *it = (JsonbIterator *) *it_io;
			JsonbValue *v = (JsonbValue *) jbv_buf;
			JsonbIteratorToken tok = JsonbIteratorNext(&it, v, true);
			*it_io = it;
			*tok_out = (int) tok;
			if (tok == WJB_KEY || tok == WJB_VALUE || tok == WJB_ELEM)
				decode_jbv(v, out);
		}
		SIFT_HOST_CATCH();
		return st;
	}
}
void sift_r3_jb_iter_free(void *it) {
	if (it == NULL)
		return;
	if (likely(fast_jb_is_pooled(it)))
		fast_jb_release(it);
	else
		pfree(it);
}
SiftStatus sift_r3_numeric_scale(const void *num, int *out, SiftErrBuf *err) {
	if (likely(!VARATT_IS_COMPRESSED(num) && !VARATT_IS_EXTERNAL(num))) {
		const uint8 *p = (const uint8 *) VARDATA_ANY(num);
		uint16 hdr;
		memcpy(&hdr, p, sizeof(hdr));
		uint16 sign_bits = hdr & 0xC000u;
		if (likely(sign_bits == 0x8000u)) {
			*out = (int) ((hdr & 0x1F80u) >> 7);
			return SIFT_STATUS_OK;
		}
		if (sign_bits != 0xC000u) {
			*out = (int) (hdr & 0x3FFFu);
			return SIFT_STATUS_OK;
		}
	}
	{
		SiftStatus st;
		*out = 0;
		SIFT_HOST_TRY(err, st) { *out = DatumGetInt32(DirectFunctionCall1(numeric_scale, NumericGetDatum((Numeric) num))); }
		SIFT_HOST_CATCH();
		return st;
	}
}
SiftStatus sift_r3_numeric_float8(const void *num, double *out, SiftErrBuf *err) {
	SiftStatus st;
	*out = 0.0;
	SIFT_HOST_TRY(err, st) { *out = DatumGetFloat8(DirectFunctionCall1(numeric_float8_no_overflow, NumericGetDatum((Numeric) num))); }
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_r3_numeric_out(const void *num, char **out, SiftErrBuf *err) {
	SiftStatus st;
	*out = NULL;
	SIFT_HOST_TRY(err, st) { *out = DatumGetCString(DirectFunctionCall1(numeric_out, NumericGetDatum((Numeric) num))); }
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_r3_int8_out(int64 v, char **out, SiftErrBuf *err) {
	SiftStatus st;
	*out = NULL;
	SIFT_HOST_TRY(err, st) { *out = DatumGetCString(DirectFunctionCall1(int8out, Int64GetDatum(v))); }
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_r3_arr_iter_begin(const void *arr_p, uint32 *elem_oid_out, void **it_out, SiftErrBuf *err) {
	SiftStatus st;
	*elem_oid_out = InvalidOid;
	*it_out = NULL;
	SIFT_HOST_TRY(err, st) {
		ArrayType *arr = (ArrayType *) arr_p;
		const Oid elem = ARR_ELEMTYPE(arr);
		ArrayMetaState meta = {.element_type = elem};
		sift_rs_shred_arr_elem_meta(elem, FLOAT8PASSBYVAL, &meta.typlen, &meta.typbyval, &meta.typalign);
		*elem_oid_out = elem;
		*it_out = array_create_iterator(arr, 0, &meta);
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_r3_arr_iter_next(void *it, uint32 elem_oid, CR3ArrElem *out, bool *has_next_out, SiftErrBuf *err) {
	SiftStatus st;
	*has_next_out = false;
	SIFT_HOST_TRY(err, st) {
		Datum d;
		bool isnull = false;
		if (array_iterate((ArrayIterator) it, &d, &isnull)) {
			*has_next_out = true;
			*out = (CR3ArrElem) {.isnull = isnull};
			if (!isnull) {
				if (sift_rs_shred_arr_is_int(elem_oid)) {
					out->is_int = true;
					out->ival = elem_oid == INT2OID ? DatumGetInt16(d) : elem_oid == INT4OID ? DatumGetInt32(d) : DatumGetInt64(d);
				} else {
					text *t = DatumGetTextPP(d);
					out->str_ptr = VARDATA_ANY(t);
					out->str_len = (int) VARSIZE_ANY_EXHDR(t);
					out->str_free_ptr = ((Pointer) t != DatumGetPointer(d)) ? (void *) t : NULL;
				}
			}
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
void sift_r3_arr_iter_end(void *it) { if (it != NULL) array_free_iterator((ArrayIterator) it); }
SiftStatus sift_r3_recheck_init_fmgr(MemoryContext mcxt, const SiftShredSpec *spec, MemoryContext *err_cx_out, void **in_fns_out, SiftErrBuf *err) {
	SiftStatus st;
	*err_cx_out = NULL;
	*in_fns_out = NULL;
	SIFT_HOST_TRY(err, st) {
		MemoryContext old = MemoryContextSwitchTo(mcxt);
		FmgrInfo *in_fns;
		*err_cx_out = AllocSetContextCreate(mcxt, "sift shred recheck errors", ALLOCSET_SMALL_SIZES);
		in_fns = palloc0(Max(spec->ncols, 1) * sizeof(FmgrInfo));
		for (int c = 0; c < spec->ncols; c++) {
			Oid fn = sift_rs_shred_recheck_input_fn((int) spec->cols[c].type);
			if (OidIsValid(fn))
				fmgr_info(fn, &in_fns[c]);
		}
		*in_fns_out = in_fns;
		MemoryContextSwitchTo(old);
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_r3_recheck_save_error(MemoryContext err_cx, int code_tag, const char *msg, void **edata_out, SiftErrBuf *err) {
	SiftStatus st;
	*edata_out = NULL;
	SIFT_HOST_TRY(err, st) {
		ErrorSaveContext esc = {T_ErrorSaveContext};
		MemoryContext old = MemoryContextSwitchTo(err_cx);
		esc.details_wanted = true;
		errsave((Node *) &esc, (errcode(sift_rs_shred_save_sqlstate(code_tag)), errmsg("%s", msg)));
		*edata_out = esc.error_data;
		MemoryContextSwitchTo(old);
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_r3_recheck_input_call_safe(void *in_fns, int col, int shred_ty, MemoryContext err_cx, char *text, bool *ok_out, int64 *ival_out, double *fval_out, void **edata_out, SiftErrBuf *err) {
	SiftStatus st;
	*ok_out = false;
	*ival_out = 0;
	*fval_out = 0.0;
	*edata_out = NULL;
	SIFT_HOST_TRY(err, st) {
		ErrorSaveContext esc = {T_ErrorSaveContext};
		MemoryContext old = MemoryContextSwitchTo(err_cx);
		Datum d;
		bool ok;
		esc.details_wanted = true;
		ok = InputFunctionCallSafe(&((FmgrInfo *) in_fns)[col], text, InvalidOid, -1, (Node *) &esc, &d);
		MemoryContextSwitchTo(old);
		pfree(text);
		*ok_out = ok;
		if (!ok)
			*edata_out = esc.error_data;
		else {
			switch ((SiftShredType) shred_ty) {
			case SIFT_SHRED_BOOL:
				*ival_out = DatumGetBool(d);
				break;
			case SIFT_SHRED_INT2:
				*ival_out = DatumGetInt16(d);
				break;
			case SIFT_SHRED_INT4:
				*ival_out = DatumGetInt32(d);
				break;
			case SIFT_SHRED_INT8:
				*ival_out = DatumGetInt64(d);
				break;
			default:
				*fval_out = shred_ty == SIFT_SHRED_FLOAT4 ? sift_f4_datum_wide(d) : DatumGetFloat8(d);
				break;
			}
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_r3_recheck_value_text(const CR3JsonbVal *v, char **out, SiftErrBuf *err) {
	SiftStatus st;
	*out = NULL;
	SIFT_HOST_TRY(err, st) {
		switch ((enum jbvType) v->ty) {
		case jbvString:
			*out = pnstrdup((const char *) v->ptr, v->len);
			break;
		case jbvNumeric:
			*out = DatumGetCString(DirectFunctionCall1(numeric_out, NumericGetDatum((Numeric) v->ptr)));
			break;
		case jbvBool:
			*out = pstrdup(v->boolean ? "true" : "false");
			break;
		case jbvBinary:
			*out = JsonbToCString(NULL, (JsonbContainer *) v->ptr, v->len);
			break;
		default:
			*out = NULL;
			break;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
int64 sift_r3_recheck_numeric_int8(const void *num, bool *err_flag) { return sift_numeric_int8((Numeric) num, err_flag); }
SiftStatus sift_r3_recheck_format_type(uint32 typid, char **out, SiftErrBuf *err) {
	SiftStatus st;
	*out = NULL;
	SIFT_HOST_TRY(err, st) { *out = format_type_be((Oid) typid); }
	SIFT_HOST_CATCH();
	return st;
}
bool sift_r3_recheck_json_null_cast_raises(void) { return SIFT_JSON_NULL_CAST_RAISES; }
const char *sift_shred_pay_jsonb(const void *ev, uint32 *len) {
	Jsonb *jb = JsonbValueToJsonb((JsonbValue *) ev);
	*len = VARSIZE(jb);
	return (const char *) jb;
}
bool sift_shred_held_int(const char *payload, uint32 len, int64 *out) {
	int rc = sift_rs_shred_held_int(payload, len, out);
	if (rc < 0)
		SIFT_FAIL_CORRUPT("sift: a kept jsonb value of %u bytes is not one", len);
	return rc > 0;
}
SiftShred *sift_shred_create(const SiftShredSpec *spec, const SiftShredLimits *limits, bool cached) {
	SiftShred *out = NULL;
	SIFT_RS_CALL(NULL, sift_rs_shred_create(spec, limits, cached, &out, &_sift_eb));
	return out;
}
void sift_shred_begin(SiftShred *sh) { SIFT_RS_CALL(NULL, sift_rs_shred_begin(sh, &_sift_eb)); }
SiftShredKey sift_shred_key(SiftShred *sh, const char *key, int len) {
	int out = SIFT_SHRED_SKIP;
	SIFT_RS_CALL(NULL, sift_rs_shred_key(sh, key, len, &out, &_sift_eb));
	return (SiftShredKey) out;
}
bool sift_shred_enter(SiftShred *sh, bool is_array) {
	bool out = false;
	SIFT_RS_CALL(NULL, sift_rs_shred_enter(sh, is_array, &out, &_sift_eb));
	return out;
}
void sift_shred_null(SiftShred *sh) { SIFT_RS_CALL(NULL, sift_rs_shred_null(sh, &_sift_eb)); }
void sift_shred_bool(SiftShred *sh, bool b) { SIFT_RS_CALL(NULL, sift_rs_shred_bool(sh, b, &_sift_eb)); }
void sift_shred_string(SiftShred *sh, const char *s, int len) { SIFT_RS_CALL(NULL, sift_rs_shred_string(sh, s, len, &_sift_eb)); }
void sift_shred_number(SiftShred *sh, const char *text, int len) { SIFT_RS_CALL(NULL, sift_rs_shred_number(sh, text, len, &_sift_eb)); }
void sift_shred_finish(SiftShred *sh) { SIFT_RS_CALL(NULL, sift_rs_shred_finish(sh, &_sift_eb)); }
void sift_shred_value_rc(SiftShred *sh, Jsonb *jb, SiftShredRecheck *rc) { SIFT_RS_CALL(NULL, sift_rs_shred_value_rc(sh, jb, rc, &_sift_eb)); }
void sift_shred_jsonb(SiftShred *sh, Jsonb *jb) { SIFT_RS_CALL(NULL, sift_rs_shred_jsonb(sh, jb, &_sift_eb)); }
void sift_shred_array(SiftShred *sh, ArrayType *arr) { SIFT_RS_CALL(NULL, sift_rs_shred_array(sh, arr, &_sift_eb)); }
