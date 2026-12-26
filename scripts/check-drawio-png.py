#!/usr/bin/env python3
"""C2-11 审核：兼容已有文档命令；实际校验逻辑统一在 scripts/code-check。"""
import runpy
from pathlib import Path

if __name__ == "__main__":
    runpy.run_path(str(Path(__file__).resolve().parent / "code-check" / "check-drawio-png.py"), run_name="__main__")
