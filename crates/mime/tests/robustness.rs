//! Fuzz-style tests: random and mutated bytes must never panic the parser.

use hermod_mime::{display, index_fields};
use proptest::prelude::*;

const SEEDS: [&str; 6] = [
    "plain",
    "alternative",
    "attachment",
    "pgp_mime",
    "pgp_nested",
    "broken",
];

fn seed(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/tests/corpus/{name}.eml",
        env!("CARGO_MANIFEST_DIR")
    ))
    .expect("corpus file")
}

proptest! {
    #[test]
    fn random_bytes_do_not_panic(raw in proptest::collection::vec(any::<u8>(), 0..2048)) {
        let _ = index_fields(&raw);
        let _ = display(&raw);
    }

    #[test]
    fn mutated_corpus_does_not_panic(
        name in proptest::sample::select(SEEDS.to_vec()),
        edits in proptest::collection::vec((any::<usize>(), any::<u8>()), 0..32),
        cut in any::<usize>(),
    ) {
        let mut raw = seed(name);
        for (position, byte) in edits {
            let len = raw.len();
            raw[position % len] = byte;
        }
        raw.truncate(cut % (raw.len() + 1));
        let _ = index_fields(&raw);
        let _ = display(&raw);
    }
}
