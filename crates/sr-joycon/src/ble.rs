//! What a Bluetooth stack needs to find a Joy-Con 2 and switch it on.

use crate::Side;

/// Company id in the advertisement (Nintendo).
pub const MANUFACTURER_ID: u16 = 0x0553;
/// Characteristic that notifies input reports.
pub const INPUT_UUID: &str = "ab7de9be-89fe-49ad-828f-118f09df7fd2";
/// Characteristic that takes commands.
pub const COMMAND_UUID: &str = "649d4ac9-8eb7-4e6c-af44-1ea54fe5f005";

/// Whether the advertised manufacturer data (without the company id) is that
/// of a Joy-Con 2.
pub fn is_joycon(data: &[u8]) -> bool {
    data.starts_with(&[0x01, 0x00, 0x03, 0x7E])
}

/// Which half advertises itself. Some systems show the name late, so the
/// product id in the manufacturer data counts as well.
pub fn side_of(name: &str, data: &[u8]) -> Option<Side> {
    let name = name.to_ascii_uppercase();
    if name.contains("(L)") {
        return Some(Side::Left);
    }
    if name.contains("(R)") {
        return Some(Side::Right);
    }
    match data.get(5..7) {
        Some([0x67, 0x20]) => Some(Side::Left),
        Some([0x66, 0x20]) => Some(Side::Right),
        _ => None,
    }
}

fn command(id: u8, sub: u8, value: u8) -> Vec<u8> {
    // Shorter payloads than eight bytes confuse the firmware.
    let mut packet = vec![id, 0x91, 0x01, sub, 0x00, 0x08, 0x00, 0x00];
    packet.extend_from_slice(&[value, 0, 0, 0, 0, 0, 0, 0]);
    packet
}

/// Commands to write after connecting, each with the pause before it in
/// milliseconds: player light, a short vibration, mouse sensor on.
pub fn setup_commands() -> Vec<(u32, Vec<u8>)> {
    let sensor = |sub: u8| vec![0x0C, 0x91, 0x01, sub, 0, 0x04, 0, 0, 0x10, 0, 0, 0];
    vec![
        (500, command(0x09, 0x07, 0x01)),
        (500, command(0x0A, 0x02, 0x04)),
        (500, sensor(0x02)),
        (300, sensor(0x04)),
    ]
}
