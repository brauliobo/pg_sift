use crate::f2::consts::{SIFT_FSM_META_SLAB, SIFT_FSM_SLAB_FIRST};
use crate::f2::manifest::CSiftExtent;
use crate::f2::manifest::edit::Lock;
use crate::f2::manifest::fsm::check::{sift_rs_fsm_meta_move_short_below, sift_rs_fsm_meta_short_below};
use crate::f2::manifest::fsm::core::coalesce_into_classes;
use crate::f2::manifest::fsm::rt::{FsmCtx, alloc_below, read_list_page, read_root};
use crate::f2::manifest::fsm::rt_lists::slab_mark;
use crate::f2::manifest::fsm::rt_slab::{adopt_slabs, claim_slab};
use crate::f2::manifest::fsm::rt_sweep::note_orphans;
use crate::f2::manifest::fsm::tree::{list_head, list_next, next_meta_pages, rehome_list_page};
use crate::f2::manifest::page::Page;
use crate::f2::manifest::pg_io::{sift_f2_pg_newlog_write, sift_f2_pg_phase_visit};
use core::ptr;
use core::sync::atomic::{AtomicPtr, Ordering};
use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_fsm::wire::{
    SIFT_FSM_CLASS_STRUCT_Q, SIFT_FSM_NCLASSES, SIFT_FSM_PAGE_CAP, SIFT_FSM_WINDOW_CLASSES, SiftFsmExtent,
};
use sift_f2_wire::page::BLCKSZ;
use sift_host::SiftError;
const SIFT_FSM_WINDOW_MAX_PAGES: usize = 8;

/// The relation whose metadata pages move. It is only compared.
static MOVING_META: AtomicPtr<HostRel> = AtomicPtr::new(ptr::null_mut());

#[derive(Debug, Copy, Clone)]
pub struct MetadataMove(*mut HostRel);
impl MetadataMove {
    pub fn restore(self) {
        MOVING_META.store(self.0, Ordering::Relaxed)
    }
}
pub fn sift_fsm_meta_move_set(rel: Option<&HostRel>) -> MetadataMove {
    MetadataMove(MOVING_META.swap(rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()), Ordering::Relaxed))
}

pub(crate) fn meta_move_active(rel: &HostRel) -> bool {
    ptr::eq(MOVING_META.load(Ordering::Relaxed), rel.as_ptr())
}

/// Makes room below `cut` for the metadata pages that a move takes from above it. Returns whether they fit.
pub fn move_meta_below(rel: &HostRel, cut: u32, pages: u32) -> Result<bool, SiftError> {
    let exclusive = meta_move_active(rel);
    let lack = sift_rs_fsm_meta_move_short_below(rel, cut, pages, exclusive)?;
    if lack == 0 || lack > SIFT_FSM_META_SLAB {
        return Ok(lack == 0);
    }
    let want = lack.max(SIFT_FSM_SLAB_FIRST).next_power_of_two().min(SIFT_FSM_META_SLAB);
    let mut extents = [CSiftExtent::default(); 16];
    let mut n = alloc_below(rel, u64::from(want), cut, true, &mut extents[..1])?;
    if n == 0 {
        let pieces = extents.len().min(lack as usize);
        n = alloc_below(rel, u64::from(lack), cut, true, &mut extents[..pieces])?;
    }
    if n == 0 {
        return Ok(false);
    }
    adopt_slabs(&mut FsmCtx::open(rel)?, &extents[..n])?;
    Ok(sift_rs_fsm_meta_move_short_below(rel, cut, pages, exclusive)? == 0)
}

/// Makes room below `from` for the metadata pages above it. Returns whether they fit.
pub(crate) fn slab_room_below(rel: &HostRel, from: u32) -> Result<bool, SiftError> {
    let mut lack = sift_rs_fsm_meta_short_below(rel, from, false)?;
    if lack == 0 {
        lack = sift_rs_fsm_meta_short_below(rel, from, true)?;
    }
    let mut want = lack.next_multiple_of(SIFT_FSM_SLAB_FIRST).min(SIFT_FSM_META_SLAB);
    let mut extent = [CSiftExtent::default()];
    let mut n = 0;
    while want > 0 && n == 0 {
        n = alloc_below(rel, u64::from(want), from, true, &mut extent)?;
        want /= 2;
    }
    if n > 0 {
        adopt_slabs(&mut FsmCtx::open(rel)?, &extent)?;
    }
    Ok(sift_rs_fsm_meta_short_below(rel, from, false)? == 0)
}

/// Moves the list pages from `from` on to lower blocks, and returns how many moved.
pub(crate) fn rehome_lists(rel: &HostRel, from: u32) -> Result<u32, SiftError> {
    let mut c = FsmCtx::open(rel)?;
    let mut moved = 0;
    for cls in 0..=SIFT_FSM_CLASS_STRUCT_Q {
        let (mut prev, mut blk) = (INVALID_BLOCK_NUMBER, list_head(rel, cls)?);
        while blk != INVALID_BLOCK_NUMBER {
            let next = list_next(rel, cls, blk)?;
            let at = if blk >= from { rehome_list_page(&mut c, cls, prev, blk)? } else { blk };
            moved += u32::from(at != blk);
            prev = at;
            blk = next;
        }
    }
    Ok(moved)
}

/// The part of one list that a pass reads, and the pages that take its place.
#[derive(Copy, Clone)]
struct FreeWindow {
    prev: u32,
    next: u32,
    before_last: u32,
    replacement: u32,
    replacement_before_last: u32,
    nentries: u32,
    finished: bool,
}

const NO_WINDOW: FreeWindow = FreeWindow {
    prev: 0,
    next: 0,
    before_last: 0,
    replacement: 0,
    replacement_before_last: 0,
    nentries: 0,
    finished: false,
};

type Classes<T> = [T; SIFT_FSM_NCLASSES];

/// What a pass read: the pages of its windows and their extents.
struct CoalescePass {
    first: usize,
    windows: Classes<FreeWindow>,
    pages: Vec<u32>,
    extents: Vec<SiftFsmExtent>,
}

fn list_page(rel: &HostRel, blk: u32, cls: usize) -> Result<Page, SiftError> {
    Ok(read_list_page(rel, blk, cls as u16, Lock::Share)?.page().clone())
}

/// Reads one window of every list below the class `target`, from where the last pass stopped.
fn read_windows(rel: &HostRel, root: &Page, target: usize) -> Result<CoalescePass, SiftError> {
    let m = root.meta();
    let resume = usize::from(m.window_target) == target;
    let first = if resume { m.window_first.into() } else { target.saturating_sub(SIFT_FSM_WINDOW_CLASSES) };
    let mut pass =
        CoalescePass { first, windows: [NO_WINDOW; SIFT_FSM_NCLASSES], pages: Vec::new(), extents: Vec::new() };
    let page_cap = SIFT_FSM_WINDOW_CLASSES * SIFT_FSM_WINDOW_MAX_PAGES + SIFT_FSM_NCLASSES;
    for (cls, w) in pass.windows.iter_mut().enumerate().take(target) {
        let slot = cls.checked_sub(first).filter(|&slot| slot < SIFT_FSM_WINDOW_CLASSES);
        let cursor = slot.filter(|_| resume).map_or(INVALID_BLOCK_NUMBER, |slot| root.v2().window_prev[slot]);
        let limit = if slot.is_some() && cursor != 0 { SIFT_FSM_WINDOW_MAX_PAGES } else { 1 };
        w.finished = cursor == 0;
        w.prev = if w.finished { INVALID_BLOCK_NUMBER } else { cursor };
        w.before_last = w.prev;
        w.replacement_before_last = w.prev;
        let mut prev = w.prev;
        let mut blk = m.class_head[cls];
        if w.prev != INVALID_BLOCK_NUMBER {
            blk = list_page(rel, w.prev, cls)?.list().next_blk;
        }
        for _ in 0..limit {
            if blk == INVALID_BLOCK_NUMBER {
                break;
            }
            let page = list_page(rel, blk, cls)?;
            if pass.pages.len() >= page_cap {
                return Err(SiftError::invariant("a coalescing pass exceeded its page budget"));
            }
            pass.pages.push(blk);
            w.before_last = prev;
            prev = blk;
            w.nentries += page.list().nentries;
            pass.extents.extend(page.extents()?.iter().map(|e| SiftFsmExtent { fence: 0, ..*e }));
            blk = page.list().next_blk;
        }
        w.replacement = blk;
        w.next = blk;
    }
    Ok(pass)
}

/// The new lists of a pass that joined extents.
struct Merged {
    blks: Vec<u32>,
    images: Vec<u8>,
    heads: Classes<u32>,
    added: Classes<u32>,
}

/// Writes the joined extents to new list pages, in front of what each list keeps.
fn build_lists(
    pass: &mut CoalescePass,
    target: usize,
    classes: &Classes<Vec<SiftFsmExtent>>,
    heads: Classes<u32>,
    blks: Vec<u32>,
) -> Result<Merged, SiftError> {
    let mut merged = Merged { images: Vec::with_capacity(blks.len() * BLCKSZ), blks, heads, added: [0; _] };
    let mut free = merged.blks.iter().copied();
    for (cls, extents) in classes.iter().enumerate() {
        merged.added[cls] = extents.len() as u32;
        let mut next = if cls < target { pass.windows[cls].next } else { merged.heads[cls] };
        let chunks = extents.chunks(SIFT_FSM_PAGE_CAP);
        let last = chunks.len().wrapping_sub(1);
        for (at, chunk) in chunks.enumerate().rev() {
            let blk = free.next().ok_or_else(|| SiftError::invariant("a joined list has more pages than planned"))?;
            if at + 1 == last {
                pass.windows[cls].replacement_before_last = blk;
            }
            let mut page = Page::zeroed();
            page.init_list(cls as u16, 0, next);
            page.set_extents(&chunk.iter().rev().copied().collect::<Vec<_>>())?;
            page.seal_list()?;
            merged.images.extend_from_slice(&page[..]);
            next = blk;
        }
        if cls < target {
            pass.windows[cls].replacement = next;
        } else {
            merged.heads[cls] = next;
        }
    }
    Ok(merged)
}

/// Where the next pass goes on: its first class, and the page before each of its windows.
fn next_cursor(pass: &CoalescePass, target: usize, merged: bool) -> (usize, [u32; SIFT_FSM_WINDOW_CLASSES]) {
    let cursor = core::array::from_fn(|slot| {
        let Some(w) = pass.windows[..target].get(pass.first + slot) else {
            return 0;
        };
        match w {
            w if w.finished || w.next == INVALID_BLOCK_NUMBER => 0,
            w if merged => w.replacement_before_last,
            w => w.before_last,
        }
    });
    if cursor != [0; SIFT_FSM_WINDOW_CLASSES] {
        return (pass.first, cursor);
    }
    let from = if pass.first == 0 { target } else { pass.first };
    (from.saturating_sub(SIFT_FSM_WINDOW_CLASSES), [INVALID_BLOCK_NUMBER; SIFT_FSM_WINDOW_CLASSES])
}

fn commit(c: &mut FsmCtx<'_>, pass: &CoalescePass, target: usize, merged: Option<&Merged>) -> Result<(), SiftError> {
    let rel = c.rel;
    if let Some(new) = merged {
        slab_mark(rel, &new.blks, false)?;
        sift_f2_pg_newlog_write(rel, &new.blks, &new.images)?;
    }
    let (first, cursor) = next_cursor(pass, target, merged.is_some());
    let (mut x, root) = c.change_root()?;
    if let Some(new) = merged {
        for (cls, w) in pass.windows.iter().enumerate().take(target) {
            if w.prev == INVALID_BLOCK_NUMBER {
                x.page_mut(root).meta_mut().class_head[cls] = w.replacement;
            } else {
                let prev = x.register(read_list_page(rel, w.prev, cls as u16, Lock::Exclusive)?)?;
                x.page_mut(prev).list_mut().next_blk = w.replacement;
                x.page_mut(prev).seal_list()?;
            }
            let listed = &mut x.page_mut(root).meta_mut().class_free_extents[cls];
            *listed = listed.wrapping_sub(w.nentries);
        }
        let m = x.page_mut(root).meta_mut();
        m.class_head[target..].copy_from_slice(&new.heads[target..]);
        for (listed, added) in m.class_free_extents.iter_mut().zip(new.added) {
            *listed = listed.wrapping_add(added);
        }
    }
    let page = x.page_mut(root);
    let m = page.meta();
    let moved = usize::from(m.window_target) != target
        || usize::from(m.window_first) != first
        || page.v2().window_prev != cursor;
    if merged.is_none() && !moved {
        return Ok(());
    }
    page.meta_mut().window_first = first as u8;
    page.meta_mut().window_target = target as u8;
    page.v2_mut().window_prev = cursor;
    page.seal_root();
    x.finish()?;
    if merged.is_some() {
        slab_mark(rel, &pass.pages, true)?;
    }
    Ok(())
}

/// Joins the neighbors in one window of every list below the class `target`. Returns whether any joined.
pub(crate) fn coalesce_window(c: &mut FsmCtx<'_>, target: usize) -> Result<bool, SiftError> {
    let rel = c.rel;
    let (mut pass, merged) = loop {
        let root = read_root(rel, Lock::Share)?.page().clone();
        let mut pass = read_windows(rel, &root, target)?;
        sift_f2_pg_phase_visit(if pass.extents.is_empty() { 20 } else { 21 });
        let classes = coalesce_into_classes(&pass.extents)?;
        if classes.iter().map(Vec::len).sum::<usize>() >= pass.extents.len() {
            break (pass, None);
        }
        let pages: usize = classes.iter().map(|class| class.len().div_ceil(SIFT_FSM_PAGE_CAP)).sum();
        if pages <= root.meta().meta_free_count as usize {
            let blks = next_meta_pages(rel, &root, pages)?;
            let merged = build_lists(&mut pass, target, &classes, root.meta().class_head, blks)?;
            break (pass, Some(merged));
        }
        claim_slab(c)?;
    };
    pass.extents = Vec::new();
    commit(c, &pass, target, merged.as_ref()).inspect_err(|_| note_orphans(rel))?;
    Ok(merged.is_some())
}
