#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    mcbrowser_lib::run_with_builder(|builder| {
        builder.plugin(tauri_wd::init())
    });
}
