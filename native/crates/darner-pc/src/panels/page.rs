//! What a panel says and where: words, boxes and columns, measured in the height of its text. Nothing of texels or of Windows.

/// Red, green, blue.
pub(super) type Colour = [u8; 3];

pub(super) const GROUND: Colour = [0x0d, 0x0e, 0x12];
pub(super) const HEAD: Colour = [0x15, 0x17, 0x1c];
pub(super) const CHOSEN: Colour = [0x23, 0x26, 0x2e];
pub(super) const LINE: Colour = [0x23, 0x26, 0x2e];
pub(super) const EDGE: Colour = [0x2c, 0x30, 0x3a];
pub(super) const TEXT: Colour = [0xec, 0xee, 0xf3];
pub(super) const QUIET: Colour = [0xa9, 0xaf, 0xbd];
pub(super) const ACCENT: Colour = [0xff, 0x4f, 0xa3];
pub(super) const VALUE: Colour = [0xff, 0xa3, 0xd0];
pub(super) const GOOD: Colour = [0x7f, 0xd6, 0x9a];
pub(super) const WARN: Colour = [0xff, 0xb8, 0x4d];
pub(super) const BAD: Colour = [0xff, 0x5c, 0x6c];

/// Polka's run of colours, from pink over violet and blue to green (as on the launcher): the colour `t` of the way along (0 to 1).
pub(super) fn run(t: f32) -> Colour {
    const RUN: [(f32, Colour); 4] = [(0.0, ACCENT), (0.42, [0xa5, 0x5c, 0xff]), (0.78, [0x3f, 0x7d, 0xff]), (1.0, [0x35, 0xe0, 0xa8])];
    let t = t.clamp(0.0, 1.0);
    let i = RUN.iter().position(|&(stop, _)| t <= stop).unwrap_or(RUN.len() - 1).max(1);
    let ((from, a), (to, b)) = (RUN[i - 1], RUN[i]);
    std::array::from_fn(|c| (f32::from(a[c]) + (f32::from(b[c]) - f32::from(a[c])) * (t - from) / (to - from)).round() as u8)
}

/// Where words stand in the room they have.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Side {
    Left,
    Middle,
    Right,
}

/// How words look.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct How {
    pub(super) colour: Colour,
    /// How much larger than the panel's text.
    pub(super) em: f32,
    pub(super) bold: bool,
    pub(super) side: Side,
    /// They go on in the next line. (Otherwise they are one line in the middle of their room, cut off where it ends.)
    pub(super) wrap: bool,
}

impl How {
    pub(super) const fn of(colour: Colour) -> How {
        How { colour, em: 1.0, bold: false, side: Side::Left, wrap: false }
    }

    pub(super) const fn em(self, em: f32) -> How {
        How { em, ..self }
    }

    pub(super) const fn bold(self) -> How {
        How { bold: true, ..self }
    }

    pub(super) const fn at(self, side: Side) -> How {
        How { side, ..self }
    }

    pub(super) const fn wrap(self) -> How {
        How { wrap: true, ..self }
    }
}

#[derive(Clone, Debug)]
pub(super) enum Mark {
    Box { at: [f32; 2], size: [f32; 2], colour: Colour },
    Words { at: [f32; 2], size: [f32; 2], text: String, how: How },
    /// Numbers side by side, the last at the right, each as a column as high as it is large: one of `top` fills the room. Each of `lines` is a
    /// line across.
    Columns { at: [f32; 2], size: [f32; 2], numbers: Vec<f32>, top: f32, lines: Vec<f32>, colour: fn(f32) -> Colour },
}

/// How much a panel covers of the picture under it.
const COVERS: f32 = 0.94;

/// A panel. (Boxes and columns lie in the order they were put there; words lie over all of them.)
#[derive(Clone, Debug, Default)]
pub(super) struct Page {
    pub(super) size: [f32; 2],
    pub(super) covers: f32,
    pub(super) marks: Vec<Mark>,
}

impl Page {
    pub(super) fn wide(width: f32) -> Page {
        Page { size: [width, 0.0], covers: COVERS, marks: Vec::new() }
    }

    /// Room as high as this below what there is: where it begins.
    pub(super) fn more(&mut self, height: f32) -> f32 {
        let y = self.size[1];
        self.size[1] += height;
        y
    }

    pub(super) fn fill(&mut self, at: [f32; 2], size: [f32; 2], colour: Colour) {
        self.marks.push(Mark::Box { at, size, colour });
    }

    pub(super) fn words(&mut self, at: [f32; 2], size: [f32; 2], text: impl Into<String>, how: How) {
        self.marks.push(Mark::Words { at, size, text: text.into(), how });
    }

    /// Polka's run of colours along a strip: from `from` to `to` of the run (each 0 to 1).
    pub(super) fn strip(&mut self, at: [f32; 2], size: [f32; 2], from: f32, to: f32) {
        const STEPS: usize = 60;
        let width = size[0] / STEPS as f32;
        for n in 0..STEPS {
            let t = from + (to - from) * n as f32 / (STEPS - 1) as f32;
            // (A little over its neighbour, so that no gap shows between two.)
            self.fill([at[0] + n as f32 * width, at[1]], [(width + 0.02).min(size[0] - n as f32 * width), size[1]], run(t));
        }
    }

    /// Polka's mark, a P of nine dots, this wide.
    pub(super) fn mark(&mut self, at: [f32; 2], width: f32) {
        // (Each dot: where it is on a grid of 15 by 25, and how far down the run.)
        const DOTS: [(f32, f32, f32); 9] = [
            (2.5, 2.5, 0.0), (7.5, 2.5, 0.075), (12.5, 5.0, 0.275), (2.5, 7.5, 0.25), (12.5, 10.0, 0.525),
            (2.5, 12.5, 0.5), (7.5, 12.5, 0.575), (2.5, 17.5, 0.75), (2.5, 22.5, 1.0),
        ];
        let unit = width / 15.0;
        for (x, y, t) in DOTS {
            self.fill([at[0] + (x - 2.0) * unit, at[1] + (y - 2.0) * unit], [4.0 * unit, 4.0 * unit], run(t));
        }
    }

    /// A thin line across, `margin` from both sides.
    pub(super) fn rule(&mut self, margin: f32) {
        let y = self.more(0.06);
        self.fill([margin, y], [self.size[0] - 2.0 * margin, 0.06], LINE);
    }

    /// All words on it, for tests.
    #[cfg(test)]
    pub(super) fn text(&self) -> Vec<&str> {
        let words = |m| if let &Mark::Words { ref text, .. } = m { Some(text.as_str()) } else { None };
        self.marks.iter().filter_map(words).collect()
    }
}
