//! Break a sampled graphics list into consecutive draws or dispatches of a requested program.
//! Each list has its own bounded row in the statistics heap. A row contains
//! only complete queries in the order in which they were ended.

use super::{COUNTS, Clock, MARKS, Open, lock};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use windows::Win32::Graphics::Direct3D12::*;

pub(super) const SLOTS: usize = 128;
const _: () = assert!(MARKS <= u16::MAX as usize);
const _: () = assert!(SLOTS * super::FEW_LISTS <= u32::MAX as usize);
const _: () = assert!(size_of::<D3D12_QUERY_DATA_PIPELINE_STATISTICS1>() == COUNTS * 8);
const _: () = assert!(std::mem::offset_of!(D3D12_QUERY_DATA_PIPELINE_STATISTICS1, CSInvocations) == 10 * 8);

pub(super) struct Selected {
    programs: HashSet<u64>,
    /// Intervals in the list that will land, indexed by query offset.
    pending: Mutex<HashMap<usize, Vec<Interval>>>,
}

/// Actual game dispatches recorded under one mark. Extra work injected by
/// the renderer does not contribute to these numbers. Indirect dimensions
/// belong to the GPU and cannot be inferred from a CPU placeholder.
#[derive(Default)]
pub(super) struct Submitted {
    pub(super) direct: u32,
    pub(super) indirect: u32,
    pub(super) substituted: u32,
    pub(super) first: [u32; 3],
    pub(super) groups: u128,
}

pub(super) struct Stats {
    pub(super) card: [u64; COUNTS],
    pub(super) cpu: Submitted,
}

struct Interval {
    mark: u16,
    cpu: Submitted,
}

/// State of a single recording. Only the last interval may be open.
#[derive(Default)]
pub(super) struct Row {
    active: Option<u16>,
    intervals: Vec<Interval>,
}

impl Row {
    fn start(&mut self, mark: usize) -> Option<usize> {
        let slot = self.intervals.len();
        if self.active.is_some() || slot >= SLOTS || mark >= MARKS - 1 {
            return None;
        }
        self.active = Some(mark as u16);
        self.intervals.push(Interval { mark: mark as u16, cpu: Submitted::default() });
        Some(slot)
    }

    pub(super) fn sent(&mut self, groups: [u32; 3], indirect: bool, substituted: bool) {
        if self.active.is_none() {
            return;
        }
        let cpu = &mut self.intervals.last_mut().expect("an active interval").cpu;
        cpu.substituted += u32::from(substituted);
        if indirect {
            cpu.indirect += 1;
        } else {
            if cpu.direct == 0 {
                cpu.first = groups;
            }
            cpu.direct += 1;
            // Even u32::MAX groups on every axis for u32::MAX calls fit.
            cpu.groups += groups.into_iter().map(u128::from).product::<u128>();
        }
    }

    fn complete(&self) -> usize {
        self.intervals.len() - usize::from(self.active.is_some())
    }

    fn end(&mut self) -> Option<usize> {
        self.active.take()?;
        Some(self.intervals.len() - 1)
    }
}

impl Selected {
    pub(super) fn read() -> Result<Option<Self>, String> {
        let text = match std::env::var("POLKA_CARD_DRAWS") {
            Ok(t) if t.trim().is_empty() => return Ok(None),
            Ok(t) => t,
            Err(std::env::VarError::NotPresent) => return Ok(None),
            Err(e) => return Err(format!("cannot read POLKA_CARD_DRAWS: {e}")),
        };
        if std::env::var("POLKA_MESH_BATCH").is_ok_and(|v| v.trim() == "1") {
            return Err("a batch can contain draws outside the measured interval, turn POLKA_MESH_BATCH off".into());
        }
        let programs = parse(&text)?;
        tracing::info!("PC renderer: counting consecutive draws or dispatches of the {} selected programs, at most {SLOTS} intervals per list", programs.len());
        Ok(Some(Self { programs, pending: Mutex::default() }))
    }

    fn wants(&self, label: &str) -> bool {
        label.split_whitespace().skip(1).take_while(|word| *word != "to").any(|word| {
            word.split_once('=').is_some_and(|(stage, id)| {
                matches!(stage, "ms" | "vs" | "ps")
                    && u64::from_str_radix(id, 16).is_ok_and(|n| self.programs.contains(&n))
            })
        })
    }

    // The same mark must qualify when its query is started and when the
    // completed list is read. Draw keys have their high bit set.
    fn accepts(&self, kind: u64, name: &str) -> bool {
        if kind >> 63 == 1 { self.wants(name) } else { self.wants_dispatch(name) }
    }

    pub(super) fn begin(&self, clock: &Clock, open: &mut Open) {
        if open.drawn.row.active.is_some() || open.marks.len() >= MARKS - 1 {
            return;
        }
        let Some(kind) = open.marks.last().filter(|k| **k >> 63 == 1) else { return };
        if !lock(&clock.names).get(kind).is_some_and(|name| self.accepts(*kind, name)) {
            return;
        }
        self.start(clock, open);
    }

    fn wants_dispatch(&self, label: &str) -> bool {
        label.strip_prefix("cs=").is_some_and(|id| {
            id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit())
                && u64::from_str_radix(id, 16).is_ok_and(|n| self.programs.contains(&n))
        })
    }

    pub(super) fn dispatch(&self, clock: &Clock, open: &mut Open) {
        if open.drawn.row.active.is_some() || open.marks.len() >= MARKS - 1 {
            return;
        }
        let Some(kind) = open.marks.last().filter(|k| **k >> 63 == 0) else { return };
        if !lock(&clock.names).get(kind).is_some_and(|name| self.accepts(*kind, name)) {
            return;
        }
        // SAFETY: the open list is live. Only use the same kind of lists as for draws.
        if unsafe { open.list.GetType() } == D3D12_COMMAND_LIST_TYPE_DIRECT {
            self.start(clock, open);
        }
    }

    fn start(&self, clock: &Clock, open: &mut Open) {
        if let Some(i) = open.drawn.row.start(open.marks.len() - 1) {
            let index = open.number * SLOTS + i;
            // SAFETY: a direct list on which a measured interval begins. One active slot
            // and no more than SLOTS begins in this recording.
            unsafe { open.list.BeginQuery(&clock.counts, D3D12_QUERY_TYPE_PIPELINE_STATISTICS1, index as u32) };
        }
    }

    pub(super) fn finish(&self, clock: &Clock, open: &mut Open) {
        if let Some(i) = open.drawn.row.end() {
            let index = open.number * SLOTS + i;
            // SAFETY: this is the sole end of the most recent begin.
            unsafe { open.list.EndQuery(&clock.counts, D3D12_QUERY_TYPE_PIPELINE_STATISTICS1, index as u32) };
        }
    }

    pub(super) fn close(&self, clock: &Clock, open: &mut Open) {
        self.finish(clock, open);
        let slots = open.drawn.row.complete();
        let row = std::mem::take(&mut open.drawn.row.intervals);
        debug_assert_eq!(slots, row.len());
        let mut pending = lock(&self.pending);
        // A previous recording of this list may have been discarded.
        pending.remove(&open.number);
        if row.is_empty() {
            return;
        }
        let first = open.number * SLOTS;
        // SAFETY: the closed prefix only. No holes, unfinished queries,
        // padding slots or queries belonging to other recordings.
        unsafe {
            open.list.ResolveQueryData(
                &clock.counts, D3D12_QUERY_TYPE_PIPELINE_STATISTICS1, first as u32, slots as u32,
                &clock.counted, (first * COUNTS * 8) as u64,
            );
        }
        pending.insert(open.number, row);
    }

    pub(super) fn take(&self, clock: &Clock, number: usize, marks: &[u64]) -> HashMap<usize, Box<Stats>> {
        let mut answer = HashMap::new();
        if let Some(row) = lock(&self.pending).remove(&number) {
            let names = lock(&clock.names);
            for (i, Interval { mark, cpu }) in row.into_iter().enumerate() {
                let mark = usize::from(mark);
                if mark >= marks.len() || !names.get(&marks[mark]).is_some_and(|n| self.accepts(marks[mark], n)) {
                    tracing::warn!("PC renderer: program statistics for missing mark {mark} of list {number}");
                    continue;
                }
                let offset = (number * SLOTS + i) * COUNTS;
                // SAFETY: called only at retirement, before the number is
                // available again. Every element belongs to this list.
                let v = unsafe { (clock.counted_seen as *const u64).add(offset).cast::<[u64; COUNTS]>().read() };
                if answer.insert(mark, Box::new(Stats { card: v, cpu })).is_some() {
                    tracing::warn!("PC renderer: two counts for mark {mark} of list {number}");
                }
            }
        }
        answer
    }
}

fn parse(text: &str) -> Result<HashSet<u64>, String> {
    let mut ids = HashSet::new();
    for raw in text.split(',') {
        let id = raw.trim();
        if id.len() != 16 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("expected a 16-digit program hash in POLKA_CARD_DRAWS, got {id:?}"));
        }
        ids.insert(u64::from_str_radix(id, 16).map_err(|e| format!("program hash {id}: {e}"))?);
    }
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draw_counts_are_only_for_named_stages() {
        let programs = parse("aaaabbbbccccdddd, 0000FFFF0000FFFF").unwrap();
        let selected = Selected { programs, pending: Mutex::default() };
        assert!(selected.wants("draws ms=aaaabbbbccccdddd ps=17 to []"));
        assert!(selected.wants("draws vs=12 ps=0000ffff0000ffff to []"));
        assert!(!selected.wants("draws vs=1 to ps=aaaabbbbccccdddd"));
        assert!(!selected.wants("draws cs=aaaabbbbccccdddd to []"));
        for text in ["", "abc", "+aaaabbbbccccddd", "aaaabbbbccccdddd,"] {
            assert!(parse(text).is_err());
        }
    }

    #[test]
    fn draw_counts_accept_completed_intervals_of_both_kinds() {
        let programs = parse("0000000000000012").unwrap();
        let selected = Selected { programs, pending: Mutex::default() };
        let names = ["cs=0000000000000012", "draws vs=0000000000000012 to []"];
        let kinds = [12, (1 << 63) | 12];
        let mut row = Row::default();
        for i in 0..2 {
            assert!(selected.accepts(kinds[i], names[i]));
            assert!(!selected.accepts(kinds[i], names[1 - i]));
            assert_eq!(row.start(i), Some(i));
            assert_eq!(row.end(), Some(i));
        }
        for i in row.intervals.into_iter().map(|r| usize::from(r.mark)) {
            assert!(selected.accepts(kinds[i], names[i]));
        }
    }

    #[test]
    fn draw_counts_dispatch_name_must_be_exact() {
        let programs = parse("1234567890abcdef,0000000000000000").unwrap();
        let selected = Selected { programs, pending: Mutex::default() };
        assert!(selected.wants_dispatch("cs=1234567890abcdef"));
        assert!(selected.wants_dispatch("cs=0000000000000000"));
        for name in ["cs=1234567890abcdee", "ps=1234567890abcdef", "cs=+000000000000000",
            "cs=0", "cs=0000000000000000 to []", "draws cs=1234567890abcdef", ""] {
            assert!(!selected.wants_dispatch(name));
        }
    }

    #[test]
    fn draw_counts_measure_only_submitted_direct_groups() {
        let mut row = Row::default();
        row.sent([50; 3], false, false);
        assert_eq!(row.start(5), Some(0));
        row.sent([91; 3], true, false);
        row.sent([320, 180, 1], false, true);
        assert_eq!(row.start(6), None);
        row.sent([3, 4, 2], false, false);
        row.sent([0, 4, 2], false, false);
        assert_eq!(row.end(), Some(0));
        row.sent([11; 3], false, false);
        assert_eq!(row.start(8), Some(1));
        assert_eq!(row.end(), Some(1));
        assert_eq!(row.start(10), Some(2));
        row.sent([u32::MAX; 3], false, false);
        assert_eq!(row.end(), Some(2));
        let a = &row.intervals[0].cpu;
        assert_eq!((a.direct, a.indirect, a.substituted), (3, 1, 1));
        assert_eq!(a.first, [320, 180, 1]);
        assert_eq!(a.groups, 57624);
        let b = &row.intervals[1].cpu;
        assert_eq!((b.direct, b.indirect, b.substituted, b.groups), (0, 0, 0, 0));
        assert_eq!(row.intervals[2].cpu.groups, u128::from(u32::MAX).pow(3));
    }

    #[test]
    fn draw_counts_keep_slots_separate_for_all_lists() {
        let rows = super::super::FEW_LISTS;
        let mut written = vec![false; rows * SLOTS];
        for n in (0..rows).rev() {
            let mut r = Row::default();
            for mark in 0..MARKS {
                if let Some(i) = r.start(mark) {
                    let index = n * SLOTS + i;
                    assert!(!written[index]);
                    written[index] = true;
                    assert_eq!(r.end(), Some(i));
                }
            }
            assert!(r.active.is_none());
            assert_eq!(r.intervals.len(), SLOTS);
        }
        assert!(written.iter().all(|w| *w));
    }

    #[test]
    fn draw_counts_resolve_a_complete_prefix_only() {
        for live in 0..=SLOTS + 5 {
            let mut r = Row::default();
            assert_eq!(r.start(MARKS - 1), None);
            for k in 0..live {
                assert_eq!(r.end(), None);
                assert_eq!(r.start(k + 2), (k < SLOTS).then_some(k));
                assert_eq!(r.start(k + 3), None);
                assert_eq!(r.complete(), k.min(SLOTS));
                assert_eq!(r.intervals.len(), (k + 1).min(SLOTS));
                assert_eq!(r.end(), (k < SLOTS).then_some(k));
            }
            assert_eq!(r.end(), None);
            assert_eq!(r.intervals.iter().map(|r| r.mark).collect::<Vec<_>>(), (2..2 + live.min(SLOTS) as u16).collect::<Vec<_>>());
        }
    }
}
