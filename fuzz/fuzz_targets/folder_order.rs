//! Untrusted file names through the natural order folders are sorted by. The input is three
//! names, separated by newlines. The order must be a consistent one, or sorting could panic.
#![no_main]

use dsdamp_engine::folder::{is_playable, natural};
use libfuzzer_sys::fuzz_target;
use std::cmp::Ordering;
use std::path::Path;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let mut names = text.splitn(3, '\n');
    let (Some(a), Some(b), Some(c)) = (names.next(), names.next(), names.next()) else { return };
    let _ = is_playable(Path::new(a));
    assert_eq!(natural(a, a), Ordering::Equal);
    assert_eq!(natural(a, b), natural(b, a).reverse());
    if natural(a, b) != Ordering::Greater && natural(b, c) != Ordering::Greater {
        assert_ne!(natural(a, c), Ordering::Greater);
        if natural(a, c) == Ordering::Equal {
            assert_eq!(natural(a, b), Ordering::Equal);
        }
    }
});
