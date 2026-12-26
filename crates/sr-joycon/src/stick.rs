//! Stick readings: 12 bits per axis, no factory calibration.

/// Distance from the centre to the edge in raw units, roughly.
const FULL_SCALE: f64 = 1200.0;
const NOMINAL_CENTRE: f64 = 2048.0;
/// Readings that must agree before their middle counts as the centre.
const STILL_READINGS: usize = 12;
/// After this many readings without rest the nominal centre is taken.
const GIVE_UP_AFTER: usize = 400;

/// One stick, which learns its centre and its travel while it is used.
pub(crate) struct Stick {
    readings: Vec<(u16, u16)>,
    count: usize,
    centre: Option<(f64, f64)>,
    /// Largest travel seen: left, right, down, up.
    travel: [f64; 4],
}

impl Default for Stick {
    fn default() -> Stick {
        Stick {
            readings: Vec::with_capacity(STILL_READINGS),
            count: 0,
            centre: None,
            travel: [FULL_SCALE * 0.8; 4],
        }
    }
}

fn median(mut values: Vec<u16>) -> f64 {
    values.sort_unstable();
    let mid = values.len() / 2;
    (f64::from(values[mid - 1]) + f64::from(values[mid])) / 2.0
}

fn spread(values: &[u16]) -> u16 {
    let min = values.iter().min().copied().unwrap_or(0);
    values.iter().max().copied().unwrap_or(0) - min
}

impl Stick {
    /// Position as -1..=1, right and up positive.
    pub fn read(&mut self, b: [u8; 3]) -> (f64, f64) {
        let x = (u16::from(b[1] & 0x0F) << 8) | u16::from(b[0]);
        let y = (u16::from(b[2]) << 4) | u16::from(b[1] >> 4);
        if x == 0 && y == 0 {
            return (0.0, 0.0); // no stick data yet
        }
        let Some((cx, cy)) = self.centre.or_else(|| self.calibrate(x, y)) else {
            return (0.0, 0.0);
        };
        (
            self.scale(0, f64::from(x) - cx),
            self.scale(2, f64::from(y) - cy),
        )
    }

    fn calibrate(&mut self, x: u16, y: u16) -> Option<(f64, f64)> {
        self.readings.push((x, y));
        self.count += 1;
        if self.readings.len() < STILL_READINGS {
            return None;
        }
        let (xs, ys): (Vec<_>, Vec<_>) = self.readings.iter().copied().unzip();
        let still = spread(&xs) <= 40 && spread(&ys) <= 40;
        let (cx, cy) = (median(xs), median(ys));
        let near = |c: f64| (c - NOMINAL_CENTRE).abs() <= 500.0;
        if still && near(cx) && near(cy) {
            self.centre = Some((cx, cy));
        } else if self.count >= GIVE_UP_AFTER {
            self.centre = Some((NOMINAL_CENTRE, NOMINAL_CENTRE));
        } else {
            self.readings.drain(..STILL_READINGS / 2);
        }
        self.centre
    }

    fn scale(&mut self, axis: usize, distance: f64) -> f64 {
        let travel = &mut self.travel[axis + usize::from(distance > 0.0)];
        *travel = travel.max(distance.abs().min(FULL_SCALE * 1.4));
        (distance / *travel).clamp(-1.0, 1.0)
    }
}

/// Round dead zone, then the full range again.
pub(crate) fn shape(x: f64, y: f64) -> (i16, i16) {
    const DEADZONE: f64 = 0.10;
    const EDGE: f64 = 0.95;
    let tilt = x.hypot(y);
    if tilt <= DEADZONE {
        return (0, 0);
    }
    let k = ((tilt - DEADZONE) / (EDGE - DEADZONE)).min(1.0) / tilt * f64::from(i16::MAX);
    ((x * k).round() as i16, (y * k).round() as i16)
}
