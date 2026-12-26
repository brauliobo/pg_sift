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
    for path in sorted(git_files('src')):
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
    ('rust/crates/sift-ffi/src/r3_f1_bm_ffi/build/spill_orch.rs', 'MB of temporary files, in chunks of',
     'NOTICE', 'sift_col index "%s": %d key ranges, about %.1f MB of temporary files, in chunks of %u rows (%s)', '', ''),
    ('rust/crates/sift-ffi/src/r3_f1_bm_ffi/build/spill_orch.rs', 'MB of temporary files, packed in blocks',
     'NOTICE', 'sift_col index "%s": %d key ranges, about %.1f MB of temporary files, packed in blocks', '', ''),
    ('rust/crates/sift-ffi/src/r3_f1_bm_ffi/build/spill_orch.rs', "no room for the key ranges' files, every key range is an open unit",
     'NOTICE', "sift_col index \"%s\": no room for the key ranges' files, every key range is an open unit", '?', '?'),
    ('rust/crates/sift-ffi/src/r3_f1_bm_ffi/build/spill_orch.rs', 'the index grows from {:.1} MB to {:.1} MB (+{:.0}%)',
     'NOTICE', 'scope "%s": %s entries for %s rows (%.2f per row); the index grows from %.1f MB to %.1f MB (+%.0f%%)', '', ''),
    ('rust/crates/sift-ffi/src/r3_f1_bm_ffi/build/spill_orch.rs', 'entries for {eb2} rows ({per_row:.2} per row)',
     'NOTICE', 'scope "%s": %s entries for %s rows (%.2f per row)', '', ''),
    ('rust/crates/sift-ffi/src/r3_f1_bm_ffi/build/spill_orch.rs', 'the rollup of the rows ({cols}) takes {:.1} MB of the index (+{:.1}%)',
     'NOTICE', 'sift_col index "%s": the rollup of the rows (%s) takes %.1f MB of the index (+%.1f%%)', '', ''),
    ('rust/crates/sift-ffi/src/r3_f1_bm_ffi/build/spill_orch.rs', 'the rollup of the rows ({cols}) is kept in the units and key groups',
     'NOTICE', 'sift_col index "%s": the rollup of the rows (%s) is kept in the units and key groups', '', ''),
    ('rust/crates/sift-ffi/src/r3_ajsp_ffi/quar_pg_ops.rs', 'is quarantined; {act}',
     'WARNING', 'sift index "%s" is quarantined; %s', '', '?'),
    ('rust/crates/sift-ffi/src/f1_tbl_dml_ffi/f1_vac_exec.rs', 'removed in {} batches, {:.0} remain, {:.0} are dead but not yet removable',
     'INFO', 'table "%s": rows: %llu removed in %d batches, %.0f remain, %.0f are dead but not yet removable', '', ''),
    ('rust/crates/sift-ffi/src/f1_tbl_dml_ffi/f1_aux_bulk.rs', 'is sorted by ({sp}) when VACUUM FULL rewrites it',
     'NOTICE', 'sift_table "%s" is sorted by (%s) when VACUUM FULL rewrites it', '?', '?'),
    ('rust/crates/sift-ffi/src/f1_tbl_dml_ffi/f1_aux_bulk.rs', 'of its rows are out of its key_order ({sp})',
     'NOTICE', 'sift_table "%s": %.0f%% of its rows are out of its key_order (%s)', '?', '?'),
    ('rust/crates/sift-ffi/src/f2_fsm_manifest_ffi/prog_vm_rt.rs', 'background maintenance is unavailable',
     'NOTICE', 'sift_col index "%s": background maintenance is unavailable', '', ''),
    ('rust/crates/sift-ffi/src/f2_fsm_manifest_ffi/prog_vm_rt.rs', 'Chosen from the data: {cs}.',
     'NOTICE', '?', '?', '?'),
    ('rust/crates/sift-ffi/src/r3_core_ffi/core_entry_pg_ops_ext.rs', 'is the older name of',
     'NOTICE', 'reloption "%s" is the older name of "%s"', '', '?'),
    ('rust/crates/sift-ffi/src/r3_core_ffi/core_entry_pg_ops_ext.rs', 'is deprecated and ignored',
     'NOTICE', 'reloption "%s" is deprecated and ignored', '', '?'),
    ('rust/crates/sift-ffi/src/r3_tbl2_ffi/pg_leaf/aux.rs', 'upgraded to Format 2.0',
     'NOTICE', 'sift_table "%s" upgraded to Format 2.0 (%lld rows, %s -> %s, %.1f ms)', '', ''),
    ('rust/crates/sift-ffi/src/r3_tbl2_ffi/pg_leaf/aux.rs', r'sift_table \"{rname}\" {w}',
     'NOTICE', 'sift_table "%s" %s', '', ''),
    ('rust/crates/sift-ffi/src/r3_tbl2_ffi/tbl_leaf_fast.rs', 'is an option of Format 1 that Format 2.0 ignores',
     'NOTICE', 'option "%s" of sift_table "%s" is an option of Format 1 that Format 2.0 ignores', '', '?'),
    ('rust/crates/sift-ffi/src/f2_store/tier/step.rs', 'sift: {what}: {msg}',
     'WARNING', 'sift: %s: %s', '', ''),
    ('rust/crates/sift-ffi/src/f2_store/tier/step_run.rs', 'is not a time column of the table: the TTL does not run',
     'WARNING', 'sift: the TTL column "%s" of "%s" is not a time column of the table: the TTL does not run', '', ''),
    ('rust/crates/sift-ffi/src/f2_store/tier/step_run.rs', 'has the tier policy of the database it was copied from: no part moves',
     'WARNING', 'sift: "%s" has the tier policy of the database it was copied from: no part moves', '', '?'),
    ('rust/crates/sift-ffi/src/f2_store/tier/step_run.rs', 'is in a logical publication: its TTL does not run',
     'WARNING', 'sift: "%s" is in a logical publication: its TTL does not run', '', ''),
    ('rust/crates/sift-ffi/src/r3_f1_ct_ffi/core_f1_lane_write.rs', 'segments and its write buffer stays open',
     'WARNING', 'sift index "%s": it has %d segments and its write buffer stays open', '?', '?'),
    ('rust/crates/sift-ffi/src/r3_f1_ct_ffi/core_f1_space_ops.rs', 'truncated {} to {nblks} pages',
     'INFO', '%s "%s": truncated %u to %u pages (reclaimed %s%s)', '', ''),
    ('rust/crates/sift-ffi/src/r3_f1_ct_ffi/core_f1_space_ops.rs', 'relocated {sz} from the end of the file into lower free extents',
     'INFO', 'index "%s": relocated %s from the end of the file into lower free extents', '', ''),
    ('rust/crates/sift-ffi/src/r3_f1_ct_ffi/core_f1_space_ops.rs', 'not truncating while a standby streams:',
     'INFO', '%s "%s": not truncating while a standby streams: %lld free blocks (%s) stay', '', ''),
    ('rust/crates/sift-ffi/src/r3_f1_ct_ffi/core_f1_space_ops.rs', 'not truncating, a lock is held on it',
     'INFO', '%s "%s": not truncating, a lock is held on it (waited %d ms): %lld free blocks (%s) stay', '', ''),
    ('rust/crates/sift-ffi/src/r3_f1_ct_ffi/core_f1_space_ops.rs', 'blocks moved, {more} given back online',
     'INFO', '%s "%s": a lock is held on it (waited %d ms): %lld blocks moved, %lld given back online (%s)', '', ''),
    ('rust/crates/sift-ffi/src/r3_f1_ct_ffi/core_f1_space_ops.rs', 'held by a snapshot that may still read them',
     'INFO', '%s "%s": %lld free blocks (%s) stay, held by a snapshot that may still read them', '', ''),
    ('rust/crates/sift-ffi/src/r3_tbl2_ffi/pg_leaf/lock_tier1.rs', 'sift_table row locks use the lock manager of the server:',
     'WARNING', 'sift_table row locks use the lock manager of the server: %s', '', ''),
    ('rust/crates/sift-ffi/src/f2c_preagg_derived_ffi/pdl_pg/derived_bind/part1.rs', r'bound to base index \"{}\""',
     'NOTICE', 'bound to base index "%s"', '', ''),
    ('rust/crates/sift-ffi/src/f2c_preagg_derived_ffi/pdl_pg/derived_bind/part1.rs', r'bound to base index \"{}\" among {matches} covering indexes',
     'NOTICE', 'bound to base index "%s" among %d covering indexes', '', '?'),
    ('rust/crates/sift-ffi/src/f2c_preagg_derived_ffi/pdl_pg/derived_am/part1.rs', r'asynchronous population of derived index \"{}\" has no maintenance workers',
     'WARNING', 'asynchronous population of derived index "%s" has no maintenance workers', '', '?'),
)


def rust_emitters():
    """Rust NOTICE/WARNING/INFO emitters moved out of C during the Rust cutover."""
    out, cache = [], {}
    prog = 'rust/crates/sift-ffi/src/r3_core_ffi/progress_sql.rs'
    if os.path.exists(os.path.join(ROOT, prog)):
        text = read(prog)
        for m in re.finditer(r'format!\(\s*"(sift: [^"]+)"', text):
            msg = re.sub(r'\{[^}]*\}', '%s', m.group(1))
            out.append(dict(kind='rust', files={prog}, level='NOTICE', msg=msg, detail='', hint=''))
    batch = 'rust/crates/sift-ffi/src/flip2_f1/batch.rs'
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
