//! `in inuit`: draws a screen with Inuit, the renderer of `.inui` files.
//!
//! Inuit is a project of its own, `softwarecorporation/inuit`. This command
//! runs its `inuit` program, which reads a screen in the Crepus format, draws
//! it, and writes a picture and an element tree. The program is found through
//! `INUIT_BIN`, or on the `PATH`.

use crate::{InError, Result};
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

/// The `inuit` program: the one `INUIT_BIN` names, or the first one on `PATH`.
fn inuit_program() -> Option<std::path::PathBuf> {
    if let Some(named) = std::env::var_os("INUIT_BIN") {
        let named = std::path::PathBuf::from(named);
        return named.is_file().then_some(named);
    }
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|dir| dir.join("inuit"))
            .find(|program| program.is_file())
    })
}

/// Runs `inuit render` with the flags the command was given.
pub(crate) fn cmd_inuit(command: InuitCommand) -> Result<()> {
    let program = inuit_program().ok_or_else(|| {
        InError::Message(
            "`inuit` was not found. Build Inuit and put its `inuit` program on the PATH, or \
             name it with INUIT_BIN."
                .to_string(),
        )
    })?;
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
        .map_err(|err| InError::Message(format!("run `{}`: {err}", program.display())))?;
    if !status.success() {
        return Err(InError::Message(format!(
            "`inuit render {path}` ended with {status}"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inuit_bin_names_the_program_and_must_exist() {
        let missing = std::env::temp_dir().join("inuit-that-is-not-here");
        // SAFETY: the test runs alone in its process for this variable.
        unsafe { std::env::set_var("INUIT_BIN", &missing) };
        assert_eq!(inuit_program(), None);
        // SAFETY: as above.
        unsafe { std::env::remove_var("INUIT_BIN") };
    }

    #[test]
    fn without_the_program_the_command_says_how_to_get_it() {
        // SAFETY: the test runs alone in its process for these variables.
        unsafe {
            std::env::set_var(
                "INUIT_BIN",
                std::env::temp_dir().join("inuit-that-is-not-here"),
            );
        }
        let command = InuitCommand::Render {
            path: "screen.inui".to_string(),
            context: None,
            snap: None,
            tree: None,
            font: None,
            width: 390.0,
            height: 844.0,
            scale: 2.0,
        };
        let message = cmd_inuit(command).unwrap_err().to_string();
        // SAFETY: as above.
        unsafe { std::env::remove_var("INUIT_BIN") };
        assert!(message.contains("INUIT_BIN"), "{message}");
    }
}
