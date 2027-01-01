"""For rust-null-ref --selftest: sources in Rust and C with the parameters it must and must not refuse."""
from collections import Counter
from pathlib import Path
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parent.parent.parent / 'bench/steps'))
import tmpfs  # noqa: E402,F401  (tempfile on tmpfs)
from null_ref_scan import scan_c, scan_rust


def selftest(lint):
    rust = '''
struct Ops { visit: unsafe fn(*mut S), other: Option<unsafe fn(*mut S)> }
static OPS: Ops = Ops { visit: by_field, other: Some(by_option) };
#[no_mangle]
pub static vtbl: FnTable<2> = FnTable([unused as *const (), m::from_c as *const ()]);
unsafe fn local_overlay() { let p = overlay().map_or(ptr::null(), ptr::from_ref); read(&*p); }
unsafe fn local_mut(x: Option<&mut S>) { let p = x.map_or(ptr::null_mut(), ptr::from_mut); write(&mut *p); }
unsafe fn local_branch(ok: bool) { let p = if ok { get() } else { ptr::null() }; read(&(*p).a); }
unsafe fn local_lazy() { let p = get().unwrap_or_else(ptr::null); read(&*p); }
unsafe fn local_closure() { let p = get().map_or_else(|| ptr::null(), ptr::from_ref); read(&*p); }
unsafe fn local_guard() { let p = get().unwrap_or(ptr::null()); if !p.is_null() { read(&*p); } }
unsafe fn local_filled() { let mut p = ptr::null_mut(); fill(&mut p); read(&*p); }
unsafe fn local_shadow() { let p = get().unwrap_or(ptr::null()); let p = make(); read(&*p); }
unsafe fn literal(p: *mut S) { let s = &mut *p; }
unsafe fn calls_literal() { literal(ptr::null_mut()) }
unsafe fn tested_first(p: *const S) { if p.is_null() { return; } let s = &*p; }
unsafe fn inside_if(p: *const S) { if !p.is_null() && (&*p).a == 1 {} if !p.is_null() { let s = &*p; } }
unsafe fn in_else(p: *const S) -> u8 { if p.is_null() { 0 } else { (&*p).a } }
unsafe fn then(p: *const S) { let s = (!p.is_null()).then(|| unsafe { &*p }); }
unsafe fn asserted(p: *const S) { assert!(!p.is_null()); let s = &*p; }
unsafe fn let_else(p: *const S) { let Some(s) = p.as_ref() else { return }; let t = &*p; }
unsafe fn safe_callers() { tested_first(ptr::null()); inside_if(ptr::null()); in_else(ptr::null());
    then(ptr::null()); asserted(ptr::null()); let_else(ptr::null()); }
unsafe fn sink(p: *const u8) { let s = &*p.cast::<S>(); }
unsafe fn middle(q: *mut u8) { sink(q.cast_const()) }
sift_pg_base::pg_plain_fns! {
    pub(crate) declared(p0: *mut S) -> () => use_it(&mut *p0);
}
pub(crate) use self::declared as renamed;
host_fns! { unsafe
    pub(crate) fn hosted(p: *mut S) -> () => hosted_sink(p);
}
unsafe fn hosted_sink(p: *mut S) { let s = &*p; }
unsafe fn through_wrappers() { middle(std::ptr::null_mut()); renamed(ptr::null_mut()); }
unsafe fn field(p: *const S) { let s = p.as_ref().unwrap(); }
unsafe fn mapped(x: Option<&S>) { field(x.map_or(ptr::null(), ptr::from_ref)) }
unsafe fn none_mapped() { mapped(None) }
unsafe fn branch_local(c: bool, v: &S) { let q = if c { ptr::from_ref(v) } else { ptr::null() }; second(q) }
unsafe fn second(p: *const S) { let s = &(*p).a; }
unsafe fn watched(p: *const S) { let s = &*p; }
unsafe fn watches(h: &H) { if h.obj.is_null() { log(); } watched(h.obj) }
unsafe fn guarded_caller(h: &H) { if !h.other.is_null() { quiet(h.other) } }
unsafe fn quiet(p: *const S) { let s = &*p; }
unsafe fn by_field(p: *mut S) { let s = &*p; }
unsafe fn by_option(p: *mut S) { let s = &*p; }
unsafe fn dispatch(o: &Ops) { (o.visit)(ptr::null_mut()); o.other.unwrap()(ptr::null_mut()); }
unsafe fn address() { let mut q = ptr::null_mut(); not_passed(&mut q) }
unsafe fn out_param() { let mut r = ptr::null_mut(); make(&mut r); filled(r) }
unsafe fn filled(p: *mut S) { let s = &*p; }
unsafe fn not_passed(p: *mut S) { let s = &*p; }
unsafe fn real_value(v: &mut S) { not_passed(v) }
extern "C" fn from_c(p: *mut S) { let s = &*p; }
extern "C" fn through_c(p: *mut S) { let s = &*p; }
unsafe fn into_c() { c_middle(ptr::null_mut()) }
const OP_NINE: u32 = 9;
unsafe fn nine(id: u32, p: *mut S) { if id == 26 { let s = &*p; } }
unsafe fn asks_alias() { far_alias(ptr::null_mut()) }
unsafe fn asks_nine() { nine(OP_NINE, ptr::null_mut()) }
struct T;
impl T { fn of(p: *mut S) { let s = unsafe { &*p }; } }
unsafe fn other_type() { U::of(ptr::null_mut()) }
unsafe fn labelled(p: *mut S) -> Both { Both { has: !p.is_null() && check(&*p) } }
unsafe fn asks_labelled() { labelled(ptr::null_mut()) }
unsafe fn implied(p: *mut S) { let has = if p.is_null() { false } else { true }; if has { let s = &*p; } }
unsafe fn asks_implied() { implied(ptr::null_mut()) }
unsafe fn checked(p: *mut S) { if p.as_ref().is_some_and(|s| s.a == 1) { let s = &*p; } }
unsafe fn asks_checked() { checked(ptr::null_mut()) }
fn opt_mid(x: Option<&S>) { opt_sink(x.map_or(ptr::null(), ptr::from_ref)) }
unsafe fn opt_sink(p: *const S) { let s = &*p; }
fn asks_none() { opt_mid(None) }
fn opt_some(x: Option<&S>) { some_sink(x.map_or(ptr::null(), ptr::from_ref)) }
unsafe fn some_sink(p: *const S) { let s = &*p; }
fn asks_some(v: &S) { opt_some(Some(v)) }
unsafe fn via_as_ref(x: Option<&S>) { let q = x.map_or(ptr::null_mut(), S::as_ptr); ref_sink(q) }
unsafe fn ref_sink(p: *const S) { let s = &*p; }
unsafe fn asks_as_ref() { via_as_ref(ptr::null::<S>().as_ref()) }
fn maybe(x: Option<*mut S>) { if let Some(q) = x { maybe_sink(q) } }
unsafe fn maybe_sink(p: *mut S) { let s = &*p; }
fn asks_maybe() { maybe(None) }
fn from_mut(p: *mut S) { let s = unsafe { &*p }; }
fn library() { ptr::from_mut(ptr::null_mut()) }
fn through_a_trait() { <Handle<'_> as Ops>::from_mut(ptr::null_mut()) }
unsafe fn inner(p: *mut S) { let s = &*p; }
unsafe fn of_a_result(x: Option<&S>) { let q = open(x.map_or(ptr::null(), ptr::from_ref)); inner(q) }
unsafe fn after_block(p: *mut S, q: bool) -> bool { if q { return true; } !p.is_null() && check(&*p) }
unsafe fn asks_after_block() { after_block(ptr::null_mut(), true) }
unsafe fn both(p: *mut S, q: *mut S) { let (Some(a), Some(b)) = (p.as_ref(), q.as_ref()) else { return }; let s = &*q; }
unsafe fn asks_both() { both(ptr::null_mut(), ptr::null_mut()) }
unsafe fn in_closure() { let mut q = ptr::null_mut(); run(|| { q = make(); }); not_passed(q) }
unsafe fn some_of(p: *mut S) { if let Some(p) = unsafe { p.as_ref() } { not_passed(p) } }
unsafe fn asks_some_of() { some_of(ptr::null_mut()) }
unsafe fn arms(op: u8, h: *mut S) { match op { 1 => { if h.is_null() { log(); } } _ => not_passed(h) } }
unsafe fn branches(c: bool, h: *mut S) { if c { if h.is_null() { log(); } } else { not_passed(h) } }
unsafe fn filled_in(mut h: *mut S) { if h.is_null() { h = make(); } else { other(); } let s = &*h; }
unsafe fn asks_filled_in() { filled_in(ptr::null_mut()) }
unsafe fn replaced(mut h: *mut S) { if h.is_null() { h = make(); let s = &*h; } }
unsafe fn asks_replaced() { replaced(ptr::null_mut()) }
unsafe fn low(id: u32, p: *mut S) { if id < 4 { let s = &*p; } }
unsafe fn asks_high() { low(11, ptr::null_mut()) }
unsafe fn flagged(want: bool, p: *mut S) { if want { let s = &mut *p; } }
unsafe fn asks_nothing() { flagged(false, ptr::null_mut()) }
unsafe fn flagged_too(want: bool, p: *mut S) { if !want { return; } let s = &mut *p; }
unsafe fn asks_too() { flagged_too(true, ptr::null_mut()) }
unsafe fn by_op(op: u8, p: *mut S) { match op { 1 | 2 => { let s = &*p; } _ => {} } }
unsafe fn op_three() { by_op(3, ptr::null_mut()) }
unsafe fn op_four(op: u8, p: *mut S) { match op { 4 => use_it(&*p), _ => other(p) } }
unsafe fn passes_on(p: *mut S) { op_four(4, p) }
unsafe fn asks_four() { passes_on(ptr::null_mut()) }
extern "C" fn x_amvacuumcleanup(info: *mut I, stats: *mut S) { let s = &mut *stats; let i = &*info; }
#[cfg(test)]
mod tests { fn t() { not_passed(ptr::null_mut()) } }
'''
    other = 'pub(crate) use self::hosted as far_alias;'
    c = '''
#define c_slot ((void (*)(S *p)) vtbl[1])
static void c_null(void) { c_slot(NULL); }
void c_middle(S *p) { through_c(p); }
'''
    callbacks = {'amvacuumcleanup': (2, {1: 'no bulk delete ran'})}
    results = [scan_rust('rust/crates/sift-pg-x/src/a.rs', rust.encode()),
               scan_rust('rust/crates/sift-pg-x/src/b.rs', other.encode()), scan_c('postgres/a.c', c.encode())]
    found = sorted(row[2] for row in lint.analyze(results, callbacks))
    want = sorted(['local_overlay', 'local_mut', 'local_branch', 'local_lazy', 'local_closure',
                   'literal', 'sink', 'declared', 'field', 'second', 'watched', 'by_field', 'by_option', 'from_c',
                   'through_c', 'x_amvacuumcleanup', 'flagged_too', 'op_four', 'hosted_sink', 'opt_sink', 'ref_sink'])
    assert found == want, (sorted(set(found) - set(want)), sorted(set(want) - set(found)))
    with tempfile.TemporaryDirectory() as tree:
        (Path(tree) / lint.BASELINE).parent.mkdir(parents=True)
        known = {'a\tf\tnull-ref\tx': (2, 'never null'), 'a\tg\tnull-ref\ty': (1, 'gone')}
        lint.shrink_baseline(Path(tree), Counter({'a\tf\tnull-ref\tx': 1, 'a\th\tnull-ref\tz': 1}), known)
        assert lint.read_baseline(Path(tree), None) == {'a\tf\tnull-ref\tx': (1, 'never null')}
    print('rust-null-ref: selftest ok')
    return 0
