//! The MINILOUD editor (egui) and its window, shared by every format. The per-system pieces are in
//! `platform`.

pub mod editor;
/// The egui version the editor uses, for hosts that draw their own controls next to it.
pub use egui_baseview::egui;
pub mod gui;
mod platform;
