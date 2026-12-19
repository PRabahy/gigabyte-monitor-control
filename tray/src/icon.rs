//! The tray icon, drawn in code so the repo needs no image assets: a small monitor on a stand.

pub const SIZE: u32 = 32;

pub fn rgba() -> Vec<u8> {
    let mut px = vec![0u8; (SIZE * SIZE * 4) as usize];
    let mut put = |x: u32, y: u32, c: [u8; 4]| {
        let i = ((y * SIZE + x) * 4) as usize;
        px[i..i + 4].copy_from_slice(&c);
    };
    let frame = [0xF2, 0xF2, 0xF2, 0xFF];
    let screen = [0x2E, 0x8B, 0xFF, 0xFF];
    let glare = [0x6F, 0xB1, 0xFF, 0xFF];
    for y in 0..SIZE {
        for x in 0..SIZE {
            // Bezel 2..30 x 4..23 with the corners knocked off; screen inset by 2.
            let corner = (x == 2 || x == 29) && (y == 4 || y == 22);
            if (2..30).contains(&x) && (4..23).contains(&y) && !corner {
                let inner = (4..28).contains(&x) && (6..21).contains(&y);
                let c = match inner {
                    true if x + y < 20 => glare,
                    true => screen,
                    false => frame,
                };
                put(x, y, c);
            }
            // Neck and foot.
            if (14..18).contains(&x) && (23..26).contains(&y) || (9..23).contains(&x) && (26..28).contains(&y) {
                put(x, y, frame);
            }
        }
    }
    px
}
