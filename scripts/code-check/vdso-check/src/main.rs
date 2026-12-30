//! RF-10：最终测试集共用的 vDSO 构建器，不读写任何 OS 仓的生成物。
//! C1 审核：本机缺少 sibling vdso_builder，提供等价的固定版本离线验证入口。
//! 依据：doc/编译命令.md；运行方法与验证范围见 doc/plans/0003-scheduler-refactor/c1-irq.md。

use std::{env, fs, path::PathBuf};

use build_vdso::{build_vdso, BuildConfig};

fn main() {
    let out_dir = PathBuf::from(env::args_os().nth(1).expect("需要指定独立输出目录"));
    fs::create_dir_all(&out_dir).expect("创建输出目录失败");
    let out_dir = out_dir.canonicalize().expect("解析输出目录失败");
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .expect("找不到 vsched2 源码");

    // 构建器会清除 CARGO_* 环境变量；在生成物目录显式约束离线解析，
    // 避免内层 cargo 忽略外层 --offline 后访问网络。
    let config_dir = out_dir.join("vdso_wrapper/.cargo");
    fs::create_dir_all(&config_dir).expect("创建离线配置目录失败");
    fs::write(config_dir.join("config.toml"), "[net]\noffline = true\n")
        .expect("写入生成物离线配置失败");
    // wrapper 是独立包；沿用源码锁文件，避免重新解析时选不到已撤回的固定版本。
    fs::copy(
        source.join("Cargo.lock"),
        out_dir.join("vdso_wrapper/Cargo.lock"),
    )
    .expect("复制源码锁文件失败");

    // C1 审核：固定同一份源码、feature 与工具链，生成新 .so/wrapper，不手改旧符号偏移。
    let mut config = BuildConfig::new(source.to_str().unwrap(), "vsched2");
    config.out_dir = out_dir.to_str().unwrap().to_owned();
    config.so_name = "libvsched2".to_owned();
    config.api_lib_name = "libvsched2".to_owned();
    config.toolchain = "nightly-2025-12-12".to_owned();
    config.features = vec!["vdso_only".to_owned()];
    config.log = true;
    build_vdso(&config);
    // VD-03 审核：生成 API 也是独立包；沿用源码锁定的 spin，避免重新解析已撤回版本。
    // 只写测试输出目录，不改变调用者的依赖；供 --vdso 后的 API 编译检查使用。
    fs::copy(
        source.join("Cargo.lock"),
        out_dir.join("libvsched2/Cargo.lock"),
    )
    .expect("复制生成 API 的依赖锁文件失败");
}
