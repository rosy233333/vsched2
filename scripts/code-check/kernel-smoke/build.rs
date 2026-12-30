fn main() {
    // RF-10：沿用同一测试内核的链接约定，不影响库或 OS 仓。
    println!(
        "cargo:rustc-link-arg=-T{}/kernel.ld",
        std::env::var("CARGO_MANIFEST_DIR").unwrap()
    );
    println!("cargo:rerun-if-changed=kernel.ld");
}
