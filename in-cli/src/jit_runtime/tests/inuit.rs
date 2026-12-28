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

/// Bytes that the caller of the hosted interface lends, as `inuit_host.h`
/// lays them out on a 64-bit machine.
#[repr(C)]
#[derive(Default)]
struct HostBytes {
    data: *const u8,
    len: usize,
}

#[repr(C)]
#[derive(Default)]
struct HostFont {
    bytes: HostBytes,
    index: u32,
}

#[repr(C)]
#[derive(Default)]
struct HostBuffer {
    data: *mut u8,
    capacity: usize,
}

/// What the hosted interface of Inuit takes.
#[repr(C)]
struct HostRequest {
    version: u32,
    kind: u32,
    screen: HostBytes,
    context: HostBytes,
    folder: HostBytes,
    fonts: [HostFont; 4],
    width: f32,
    height: f32,
    scale: f32,
    png: HostBuffer,
    tree: HostBuffer,
    message: HostBuffer,
}

/// What it gives back.
#[repr(C)]
#[derive(Default)]
struct HostReport {
    code: u32,
    png_len: usize,
    tree_len: usize,
    message_len: usize,
}

const _: () = {
    assert!(size_of::<HostRequest>() == 216);
    assert!(size_of::<HostReport>() == 32);
};

/// A request for the screen of the fixture, drawn at 160 by 140 points with
/// one pixel in a point, writing into the buffers given.
fn host_request<'a>(
    view: &'a [u8],
    context: &'a [u8],
    font: &'a [u8],
    png: &'a mut [u8],
    tree: &'a mut [u8],
    message: &'a mut [u8],
) -> HostRequest {
    let bytes = |data: &'a [u8]| HostBytes {
        data: data.as_ptr(),
        len: data.len(),
    };
    let buffer = |data: &'a mut [u8]| HostBuffer {
        data: data.as_mut_ptr(),
        capacity: data.len(),
    };
    HostRequest {
        version: 1,
        // View IR as JSON.
        kind: 1,
        screen: bytes(view),
        context: bytes(context),
        folder: HostBytes::default(),
        fonts: [
            HostFont {
                bytes: bytes(font),
                index: 0,
            },
            HostFont::default(),
            HostFont::default(),
            HostFont::default(),
        ],
        width: 160.0,
        height: 140.0,
        scale: 1.0,
        png: buffer(png),
        tree: buffer(tree),
        message: buffer(message),
    }
}

/// The picture and the element tree of the fixture's screen, from the hosted
/// interface called from Rust: what the calls from `.in` must give too.
fn drawn_in_rust(view: &[u8], context: &[u8], font: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let mut message = [0u8; 1024];
    let mut no_picture = [0u8; 0];
    let mut no_tree = [0u8; 0];
    let mut report = HostReport::default();
    // SAFETY: the request and the report are laid out as the header says, and
    // every buffer is lent apart.
    let code = unsafe {
        native_link::inuit_host_render(
            (&host_request(
                view,
                context,
                font,
                &mut no_picture,
                &mut no_tree,
                &mut message,
            ) as *const HostRequest)
                .cast(),
            (&mut report as *mut HostReport).cast(),
        )
    };
    assert_eq!((code, report.code), (4, 4), "the first call measures");
    let mut png = vec![0u8; report.png_len];
    let mut tree = vec![0u8; report.tree_len];
    // SAFETY: the request and the report are laid out as the header says, and
    // every buffer is lent apart.
    let code = unsafe {
        native_link::inuit_host_render(
            (&host_request(view, context, font, &mut png, &mut tree, &mut message)
                as *const HostRequest)
                .cast(),
            (&mut report as *mut HostReport).cast(),
        )
    };
    assert_eq!(
        (code, report.code),
        (0, 0),
        "message: {}",
        String::from_utf8_lossy(&message)
    );
    assert_eq!((report.png_len, report.tree_len), (png.len(), tree.len()));
    (png, tree)
}

/// A program in `.in` builds the request in memory that is lent, calls the
/// hosted interface of Inuit itself, and reads the report. Its picture and
/// element tree are the ones a call from Rust gives.
#[test]
fn a_program_in_in_draws_through_the_hosted_interface_of_inuit() {
    native_link::bootstrap_jit_native();
    for name in [
        "inuit_host_render",
        "inuit_controls",
        "inuit_key",
        "inuit_render",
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
    let (png, tree) = drawn_in_rust(view, context, &font);

    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/inuit/host.in");
    let mut module = crate::in_lang_parse::parse_in_file(&path).unwrap();
    // A build gives the operations of `f32` their meaning in ordinary Core IR
    // before anything lowers them.
    crate::core_ir::float32::lower_module(
        &mut module,
        crate::parser_registry::ParserId::In,
        cfg!(target_arch = "aarch64"),
    )
    .unwrap();
    let runtime = super::runtime_for_module(&module, EmitProfile::Default);

    let mut request = [0u8; 216];
    let mut report = [0xffu8; 32];
    let mut message = [0u8; 1024];
    // The words the program reads: the three inputs, the request, the report
    // and the three outputs with their capacities.
    fn lent(
        view: &[u8],
        context: &[u8],
        font: &[u8],
        buffers: [*mut u8; 3],
        outputs: [usize; 4],
    ) -> [usize; 14] {
        [
            view.as_ptr() as usize,
            view.len(),
            context.as_ptr() as usize,
            context.len(),
            font.as_ptr() as usize,
            font.len(),
            buffers[0] as usize,
            buffers[1] as usize,
            outputs[0],
            outputs[1],
            outputs[2],
            outputs[3],
            buffers[2] as usize,
            1024,
        ]
    }
    let buffers = [
        request.as_mut_ptr(),
        report.as_mut_ptr(),
        message.as_mut_ptr(),
    ];
    let length =
        |report: &[u8], at: usize| usize::from_le_bytes(report[at..at + 8].try_into().unwrap());

    // With nothing lent for the picture and the element tree, the call
    // measures them.
    let table = lent(view, context, &font, buffers, [0, 0, 0, 0]);
    assert_eq!(
        unsafe { runtime.invoke("main", &[&table as *const _ as i64]) },
        Some(4),
        "report: {report:?}"
    );
    assert_eq!(length(&report, 8), png.len());
    assert_eq!(length(&report, 16), tree.len());

    // The program reads the same lengths from the report.
    let mut lengths = [u64::MAX; 3];
    assert_eq!(
        unsafe {
            runtime.invoke(
                "inuit-host-lengths",
                &[report.as_ptr() as i64, lengths.as_mut_ptr() as i64],
            )
        },
        Some(4)
    );
    assert_eq!(&lengths[..2], &[png.len() as u64, tree.len() as u64]);
    assert_eq!(lengths[2], length(&report, 24) as u64);

    // With exactly that room lent, the call draws.
    let mut drawn_png = vec![0u8; png.len()];
    let mut drawn_tree = vec![0u8; tree.len()];
    report.fill(0xff);
    let table = lent(
        view,
        context,
        &font,
        buffers,
        [
            drawn_png.as_mut_ptr() as usize,
            drawn_png.len(),
            drawn_tree.as_mut_ptr() as usize,
            drawn_tree.len(),
        ],
    );
    assert_eq!(
        unsafe { runtime.invoke("main", &[&table as *const _ as i64]) },
        Some(0),
        "report: {report:?}"
    );
    assert_eq!(
        (length(&report, 8), length(&report, 16), length(&report, 24)),
        (png.len(), tree.len(), 0)
    );
    assert_eq!(drawn_png, png, "the picture");
    assert_eq!(drawn_tree, tree, "the element tree");

    // The request is as the header lays it out.
    assert_eq!(&request[..8], &[1, 0, 0, 0, 1, 0, 0, 0]);
    assert_eq!(
        &request[152..164],
        [160.0f32, 140.0f32, 1.0f32]
            .iter()
            .flat_map(|value| value.to_bits().to_le_bytes())
            .collect::<Vec<u8>>()
    );
    assert_eq!(request[120..152], [0; 32], "the unused slots for fonts");

    // A slot of a font outside 0 to 3 stores nothing in the request.
    let filled = request;
    for slot in [-1, 4, 7] {
        assert_eq!(
            unsafe {
                runtime.invoke(
                    "inuit-host-font-slot-outside",
                    &[request.as_mut_ptr() as i64, slot],
                )
            },
            Some(1),
            "slot {slot}"
        );
    }
    assert_eq!(
        request, filled,
        "a slot outside 0 to 3 wrote into the request"
    );

    // What was drawn is a picture of the size asked and an element tree.
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    let side = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap());
    assert_eq!((side(16), side(20)), (160, 140));
    assert_eq!(tree.first(), Some(&b'{'));
    assert_eq!(tree.last(), Some(&b'\n'));
}
