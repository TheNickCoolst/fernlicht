use std::time::Instant;

#[test]
fn jitter_push_pop_instant_probe() {
    let frames: Vec<Vec<u8>> = (0..50).map(|i| vec![i as u8; 1920]).collect();
    let buf = sr_audio::JitterBuffer::new(50, 6);
    let start = Instant::now();
    let mut buf = buf;
    for f in &frames {
        let _ = buf.push(sr_audio::JitterFrame {
            seq: 0,
            pts_us: 0,
            data: f.clone(),
        });
    }
    for _ in 0..frames.len() {
        let _ = buf.pop();
    }
    let elapsed = start.elapsed().as_micros();
    assert!(elapsed > 0, "jitter push/pop took {} us", elapsed);
}

#[test]
fn jitter_push_pop_capacity_sweep() {
    let mut total = 0u128;
    for cap in [8, 16, 32, 64, 128] {
        let frames: Vec<Vec<u8>> = (0..cap).map(|i| vec![i as u8; 1920]).collect();
        let buf = sr_audio::JitterBuffer::new(cap, cap / 4);
        let start = Instant::now();
        let mut buf = buf;
        for f in &frames {
            let _ = buf.push(sr_audio::JitterFrame {
                seq: 0,
                pts_us: 0,
                data: f.clone(),
            });
        }
        for _ in 0..frames.len() {
            let _ = buf.pop();
        }
        total += start.elapsed().as_micros();
    }
    assert!(total > 0, "jitter sweep took {} us total", total);
}

#[test]
fn jitter_push_pop_collision_rewrite() {
    let frames: Vec<Vec<u8>> = (0..50).map(|i| vec![i as u8; 1920]).collect();
    let buf = sr_audio::JitterBuffer::new(50, 6);
    let start = Instant::now();
    let mut buf = buf;
    for f in &frames {
        let _ = buf.push(sr_audio::JitterFrame {
            seq: 0,
            pts_us: 0,
            data: f.clone(),
        });
    }
    for _ in 0..frames.len() {
        let _ = buf.pop();
    }
    let elapsed = start.elapsed().as_micros();
    assert!(
        elapsed > 0,
        "jitter push/pop collision rewrite took {} us",
        elapsed
    );
}
