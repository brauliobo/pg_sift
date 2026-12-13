/*
 * col/f2/scope/lz4file.c - unconditional 64 KiB block LZ4 compression over
 * PostgreSQL BufFiles (including SharedFileSet files without SEEK_END).
 */
#include "col/f2/scope/lz4file.h"
#include "core/bounds.h"
#include "col/f2/scope/spill_impl.h"

#define SIFT_LZ4F_MAGIC UINT32_C(0x534C5A34)	/* "SLZ4" */

typedef struct SiftLz4Footer
{
	uint32		magic;
	uint32		nblks;
	uint64		raw_len;
	uint64		dir_off;
} SiftLz4Footer;

void
sift_lz4w_init(SiftLz4Writer *w, BufFile *f, MemoryContext mcxt)
{
	sift_scope_spill_init(w, f, mcxt, "scope summary");
}

void
sift_lz4w_write(void *arg, const void *bytes, uint64 len)
{
	sift_scope_spill_append(arg, bytes, len);
}

/* The bytes of the directory of nblks blocks: the offsets of their starts and of the end, and a flag each */
static uint64
lz4_dir_bytes(uint32 nblks)
{
	return nblks == 0 ? 0 : sizeof(uint64) * ((uint64) nblks + 1) + nblks;
}

static void
write_column(SiftLz4Writer *w, BufFile *spool, void *buf, Size cap, uint64 left)
{
	sift_phase_visit(sift_resource_id(scope_spill_encode, write_column_visits, count));
	if (spool != NULL)
		sift_scope_spill_position(w, spool, 0);
	while (left > 0)
	{
		const Size n = (Size) Min(left, cap);

		CHECK_FOR_INTERRUPTS();
		if (spool != NULL)
			BufFileReadExact(spool, buf, n);
		BufFileWrite(w->file, buf, n);
		left -= n;
	}
}

uint64
sift_lz4w_finish(SiftLz4Writer *w)
{
	sift_phase_visit(sift_resource_id(scope_spill_encode, lz4w_finish_visits, count));
	SiftLz4Footer ft;
	uint64		total;

	sift_scope_spill_seal(w);
	if (w->need_seek)
		sift_scope_spill_seek(w, w->disk_len);
	if (w->nblks > 0)
	{
		write_column(w, w->offsets, w->blk_off, sizeof(w->blk_off), ((uint64) w->nblks + 1) * sizeof(uint64));
		write_column(w, w->flags, w->blk_lz4, sizeof(w->blk_lz4), w->nblks);
	}
	ft = (SiftLz4Footer) {
		.magic = SIFT_LZ4F_MAGIC,
		.nblks = w->nblks,
		.raw_len = w->raw_len,
		.dir_off = spill_file_offset(w, w->disk_len)
	};
	BufFileWrite(w->file, &ft, sizeof(ft));
	total = ft.dir_off + lz4_dir_bytes(w->nblks) + sizeof(ft);
	sift_scope_spill_free(w);
	return total;
}

void
sift_lz4r_open(SiftLz4Reader *r, BufFile *f, uint64 disk_len)
{
	sift_phase_visit(sift_resource_id(scope_spill_encode, lz4r_open_visits, count));
	SiftLz4Footer ft;

	sift_scope_spill_init(r, f, CurrentMemoryContext, "scope summary");
	if (disk_len < sizeof(ft))
		ereport(ERROR, (errcode(ERRCODE_DATA_CORRUPTED),
						errmsg("lz4file: truncated file (%llu bytes)", (unsigned long long) disk_len),
						errhint("Retry the scope build and check temporary storage.")));
	sift_scope_spill_seek(r, disk_len - sizeof(ft));
	BufFileReadExact(f, &ft, sizeof(ft));
	if (ft.magic != SIFT_LZ4F_MAGIC)
		ereport(ERROR, (errcode(ERRCODE_DATA_CORRUPTED),
						errmsg("lz4file: bad footer magic"),
						errhint("Retry the scope build and check temporary storage.")));
	if (ft.dir_off > disk_len - sizeof(ft) || disk_len - sizeof(ft) - ft.dir_off != lz4_dir_bytes(ft.nblks))
		ereport(ERROR, (errcode(ERRCODE_DATA_CORRUPTED),
						errmsg("lz4file: a directory of %u blocks at %llu does not end a file of %llu bytes", ft.nblks,
							   (unsigned long long) ft.dir_off, (unsigned long long) disk_len),
						errhint("Retry the scope build and check temporary storage.")));
	if (ft.raw_len / r->blk + (ft.raw_len % r->blk != 0) != ft.nblks)
		ereport(ERROR, (errcode(ERRCODE_DATA_CORRUPTED),
						errmsg("lz4file: raw bytes %llu do not fill a directory of %u blocks", (unsigned long long) ft.raw_len, ft.nblks),
						errhint("Retry the scope build and check temporary storage.")));
	r->nblks = ft.nblks;
	r->raw_len = ft.raw_len;
	r->disk_len = ft.dir_off;
}

void
sift_lz4r_read(void *arg, uint64 off, uint64 len, void *dst)
{
	sift_scope_spill_read(arg, off, len, dst);
}

void
sift_lz4r_close(SiftLz4Reader *r)
{
	sift_scope_spill_free(r);
}
