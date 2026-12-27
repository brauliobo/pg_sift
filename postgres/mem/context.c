#include "postgres/ffi.h"

SiftStatus sift_host_pg_mcxt_reset(MemoryContext cx, SiftErrBuf *err) {
	SiftStatus	st;
	if (cx == NULL)
		return SIFT_STATUS_OK;
	SIFT_HOST_TRY(err, st) {
		MemoryContextReset(cx);
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_host_pg_mcxt_delete(MemoryContext cx, SiftErrBuf *err) {
	SiftStatus	st;
	if (cx == NULL)
		return SIFT_STATUS_OK;
	SIFT_HOST_TRY(err, st) {
		MemoryContextDelete(cx);
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_host_pg_mcxt_create_small(MemoryContext parent, const char *name, MemoryContext *out, SiftErrBuf *err) {
	SiftStatus	st;
	*out = NULL;
	SIFT_HOST_TRY(err, st) {
		*out = AllocSetContextCreateInternal(parent ? parent : CurrentMemoryContext, name, ALLOCSET_SMALL_SIZES);
	}
	SIFT_HOST_CATCH();
	return st;
}

MemoryContext sift_pg_mcxt_chunk_ctx(void *p) { return GetMemoryChunkContext(p); }
void sift_pg_mcxt_reset_if(MemoryContext cx) { if (cx != NULL) MemoryContextReset(cx); }
void sift_pg_mcxt_delete_if(MemoryContext cx) { if (cx != NULL) MemoryContextDelete(cx); }
void sift_pg_pfree_if(void *p) { if (p != NULL) pfree(p); }
