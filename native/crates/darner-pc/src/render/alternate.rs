//! A few of the engine's heaviest compute passes run every other frame, and the frames between keep what the pass wrote last. From CoreRunner
//! (`inspector-gpu/src/amortize.rs`, GPL-3.0-or-later). What such a pass wrote is a frame older half the time, so this is off unless asked for.
//!
//! `POLKA_ALTERNATE`: unset, empty or `0`: off; `1`: CoreRunner's list ([`USUAL`]); else the hashes of compute programs, with commas between.
//! The passes are spread over the two frames by their place in the list, so that both frames save as much.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Ray-traced reflections and the lighting passes after them: the heaviest in the open world at 2560x1440, as CoreRunner measured them.
const USUAL: [u64; 4] = [0x6d7f_e774_5ab9_c6d8, 0x87df_9971_1607_dd60, 0x8bbc_bda6_008e_aa37, 0x6f22_5b64_1c5b_0708];

static LEFT_OUT: AtomicU64 = AtomicU64::new(0);

fn read(text: &str) -> Vec<u64> {
    match text.trim() {
        "" | "0" | "off" => Vec::new(),
        "1" | "on" | "auto" => USUAL.to_vec(),
        list => list
            .split(',')
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .filter_map(|h| match u64::from_str_radix(h, 16) {
                Ok(hash) => Some(hash),
                Err(e) => {
                    tracing::warn!("PC renderer: passes every other frame: POLKA_ALTERNATE names {h:?}, which is no hash ({e}); left out of the list");
                    None
                }
            })
            .collect(),
    }
}

fn list() -> &'static [u64] {
    static LIST: OnceLock<Vec<u64>> = OnceLock::new();
    LIST.get_or_init(|| {
        let list = read(&std::env::var("POLKA_ALTERNATE").unwrap_or_default());
        if !list.is_empty() {
            tracing::info!("PC renderer: {} compute passes run every other frame (POLKA_ALTERNATE); what they write is a frame older half the time", list.len());
        }
        list
    })
}

/// Whether a dispatch of the compute program `hash` is left out in frame `frame`: it ran in the frame before.
fn rests(list: &[u64], hash: u64, frame: u64) -> bool {
    list.iter().position(|&h| h == hash).is_some_and(|at| (frame + at as u64) % 2 == 1)
}

/// Whether this dispatch is left out now.
pub(super) fn leaves_out(hash: Option<u64>) -> bool {
    let list = list();
    if list.is_empty() {
        return false;
    }
    let Some(hash) = hash else { return false };
    let out = rests(list, hash, super::frames::now());
    if out {
        LEFT_OUT.fetch_add(1, Relaxed);
    }
    out
}

/// Dispatches left out so far.
#[allow(dead_code)]
pub(super) fn left_out() -> u64 {
    LEFT_OUT.load(Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pass_runs_in_one_frame_of_two_and_neighbours_take_turns() {
        assert!(read("").is_empty() && read(" 0 ").is_empty() && read("off").is_empty());
        assert_eq!(read("1"), USUAL);
        assert_eq!(read("6d7fe7745ab9c6d8, 10,zz"), [0x6d7f_e774_5ab9_c6d8, 0x10]);
        let list = read("1");
        assert!(!rests(&list, USUAL[0], 10) && rests(&list, USUAL[0], 11));
        assert!(rests(&list, USUAL[1], 10) && !rests(&list, USUAL[1], 11));
        assert!(!rests(&list, 0x1234, 11));
    }
}
