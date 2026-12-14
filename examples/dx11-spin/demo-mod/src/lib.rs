//! A small mod for `dx11-spin`, used by the demo of two builds (`examples/demo`).
//!
//! `dx11-spin --mod demo_mod.dll` loads it. Each time the green square moves,
//! the app calls `mod_player_moved` with its top left corner, and the mod
//! counts the visits to each tile of a small map. The app draws the right edge
//! of the map, at `mod_map_width` pixels.
//!
//! Builds differ in two ways:
//! - `DEMO_MOD_BUILD` (an environment variable at build time) is the build
//!   number, which the app shows in its title. It also makes each build's
//!   file different, so each one is its own vink generation.
//! - The `regression` feature leaves out the check for the edge of the map.
//!   When the square leaves the map, the mod then writes through a null
//!   pointer and the app crashes inside `demo_mod.dll`.

use std::sync::atomic::AtomicU32;

/// Side of a tile, in pixels.
const TILE: i32 = 20;
const COLS: i32 = 16;
const ROWS: i32 = 16;

/// Visits to each tile, row by row.
const TILES: usize = (COLS * ROWS) as usize;
static VISITS: [AtomicU32; TILES] = [const { AtomicU32::new(0) }; TILES];

const BUILD: &str = match option_env!("DEMO_MOD_BUILD") {
    Some(build) => build,
    None => "0",
};

/// The counter of the tile under `(x, y)`, or null off the map.
fn tile(x: i32, y: i32) -> *mut u32 {
    let (col, row) = (x.div_euclid(TILE), y.div_euclid(TILE));
    if (0..COLS).contains(&col) && (0..ROWS).contains(&row) {
        VISITS[(row * COLS + col) as usize].as_ptr()
    } else {
        std::ptr::null_mut()
    }
}

/// The build number, from `DEMO_MOD_BUILD` (0 without it).
#[unsafe(no_mangle)]
pub extern "C" fn mod_build() -> u32 {
    BUILD.parse().unwrap_or(0)
}

/// Width of the map in pixels: the app draws its right edge there.
#[unsafe(no_mangle)]
pub extern "C" fn mod_map_width() -> i32 {
    COLS * TILE
}

/// Counts a visit to the tile under `(x, y)`, and answers how many it has had.
/// Off the map it answers 0.
#[unsafe(no_mangle)]
#[inline(never)]
pub extern "C" fn mod_player_moved(x: i32, y: i32) -> u32 {
    let visits = tile(x, y);
    // The check that the `regression` builds leave out.
    #[cfg(not(feature = "regression"))]
    if visits.is_null() {
        return 0;
    }
    // SAFETY: the only thread that calls the mod is the app's, and on the map
    // `visits` points into `VISITS`. Off the map, in a `regression` build, it
    // is null: that read is the crash of the demo.
    unsafe {
        let n = std::ptr::read_volatile(visits) + 1;
        std::ptr::write_volatile(visits, n);
        n
    }
}
