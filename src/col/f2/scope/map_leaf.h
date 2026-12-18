/*
 * col/f2/scope/map_leaf.h - the leaves of a map measure in a part: its parent, key and value columns as the part stores them.
 */
#ifndef SIFT_F2_SCOPE_MAP_LEAF_H
#define SIFT_F2_SCOPE_MAP_LEAF_H

#include "col/f2/scope/int.h"
#include "table/f2/tbl.h"

static inline int
phys_direct(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, int leaf)
{
	const int	phys = sift_f2s_slot_phys(p, s, leaf);

	return s->map == NULL || s->map->mode[leaf] == SIFT_CMAP_DIRECT ? phys : -1;
}

static inline int
parent_leaf(const SiftF2ScopeParts *p, const SiftScopeMapMeasure *m)
{
	return p->store->schema->cols[m->val_leaf].parent;
}

static inline bool
map_phys(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftScopeMapMeasure *m, int *parent, int *key, int *val)
{
	*parent = phys_direct(p, s, parent_leaf(p, m));
	*key = phys_direct(p, s, m->key_leaf);
	*val = phys_direct(p, s, m->val_leaf);
	return *parent >= 0 && *key >= 0 && *val >= 0;
}

static inline bool
maps_have_key(const SiftScopeMapMeasures *maps, uint16 val_leaf, const char *s, uint32 len)
{
	if (len == 0)
		return false;
	for (int i = 0; i < maps->n; i++)
	{
		const SiftScopeMapMeasure *m = &maps->entry[i];

		if (m->val_leaf == val_leaf && strlen(m->key) == len && memcmp(m->key, s, len) == 0)
			return true;
	}
	return false;
}

#endif
