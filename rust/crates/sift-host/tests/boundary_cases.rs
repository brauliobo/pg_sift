use sift_abi::SiftErrBuf;
use sift_host::{SiftError, StackVec, corrupt_data, corrupt_index, lru_cache::LruOrderMap};

#[test]
fn touching_absent_keys_does_not_hide_live_entries() {
    let mut cache = LruOrderMap::new();
    cache.touch(&0);
    cache.insert(1, 10);
    assert_eq!(cache.oldest(), Some(&10));
    assert_eq!(cache.insert(1, 11), Some(10));
    assert_eq!(cache.pop_oldest(), Some(11));
    assert!(cache.is_empty());
}

#[test]
fn zero_inline_capacity_preserves_insertion_order() {
    let mut values = StackVec::<u32, 0>::new();
    assert_eq!(values.pop(), None);
    values.push(u32::MAX);
    values.insert(0, 1);
    assert_eq!(values.remove(1), u32::MAX);
    assert_eq!(values.into_vec(), [1]);
}

#[test]
fn corruption_errors_preserve_status_message_and_detail() {
    for err in [corrupt_data("payload"), corrupt_index("index")] {
        let err = err.with_detail("offset");
        let mut buf = SiftErrBuf::default();
        err.write_text_to_buf(&mut buf);
        let restored = SiftError::from_buf_text(err.status(), &buf);
        assert_eq!(restored.kind(), err.kind());
    }
}

#[test]
fn a_damage_report_keeps_the_detail_of_the_place_that_found_it() {
    let named = "sift index \"i\" is corrupted";
    for (error, text) in [
        (corrupt_index("bad page"), "bad page"),
        (corrupt_index("bad page").with_detail("byte 7"), "bad page (byte 7)"),
        (corrupt_index(named).with_detail("byte 7 of a bad page"), "byte 7 of a bad page"),
    ] {
        let mut buf = SiftErrBuf::default();
        error.write_text_to_buf(&mut buf);
        assert_eq!((error.damage_text().as_ref(), SiftError::damage_of(&buf).msg_str()), (text, text));
    }
}
