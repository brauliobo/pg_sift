/*
 * agg/group/cmp.h - the table of the compact group table of Sift Aggregate (agg/group/compact.h), shared by the table of integer keys (agg/group/compact.c), the table of one text key
 * (agg/group/str.c) and the threads of the parallel aggregation (agg/par/group.c): the one table, whatever memory it lives in. A slot is a power of two words. The count of the rows of a group is the
 * word after its key words, or, when cnt_hi is set, the upper half of key word 1: a packed key of two words whose null flags are all clear, and the one text key (word 0: the hash and the place in
 * the arena of its string, word 1: the length of the string), which then take half the words.
 *
 * The memory of a table is the arena of a thread (arena set: nothing is freed, and a call that needs more than the arena has says so by false or NULL, with the table as it was), or the context of
 * the backend (arena NULL: the table grows as far as the caller's budget lets it).
 */
#ifndef SIFT_AGG_GROUP_CMP_H
#define SIFT_AGG_GROUP_CMP_H

#include "port/pg_bitutils.h"

#include "agg/kern/kern.h"
#include "agg/group/compact.h"
#include "agg/group/fast.h"
#include "core/par/arena.h"

#define CMP_MAX_WORDS	32
#define CMP_NO_ID		UINT32_MAX

/* The strings a text key has had, each once, numbered in the order they came: a group's key holds the number */
typedef struct IStr
{
	uint64		hash;
	uint32		off;
	uint32		len;
} IStr;

typedef struct Intern
{
	uint32	   *ht;				/* the number of a string + 1, 0 for an empty entry; a power of 2 of them */
	uint32		cap;
	uint32		n;
	uint32		str_cap;
	IStr	   *str;
	char	   *arena;
	Size		used;
	Size		arena_cap;
} Intern;

typedef struct SiftCompact
{
	SiftArena  *arena;			/* where the table lives, or NULL: cx */
	MemoryContext cx;
	int			kw;				/* words of the key: 1 for one integer, 2 for a packed key */
	int			sw;				/* words of a slot */
	int			nsum;
	bool		sum32;
	int			sum0;			/* the word of the first sum */
	bool		cnt_hi;			/* the count is the upper half of word 1 (the key of word 1 is its lower half) */
	int			cw;				/* the word of the count, and the bit of it where the count starts, and what a row adds */
	int			cshift;
	uint64		cinc;
	uint64		last_mask;		/* the bits of the last key word that are the key: all, or the lower half when the count has the upper */
	bool		strm;			/* one text key held by the table itself: a slot is its hash, its place in the arena and its length, and its count */
	int8	   *word;			/* the first word of each aggregate state, or -1 */
	SiftPackSpec pack;			/* a set of fixed-width keys: the key columns in the two words of its packed key */
	int			strk;			/* the text key's place among the keys of the set, or -1: its word has the number of the string, and the null flags of every key column from bit 32 */
	uint64	   *rowk;			/* a text among other keys: the key words of the rows of a batch, kw each */
	Intern		in;
	uint32	   *code_id;		/* the number of the string of each code of the dictionary of the part named by map_gen (CMP_NO_ID: not seen) */
	uint64	   *code_ent;		/* strm: of each code, the hash of its string, and from bit 32 its place in the arena + 1 once it has a group (0: not seen) */
	uint32		code_cap;
	uint32		map_n;
	uint32		map_filled;
	uint64		map_gen;
	uint64	   *tab;
	uint64		cap;
	uint64		mask;
	uint64		count;
	uint64		rows;
	AggAcc	   *emit_acc;
	uint64		null_group[CMP_MAX_WORDS];	/* kw 1: the group of the rows whose key is NULL */
} SiftCompact;

/* The rows of a count, and the sums, into the group of a slot: what a partial aggregate of the same group adds */

/* ---- memory ---- */

/* n bytes at align, zeroed when zero; NULL when the arena has no room */

/* An arena keeps what it gave: it is rewound, not freed */

/* ---- the layout, and the table ---- */

/*
 * The layout of the slots of the table of c->kw key words (strk: the text key's place, or -1) and c->nsum sums: c->sw and the words of the parts of a slot. cnt_hi: the
 * count takes the upper half of key word 1, when the keys are two words with a text in neither and word 1 has no bit above 31 (a packed key whose null flags are clear, key1_u32). false when the
 * slot would pass max_words.
 */
extern bool cmp_layout(SiftCompact *c, bool key1_u32, int max_words);
/* The table of cap slots (a power of 2), empty; false when the arena has no room */
extern bool cmp_init(SiftCompact *c, uint64 cap);
/* The memory the table holds: slots, strings and their numbers */
extern uint64 cmp_bytes(const SiftCompact *c);
/*
 * What the table would hold at the peak of taking bytes more bytes of strings and n more strings, the arrays that grow held old and new at once while they are copied; SIZE_MAX when an array
 * would pass MaxAllocSize (the offsets of the strings are 32 bits)
 */
extern Size cmp_grow_peak(const SiftCompact *c, Size bytes, uint32 n);
/* Room for n more groups at the load limit of 5 in 8, so that the next n rows grow nothing; false when the groups would need more than budget bytes (the tables of both sizes are held while the groups move) or the arena has no room */
extern bool cmp_reserve(SiftCompact *c, uint64 n, uint64 budget);
extern void cmp_free_all(SiftCompact *c);

/* ---- the numbers of the strings (a text key among other keys, or with sums) ---- */

/* The number of the string whose hash is h (the same function of the bytes for every call on a table), which is new when it has none yet; CMP_NO_ID when the arena has no room (the numbers are as they were) */
extern uint32 cmp_intern_h(SiftCompact *c, uint64 h, const char *p, uint32 len);


/* Room for n more strings of bytes bytes in all: their numbers, and the places they take, so that cmp_intern of that many cannot fail */
extern bool cmp_intern_reserve(SiftCompact *c, uint32 n, Size bytes);

/* ---- one text key (strm) ---- */

/* The slot of the string of a code, whose place in the arena is known */
/* The bytes of a new string in the arena of the strings: false when the memory has no room */
extern bool sstr_put(SiftCompact *c, const char *p, uint32 len);


/* The groups of the table again in a table of twice the slots */

/* The rows sel[0 .. n-1] of the text vector kv into the table, which has room for n more groups */
extern void sstr_batch(SiftCompact *c, SiftAggGroup *g, const SiftVec *kv, uint16 n);

#endif							/* SIFT_AGG_GROUP_CMP_H */
