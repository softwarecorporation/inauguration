#![no_std]
#![no_main]

use inuit_inaug::{choose, edges, Edges, Way};
use inuit_scene::{op, DrawRecord};
use inuit_soft::{paint, scratch_bytes, Target};

extern "system" {
    fn ExitProcess(code: u32) -> !;
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { ExitProcess(100) }
}

#[no_mangle]
pub extern "system" fn run() -> ! {
    unsafe { ExitProcess(verify()) }
}

const LEN: usize = 32 * 24 * 4;

fn render(records: &[DrawRecord], buf: &mut [u8; LEN + 32]) -> bool {
    buf.fill(19);
    paint(
        records,
        &[],
        &[],
        &mut Target {
            pixels: &mut buf[16..16 + LEN],
            stride: 128,
            width: 32,
            height: 24,
        },
    );
    buf[..16] == [19; 16]
        && buf[16 + LEN..] == [19; 16]
        && buf[16..16 + LEN].iter().any(|&x| x != 19)
}

// Return the failing fixture and check to no_std callers without a console.
pub fn verify() -> u32 {
    let screen = [0., 0., 32., 24.];
    let mut rect = DrawRecord::fill([1.25, 2.5, 27.25, 20.5], screen, 0x3366cc80);
    rect.detail = [11.5, 2.75, 3., 6.25];
    rect.extra = 0xff0000ff;
    rect.border = 1.25;
    let border = [rect];
    let clip = [
        DrawRecord {
            op: op::RECT | (2 << 8),
            ..rect
        },
        DrawRecord::rounded_clip([2.5, 3., 26., 19.], [9., 3., 5., 4.], 0),
        DrawRecord::rounded_clip([4., 2., 22., 18.], [3., 6., 8., 2.], 1),
    ];
    let shadow = [
        DrawRecord {
            op: op::EFFECT,
            color: 0,
            extra: 0,
            border: 0.,
            ..rect
        },
        DrawRecord::shadow([3., -1.], 2., 0x00ff00ff),
    ];
    let mut expected = [0; LEN + 32];
    let mut actual = [0; LEN + 32];
    for (i, scene) in [&border[..], &clip[..], &shadow[..]]
        .into_iter()
        .enumerate()
    {
        let base = (i + 1) as u32 * 10;
        choose(Way::Rust);
        if edges().is_some() || scratch_bytes(scene) != 0 || !render(scene, &mut expected) {
            return base + 1;
        }
        for (mode, way) in [Way::Numbers, Way::Inauguration].into_iter().enumerate() {
            choose(way);
            if !matches!(
                (way, edges()),
                (Way::Numbers, Some(Edges::Numbers(_)))
                    | (Way::Inauguration, Some(Edges::Whole(_)))
            ) {
                return base + 2;
            }
            if scratch_bytes(scene) != 0 || !render(scene, &mut actual) {
                return base + 3;
            }
            if actual != expected {
                return base + 4 + mode as u32;
            }
            expected[17] ^= 1;
            if actual == expected {
                return base + 6;
            }
            expected[17] ^= 1;
        }
    }
    choose(Way::Built);
    0
}
