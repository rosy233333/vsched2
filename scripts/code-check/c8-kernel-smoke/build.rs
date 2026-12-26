fn main() {
    // C8-12 审核：独立测试内核，只为本包设置链接脚本，不影响库或 OS 仓。
    println!(
        "cargo:rustc-link-arg=-T{}/kernel.ld",
        std::env::var("CARGO_MANIFEST_DIR").unwrap()
    );
    println!("cargo:rerun-if-changed=kernel.ld");
}
