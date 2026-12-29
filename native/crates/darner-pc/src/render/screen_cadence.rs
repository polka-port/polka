//! A present can spend most of a frame waiting even with a 1 ms game tick.
//! Count time in refresh pacing separately from time inside DXGI. Neither proves a driver cap.
use std::time::Instant;
use super::frames;

pub(super) struct Call {
    pub called: Instant,
    pub interval: u32,
    pub tearing: bool,
    pub even: bool,
    pub paced: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Mode {
    cap: Option<u32>,
    interval: u32,
    tearing: bool,
    even: bool,
    generated: bool,
    playing: bool,
}

#[derive(Default)]
pub(super) struct Batch {
    mode: Mode,
    last: Option<Instant>,
    count: u32,
    near_30: u32,
    before: u128,
    inside: u128,
    elapsed: u128,
    warned: bool,
}

impl Batch {
    fn blocked_at_thirty(&self) -> bool {
        self.mode.playing && self.mode.cap.is_some_and(|n| n > 30) && self.mode.interval == 0
            && !self.mode.even && !self.mode.generated && self.count >= 120 && self.near_30 * 10 >= self.count * 9
            && self.inside >= 24_000 * u128::from(self.count)
    }

    pub(super) fn add(&mut self, call: Call, began: Instant, end: Instant, streams: bool) {
        let mode = Mode {
            cap: frames::requested_limit(), interval: call.interval, tearing: call.tearing,
            even: call.even, generated: call.paced || streams, playing: !frames::in_a_menu(),
        };
        // Do not mix modes or count the preceding mode's last interval.
        if self.mode != mode || self.last.is_none() {
            *self = Self { mode, last: Some(end), ..Self::default() };
            return;
        }
        let gap = end.duration_since(self.last.replace(end).unwrap()).as_micros();
        self.count += 1;
        self.near_30 += u32::from((32_800..=33_900).contains(&gap));
        self.before += call.called.duration_since(began).as_micros();
        self.inside += end.duration_since(call.called).as_micros();
        self.elapsed += gap;
        if self.count < 120 {
            return;
        }
        let front = frames::in_front();
        let ms = |us: u128| us as f64 / (1000.0 * f64::from(self.count));
        tracing::info!(
            "presentation: {:?}, foreground={front}, {} calls, {:.2} ms between, {:.2} ms before DXGI, {:.2} ms inside Present, {} near 30 fps",
            mode, self.count, ms(self.elapsed), ms(self.before), ms(self.inside), self.near_30,
        );
        let warn = front && self.blocked_at_thirty();
        if warn && !self.warned {
            tracing::warn!("presentation: near 30 fps with sync interval 0 and most time in Present. Check display refresh, per-app frame limits and VSync overrides.");
        }
        *self = Self { mode, last: Some(end), warned: self.warned || warn, ..Self::default() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguish_a_long_present_from_an_intentional_thirty() {
        let mode = Mode { cap: Some(1000), playing: true, ..Mode::default() };
        let mut b = Batch { mode, count: 120, near_30: 118, inside: 31_900 * 120, ..Batch::default() };
        assert!(b.blocked_at_thirty());
        for skip in [
            Mode { cap: None, ..mode }, Mode { cap: Some(30), ..mode }, Mode { playing: false, ..mode },
            Mode { even: true, ..mode }, Mode { interval: 2, ..mode }, Mode { generated: true, ..mode },
        ] {
            b.mode = skip;
            assert!(!b.blocked_at_thirty());
        }
        b.mode = mode;
        b.inside = 500 * 120;
        assert!(!b.blocked_at_thirty());
        b.inside = 31_900 * 120;
        b.near_30 = 45;
        assert!(!b.blocked_at_thirty());
    }
}
