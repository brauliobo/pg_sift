/*
 * bridge.h - temporary: the text engine for the plugin (rust/crates/sift-mariadb/src/bridge.rs), until that engine is safe Rust.
 *
 * The engine raises an error by a jump that only C can catch. Each function here is one whole operation inside one error frame and
 * returns 0, or -1 with the message in err; one that makes a handle returns it, or NULL with the message. Its callbacks return -1 to stop it. Any thread may call any of them.
 */
#ifndef SIFT_MDB_BRIDGE_H
#define SIFT_MDB_BRIDGE_H

#include "store.h"

#define BR_ERR	1024

typedef struct BrOptions
{
	double		k1,
				b;
	const char *stemmer,		/* "" for none */
			   *fields;
	int			prefix_index;
	bool		case_folding,
				accent_folding,
				positions,
				keyword;
} BrOptions;

/* A mapped segment: slot is its place in the block numbers of the index, map its entry in the table of mapped files */
typedef struct BrSegment
{
	SiftSegEntry e;
	uint32		slot;
	uint32		blocks;
	int			map;
} BrSegment;

typedef struct BrQuery
{
	const BrSegment *segs;
	size_t		nsegs;
	const int64 *dead[2];		/* documents that do not count, ascending */
	size_t		ndead[2];
	const int64 *only;			/* the documents a filter allows, ascending; NULL without a filter */
	size_t		nonly;
	const char *text;
	size_t		len;
	void	   *ctx;
	/* the text of a document, valid until the next call: 1, or 0 when it has none, or -1 */
	int			(*recheck) (void *ctx, int64 doc, const char **text, size_t *len);
} BrQuery;

typedef struct BrBuild BrBuild;

extern void br_temp_dir(const char *dir);

/* The handle of an index; `check` only looks whether the engine accepts the options */
extern SiftRel *br_open(const char *name, const char *dir, uint32 dpp, const BrOptions *o, bool check, char *err);
extern void br_close(SiftRel *sr);
extern int	br_map(const char *path, BrSegment *s, char *err);
extern void br_unmap(const BrSegment *s);

/* Documents into a segment: the file new-<slot>.tmp of the index, synced, or memory (mapped) */
extern BrBuild *br_build(const SiftRel *sr, size_t budget, char *err);
extern int	br_build_add(BrBuild *b, int64 doc, const char *text, size_t len, char *err);
extern int	br_build_end(BrBuild *b, uint64 gen, bool mem, BrSegment *s, char *err);
extern void br_build_free(BrBuild *b);

/* Segments of the index directory into the file new-<slot>.tmp, without the dead */
typedef struct BrMerge
{
	const BrSegment *src;
	size_t		n;
	const int64 *dead;
	size_t		ndead;
	uint64		gen;
	BrSegment	s;				/* with its slot; e.ndocs is 0 when no document is left */
	int64	   *dropped;		/* room for ndead: the dead the sources held */
	size_t		ndropped;
} BrMerge;

extern int	br_merge(const SiftRel *sr, BrMerge *m, char *err);
/* How many of the documents the segment holds */
extern int	br_holds(const SiftRel *sr, const BrSegment *s, const int64 *docs, size_t n, size_t *held, char *err);

extern int	br_count(const SiftRel *sr, const BrQuery *q, int64 *count, char *err);
/* Every match, ascending, some at a time */
extern int	br_matches(const SiftRel *sr, const BrQuery *q, int (*take) (void *ctx, const int64 *docs, size_t n), char *err);
/* The best k. take answers how many of the hits count: that many are missing from k are ranked next */
extern int	br_rank(const SiftRel *sr, const BrQuery *q, size_t k, int64 (*take) (void *ctx, const int64 *docs, const float *scores, size_t n), char *err);
extern int	br_tokens(const SiftRel *sr, const char *text, size_t len, void *ctx, int (*take) (void *ctx, const char *word, size_t len), char *err);

#endif							/* SIFT_MDB_BRIDGE_H */
