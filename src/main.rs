//! notepad_html — an extremely high-performance, GPU-accelerated WYSIWYG notes editor.
//!
//! Entry point: configures the eframe window and launches the egui app.

// Release builds are native Windows GUI applications and must not allocate a
// companion console window. Debug builds intentionally keep the console so
// startup failures and diagnostics remain visible during development.
#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]
//
// This is an application binary, not a library: several public methods and
// fields on the document/editor types are kept as intentional API surface for
// future use (undo generation, caret validation, theme fields, the light
// theme, etc.). Silence dead-code warnings for the crate rather than clutter
// every item with attributes.
#![allow(dead_code)]

mod app;
mod doc;
mod editor;
mod encoding;
mod html;
mod workspace;

use eframe::egui;
use std::env;

fn main() -> eframe::Result {
    let args: Vec<String> = env::args().collect();
    let initial_file = args.get(1).map(std::path::PathBuf::from);

    let viewport = egui::ViewportBuilder::default()
        .with_title("notepad_html")
        .with_inner_size([1100.0, 760.0])
        .with_min_inner_size([480.0, 360.0])
        .with_icon(std::sync::Arc::new(load_icon()));

    let options = eframe::NativeOptions {
        viewport,
        centered: true,
        ..Default::default()
    };

    eframe::run_native(
        "notepad_html",
        options,
        Box::new(move |cc| {
            // Install custom fonts once at creation, before the first frame.
            editor::install_fonts(&cc.egui_ctx);
            let mut visuals = egui::Visuals::dark();
            visuals.panel_fill = egui::Color32::from_rgb(0x25, 0x25, 0x25);
            visuals.window_fill = egui::Color32::from_rgb(0x2A, 0x2A, 0x2A);
            cc.egui_ctx.set_visuals(visuals);
            Ok(Box::new(app::NotepadHtmlApp::new(initial_file)))
        }),
    )
}

/// A procedurally-generated 32x32 RGBA icon (dark square with an accent border).
fn load_icon() -> egui::IconData {
    let size: u32 = 32;
    let mut rgba = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let border = x == 0 || y == 0 || x == size - 1 || y == size - 1;
            if border {
                rgba.extend_from_slice(&[0x4E, 0xC9, 0xB0, 0xFF]);
            } else {
                rgba.extend_from_slice(&[0x1E, 0x1E, 0x1E, 0xFF]);
            }
        }
    }
    egui::IconData {
        rgba,
        width: size,
        height: size,
    }
}
