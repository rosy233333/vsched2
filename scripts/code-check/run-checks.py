#!/usr/bin/env python3
"""C5-07 审核：复用 C1～C4 验证入口，默认仍只跑主机测试和一次 RISC-V 编译。"""
import argparse
import os
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[2]
TOOLCHAIN = "nightly-2025-12-12"


def run(args, *, env=None):
    print("+ " + " ".join(map(str, args)), flush=True)
    subprocess.run(list(map(str, args)), cwd=ROOT, env=env, check=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    # C5-07 审核：增加接收队列测试，不另建构建工具或默认扩大验证矩阵。
    # C6-09 审核：继续复用同一测试/构建入口，只增加阶段和导出检查项。
    # C7-08 审核：复用一次主机测试/四核编译；只增加当前阶段及新导出检查。
    # C8-12 审核：延续同一最小入口；完整生成物检查通过 --vdso 按需运行。
    # C9-07 审核：继续复用同一入口；c9 的可选冒烟只给现有测试内核启用 idle 场景。
    # C10-07 审核：生命周期收尾复用所有既有测试和生成物检查。
    parser.add_argument("stage", choices=["c1", "c2", "c3", "c4", "c5", "c6", "c7", "c8", "c9", "c10"])
    parser.add_argument("--full", action="store_true", help="also run static audit and extra targets")
    parser.add_argument("--vdso", action="store_true", help="also link vDSO and generate wrapper")
    parser.add_argument("--kernel-smoke", action="store_true", help="C8-C10: boot the minimal RISC-V kernel in QEMU")
    parser.add_argument("--output-root", type=Path, default=Path("/tmp/vsched2-code-check"))
    args = parser.parse_args()
    output = args.output_root.resolve()
    cargo = ["cargo", "+" + TOOLCHAIN]
    # C2-14 审核：旧矩阵和审计保留为可选项，不再增加每次验证的默认负担。
    if args.stage != "c1" and args.full:
        run([sys.executable, "scripts/code-check/check-c2-state-access.py"])
    test = cargo + ["test", "--offline", "--locked", "--lib", "--target",
                    "x86_64-unknown-linux-gnu", "--target-dir", output / "tests"]
    if args.stage == "c1":
        test.append("irq::tests::")
    run(test)
    for cpus in ([1, 4] if args.full else [4]):
        env = dict(os.environ, CPU_NUM=str(cpus))
        run(cargo + ["check", "--offline", "--locked", "--lib", "--target",
                     "riscv64gc-unknown-none-elf", "--features", "vdso_only",
                     "--target-dir", output / "riscv-check"], env=env)
    if args.full:
        run(cargo + ["check", "--offline", "--locked", "--lib", "--target",
                     "x86_64-unknown-none", "--target-dir", output / "interface-check"])
    if args.vdso:
        # 构建器会打印子进程环境；只传必需变量，避免输出调用方的完整环境。
        env = {key: os.environ[key] for key in ["HOME", "PATH"] if key in os.environ}
        env["CPU_NUM"] = "4"
        vdso = output / "vdso"
        run(cargo + ["run", "--offline", "--locked", "--manifest-path",
                     "scripts/code-check/c1-vdso-check/Cargo.toml", "--target-dir",
                     output / "build-tool", "--", vdso], env=env)
        if args.stage != "c1":
            check = [sys.executable, "scripts/code-check/check-c2-vdso.py", vdso]
            if args.stage in {"c5", "c6", "c7", "c8", "c9", "c10"}:
                check.append("--c5")
            if args.stage in {"c6", "c7", "c8", "c9", "c10"}:
                check.append("--c6")
            if args.stage in {"c7", "c8", "c9", "c10"}:
                check.append("--c7")
            if args.stage in {"c8", "c9", "c10"}:
                check.append("--c8")
            if args.stage in {"c9", "c10"}:
                check.append("--c9")
            if args.stage == "c10":
                check.append("--c10")
            run(check)
        if args.stage in {"c5", "c6", "c7", "c8", "c9", "c10"}:
            # VD-03 审核：仅在显式 --vdso 时编译生成 API，验证导出类型能被调用侧使用。
            # 生成器复制了源码锁文件；首次解析允许补齐 API 专属依赖，不使用 --locked。
            run(cargo + ["check", "--offline", "--manifest-path", vdso / "libvsched2/Cargo.toml",
                         "--target", "riscv64gc-unknown-none-elf", "--target-dir",
                         output / "generated-api"], env=env)
    if args.kernel_smoke:
        if args.stage not in {"c8", "c9", "c10"}:
            parser.error("--kernel-smoke requires c8, c9 or c10")
        # C8-12 审核：两种编译配置分别覆盖单核借栈/多核先离栈分支；QEMU 都只启动一个 hart。
        # 这不是 SMP 实际并发验收。必须检查 PASS 文本，不能只依靠 virt 退出码。
        for cpus in [1, 4]:
            env = dict(os.environ, CPU_NUM=str(cpus))
            build = cargo + ["build", "--offline", "--locked", "--manifest-path",
                "scripts/code-check/c8-kernel-smoke/Cargo.toml", "--target",
                "riscv64gc-unknown-none-elf", "--target-dir", output / "kernel-smoke"]
            if args.stage == "c9":
                build += ["--features", "c9-idle"]
            if args.stage == "c10":
                build += ["--features", "c10-lifecycle"]
            run(build, env=env)
            kernel = output / "kernel-smoke/riscv64gc-unknown-none-elf/debug/c8-kernel-smoke"
            command = ["qemu-system-riscv64", "-machine", "virt", "-m", "128M", "-smp", "1",
                "-nographic", "-bios", "default", "-kernel", str(kernel)]
            result = subprocess.run(command, capture_output=True, timeout=20, check=True)
            log = (result.stdout + result.stderr).decode(errors="replace")
            (output / f"{args.stage}-kernel-smoke-cpu{cpus}.log").write_text(log)
            stage = args.stage.upper()
            assert f"{stage} KERNEL SMOKE PASS" in log and "KERNEL SMOKE FAIL" not in log, log
            print(f"{stage} QEMU kernel smoke PASS (CPU_NUM={cpus}, one active hart)", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
