//! `in inuit`: draws a screen with Inuit, the renderer of `.inui` files.
//!
//! Inuit is a project of its own, `softwarecorporation/inuit`. A screen in the
//! Crepus format is read, drawn, and written as a picture and an element tree.
//!
//! When `in` is built with the `inuit` Cargo feature, Inuit's hosted interface
//! is linked into it and draws in this process. Otherwise this command runs
//! Inuit's own `inuit` program, which is found through `INUIT_BIN`, or on the
//! `PATH`.
//!
//! The two give the same picture and the same element tree for View IR, and
//! for a template with no `include` and no component file beside it. The
//! hosted interface lowers a template from its text alone, so it cannot read
//! an `include` or a component from a file beside the screen, where Inuit's
//! own program reads both.

use crate::Result;
use clap::Subcommand;

/// What to do with Inuit.
#[derive(Subcommand, Debug)]
pub enum InuitCommand {
    /// Draw a screen to a picture and an element tree.
    #[command(about = "Draw a screen to a picture and an element tree")]
    Render {
        /// The screen: an `.inui` file, or a View IR file in JSON.
        path: String,
        /// A JSON file with the values the screen's bindings name.
        #[arg(long)]
        context: Option<String>,
        /// Where to write the picture, as a PNG file.
        #[arg(long)]
        snap: Option<String>,
        /// Where to write the element tree, as a JSON file.
        #[arg(long)]
        tree: Option<String>,
        /// A TrueType or OpenType font to draw with, instead of the system font.
        #[arg(long)]
        font: Option<String>,
        /// The width of the screen, in points.
        #[arg(long, default_value_t = 390.0)]
        width: f32,
        /// The height of the screen, in points.
        #[arg(long, default_value_t = 844.0)]
        height: f32,
        /// Device pixels in a point.
        #[arg(long, default_value_t = 2.0)]
        scale: f32,
    },
}

/// The `inuit` program: the one `named`, when that is a path to a file that
/// can be run, or else the first file called `inuit` in the directories of
/// `paths` that can be run.
///
/// A name without a directory in it is not taken as the named program: it
/// would be checked beside the current directory and run from the path, which
/// may hold a different file. It is looked up on the path under its own name
/// first, so that `inuit-debug` names a program of its own, and then the file
/// called `inuit` is looked up.
///
/// The caller reads `INUIT_BIN` and `PATH` and passes them in, so the lookup
/// itself changes nothing and the tests of this file do not touch the
/// environment while they run side by side.
#[cfg(not(feature = "inuit"))]
fn inuit_program(
    named: Option<std::ffi::OsString>,
    paths: Option<std::ffi::OsString>,
) -> Option<std::path::PathBuf> {
    let named = named.filter(|named| !named.is_empty());
    if let Some(named) = named.as_ref().filter(|named| {
        let named = std::path::Path::new(named);
        named.is_absolute() || named.components().count() > 1
    }) {
        let named = std::path::PathBuf::from(named);
        if runnable(&named) {
            return Some(named);
        }
    }
    let directories: Vec<std::path::PathBuf> = std::env::split_paths(&paths?).collect();
    let bare = named.filter(|named| {
        std::path::Path::new(named).components().count() == 1
            && !std::path::Path::new(named).is_absolute()
    });
    if let Some(found) = bare.and_then(|bare| {
        directories
            .iter()
            .map(|dir| dir.join(&bare))
            .find(|program| runnable(program))
    }) {
        return Some(found);
    }
    directories
        .iter()
        .map(|dir| dir.join("inuit"))
        .find(|program| runnable(program))
}

/// True when a file can be run: it is a file, and on a Unix system the user
/// of this process may execute it. A file that carries a permission to run
/// only for its group or for others is not taken, because the launch would
/// then be refused, and the program called `inuit` is looked up instead.
#[cfg(not(feature = "inuit"))]
fn runnable(path: &std::path::Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(not(unix))]
    return true;
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        // SAFETY: `path` is a valid string of the C kind, and `access` only
        // reads it and answers for the user of this process.
        unsafe { libc::access(path.as_ptr(), libc::X_OK) == 0 }
    }
}

/// The error for a machine that has no `inuit` program.
#[cfg(not(feature = "inuit"))]
fn no_inuit_program() -> crate::InError {
    crate::InError::Message(
        "`inuit` was not found. Build Inuit and put its `inuit` program on the PATH, or \
         name it with INUIT_BIN."
            .to_string(),
    )
}

/// Draws the screen with the flags the command was given: through Inuit's
/// hosted interface when it is linked into this program, and otherwise with
/// Inuit's own program.
pub(crate) fn cmd_inuit(command: InuitCommand) -> Result<()> {
    if !cfg!(inuit_required_host)
        && std::env::var("INUIT_INAUGURATION").as_deref() == Ok("required")
    {
        return Err(crate::InError::Message(
            "INUIT_INAUGURATION=required needs `in` built with --features inuit in required mode; external renderers and unverified hosts are not accepted (see shared/inuit/README.md)".into(),
        ));
    }
    let InuitCommand::Render {
        path,
        context,
        snap,
        tree,
        font,
        width,
        height,
        scale,
    } = command;
    #[cfg(feature = "inuit")]
    {
        hosted::render(&path, context, snap, tree, font, width, height, scale)
    }
    #[cfg(not(feature = "inuit"))]
    {
        run_program(path, context, snap, tree, font, width, height, scale)
    }
}

/// Runs `inuit render` with the flags the command was given.
#[cfg(not(feature = "inuit"))]
fn run_program(
    path: String,
    context: Option<String>,
    snap: Option<String>,
    tree: Option<String>,
    font: Option<String>,
    width: f32,
    height: f32,
    scale: f32,
) -> Result<()> {
    let program = inuit_program(std::env::var_os("INUIT_BIN"), std::env::var_os("PATH"))
        .ok_or_else(no_inuit_program)?;
    let mut invocation = std::process::Command::new(&program);
    invocation.arg("render").arg(&path);
    for (flag, value) in [
        ("--context", context),
        ("--snap", snap),
        ("--tree", tree),
        ("--font", font),
    ] {
        if let Some(value) = value {
            invocation.arg(flag).arg(value);
        }
    }
    invocation
        .arg("--width")
        .arg(width.to_string())
        .arg("--height")
        .arg(height.to_string())
        .arg("--scale")
        .arg(scale.to_string());
    let status = invocation
        .status()
        .map_err(|err| crate::InError::Message(format!("run `{}`: {err}", program.display())))?;
    if !status.success() {
        return Err(crate::InError::Message(format!(
            "`inuit render {path}` ended with {status}"
        )));
    }
    Ok(())
}

/// Inuit's hosted interface, as `inuit_host.h` lays it out on a 64-bit
/// machine. The caller lends a request and a report, and every buffer.
#[cfg(feature = "inuit")]
mod hosted {
    use crate::{InError, Result};

    const OK: u32 = 0;
    /// The buffers lent for the picture and the element tree are too small.
    /// The report gives their exact sizes.
    const NO_ROOM: u32 = 4;
    const TEMPLATE: u32 = 0;
    const VIEW_IR: u32 = 1;
    /// The room lent for the message of a refusal before its length is known.
    const MESSAGE_ROOM: usize = 1024;

    #[repr(C)]
    struct Bytes {
        data: *const u8,
        len: u64,
    }

    #[repr(C)]
    struct Font {
        bytes: Bytes,
        index: u32,
    }

    #[repr(C)]
    struct Buffer {
        data: *mut u8,
        capacity: u64,
    }

    /// What the interface takes.
    #[repr(C)]
    struct Request {
        version: u32,
        kind: u32,
        screen: Bytes,
        context: Bytes,
        folder: Bytes,
        fonts: [Font; 4],
        width: f32,
        height: f32,
        scale: f32,
        png: Buffer,
        tree: Buffer,
        message: Buffer,
    }

    /// What it gives back.
    #[repr(C)]
    #[derive(Default)]
    struct Report {
        code: u32,
        png_len: u64,
        tree_len: u64,
        message_len: u64,
    }

    const _: () = {
        assert!(size_of::<Request>() == 216);
        assert!(size_of::<Report>() == 32);
    };

    /// The screen: a template when the file is one, as Inuit's own command
    /// reads it, and View IR for any other file.
    fn screen(path: &str) -> Result<(Vec<u8>, u32)> {
        let bytes =
            std::fs::read(path).map_err(|error| InError::Message(format!("{path}: {error}")))?;
        let kind = if path.ends_with(".inui") || path.ends_with(".crepus") {
            TEMPLATE
        } else {
            VIEW_IR
        };
        Ok((bytes, kind))
    }

    /// Draws a screen through Inuit's hosted interface, in this process, and
    /// writes the picture and the element tree where asked.
    pub(super) fn render(
        path: &str,
        context: Option<String>,
        snap: Option<String>,
        tree: Option<String>,
        font: Option<String>,
        width: f32,
        height: f32,
        scale: f32,
    ) -> Result<()> {
        let (screen, kind) = screen(path)?;
        let read = |path: &str| {
            std::fs::read(path).map_err(|error| InError::Message(format!("{path}: {error}")))
        };
        let context = match &context {
            Some(path) => read(path)?,
            None => b"{}".to_vec(),
        };
        let font = match &font {
            Some(path) => Some(read(path)?),
            None => None,
        };
        // Relative names of pictures are read from the folder of the screen.
        let folder = std::path::Path::new(path)
            .parent()
            .map(std::path::Path::to_string_lossy)
            .filter(|folder| !folder.is_empty())
            .unwrap_or_else(|| ".".into())
            .into_owned();

        let mut report = Report::default();
        let mut message = vec![0u8; MESSAGE_ROOM];
        // The same request, with the buffers lent to one call.
        let mut draw =
            |png: &mut [u8], tree: &mut [u8], message: &mut [u8], report: &mut Report| {
                call(
                    &screen,
                    kind,
                    &context,
                    font.as_deref(),
                    folder.as_bytes(),
                    width,
                    height,
                    scale,
                    png,
                    tree,
                    message,
                    report,
                )
            };
        // The first call measures the picture and the element tree.
        let code = draw(&mut [], &mut [], &mut message, &mut report);
        if code != NO_ROOM {
            return refused(&mut draw, code, &mut message, &mut report, path);
        }
        let mut png = vec![0u8; report.png_len as usize];
        let mut element_tree = vec![0u8; report.tree_len as usize];
        // The second call draws into exactly that room.
        let code = draw(&mut png, &mut element_tree, &mut message, &mut report);
        if code != OK {
            return refused(&mut draw, code, &mut message, &mut report, path);
        }
        if (report.png_len, report.tree_len) != (png.len() as u64, element_tree.len() as u64) {
            return Err(InError::Message(format!(
                "`inuit render {path}`: Inuit measured {} bytes for the picture and {} for \
                 the element tree, and wrote {} and {}",
                png.len(),
                element_tree.len(),
                report.png_len,
                report.tree_len
            )));
        }
        for (target, bytes) in [(snap, &png), (tree, &element_tree)] {
            if let Some(target) = target {
                std::fs::write(&target, bytes)
                    .map_err(|error| InError::Message(format!("{target}: {error}")))?;
            }
        }
        Ok(())
    }

    /// Says why Inuit refused the screen, with the whole message of the
    /// report. The report gives the length of a message even when the buffer
    /// lent for it is shorter, so a longer message is asked for again with a
    /// buffer of that length.
    fn refused(
        draw: &mut impl FnMut(&mut [u8], &mut [u8], &mut [u8], &mut Report) -> u32,
        code: u32,
        message: &mut Vec<u8>,
        report: &mut Report,
        path: &str,
    ) -> Result<()> {
        let mut code = code;
        if report.message_len > message.len() as u64 {
            message.resize(report.message_len as usize, 0);
            code = draw(&mut [], &mut [], message, report);
        }
        let length = (message.len() as u64).min(report.message_len) as usize;
        let text = String::from_utf8_lossy(&message[..length]);
        Err(InError::Message(if text.is_empty() {
            format!("`inuit render {path}` was refused with code {code}")
        } else {
            format!("`inuit render {path}`: {text}")
        }))
    }

    /// Calls the interface once with the buffers given.
    #[allow(clippy::too_many_arguments)]
    fn call<'a>(
        screen: &'a [u8],
        kind: u32,
        context: &'a [u8],
        font: Option<&'a [u8]>,
        folder: &'a [u8],
        width: f32,
        height: f32,
        scale: f32,
        png: &'a mut [u8],
        tree: &'a mut [u8],
        message: &'a mut [u8],
        report: &mut Report,
    ) -> u32 {
        let bytes = |data: &'a [u8]| Bytes {
            data: data.as_ptr(),
            len: data.len() as u64,
        };
        let buffer = |data: &'a mut [u8]| Buffer {
            data: data.as_mut_ptr(),
            capacity: data.len() as u64,
        };
        let (png, tree, message) = (buffer(png), buffer(tree), buffer(message));
        let request = Request {
            version: 1,
            kind,
            screen: bytes(screen),
            context: bytes(context),
            folder: bytes(folder),
            fonts: [
                Font {
                    bytes: bytes(font.unwrap_or(&[])),
                    index: 0,
                },
                Font {
                    bytes: bytes(&[]),
                    index: 0,
                },
                Font {
                    bytes: bytes(&[]),
                    index: 0,
                },
                Font {
                    bytes: bytes(&[]),
                    index: 0,
                },
            ],
            width,
            height,
            scale,
            png,
            tree,
            message,
        };
        // SAFETY: the request and the report are laid out as the header says,
        // and every buffer is lent apart from the others.
        unsafe {
            inauguration::native_emit::native_link::inuit_host_render(
                (&request as *const Request).cast(),
                (report as *mut Report).cast(),
            )
        }
    }

    #[cfg(test)]
    mod message_tests {
        use super::*;

        /// Inuit refused the screen, and the report says why.
        const INVALID: u32 = 1;

        #[test]
        fn a_message_longer_than_the_room_lent_is_asked_for_again() {
            let long = "x".repeat(MESSAGE_ROOM * 2);
            // What Inuit does: write only what fits, and say how long it all is.
            let mut lent = 0;
            let mut draw = |_: &mut [u8], _: &mut [u8], message: &mut [u8], report: &mut Report| {
                lent = message.len();
                report.message_len = long.len() as u64;
                let length = message.len().min(long.len());
                message[..length].copy_from_slice(&long.as_bytes()[..length]);
                INVALID
            };
            let mut message = vec![0u8; MESSAGE_ROOM];
            let mut report = Report {
                message_len: long.len() as u64,
                ..Default::default()
            };
            let error = refused(&mut draw, INVALID, &mut message, &mut report, "screen.json")
                .unwrap_err()
                .to_string();
            assert_eq!(
                lent,
                long.len(),
                "the buffer lent is as long as the report says"
            );
            assert!(error.contains(&long), "{error}");
        }
    }
}

#[cfg(all(test, not(feature = "inuit")))]
mod tests {
    use super::*;

    fn empty_program(folder: &std::path::Path, name: &str) -> std::path::PathBuf {
        let program = folder.join(name);
        std::fs::write(&program, b"").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        program
    }

    #[test]
    fn a_named_program_is_taken_only_when_it_can_be_run() {
        let missing = std::env::temp_dir().join("inuit-that-is-not-here");
        assert_eq!(
            inuit_program(Some(missing.clone().into_os_string()), None),
            None
        );
        // A path that exists but cannot be run is not taken either.
        let folder = std::env::temp_dir().join(format!("inuit-named-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let dormant = folder.join("inuit");
        std::fs::write(&dormant, b"").unwrap();
        let found = inuit_program(Some(dormant.into_os_string()), None);
        std::fs::remove_dir_all(&folder).unwrap();
        // Only a Unix system refuses a file that has no permission to run.
        #[cfg(unix)]
        assert_eq!(
            found, None,
            "a file without a permission to run is not taken"
        );
        #[cfg(not(unix))]
        let _ = missing;
    }

    #[test]
    fn a_bare_name_is_looked_up_on_the_path() {
        let folder = std::env::temp_dir().join(format!("inuit-bare-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let program = empty_program(&folder, "inuit");
        let paths = std::env::join_paths([&folder]).unwrap();
        let found = inuit_program(Some("inuit".into()), Some(paths.clone()));
        let direct = inuit_program(None, Some(paths));
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(found, direct);
        assert_eq!(direct, Some(program));
        assert_eq!(inuit_program(None, None), None);
    }

    #[test]
    fn a_bare_name_of_its_own_is_looked_up_before_inuit() {
        let folder = std::env::temp_dir().join(format!("inuit-own-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let other = empty_program(&folder, "inuit");
        let named = empty_program(&folder, "inuit-debug");
        let paths = std::env::join_paths([&folder]).unwrap();
        let found = inuit_program(Some("inuit-debug".into()), Some(paths.clone()));
        // A bare name that the path does not hold gives way to `inuit`.
        let fallback = inuit_program(Some("inuit-release".into()), Some(paths));
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(
            found,
            Some(named),
            "a bare name is looked up under its own name"
        );
        assert_eq!(fallback, Some(other));
    }

    #[test]
    fn the_first_program_that_can_be_run_is_taken() {
        let first = std::env::temp_dir().join(format!("inuit-first-{}", std::process::id()));
        let second = std::env::temp_dir().join(format!("inuit-second-{}", std::process::id()));
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        std::fs::write(first.join("inuit"), b"").unwrap();
        let runnable = empty_program(&second, "inuit");
        let paths = std::env::join_paths([&first, &second]).unwrap();
        let found = inuit_program(None, Some(paths));
        std::fs::remove_dir_all(&first).unwrap();
        std::fs::remove_dir_all(&second).unwrap();
        assert_eq!(found, Some(runnable));
    }

    #[test]
    fn without_the_program_the_command_says_how_to_get_it() {
        assert!(no_inuit_program().to_string().contains("INUIT_BIN"));
    }
}

#[cfg(all(test, feature = "inuit"))]
mod hosted_tests {
    use super::*;

    fn fixture(name: &str) -> String {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/inuit")
            .join(name)
            .to_string_lossy()
            .into_owned()
    }

    fn font() -> String {
        [
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/System/Library/Fonts/Supplemental/Arial.ttf",
        ]
        .into_iter()
        .find(|path| std::path::Path::new(path).is_file())
        .expect("install DejaVu Sans or Arial for the Inuit scene")
        .to_string()
    }

    /// Draws a screen with the command, at 160 by 140 points, writing the
    /// picture and the element tree into the folder.
    fn draw(folder: &std::path::Path, screen: &str) -> Result<(Vec<u8>, Vec<u8>)> {
        let snap = folder.join("screen.png");
        let tree = folder.join("screen.json");
        let file = |path: &std::path::Path| path.to_string_lossy().into_owned();
        cmd_inuit(InuitCommand::Render {
            path: screen.to_string(),
            context: Some(fixture("context.json")),
            snap: Some(file(&snap)),
            tree: Some(file(&tree)),
            font: Some(font()),
            width: 160.0,
            height: 140.0,
            scale: 1.0,
        })?;
        Ok((std::fs::read(snap)?, std::fs::read(tree)?))
    }

    fn folder(name: &str) -> std::path::PathBuf {
        let folder = std::env::temp_dir().join(format!("in-inuit-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn the_command_draws_in_this_process_and_alike_each_time() {
        let folder = folder("draws");
        let screen = fixture("scene.v7.json");
        let (png, tree) = draw(&folder, &screen).unwrap();
        let (again_png, again_tree) = draw(&folder, &screen).unwrap();
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(png, again_png, "the picture");
        assert_eq!(tree, again_tree, "the element tree");
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let side = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap());
        assert_eq!((side(16), side(20)), (160, 140));
        assert_eq!(tree.first(), Some(&b'{'));
        assert_eq!(tree.last(), Some(&b'\n'));
    }

    /// The names of the entries of a folder, in order.
    fn entries(folder: &std::path::Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn the_command_writes_only_what_was_asked_for() {
        let screen = fixture("scene.v7.json");
        let folders: Vec<std::path::PathBuf> = [
            std::path::Path::new(&screen)
                .parent()
                .unwrap()
                .to_path_buf(),
            std::env::current_dir().unwrap(),
        ]
        .into();
        let before: Vec<Vec<String>> = folders.iter().map(|f| entries(f)).collect();
        cmd_inuit(InuitCommand::Render {
            path: screen,
            context: None,
            snap: None,
            tree: None,
            // A machine may have no font of its system that Inuit can read.
            font: Some(font()),
            width: 160.0,
            height: 140.0,
            scale: 1.0,
        })
        .unwrap();
        let after: Vec<Vec<String>> = folders.iter().map(|f| entries(f)).collect();
        assert_eq!(
            after, before,
            "the command wrote a file that was not asked for"
        );
    }

    #[test]
    fn a_screen_that_inuit_refuses_is_named_with_the_message_of_inuit() {
        let folder = folder("refused");
        let screen = folder.join("not-a-screen.json");
        std::fs::write(&screen, "this is not View IR").unwrap();
        let error = draw(&folder, &screen.to_string_lossy())
            .unwrap_err()
            .to_string();
        std::fs::remove_dir_all(&folder).unwrap();
        // The reason comes from Inuit, and is more than the name of the screen.
        let prefix = format!("`inuit render {}`: ", screen.display());
        assert!(
            error
                .strip_prefix(&prefix)
                .is_some_and(|reason| !reason.is_empty()),
            "{error}"
        );
    }

    #[test]
    fn a_screen_that_cannot_be_read_is_named() {
        let folder = folder("missing");
        let screen = folder.join("missing.json");
        let error = draw(&folder, &screen.to_string_lossy())
            .unwrap_err()
            .to_string();
        std::fs::remove_dir_all(&folder).unwrap();
        assert!(error.contains("missing.json"), "{error}");
    }
}
