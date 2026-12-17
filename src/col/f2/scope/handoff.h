/*
 * col/f2/scope/handoff.h - the bytes one participant of a parallel scope build hands to the others: a slot of the shared memory of the build, and
 * past it a block-compressed file of the shared file set (lz4file.h). What fits the slot writes no temporary file.
 */
#ifndef SIFT_F2_SCOPE_HANDOFF_H
#define SIFT_F2_SCOPE_HANDOFF_H

#include "storage/sharedfileset.h"

#include "col/f2/cube/meta.h"
#include "col/f2/scope/lz4file.h"

/* What a participant wrote, in the shared memory of the build */
typedef struct SiftHandoffLen
{
	uint64		shm_len;
	uint64		raw_len;
	uint64		disk_len;
} SiftHandoffLen;

typedef struct SiftHandoffWriter
{
	char	   *shm;
	uint64		cap;
	uint64		shm_len;
	uint64		raw_len;
	SharedFileSet *fs;
	const char *name;
	MemoryContext mcxt;		/* the participant's: the file and its writer are made on the first byte past the slot, under any caller */
	BufFile    *file;
	SiftLz4Writer lz4;
	SiftScopePoolBudget *budget;
	uint64		budget_held;
} SiftHandoffWriter;

typedef struct SiftHandoffReader
{
	const char *shm;
	BufFile    *file;
	SiftLz4Reader lz4;
#ifdef SIFT_TESTING
	char		name[64];
#endif
} SiftHandoffReader;

extern void sift_handoff_writer_init(SiftHandoffWriter *w, char *shm, uint64 cap, SharedFileSet *fs, const char *name, MemoryContext mcxt);
extern void sift_handoff_writer_set_budget(SiftHandoffWriter *w, SiftScopePoolBudget *budget);
extern void sift_handoff_write(void *arg, const void *bytes, uint64 len);
/* The tail compressed and its file closed: what a reader needs */
extern SiftHandoffLen sift_handoff_finish(SiftHandoffWriter *w);

extern void sift_handoff_reader_open(SiftHandoffReader *r, char *shm, SiftHandoffLen len, SharedFileSet *fs, const char *name);
extern void sift_handoff_read(void *arg, uint64 off, uint64 len, void *dst);
extern void sift_handoff_reader_close(SiftHandoffReader *r);

#endif							/* SIFT_F2_SCOPE_HANDOFF_H */
