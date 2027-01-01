use crate::shred::abi::SIFT_SHRED_MAX_STEPS;
use crate::shred::host::{JbContainer, JbVal, sift_r3_check_stack_depth};
use core::ffi::{c_int, c_void};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_shred::suggest::SuggestTree;

fn walk_container(
    tree: &mut SuggestTree,
    over_mem: bool,
    node: usize,
    cont: JbContainer<'_>,
    depth: c_int,
) -> Result<(), SiftError> {
    sift_r3_check_stack_depth()?;
    sift_pg_base::pg::check_interrupts()?;
    if cont.is_object() {
        for entry in cont.object_iter()? {
            let (kbytes, vval) = entry?;
            if kbytes.is_empty() {
                continue;
            }
            let child = if over_mem {
                tree.sink()
            } else {
                let kstr = core::str::from_utf8(kbytes).unwrap_or("");
                tree.kid_find(node, kstr, over_mem)
            };
            walk_value(tree, over_mem, child, vval, depth + 1)?;
        }
    } else {
        for elem in cont.array_iter() {
            let child = tree.elem_node(node, over_mem);
            walk_value(tree, over_mem, child, elem?, depth + 1)?;
        }
    }
    Ok(())
}

fn walk_value(
    tree: &mut SuggestTree,
    over_mem: bool,
    node: usize,
    v: JbVal<'_>,
    depth: c_int,
) -> Result<(), SiftError> {
    match v {
        JbVal::Null => tree.record_hit(node, 0, 0, ""),
        JbVal::Bool(_) => tree.record_hit(node, 1, 0, ""),
        JbVal::String(bytes) => tree.record_hit(node, 2, bytes.len() as u32, ""),
        JbVal::Numeric(num) => num.with_text(|bytes| {
            let txt = core::str::from_utf8(bytes).unwrap_or("");
            tree.record_hit(node, 3, 0, txt);
        })?,
        JbVal::Binary(cont) => {
            tree.record_hit(node, if cont.is_array() { 5 } else { 4 }, 0, "");
            if depth < SIFT_SHRED_MAX_STEPS as i32 {
                walk_container(tree, over_mem, node, cont, depth)?;
            }
        }
    }
    Ok(())
}

pub unsafe extern "C" fn sift_rs_suggest_walk_doc(
    tree: *mut SuggestTree,
    jb: *const c_void,
    over_mem: bool,
    cont_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C caller guarantees `tree`, `jb`, `cont_out`, and `err` are valid for this call.
    unsafe {
        crate::guard::run_ffi(err, || {
            let cont = JbContainer::from_pg_jsonb(PgRef::from_raw(jb.cast()))?;
            if cont.is_scalar() {
                *cont_out = false;
                return Ok(());
            }
            let t = &mut *tree;
            let root = t.begin_doc(cont.is_object());
            walk_container(t, over_mem, root, cont, 1)?;
            *cont_out = true;
            Ok(())
        })
    }
}
