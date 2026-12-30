#!/usr/bin/env python3
"""RF-10：运行最终完整测试集；不再按 C1～C10 选择历史子集。"""
import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[2]
CHECKS = ROOT / "scripts/code-check"
CARGO = ["cargo", "+nightly-2025-12-12"]
CPUS = (1, 4)

# RF-10：普通 idle 与生命周期初始化后的 idle 分开保留，避免初始化改变掩盖旧回归。
# 每项均编译两种 CPU 配置，但 QEMU 始终只有一个活动 hart。
KERNEL_CASES = (
    ("cooperative", (), ("COOPERATIVE SMOKE PASS",)),
    ("idle-thread", ("idle",), ("IDLE SMOKE PASS",)),
    ("idle-coroutine", ("idle-coroutine",),
     ("IDLE SMOKE PASS", "idle Coroutine first poll")),
    ("lifecycle-thread", ("lifecycle",),
     ("LIFECYCLE SMOKE PASS", "RF user scheduler entry assembly PASS")),
    ("lifecycle-coroutine", ("lifecycle", "idle-coroutine"),
     ("LIFECYCLE SMOKE PASS", "RF user scheduler entry assembly PASS", "idle Coroutine first poll")),
    ("retired-stack", ("retired-stack",),
     ("RETIRED STACK SMOKE PASS", *(f"retired branch {i} PASS" for i in range(4)))),
)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output-root", type=Path, default=Path("/tmp/vsched2-code-check"),
                        help="构建缓存、逐项日志和 summary.json 的目录")
    args = parser.parse_args()
    output = args.output_root.resolve()
    logs = output / "logs"
    logs.mkdir(parents=True, exist_ok=True)
    report = {"status": "running", "host_tests": {}, "checks": [],
              "scope": "主机双配置、编译、vDSO/生成 API、六类单 hart QEMU；不含真实用户/SMP"}
    summary = output / "summary.json"

    def save():
        summary.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")

    # RF-10：启动即覆盖旧汇总；中途失败或被中断不能留下上一轮的总 PASS。
    save()
    env = dict(os.environ)
    env.pop("PYTHONOPTIMIZE", None)  # 子检查仍使用 assert，不允许环境变量静默关闭断言。

    def run(name, command, *, child_env=None, timeout=None, required=()):
        command = list(map(str, command))
        log = logs / f"{name}.log"
        item = {"name": name, "status": "running", "log": str(log), "command": command}
        report["checks"].append(item)
        save()
        print(f"[运行] {name}，日志：{log}", flush=True)
        try:
            with log.open("w") as stream:
                subprocess.run(command, cwd=ROOT, env=child_env if child_env is not None else env,
                               stdout=stream, stderr=subprocess.STDOUT, timeout=timeout, check=True)
            text = log.read_text(errors="replace")
            if "KERNEL SMOKE FAIL" in text or any(marker not in text for marker in required):
                raise RuntimeError(f"{name} 的成功标记不完整或出现内核失败")
        except (OSError, subprocess.SubprocessError, RuntimeError) as error:
            item["status"] = "failed"
            item["error"] = str(error)
            save()
            raise
        item["status"] = "passed"
        save()
        print(f"[通过] {name}", flush=True)
        return text

    try:
        # 缺少工具直接失败，不用跳过后的结果宣称完整通过。
        missing = [name for name in ("cargo", "readelf", "qemu-system-riscv64", "riscv64-linux-musl-ld")
                   if shutil.which(name) is None]
        if missing:
            raise RuntimeError("缺少测试工具：" + "、".join(missing))

        run("state-access", [sys.executable, CHECKS / "check-state-access.py"])
        host_names = None
        for cpus in CPUS:
            cpu_env = dict(env, CPU_NUM=str(cpus))
            text = run(f"host-cpu{cpus}", CARGO + [
                "test", "--offline", "--locked", "--lib", "--target", "x86_64-unknown-linux-gnu",
                "--target-dir", output / "tests",
            ], child_env=cpu_env)
            result = re.search(
                r"test result: ok\. (\d+) passed; 0 failed; 0 ignored; 0 measured; 0 filtered out", text)
            names = set(re.findall(r"^test (\S+)(?: - should panic)? \.\.\. ok$", text, re.M))
            if result is None or int(result.group(1)) == 0 or len(names) != int(result.group(1)):
                raise RuntimeError(f"host-cpu{cpus} 未完整运行全部主机测试")
            if host_names is not None and names != host_names:
                raise RuntimeError("两种 CPU 配置的主机用例清单不一致")
            host_names = names
            report["host_tests"][str(cpus)] = len(names)
            save()
            run(f"riscv-cpu{cpus}", CARGO + [
                "check", "--offline", "--locked", "--lib", "--target", "riscv64gc-unknown-none-elf",
                "--features", "vdso_only", "--target-dir", output / "riscv-check",
            ], child_env=cpu_env)

        for name, features in (("x86-interface", ()), ("x86-vdso", ("--features", "vdso_only"))):
            run(name, CARGO + [
                "check", "--offline", "--locked", "--lib", "--target", "x86_64-unknown-none",
                *features, "--target-dir", output / "interface-check",
            ], child_env=dict(env, CPU_NUM="4"))

        # 构建器可能打印子进程环境，只传必需变量；不输出调用者的完整环境。
        build_env = {key: env[key] for key in ("HOME", "PATH") if key in env}
        build_env["CPU_NUM"] = "4"
        vdso = output / "vdso"
        run("vdso-build", CARGO + [
            "run", "--offline", "--locked", "--manifest-path", CHECKS / "vdso-check/Cargo.toml",
            "--target-dir", output / "build-tool", "--", vdso,
        ], child_env=build_env)
        run("vdso-abi", [sys.executable, CHECKS / "check-vdso.py", vdso])
        # 生成包首次补齐 API 专属依赖，沿用旧方案离线解析；不修改源码依赖。
        run("generated-api", CARGO + [
            "check", "--offline", "--manifest-path", vdso / "libvsched2/Cargo.toml",
            "--target", "riscv64gc-unknown-none-elf", "--target-dir", output / "generated-api",
        ], child_env=build_env)

        for name, features, markers in KERNEL_CASES:
            for cpus in CPUS:
                cpu_env = dict(env, CPU_NUM=str(cpus))
                command = CARGO + [
                    "build", "--offline", "--locked", "--manifest-path", CHECKS / "kernel-smoke/Cargo.toml",
                    "--target", "riscv64gc-unknown-none-elf", "--target-dir", output / "kernel-smoke",
                ]
                if features:
                    command += ["--features", ",".join(features)]
                run(f"{name}-build-cpu{cpus}", command, child_env=cpu_env)
                kernel = output / "kernel-smoke/riscv64gc-unknown-none-elf/debug/kernel-smoke"
                run(f"{name}-qemu-cpu{cpus}", [
                    "qemu-system-riscv64", "-machine", "virt", "-m", "128M", "-smp", "1",
                    "-nographic", "-bios", "default", "-kernel", kernel,
                ], child_env=cpu_env, timeout=20, required=markers)
    except (OSError, subprocess.SubprocessError, RuntimeError) as error:
        report["status"] = "failed"
        report["error"] = str(error)
        save()
        print(f"[失败] {error}；检查日志和 {summary}", file=sys.stderr)
        return 1

    report["status"] = "passed"
    save()
    print(f"完整测试通过：主机 {report['host_tests']}；QEMU 六类 × 两配置，共 12 次单 hart 启动。")
    print(f"汇总：{summary}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
