#[cfg(not(target_arch = "wasm32"))]
fn main() {
    nestread_app::run_app();
}
