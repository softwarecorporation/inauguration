//! Package Inuit's interfaces with the host Rust runtime as a static archive.
//!
//! The interface of the guest, which a program in `.in` reaches through
//! `shared/inuit/inuit.in`, and the hosted interface, which draws a template
//! or a View IR into a picture and an element tree and is reached through
//! `shared/inuit/host.in`.
pub use inuit_abi::{
    inuit_controls, inuit_edit, inuit_focus_next, inuit_key, inuit_paint,
    inuit_paint_with_scratch, inuit_render, inuit_render_cached, inuit_export_scene,
};
pub use inuit_host::inuit_host_render;
