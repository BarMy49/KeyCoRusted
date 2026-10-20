fn main() {
    let ui = std::path::Path::new("src/ui/main_window.slint");
    slint_build::compile(ui).expect("failed to compile the Pico Keypad Slint UI");
    println!("cargo:rerun-if-changed={}", ui.display());
    println!("cargo:rerun-if-changed=src/ui/icon_win.png");
}
