//! The block of memory the engine cuts its back buffers from.
//!
//! It asks for one block, as large as a number it has for each kind of console says, cuts every back buffer out of it, and stops the program unless
//! less than 2 MiB are left. So the number must fit the output of this run: two pictures of that size, and two for the interface, which has a plane
//! of its own. The size here and in the engine's settings must agree exactly.

/// The usual separate interface.
const INTERFACE: (u32, u32) = (3840, 2160);
/// A picture is kept in squares of so many pixels a side, 64 KiB each.
const SQUARE: u32 = 128;
const SQUARE_BYTES: u64 = 64 << 10;
/// What is left must be less than this.
const STEP: u64 = 2 << 20;

/// The engine draws its interface into the picture, as the console does at 3840x2160. Not unless `POLKA_INTERFACE_IN_PICTURE=1` says so: what makes
/// pictures between the frames, and what turns them, bends an interface that is a part of them (the icons on the screen while the camera turns).
pub(crate) fn interface_in_picture(width: u32, height: u32) -> bool {
    (width, height) == INTERFACE && std::env::var("POLKA_INTERFACE_IN_PICTURE").is_ok_and(|v| v.trim() == "1")
}

// If the HUD alternates between the 4K and output coordinate systems at
// 1440p, make them agree. Keep the interface separate for frame generation,
// Frame Warp and HDR. Other sizes retain the original layout.
fn hud_plane(output: (u32, u32), in_picture: bool, native: bool) -> Option<(u32, u32)> {
    if in_picture {
        None
    } else if native && output == (2560, 1440) {
        Some(output)
    } else {
        Some(INTERFACE)
    }
}

pub(crate) fn interface_plane(output: (u32, u32)) -> Option<(u32, u32)> {
    static NATIVE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let native = *NATIVE.get_or_init(|| std::env::var("POLKA_HUD_NATIVE").is_ok_and(|value| value.trim() == "1"));
    hud_plane(output, interface_in_picture(output.0, output.1), native)
}

fn bytes(width: u32, height: u32, plane: Option<(u32, u32)>) -> Option<u32> {
    if width == 0 || height == 0 {
        return None;
    }
    let picture = |(w, h): (u32, u32)| u64::from(w.div_ceil(SQUARE)) * u64::from(h.div_ceil(SQUARE)) * SQUARE_BYTES;
    let interface = plane.map_or(0, picture);
    u32::try_from((2 * (picture((width, height)) + interface)).next_multiple_of(STEP)).ok()
}

/// Makes the block fit an output of this size.
///
/// # Safety
/// The program of this build is mapped at `base` and has not made its back buffers yet. (That happens once, after its first settings.)
pub unsafe fn fit(base: usize, width: u32, height: u32) -> Result<(), String> {
    let sites = super::known(super::places()?.capacities.as_ref(), "the back buffers' block")?.backbuffer_budget;
    let plane = interface_plane((width, height));
    let bytes = bytes(width, height, plane).ok_or_else(|| format!("no back buffers for an output of {width}x{height}"))?;
    for (rva, opcode, stock) in sites {
        let code = |n: u32| {
            let mut code = [opcode; 5];
            code[1..].copy_from_slice(&n.to_le_bytes());
            code
        };
        // SAFETY: by contract: only making the back buffers runs this code.
        unsafe { super::change(base, rva, &code(stock), &code(bytes), "the back buffers' block") }?;
    }
    tracing::info!("the engine: {} MiB for the back buffers of an output of {width}x{height}", bytes >> 20);
    if let Some((w, h)) = plane {
        tracing::info!("the engine: separate HUD plane {w}x{h}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    fn bytes(width: u32, height: u32) -> Option<u32> {
        super::bytes(width, height, super::hud_plane((width, height), (width, height) == super::INTERFACE, false))
    }

    #[test]
    fn the_block_fits_each_output() {
        // The engine's own two numbers: two pictures of 3840x2160 on one console, two of 1920x1080 and the interface's on the other.
        assert_eq!((bytes(3840, 2160), bytes(1920, 1080)), (Some(0x0400_0000), Some(0x0520_0000)));
        assert_eq!([(2560, 1440), (1664, 936), (1280, 720)].map(|(w, h)| bytes(w, h)), [Some(0x05E0_0000), Some(0x04E0_0000), Some(0x0480_0000)]);
        // Outputs of another shape: as large as in Darner, where they run.
        assert_eq!([(3440, 1440), (5120, 1440)].map(|(w, h)| bytes(w, h)), [Some(106 << 20), Some(124 << 20)]);
        assert_eq!((bytes(0, 1440), bytes(2560, 0)), (None, None));
        // The interface beside a picture of its own size: four of them.
        assert_eq!(super::bytes(3840, 2160, Some(super::INTERFACE)), Some(0x0800_0000));
    }

    #[test]
    fn native_hud_only_changes_the_separate_1440p_plane_and_its_budget() {
        let output = (2560, 1440);
        let native = super::hud_plane(output, false, true);
        assert_eq!(native, Some(output));
        // Four 20 x 12 tile surfaces at 64 KiB a tile.
        assert_eq!(super::bytes(2560, 1440, native), Some(60 << 20));
        assert_eq!(bytes(2560, 1440), Some(94 << 20));
        for size in [(1920, 1080), (3440, 1440), (3840, 2160), (5120, 1440)] {
            assert_eq!(super::hud_plane(size, false, true), Some(super::INTERFACE));
        }
        assert_eq!(super::hud_plane(super::INTERFACE, true, true), None);
    }
}
