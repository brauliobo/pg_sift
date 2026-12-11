/*
 * col/f2/scope/lz4file.c - unconditional 64 KiB block LZ4 compression over
 * PostgreSQL BufFiles (including SharedFileSet files without SEEK_END).
 */
/* check-memory: allow-allocs block offset directory grows by 9 bytes per 64 KiB block */
#include "col/f2/scope/lz4file.h"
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

uint64
sift_lz4w_finish(SiftLz4Writer *w)
{
	SiftLz4Footer ft;
	uint64		dir_off;
	uint64		total;

	sift_scope_spill_flush(w);
	dir_off = w->disk_len;
	if (w->nblks > 0)
	{
		Size		off_bytes = sizeof(uint64) * ((Size) w->nblks + 1);

		BufFileWrite(w->file, w->blk_off, off_bytes);
		BufFileWrite(w->file, w->blk_lz4, w->nblks);
		w->disk_len += off_bytes + w->nblks;
	}
	ft = (SiftLz4Footer) {
		.magic = SIFT_LZ4F_MAGIC,
		.nblks = w->nblks,
		.raw_len = w->raw_len,
		.dir_off = dir_off
	};
	BufFileWrite(w->file, &ft, sizeof(ft));
	total = w->disk_len + sizeof(ft);
	sift_scope_spill_free(w);
	return total;
}

/* The bytes of the directory of nblks blocks: the offsets of their starts and of the end, and a flag each */
static uint64
lz4_dir_bytes(uint32 nblks)
{
	return nblks == 0 ? 0 : sizeof(uint64) * ((uint64) nblks + 1) + nblks;
}

void
sift_lz4r_open(SiftLz4Reader *r, BufFile *f, uint64 disk_len)
{
	SiftLz4Footer ft;

	sift_scope_spill_init(r, f, CurrentMemoryContext, "scope summary");
	SIFT_INVARIANT(disk_len >= sizeof(ft), "lz4file: truncated file (%llu bytes)", (unsigned long long) disk_len);
	sift_scope_spill_seek(r, disk_len - sizeof(ft));
	BufFileReadExact(f, &ft, sizeof(ft));
	SIFT_INVARIANT(ft.magic == SIFT_LZ4F_MAGIC, "lz4file: bad footer magic");
	SIFT_INVARIANT(ft.dir_off <= disk_len - sizeof(ft) && disk_len - sizeof(ft) - ft.dir_off == lz4_dir_bytes(ft.nblks) &&
				   lz4_dir_bytes(ft.nblks) <= MaxAllocSize, "lz4file: a directory of %u blocks at %llu does not end a file of %llu bytes", ft.nblks,
				   (unsigned long long) ft.dir_off, (unsigned long long) disk_len);
	SIFT_INVARIANT(ft.nblks == 0 ? ft.raw_len == 0 :
				   ft.raw_len > (uint64) (ft.nblks - 1) * SIFT_SCOPE_SPILL_BLK && ft.raw_len <= (uint64) ft.nblks * SIFT_SCOPE_SPILL_BLK,
				   "lz4file: raw bytes %llu do not fill a directory of %u blocks", (unsigned long long) ft.raw_len, ft.nblks);
	r->nblks = ft.nblks;
	r->raw_len = ft.raw_len;
	if (r->nblks > 0)
	{
		Size		off_bytes = sizeof(uint64) * ((Size) r->nblks + 1);

		r->blk_off = palloc(off_bytes);
		r->blk_lz4 = palloc(r->nblks);
		sift_scope_spill_seek(r, ft.dir_off);
		BufFileReadExact(f, r->blk_off, off_bytes);
		BufFileReadExact(f, r->blk_lz4, r->nblks);
	}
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
