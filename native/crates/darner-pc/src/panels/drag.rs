//! Ctrl and Shift held, and the left button down on the figures of how the game runs: they go where the mouse takes them, and stay there. Where
//! that is stands in a small file of the port's folder (`panel-at.txt`: two numbers, parts of the picture's width and height), so it is the same
//! at the next start. A click with both keys beside the figures is nobody's. (Deleting the file puts the figures back in their corner.)
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use super::Pane;

const MK_SHIFT: usize = 0x4;
const MK_CONTROL: usize = 0x8;

/// The figures as they were handed over last, and the size of the picture they lie in.
static OURS: Mutex<Option<(Arc<Pane>, [u32; 2])>> = Mutex::new(None);
/// Where the player put them: thousandths of the picture's width and height the upper left corner is at. (`i32::MIN`: in their corner.)
static AT: [AtomicI32; 2] = [AtomicI32::new(i32::MIN), AtomicI32::new(i32::MIN)];
static HELD: AtomicBool = AtomicBool::new(false);
/// From the corner of the figures to where they were taken, in the picture.
static GRIP: [AtomicI32; 2] = [AtomicI32::new(0), AtomicI32::new(0)];

const PARTS: f32 = 100_000.0;

fn file() -> Option<std::path::PathBuf> {
    Some(super::f1::base::folders::home()?.join("panel-at.txt"))
}

fn read() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        let Some(Ok(text)) = file().map(std::fs::read_to_string) else { return };
        let mut parts = text.split_whitespace().map(|part| part.parse::<i32>().ok().filter(|n| (0..=PARTS as i32).contains(n)));
        if let (Some(Some(x)), Some(Some(y))) = (parts.next(), parts.next()) {
            AT[0].store(x, Relaxed);
            AT[1].store(y, Relaxed);
        }
    });
}

/// The figures, where the player put them (if anywhere), all of them inside the picture.
pub(super) fn placed(mut pane: Pane, picture: [u32; 2]) -> Arc<Pane> {
    read();
    let at = [AT[0].load(Relaxed), AT[1].load(Relaxed)];
    if at[0] != i32::MIN {
        for i in 0..2 {
            let most = picture[i].saturating_sub(pane.size[i]);
            pane.at[i] = ((at[i] as f32 / PARTS * picture[i] as f32).round() as u32).min(most);
        }
    }
    let pane = Arc::new(pane);
    *super::lock(&OURS) = Some((pane.clone(), picture));
    pane
}

/// The figures are not shown any more.
pub(super) fn gone() {
    *super::lock(&OURS) = None;
    HELD.store(false, Relaxed);
}

/// The left button went down at this place of a window so large. Whether that took the figures.
pub(super) fn down(keys: usize, at: (i32, i32), inside: (i32, i32)) -> bool {
    if keys & (MK_SHIFT | MK_CONTROL) != MK_SHIFT | MK_CONTROL {
        return false;
    }
    let Some((pane, picture)) = super::lock(&OURS).clone() else { return false };
    let Some(point) = in_picture(at, inside, picture) else { return false };
    let grip = [point[0] - pane.at[0] as i32, point[1] - pane.at[1] as i32];
    if (0..pane.size[0] as i32).contains(&grip[0]) && (0..pane.size[1] as i32).contains(&grip[1]) {
        GRIP[0].store(grip[0], Relaxed);
        GRIP[1].store(grip[1], Relaxed);
        HELD.store(true, Relaxed);
        return true;
    }
    false
}

/// The mouse moved, with these of its buttons and keys held.
pub(super) fn moved(keys: usize, at: (i32, i32), inside: (i32, i32)) {
    const MK_LBUTTON: usize = 0x1;
    if !HELD.load(Relaxed) {
        return;
    }
    if keys & MK_LBUTTON == 0 {
        up();
        return;
    }
    let mut ours = super::lock(&OURS);
    let Some((pane, picture)) = ours.clone() else { return };
    let Some(point) = in_picture(at, inside, picture) else { return };
    let mut new = Pane { at: pane.at, size: pane.size, texels: pane.texels.clone() };
    for i in 0..2 {
        let most = picture[i].saturating_sub(pane.size[i]) as i32;
        new.at[i] = (point[i] - GRIP[i].load(Relaxed)).clamp(0, most) as u32;
        AT[i].store((new.at[i] as f32 / picture[i].max(1) as f32 * PARTS).round() as i32, Relaxed);
    }
    let new = Arc::new(new);
    // (At once, and not when the figures are painted the next time.)
    for shown in super::lock(&super::PANES).iter_mut() {
        if Arc::ptr_eq(shown, &pane) {
            *shown = new.clone();
        }
    }
    *ours = Some((new, picture));
}

/// The button is up again: where the figures are now is written down.
pub(super) fn up() {
    if !HELD.swap(false, Relaxed) {
        return;
    }
    let text = format!("{} {}\n", AT[0].load(Relaxed), AT[1].load(Relaxed));
    let Some(file) = file() else { return };
    // (The folder is not there before something was first written into it.)
    if let Some(folder) = file.parent()
        && let Err(error) = std::fs::create_dir_all(folder)
    {
        tracing::warn!("panels: the folder {} for where the figures were put could not be made: {error}", folder.display());
    }
    if let Err(error) = std::fs::write(&file, text) {
        tracing::warn!("panels: where the figures were put could not be written to {}: {error}", file.display());
    }
}

/// A place of the window as one of the picture, which is shown over all of it.
fn in_picture(at: (i32, i32), inside: (i32, i32), picture: [u32; 2]) -> Option<[i32; 2]> {
    (inside.0 > 0 && inside.1 > 0).then(|| {
        [(at.0 as f32 * picture[0] as f32 / inside.0 as f32) as i32, (at.1 as f32 * picture[1] as f32 / inside.1 as f32) as i32]
    })
}
