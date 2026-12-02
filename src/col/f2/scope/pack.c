#include "postgres.h"

#include "fmgr.h"
#include "storage/buffile.h"
#include "utils/memutils.h"

#include "col/compress.h"
#include "col/codec/codec.h"
#include "col/f2/scope/chunk_tree.h"
#include "col/f2/scope/scope.h"
#include "core/f2/meta.h"
#include "core/memtrack.h"
#include "core/page_io.h"

#define SCOPE_PACK_LEVEL	SIFT_SCOPE_PACK_LEVEL

static void
flat_append(void *arg, const void *bytes, uint64 n)
{
	appendBinaryStringInfo(arg, bytes, (int) n);
}

static void
flat_write_at(void *arg, uint64 off, const void *bytes, uint64 n)
{
	StringInfo	si = arg;

	memcpy(si->data + off, bytes, n);
}

static void
buffile_append(void *arg, const void *bytes, uint64 n)
{
	BufFileWrite(arg, bytes, (Size) n);
}

static void
buffile_read_cb(void *arg, uint64 off, uint64 len, void *dst)
{
	sift_f2_scope_file_read(arg, off, len, dst);
}

void
sift_f2_scope_file_seek(BufFile *file, uint64 off)
{
	int64		blk = (int64) (off / BLCKSZ);
	off_t		rem = (off_t) (off % BLCKSZ);

	if (BufFileSeekBlock(file, blk) != 0 ||
		(rem != 0 && BufFileSeek(file, 0, rem, SEEK_CUR) != 0))
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not seek in scope summary file: %m")));
}

static void
buffile_write_at(void *arg, uint64 off, const void *bytes, uint64 n)
{
	sift_f2_scope_file_seek(arg, off);
	BufFileWrite(arg, bytes, (Size) n);
}

void
sift_f2_scope_pack(const StringInfoData *obj, StringInfo out)
{
	SiftScopeSection raw = {.p = obj->data, .len = (uint64) obj->len};
	SiftScopeWrite wr = {.append = flat_append, .arg = out, .write_at = flat_write_at};

	initStringInfo(out);
	sift_scope_ctree_pack(&raw, &wr, NULL, NULL);
}

void
sift_f2_scope_file_read(void *arg, uint64 off, uint64 len, char *out)
{
	BufFile    *file = arg;

	sift_f2_scope_file_seek(file, off);
	BufFileReadExact(file, out, len);
}

BufFile *
sift_f2_scope_pack_file(BufFile *raw, uint64 len, uint64 *packed_len)
{
	BufFile    *file = BufFileCreateTemp(false);
	SiftScopeSection src = {.len = len, .read = buffile_read_cb, .arg = raw};
	SiftScopeWrite wr = {.append = buffile_append, .arg = file, .read = buffile_read_cb, .write_at = buffile_write_at};

	sift_scope_ctree_pack(&src, &wr, NULL, NULL);
	*packed_len = wr.len;
	return file;
}

bool
sift_f2_scope_open_part(Relation rel, const SiftPart *part, SiftScopeMeta *m, uint32 flags)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope summary");
	MemoryContext old = MemoryContextSwitchTo(cx);
	bool		ok = sift_scope_ctree_open(rel, part, m, flags);

	MemoryContextSwitchTo(old);
	if (ok)
		m->owner = cx;
	else
		MemoryContextDelete(cx);
	return ok;
}

const SiftManifestScopeRef *
sift_f2_scope_ref(const SiftPlanSnapshot *plan, int ord)
{
	for (int i = 0; i < plan->nscopes; i++)
		if (plan->scopes[i].scope_ord == ord && (plan->scopes[i].flags & SIFT_SCOPEREF_ACTIVE))
			return &plan->scopes[i];
	return NULL;
}

void
sift_f2_scope_open_ref(Relation rel, const SiftManifestScopeRef *ref, SiftScopeMeta *m, uint32 flags)
{
	if (!sift_f2_scope_open_part(rel, sift_part_open(rel, ref->header_blk, ref->meta_gen, 0), m, flags))
		SIFT_CORRUPT(rel, "The summary of scope %d is damaged.", ref->scope_ord);
}

#ifdef SIFT_TESTING

PG_FUNCTION_INFO_V1(sift_test_scope_pack_legacy);

Datum
sift_test_scope_pack_legacy(PG_FUNCTION_ARGS)
{
	PG_RETURN_BOOL(true);
}

#endif
