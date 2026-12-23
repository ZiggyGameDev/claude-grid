#![windows_subsystem = "windows"]

#[macro_use]
mod log;
mod app;
mod clipboard;
mod drop;
mod dwrite;
mod feed;
mod footer;
mod media;
mod session;
mod update;
mod video;
mod view;

use std::sync::Arc;

fn main() -> eframe::Result {
    let elevated = is_elevated();
    update::remember_launch_exe();
    log::install_panic_hook();
    log!("start: v{} exe {} elevated {}", env!("CARGO_PKG_VERSION"), std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default(), elevated);
    // Started by a previous instance handing over to this (newer) build: take its place.
    let handoff = update::claim_from_args();
    update::clean_old_exe();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Claude Grid")
        .with_inner_size([1600.0, 1000.0])
        .with_min_inner_size([800.0, 500.0])
        // Windows blocks this kind of drop into an elevated window; see `drop.rs`.
        .with_drag_and_drop(!elevated)
        .with_decorations(false)
        .with_resizable(true);
    if let Some(w) = handoff.as_ref().and_then(|(h, _)| h.window.as_ref()) {
        viewport = viewport.with_position(w.pos).with_inner_size(w.size).with_maximized(w.maximized).with_active(w.focused && !w.minimized);
    }
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    let result = eframe::run_native(
        "Claude Grid",
        options,
        Box::new(move |cc| {
            egui_extras::install_image_loaders(&cc.egui_ctx);
            setup_style(&cc.egui_ctx);
            if elevated {
                drop::accept_from_unelevated(cc);
            }
            Ok(Box::new(app::App::new(&cc.egui_ctx, handoff)))
        }),
    );
    match &result {
        Ok(()) => log!("exit: event loop ended normally"),
        Err(e) => log!("exit: eframe error: {e}"),
    }
    result
}

fn setup_style(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    let font_dir = std::path::Path::new(&windir).join("Fonts");
    let mut load = |name: &str, file: &str| -> bool {
        match std::fs::read(font_dir.join(file)) {
            Ok(bytes) => {
                fonts.font_data.insert(name.into(), Arc::new(egui::FontData::from_owned(bytes).tweak(light_hinting())));
                true
            }
            Err(_) => false,
        }
    };
    let ui_font = load("ui", "segoeui.ttf");
    let mono = load("mono", "CascadiaMono.ttf") || load("mono", "consola.ttf");
    let sym = load("sym", "seguisym.ttf");
    let emoji = load("emoji", "seguiemj.ttf");

    let prop = fonts.families.entry(egui::FontFamily::Proportional).or_default();
    if ui_font {
        prop.insert(0, "ui".into());
    }
    if mono {
        prop.insert(0, "mono".into());
    }
    if sym {
        prop.push("sym".into());
    }
    if emoji {
        prop.push("emoji".into());
    }
    let monos = fonts.families.entry(egui::FontFamily::Monospace).or_default();
    if mono {
        monos.insert(0, "mono".into());
    }
    if sym {
        monos.push("sym".into());
    }
    if emoji {
        monos.push("emoji".into());
    }
    fonts.font_data.insert("bold".into(), Arc::new(egui::FontData::from_static(include_bytes!("../assets/CascadiaMono-Bold.ttf")).tweak(light_hinting())));
    let mut bold = vec!["bold".to_string()];
    if sym {
        bold.push("sym".into());
    }
    if emoji {
        bold.push("emoji".into());
    }
    fonts.families.insert(egui::FontFamily::Name("bold".into()), bold);
    ctx.set_fonts(fonts);
    let native = std::env::var_os("CLAUDE_GRID_EGUI_TEXT").is_none();
    let rasterizer = if native { dwrite::rasterizer() } else { None };

    let mut visuals = egui::Visuals::dark();
    visuals.override_text_color = Some(egui::Color32::from_rgb(0xcc, 0xcc, 0xcc));
    visuals.panel_fill = egui::Color32::from_rgb(0x0c, 0x0c, 0x0c);
    visuals.window_fill = egui::Color32::from_gray(0x14);
    visuals.extreme_bg_color = egui::Color32::from_gray(0x12);
    visuals.hyperlink_color = egui::Color32::from_rgb(0x3b, 0x8e, 0xea);
    visuals.selection.bg_fill = egui::Color32::from_rgb(0x26, 0x4f, 0x78);
    visuals.text_options.color_transfer_function = if rasterizer.is_some() {
        egui::epaint::FontColorTransferFunction::Off
    } else {
        egui::epaint::FontColorTransferFunction::Gamma(0.72)
    };
    if let Some(r) = rasterizer {
        ctx.add_glyph_rasterizer(r);
    }
    visuals.text_options.subpixel_binning = false;
    visuals.text_options.font_hinting = false;
    ctx.set_visuals(visuals);
    ctx.global_style_mut(|style| {
        use egui::{FontFamily, FontId, TextStyle};
        let body = 16.0;
        style.text_styles.insert(TextStyle::Body, FontId::new(body, FontFamily::Proportional));
        style.text_styles.insert(TextStyle::Monospace, FontId::new(body, FontFamily::Monospace));
        style.text_styles.insert(TextStyle::Small, FontId::new(12.5, FontFamily::Proportional));
        style.text_styles.insert(TextStyle::Button, FontId::new(13.5, FontFamily::Proportional));
        style.text_styles.insert(TextStyle::Heading, FontId::new(17.0, FontFamily::Proportional));
        style.spacing.scroll.floating = true;
        style.scroll_animation = egui::style::ScrollAnimation::none();
    });
}

fn light_hinting() -> egui::FontTweak {
    egui::FontTweak {
        hinting: Some(true),
        hinting_target: egui::epaint::text::HintingTarget::Smooth(egui::epaint::text::SmoothHinting {
            light: true,
            symmetric_rendering: true,
            preserve_linear_metrics: true,
        }),
        ..Default::default()
    }
}

/// Whether this process runs with an elevated (administrator) token; logged at startup.
fn is_elevated() -> bool {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }
}
