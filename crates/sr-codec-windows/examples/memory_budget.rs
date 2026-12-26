//! Prints struct sizes and steady-state buffer capacities for sr-codec-windows.
//!
//! Run: `cargo run -p sr-codec-windows --example memory_budget --release`

use std::mem::size_of;

use sr_codec_windows::{ltr, ring, WindowsDecoder, WindowsEncoder};

fn main() {
    println!("sr-codec-windows steady-state memory budget");
    println!(
        "  size_of::<WindowsEncoder>() = {} B",
        size_of::<WindowsEncoder>()
    );
    println!(
        "  size_of::<WindowsDecoder>() = {} B",
        size_of::<WindowsDecoder>()
    );
    println!(
        "  size_of::<RingCursor>()     = {} B",
        size_of::<ring::RingCursor>()
    );
    println!(
        "  ENCODER_INPUT_RING          = {}",
        ring::ENCODER_INPUT_RING
    );
    println!(
        "  DECODER_OUTPUT_RING         = {}",
        ring::DECODER_OUTPUT_RING
    );
    println!("  LtrState::MAX_ACK           = {}", ltr::LtrState::MAX_ACK);

    let s = ltr::LtrState::new(true);
    println!(
        "  LtrState acknowledged cap   = {}",
        s.acknowledged.capacity()
    );

    let _e = WindowsEncoder::new();
    let _d = WindowsDecoder::new();
    println!("done");
}
