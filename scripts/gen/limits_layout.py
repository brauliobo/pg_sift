CONST = {
    'CHAR_BIT': 8, 'FUNC_MAX_ARGS': 100, 'MaxHeapTuplesPerPage': 291, 'BLCKSZ': 8192,
    'PG_UINT16_MAX': 65535, 'PG_UINT32_MAX': 4294967295, 'PG_INT32_MAX': 2147483647,
    'INT_MAX': 2147483647, 'MaxAllocSize': 1073741823, 'SizeOfPageHeaderData': 24,
}
SIZEOF = {
    'uint32': 4, 'int32': 4, 'int64': 8, 'SiftI128': 16, 'SiftPageOpaqueData': 16,
    'SiftFsmMetaPageData': 136, 'SiftFsmSlab': 40, 'SiftFsmExtent': 16, 'SiftFsmRootV2': 24, 'SiftFsmStructQueue': 32, 'uint64': 8,
}
OFFSETOF = {('SiftFsmPageData', 'ext'): 24, ('SiftFsmSlabTable', 'slab'): 8, ('SiftFsmChainPageData', 'slabs.slab'): 24}
