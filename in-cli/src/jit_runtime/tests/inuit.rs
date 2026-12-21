use crate::emit_profile::EmitProfile;
use crate::native_emit::native_link;

// ABI v1. The JIT receives the caller's pointers, not Rust slices.
#[repr(C)]
struct Request {
    view_ir: *const u8,
    view_ir_len: u32,
    context: *const u8,
    context_len: u32,
    width: f32,
    height: f32,
    scale: f32,
    font: *const u8,
    font_len: u32,
    font_index: u32,
    scratch: *mut u8,
    scratch_len: u32,
    pixels: *mut u8,
    stride: u32,
}

#[test]
fn inuit_render_draws_the_scene_from_in() {
    native_link::bootstrap_jit_native();
    for name in [
        "inuit_render",
        "inuit_export_scene",
        "inuit_paint",
        "inuit_edit",
        "inuit_render_cached",
    ] {
        assert!(native_link::resolve_native_fn(name).is_some(), "{name}");
    }
    let font = [
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/System/Library/Fonts/Supplemental/Arial.ttf",
    ]
    .into_iter()
    .find_map(|path| std::fs::read(path).ok())
    .expect("install DejaVu Sans or Arial for the Inuit scene");
    let view = include_bytes!("../../../tests/fixtures/inuit/scene.v7.json");
    let context = include_bytes!("../../../tests/fixtures/inuit/context.json");
    let mut scratch = vec![0u8; 512 * 1024];
    let mut pixels = vec![0u8; 160 * 140 * 4];
    let request = Request {
        view_ir: view.as_ptr(),
        view_ir_len: view.len() as u32,
        context: context.as_ptr(),
        context_len: context.len() as u32,
        width: 160.0,
        height: 140.0,
        scale: 1.0,
        font: font.as_ptr(),
        font_len: font.len() as u32,
        font_index: 0,
        scratch: scratch.as_mut_ptr(),
        scratch_len: scratch.len() as u32,
        pixels: pixels.as_mut_ptr(),
        stride: 160 * 4,
    };
    let mut report = [u32::MAX; 5];
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/inuit/render.in");
    let module = crate::in_lang_parse::parse_in_file(&path).unwrap();
    let result = super::invoke_module(
        &module,
        EmitProfile::Default,
        &[&raw const request as i64, report.as_mut_ptr() as i64],
    );
    assert_eq!(result, Some(0), "report: {report:?}");
    assert_eq!((report[0], report[3], report[4]), (0, 10, 0));

    // Inuit examples/scene: BGRX, including both sides of the clip boundary.
    let background = [0xf5, 0xf4, 0xf4, 0xff];
    let border = [0x33, 0x33, 0xcc, 0xff];
    let child = [0, 0xcc, 0xff, 0xff];
    for (x, y, expected) in [
        (4, 4, background),
        (17, 17, background),
        (40, 17, border),
        (16, 32, border),
        (40, 32, child),
        (63, 32, child),
        (64, 32, background),
        (24, 94, [0, 0, 0xff, 0xff]),
        (16, 86, background),
    ] {
        let offset = (160 * y + x) * 4;
        assert_eq!(pixels[offset..offset + 4], expected, "pixel ({x}, {y})");
    }
}
