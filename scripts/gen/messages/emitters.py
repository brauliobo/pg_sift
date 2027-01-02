# The emitters: every NOTICE, WARNING and INFO that src/ and sql/ can send to the client, read from the sources. Run into the namespace of main.py (exec).
SKIP_C = re.compile(r'(^|/)([^/]*_)?test(_[^/]*)?(\.[ch]|/)')    # test-only files and directories (the build with SIFT_TESTING)
SKIP_SQL = re.compile(r'pg_sift_(helpers|test)--')                # the test helper extensions are never installed by a normal make install
LEVELS = ('NOTICE', 'WARNING', 'INFO')
C_CALL = re.compile(r'\b(ereport|elog)\(\s*(?:[^?,(]+\?\s*)?([A-Za-z_][A-Za-z_0-9]*)')
SQL_RAISE = re.compile(r'\bRAISE\s+(NOTICE|WARNING|INFO)\b', re.I)
ESC = {'n': '\n', 't': '\t', '"': '"', '\\': '\\', "'": "'"}


def c_text(arg):
    """the text of a C argument made only of string literals (adjacent literals join); None when it holds anything else"""
    arg = arg.strip()
    if not re.fullmatch(r'(?:"(?:\\.|[^"\\])*"\s*)+', arg):
        return None
    return ''.join(re.sub(r'\\(.)', lambda m: ESC.get(m.group(1), m.group(0)), s) for s in re.findall(r'"((?:\\.|[^"\\])*)"', arg))


def part(body, fn):
    """the text of the first argument of fn(...) in an ereport body, '' when the call has none, '?' when that argument is not one literal (built at run time)"""
    m = re.search(r'\b%s\s*\(' % fn, body)
    if not m:
        return ''
    i = body.index('(', m.start())
    t = c_text(split_args(body[i + 1:call_end(body, i)])[0])
    return '?' if t is None or t == '%s' else t


def c_emitters():
    out = []
    for path in sorted(git_files('src') + git_files('postgres')):
        if not path.endswith(('.c', '.h')) or SKIP_C.search(path):
            continue
        text = read(path)
        t = strip_comments(text)
        skip = testing_lines(text)
        for m in C_CALL.finditer(t):
            line = t.count('\n', 0, m.start()) + 1
            level = m.group(2)
            if line in skip or not (level in LEVELS or level in VARIABLE_LEVELS):
                continue
            i = t.index('(', m.start())
            body = t[i + 1:call_end(t, i)]
            if m.group(1) == 'elog':
                arg = split_args(body)[1].strip()
                if arg == '__VA_ARGS__':
                    continue
                msg = c_text(arg) or '?'
                detail = hint = ''
            else:
                msg = part(body, 'errmsg')
                detail = part(body, 'errdetail') or part(body, 'errdetail_internal')
                hint = part(body, 'errhint')
                msg = msg.replace('%.*s', '%s')
                detail = detail.replace('%.*s', '%s')
                hint = hint.replace('%.*s', '%s')
            out.append(dict(kind='c', file=path, line=line, level=VARIABLE_LEVELS.get(level, level), msg=msg, detail=detail, hint=hint))
    return out


def sql_text(s):
    """the value of a run of SQL string literals, '' doubled quotes undone"""
    return ''.join(x.replace("''", "'") for x in re.findall(r"'((?:''|[^'])*)'", s))


def sql_emitters():
    """one emitter for each RAISE of the scripts; the same text in several scripts (the full install scripts repeat a function) is one emitter with all the files. A RAISE '%' format(msg[i], ..) takes the texts of the ARRAY literals msg and hint of its block"""
    found = {}
    for path in sorted(git_files('sql')):
        if not path.endswith('.sql') or SKIP_SQL.search(path):
            continue
        text = read(path)
        for m in SQL_RAISE.finditer(text):
            end = text.index(';', m.end())
            stmt = text[m.end():end]
            lit = re.match(r"\s*('(?:''|[^'])*'(?:\s*\n\s*'(?:''|[^'])*')*)", stmt)
            msg = sql_text(lit.group(1)) if lit else '?'
            hint = re.search(r"\bHINT\s*=\s*('(?:''|[^'])*'(?:\s*\n\s*'(?:''|[^'])*')*)", stmt)
            detail = re.search(r"\bDETAIL\s*=\s*('(?:''|[^'])*')", stmt)
            if msg == '%':
                block = text[text.rindex('DECLARE', 0, m.start()):m.start()]
                arrays = {a: [sql_text(x) for x in re.findall(r"'(?:''|[^'])*'", body)] for a, body in re.findall(r'\b(msg|hint)\s+text\[\]\s*:=\s*ARRAY\[(.*?)\];', block, re.S)}
                for k, mm in enumerate(arrays.get('msg', [])):
                    found.setdefault(('WARNING', mm), dict(kind='sql', files=set(), level=m.group(1).upper(), msg=mm, detail='?', hint=(arrays.get('hint') or [''] * 9)[k]))['files'].add(path)
                continue
            e = found.setdefault((m.group(1).upper(), msg), dict(kind='sql', files=set(), level=m.group(1).upper(), msg=msg, detail=sql_text(detail.group(1)) if detail else '', hint=sql_text(hint.group(1)) if hint else ''))
            e['files'].add(path)
    return list(found.values())


RUST_EMITTER_SPECS = (
    ('rust/crates/sift-pg-f1/src/build/spill_orch.rs', 'MB of temporary files, in chunks of',
     'NOTICE', 'sift_col index "%s": %d key ranges, about %.1f MB of temporary files, in chunks of %u rows (%s)', '', ''),
    ('rust/crates/sift-pg-f1/src/build/spill_orch.rs', 'MB of temporary files, packed in blocks',
     'NOTICE', 'sift_col index "%s": %d key ranges, about %.1f MB of temporary files, packed in blocks', '', ''),
    ('rust/crates/sift-pg-f1/src/build/spill_orch.rs', "no room for the key ranges' files, every key range is an open unit",
     'NOTICE', "sift_col index \"%s\": no room for the key ranges' files, every key range is an open unit", '?', '?'),
    ('rust/crates/sift-pg-f1/src/build/spill_orch.rs', 'the index grows from {:.1} MB to {:.1} MB (+{:.0}%)',
     'NOTICE', 'scope "%s": %s entries for %s rows (%.2f per row); the index grows from %.1f MB to %.1f MB (+%.0f%%)', '', ''),
    ('rust/crates/sift-pg-f1/src/build/spill_orch.rs', 'entries for {eb2} rows ({per_row:.2} per row)',
     'NOTICE', 'scope "%s": %s entries for %s rows (%.2f per row)', '', ''),
    ('rust/crates/sift-pg-f1/src/build/spill_orch.rs', 'the rollup of the rows ({cols}) takes {:.1} MB of the index (+{:.1}%)',
     'NOTICE', 'sift_col index "%s": the rollup of the rows (%s) takes %.1f MB of the index (+%.1f%%)', '', ''),
    ('rust/crates/sift-pg-f1/src/build/spill_orch.rs', 'the rollup of the rows ({cols}) is kept in the units and key groups',
     'NOTICE', 'sift_col index "%s": the rollup of the rows (%s) is kept in the units and key groups', '', ''),
    ('rust/crates/sift-pg-agg-exec/src/gpu/scan.rs', 'sift.gpu: {}; the scan runs on the CPU',
     'WARNING', 'sift.gpu: %s; the scan runs on the CPU', '', ''),
    ('rust/crates/sift-pg-agg-plan-cold/src/plan/quarantine/pg.rs', 'is quarantined; {act}',
     'WARNING', 'sift index "%s" is quarantined; %s', '', '?'),
    ('rust/crates/sift-pg-f1/src/dml/vac_exec.rs', 'removed in {} batches, {:.0} remain, {:.0} are dead but not yet removable',
     'INFO', 'table "%s": rows: %llu removed in %d batches, %.0f remain, %.0f are dead but not yet removable', '', ''),
    ('rust/crates/sift-pg-f1/src/dml/aux_bulk.rs', 'is sorted by ({sp}) when VACUUM FULL rewrites it',
     'NOTICE', 'sift_table "%s" is sorted by (%s) when VACUUM FULL rewrites it', '?', '?'),
    ('rust/crates/sift-pg-f1/src/dml/aux_bulk.rs', 'of its rows are out of its key_order ({sp})',
     'NOTICE', 'sift_table "%s": %.0f%% of its rows are out of its key_order (%s)', '?', '?'),
    ('rust/crates/sift-pg-f2-storage/src/manifest/prog_vm_rt.rs', 'background maintenance is unavailable',
     'NOTICE', 'sift_col index "%s": background maintenance is unavailable', '', ''),
    ('rust/crates/sift-pg-f2-storage/src/manifest/prog_vm_rt.rs', 'Chosen from the data: {}.',
     'NOTICE', '?', '?', '?'),
    ('rust/crates/sift-pg-runtime/src/crt/catalog_callbacks.rs', 'is the older name of',
     'NOTICE', 'reloption "%s" is the older name of "%s"', '', '?'),
    ('rust/crates/sift-pg-runtime/src/crt/catalog_callbacks.rs', 'is deprecated and ignored',
     'NOTICE', 'reloption "%s" is deprecated and ignored', '', '?'),
    ('rust/crates/sift-pg-table/src/leaf/aux/mod.rs', 'upgraded to Format 2.0',
     'NOTICE', 'sift_table "%s" upgraded to Format 2.0 (%lld rows, %s -> %s, %.1f ms)', '', ''),
    ('rust/crates/sift-pg-table/src/leaf/aux/mod.rs', r'sift_table \"{name}\" is already on Format 2.0',
     'NOTICE', 'sift_table "%s" is already on Format 2.0', '', ''),
    ('rust/crates/sift-pg-table/src/f2/leaf_fast.rs', 'is an option of Format 1 that Format 2.0 ignores',
     'NOTICE', 'option "%s" of sift_table "%s" is an option of Format 1 that Format 2.0 ignores', '', '?'),
    ('rust/crates/sift-pg-table/src/col_am/router.rs', 'will stay in Format 1',
     'NOTICE', 'sift_col index "%s" will stay in Format 1', '', ''),
    ('rust/crates/sift-pg-f2-storage-maint/src/storage/tier/step.rs', 'sift: {what}: {msg}',
     'WARNING', 'sift: %s: %s', '', ''),
    ('rust/crates/sift-pg-f2-storage-maint/src/storage/tier/step_run.rs', 'is not a time column of the table: the TTL does not run',
     'WARNING', 'sift: the TTL column "%s" of "%s" is not a time column of the table: the TTL does not run', '', ''),
    ('rust/crates/sift-pg-f2-storage-maint/src/storage/tier/step_run.rs', 'has the tier policy of the database it was copied from: no part moves',
     'WARNING', 'sift: "%s" has the tier policy of the database it was copied from: no part moves', '', '?'),
    ('rust/crates/sift-pg-f2-storage-maint/src/storage/tier/step_run.rs', 'is in a logical publication: its TTL does not run',
     'WARNING', 'sift: "%s" is in a logical publication: its TTL does not run', '', ''),
    ('rust/crates/sift-pg-base/src/pg/owned.rs', 'sift: the cleanup of a memory context failed',
     'WARNING', 'sift: the cleanup of a memory context failed', '%s', ''),
    ('rust/crates/sift-pg-f1/src/lane/write.rs', 'segments and its write buffer stays open',
     'WARNING', 'sift index "%s": it has %d segments and its write buffer stays open', '?', '?'),
    ('rust/crates/sift-pg-f1/src/store/space_relocation.rs', 'truncated {} to {nblks} pages',
     'INFO', '%s "%s": truncated %u to %u pages (reclaimed %s%s)', '', ''),
    ('rust/crates/sift-pg-f1/src/store/space_relocation.rs', 'relocated {sz} from the end of the file into lower free extents',
     'INFO', 'index "%s": relocated %s from the end of the file into lower free extents', '', ''),
    ('rust/crates/sift-pg-f1/src/store/space_relocation.rs', 'not truncating while a standby streams:',
     'INFO', '%s "%s": not truncating while a standby streams: %lld free blocks (%s) stay', '', ''),
    ('rust/crates/sift-pg-f1/src/store/space_relocation.rs', 'not truncating, a lock is held on it',
     'INFO', '%s "%s": not truncating, a lock is held on it (waited %d ms): %lld free blocks (%s) stay', '', ''),
    ('rust/crates/sift-pg-f1/src/store/space_relocation.rs', 'blocks moved, {more} given back online',
     'INFO', '%s "%s": a lock is held on it (waited %d ms): %lld blocks moved, %lld given back online (%s)', '', ''),
    ('rust/crates/sift-pg-f1/src/store/space_relocation.rs', 'held by a snapshot that may still read them',
     'INFO', '%s "%s": %lld free blocks (%s) stay, held by a snapshot that may still read them', '', ''),
    ('rust/crates/sift-pg-table/src/leaf/lock/shared.rs', 'sift_table row locks use the lock manager of the server:',
     'WARNING', 'sift_table row locks use the lock manager of the server: %s', '', ''),
    ('rust/crates/sift-pg-table/src/f2/pg/host_vm.rs', 'is left as it was: the parts take more memory than this VACUUM has',
     'WARNING', 'the visibility map of "%s" is left as it was: the parts take more memory than this VACUUM has', '',
     'Raise maintenance_work_mem.'),
    ('rust/crates/sift-pg-f2-scope-maint/src/preagg/pdl/derived_bind/choose.rs', r'bound to base index \"{}\""',
     'NOTICE', 'bound to base index "%s"', '', ''),
    ('rust/crates/sift-pg-f2-scope-maint/src/preagg/pdl/derived_bind/choose.rs', r'bound to base index \"{}\" among {matches} covering indexes',
     'NOTICE', 'bound to base index "%s" among %d covering indexes', '', '?'),
    ('rust/crates/sift-pg-f2-scope-maint/src/preagg/pdl/derived_am/options.rs', r'asynchronous population of derived index \"{}\" has no maintenance workers',
     'WARNING', 'asynchronous population of derived index "%s" has no maintenance workers', '', '?'),
    ('rust/crates/sift-pg-f1/src/build/pg/choices_par.rs', 'which has the same layout',
     'NOTICE', 'sift_col index "%s" stores columns %s of index "%s", which has the same layout', '',
     'One index over the union of their columns is smaller at the same read cost: create it, drop both.'),
    ('rust/crates/sift-pg-f1/src/build/pg/choices_par.rs', 'Reasons, costs and how to turn each off: SELECT * FROM sift.index_choices(',
     'NOTICE', 'sift_col index "%s": %s', '', '?'),
    ('rust/crates/sift-pg-agg-plan/src/plan_path_pg/hybrid/cte_explain.rs', 'Sift aggregate candidate declined [{slug}] — {reason}',
     'NOTICE', 'Sift aggregate candidate declined [%s] — %s', 'arm: %s', ''),
    ('rust/crates/sift-pg-f1/src/build/pg/choices_par.rs', 'has a scope: column format minor',
     'NOTICE', 'sift_col index "%s" has a scope: column format minor %d, which a library before %s cannot read', '', '?'),
    ('rust/crates/sift-pg-f1/src/build/pg/choices_par.rs', 'is column format minor',
     'NOTICE', 'sift_col index "%s" is column format minor %d, which a library before %s cannot read', '?', '?'),
    ('rust/crates/sift-pg-f1/src/conn/pg/cpg.rs', 'through foreign key',
     'NOTICE', 'sift_col index "%s" connected to %s(%s) through foreign key "%s"', '', '?'),
    ('rust/crates/sift-pg-f1/src/conn/pg/cpg.rs', 'is not connected:',
     'NOTICE', 'sift_col index "%s": foreign key "%s" is not connected: %s', '', ''),
    ('rust/crates/sift-pg-f1/src/root/pg_callbacks.rs', 'bytes; the rest stay in the heap',
     'NOTICE', 'sift_col: leaf %d (attribute %d%s%s) holds strings over %lld bytes; the rest stay in the heap', '', '?'),
    ('rust/crates/sift-pg-f1/src/root/rowkey_checks.rs', 'has no unique index of its own yet',
     'NOTICE', 'sift_col index "%s": track_changes column "%s" has no unique index of its own yet', '?', '?'),
    ('rust/crates/sift-pg-f1/src/root/rowkey.rs', 'does not track changes: sift.col_format_minor is below 15',
     'NOTICE', 'sift_col index "%s" does not track changes: sift.col_format_minor is below 15', '', '?'),
    ('rust/crates/sift-pg-f1/src/root/rel.rs', 'left out of the rollups:',
     'NOTICE', 'sift_col index "%s": left out of the rollups: %s', '', ''),
    ('rust/crates/sift-pg-f1/src/build/btree_reuse.rs', 'rows taken from the index it replaces, no heap read and no row files',
     'NOTICE', 'sift_col index "%s": rows taken from the index it replaces, no heap read and no row files', '?', '?'),
    ('rust/crates/sift-pg-f1/src/build/btree_reuse.rs', 'heap read through the btree',
     'NOTICE', 'sift_col index "%s": heap read through the btree "%s" in key order, no row files', '?', '?'),
    ('rust/crates/sift-pg-f1/src/build/btree_reuse.rs', "no room for the key ranges' files, heap read through the btree",
     'NOTICE', "sift_col index \"%s\": no room for the key ranges' files, heap read through the btree \"%s\"", '?', '?'),
    ('rust/crates/sift-pg-f1/src/build/btree_reuse.rs', 'the heap is read, which costs less than the other sources of rows',
     'NOTICE', 'sift_col index "%s": the heap is read, which costs less than the other sources of rows', '?', '?'),
    ('rust/crates/sift-pg-col/src/scope/host_a2.rs', 'the pairs of',
     'NOTICE', 'scope "%s": the pairs of "%s" are the rows of its unique btree "%s"', '', ''),
    ('rust/crates/sift-pg-col/src/scope/host_a2.rs', 'the pairs of',
     'NOTICE', 'scope "%s": the pairs of "%s" are the rows of its unique btree "%s" that satisfy %s', '', ''),
    ('rust/crates/sift-pg-col/src/scope/host_a2.rs', 'has row-level security enabled',
     'NOTICE', 'scope "%s": "%s" has row-level security enabled', '?', ''),
    ('rust/crates/sift-pg-col/src/scope/host_a2.rs', 'are the distinct rows of its non-unique btree',
     'NOTICE', 'scope "%s": the %s of "%s" (%s, %s) are the distinct rows of its non-unique btree "%s"%s', '?', ''),
    ('rust/crates/sift-pg-col/src/scope/host_a2.rs', 'are the rows of its unique btree',
     'NOTICE', 'scope "%s": the %s of "%s" (%s, %s) are the rows of its unique btree "%s"', '', ''),
    ('rust/crates/sift-pg-col/src/scope/host_a2.rs', 'are the rows of its unique btree',
     'NOTICE', 'scope "%s": the %s of "%s" (%s, %s) are the rows of its unique btree "%s" that satisfy %s', '', ''),
    ('rust/crates/sift-pg-col/src/scope/host_b2.rs', 'making the journal index',
     'NOTICE', 'scope "%s": making the journal index "%s" of "%s" (%s, %s)', '?', '?'),
    ('rust/crates/sift-pg-col/src/scope/host_b2.rs', 'in the validation of this statement',
     'NOTICE', 'scope "%s": making the journal index "%s" of "%s" (%s, %s) in the validation of this statement', '?', '?'),
    ('rust/crates/sift-pg-col/src/scope/host_a3.rs', 'is a partition: a statement over the partitioned table reads no scope',
     'NOTICE', 'scope: "%s" is a partition: a statement over the partitioned table reads no scope', '?', ''),
    ('rust/crates/sift-pg-col/src/names.rs', 'its segments cannot follow the rename of column',
     'NOTICE', 'sift_col index "%s": its segments cannot follow the rename of column "%s" to "%s"', '?', '?'),
    ('rust/crates/sift-pg-bm25/src/index_access/build/progress.rs', 'segments, Format',
     'NOTICE', 'sift index "%s": built %s docs in %s (%s, %d segments, Format %u.%u)', '', ''),
    ('rust/crates/sift-pg-f1/src/track/transaction_hooks.rs', 'track_changes = ctid queues about 42 bytes a changed row',
     'NOTICE', 'sift_col index "%s": track_changes = ctid queues about 42 bytes a changed row', '', '?'),
    ('rust/crates/sift-pg-f1/src/track/transaction_hooks.rs', 'track_changes log is not complete after a concurrent build',
     'NOTICE', 'sift_col index "%s": track_changes log is not complete after a concurrent build', '', '?'),
    ('rust/crates/sift-pg-f1/src/track/transaction_hooks.rs', 'its track_changes triggers were not made, so its log is not complete',
     'NOTICE', 'sift_col index "%s": its track_changes triggers were not made, so its log is not complete', '?', '?'),
)


def rust_emitters():
    """Rust NOTICE/WARNING/INFO emitters moved out of C during the Rust cutover."""
    out, cache = [], {}
    prog = 'rust/crates/sift-maint/src/progress_fmt.rs'
    if os.path.exists(os.path.join(ROOT, prog)):
        text = read(prog)
        for m in re.finditer(r'format!\(\s*"(sift: [^"]+)"', text):
            msg = re.sub(r'\{[^}]*\}', '%s', m.group(1))
            out.append(dict(kind='rust', files={prog}, level='NOTICE', msg=msg, detail='', hint=''))
    batch = 'rust/crates/sift-pg-f1/src/core/batch.rs'
    if os.path.exists(os.path.join(ROOT, batch)):
        text = read(batch)
        if 'holds strings over {budget} bytes; the rest stay in the heap' in text:
            out.append(dict(kind='rust', files={batch}, level='NOTICE',
                            msg='sift_col: leaf %d (attribute %d%s%s) holds strings over %lld bytes; the rest stay in the heap',
                            detail='', hint='?'))
    for rel, needle, level, msg, detail, hint in RUST_EMITTER_SPECS:
        if rel not in cache:
            full = os.path.join(ROOT, rel)
            cache[rel] = read(rel) if os.path.exists(full) else ''
        if needle in cache[rel]:
            out.append(dict(kind='rust', files={rel}, level=level, msg=msg, detail=detail, hint=hint))
    return out
