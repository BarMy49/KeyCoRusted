use std::{env, fs, path::Path};

fn main() {
    let ui = std::path::Path::new("src/ui/main_window.slint");
    // The window is dark, so pin the std widgets to the dark Fluent style
    // instead of following the operating system's light/dark setting.
    // Window translations live in translations/<language>/LC_MESSAGES/keycorusted.po.
    let config = slint_build::CompilerConfiguration::new()
        .with_style("fluent-dark".into())
        .with_bundled_translations("translations")
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    slint_build::compile_with_config(ui, config).expect("failed to compile the Pico Keypad Slint UI");
    println!("cargo:rerun-if-changed={}", ui.display());
    println!("cargo:rerun-if-changed=src/ui/icon_win.png");
    println!("cargo:rerun-if-changed=translations");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_windows_icon();
    }
}

fn embed_windows_icon() {
    let png = fs::read("src/ui/icon_win.png").expect("failed to read the Pico Keypad icon");
    let icon_path =
        Path::new(&env::var_os("OUT_DIR").expect("OUT_DIR is not set")).join("pico_keypad.ico");
    fs::write(&icon_path, png_icon(&png)).expect("failed to generate the Windows icon file");
    let icon_path = icon_path.to_string_lossy();

    winres::WindowsResource::new()
        .set_icon(&icon_path)
        .compile()
        .expect("failed to embed the Pico Keypad icon in the Windows executable");
}

fn png_icon(png: &[u8]) -> Vec<u8> {
    const ICON_HEADER_SIZE: u32 = 22;
    const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

    assert!(
        png.starts_with(PNG_SIGNATURE),
        "Pico Keypad icon is not a PNG file"
    );
    let width = u32::from_be_bytes(png[16..20].try_into().expect("PNG width is missing"));
    let height = u32::from_be_bytes(png[20..24].try_into().expect("PNG height is missing"));
    assert!(
        width > 0 && width <= 256 && height > 0 && height <= 256,
        "PNG icon dimensions must be between 1 and 256 pixels"
    );

    let mut icon = Vec::with_capacity(ICON_HEADER_SIZE as usize + png.len());
    icon.extend_from_slice(&0u16.to_le_bytes());
    icon.extend_from_slice(&1u16.to_le_bytes());
    icon.extend_from_slice(&1u16.to_le_bytes());
    icon.push(if width == 256 { 0 } else { width as u8 });
    icon.push(if height == 256 { 0 } else { height as u8 });
    icon.push(0);
    icon.push(0);
    icon.extend_from_slice(&1u16.to_le_bytes());
    icon.extend_from_slice(&32u16.to_le_bytes());
    icon.extend_from_slice(
        &u32::try_from(png.len())
            .expect("PNG icon is too large")
            .to_le_bytes(),
    );
    icon.extend_from_slice(&ICON_HEADER_SIZE.to_le_bytes());
    icon.extend_from_slice(png);
    icon
}
